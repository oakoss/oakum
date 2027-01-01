//! The workflow oakum prints for the reader to paste. Oakum writes no CI file
//! (ADR-0003), so this text is the deliverable.

use std::path::Path;

use cap_std::fs::Dir;
use clap::Args;
use oakum::discover::{pnpm_version, JsManager};
use semver::Version;

use super::ci::{VERSION_BRANCH, VERSION_PR_AUTHOR};
use super::fs::read_resolved_text;
use super::github;
use super::install_pin::{self, Owed, PinPolicy};
use super::repository::{self, Repository};
use super::workspace::select_js;
use super::{binary_version, deliver_out, say_err, CliError};

#[derive(Debug, Args)]
pub(super) struct WorkflowArgs {
    #[command(flatten)]
    token: TokenArgs,
}

/// `oakum workflow`: the workflow alone on stdout, so `> oakum.yml` is the
/// paste, and what it still needs on stderr.
pub(super) fn run(args: &WorkflowArgs) -> Result<(), CliError> {
    let repo = repository::discover()?;
    // A pin naming another version refuses here: the Cargo workflow installs
    // this binary's version, and printing it would contradict the pin.
    let owed = install_pin::gate(&repo, PinPolicy::Adopt)?;
    let path = repo.ambient_path()?;
    let install = InstallFacts::read(repo.dir(), path, js_manager(&repo)?)?;
    let binary = binary_version()?;
    let pins = WorkflowPins::lookup(install, args.token.token())?;
    let workflow = workflow_text(&binary, &pins);
    deliver_out(&workflow).map_err(|err| CliError::undelivered("the workflow", &err))?;
    for step in pins.owed_steps(owed.as_ref(), &binary, &workflow) {
        say_err(&next_step(&step));
    }
    match owed.as_ref().and_then(Owed::refusal) {
        Some(refusal) => Err(refusal),
        None => Ok(()),
    }
}

/// A step the repository still owes; oakum performs none (ADR-0003).
pub(super) fn next_step(step: &str) -> String {
    format!("next: {step}")
}

/// Each pin is `<commit> # <tag>`, since a tag can move after the paste.
/// JavaScript actions are looked up because a baked-in major goes stale as
/// GitHub retires Node runtimes; [`INSTALL_ACTION_PIN`] is composite.
pub(super) struct WorkflowPins {
    checkout: String,
    upload: String,
    download: String,
    install: Install,
    token: Token,
    /// `actions/create-github-app-token`, looked up only for [`Token::App`].
    app_token: Option<String>,
}

/// The token the printed workflow hands oakum where it writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Token {
    /// `secrets.GITHUB_TOKEN`: every run has it, a fork's read-only.
    Default,
    /// The name of a repository secret, never its value, with `github.token`
    /// behind it: a fork receives none of the repository's secrets, and an
    /// absent one is empty.
    Named(String),
    /// An App installation token minted in each job that writes.
    App,
}

const APP_CLIENT_ID: &str = "APP_CLIENT_ID";
const APP_PRIVATE_KEY: &str = "APP_PRIVATE_KEY";

/// The token flags `init` and `migrate` share. Two flags, not one with a
/// reserved value, so no secret's name can collide with the App shape.
#[derive(Debug, Args)]
pub(super) struct TokenArgs {
    /// Wire the printed workflow's writing steps to this repository secret,
    /// falling back to the run's own token where it is empty, as on a fork.
    #[arg(long, value_name = "SECRET", value_parser = secret_name, conflicts_with = "app")]
    token: Option<String>,
    /// Print the workflow with a GitHub App token minted in each job that
    /// writes. It needs the `APP_CLIENT_ID` and `APP_PRIVATE_KEY` secrets.
    #[arg(long)]
    app: bool,
}

impl TokenArgs {
    pub(super) fn token(&self) -> Token {
        match (&self.token, self.app) {
            (_, true) => Token::App,
            (Some(name), false) if !name.eq_ignore_ascii_case("GITHUB_TOKEN") => {
                Token::Named(name.clone())
            }
            (_, false) => Token::Default,
        }
    }

    /// The flags as typed, so a suggested `oakum workflow` prints the same
    /// workflow; empty when there are none.
    pub(super) fn flags(&self) -> String {
        match (&self.token, self.app) {
            (_, true) => String::from(" --app"),
            (Some(name), false) => format!(" --token {name}"),
            (None, false) => String::new(),
        }
    }

    /// A rerun prints no workflow, so a flag that only shapes it would be
    /// dropped without a word.
    pub(super) fn refuse_without_workflow(&self, command: &str) -> Result<(), CliError> {
        let flag = match (&self.token, self.app) {
            (_, true) => "--app",
            (Some(_), false) => "--token",
            (None, false) => return Ok(()),
        };
        Err(CliError::new(format!(
            "`{flag}` shapes the workflow `{command}` prints, and a repository oakum already manages gets none; run without it, and `oakum workflow{}` prints the workflow",
            self.flags()
        )))
    }
}

/// GitHub's rules for a secret's name, which the workflow cannot run without.
fn secret_name(value: &str) -> Result<String, String> {
    let starts = value
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_');
    if !starts
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(String::from(
            "a secret name is letters, digits, and underscores, and does not start with a digit",
        ));
    }
    let upper = value.to_ascii_uppercase();
    if upper.starts_with("GITHUB_") && upper != "GITHUB_TOKEN" {
        return Err(String::from(
            "GitHub reserves secret names that start with `GITHUB_`",
        ));
    }
    Ok(value.to_owned())
}

/// How a job gets oakum onto `ubuntu-latest`, which ships npm, corepack and
/// Yarn 1 but neither pnpm nor `cargo-binstall`.
enum Install {
    /// A JavaScript workspace runs the `@oakoss/oakum` its lockfile pins,
    /// installed with no lifecycle script run.
    Js {
        manager: Js<PnpmSetup, YarnDeclared>,
        /// Whether the root `package.json` lists `@oakoss/oakum`, without
        /// which the workflow's `oakum` finds no command.
        has_oakum: bool,
    },
    /// oakum is not in `taiki-e/install-action`'s own manifests, so the action
    /// installs `cargo-binstall` and falls back to it.
    Cargo,
}

/// The package manager a JavaScript workspace installs with, as discovery
/// chooses it; pnpm's arm carries what `pnpm/action-setup` needs, and Yarn
/// 2+'s whether corepack will run it. A Bun workspace is pnpm's, since
/// discovery asks pnpm for its packages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Js<P = (), B = ()> {
    Pnpm(P),
    Npm,
    YarnBerry(B),
    YarnClassic,
}

impl From<JsManager> for Js {
    fn from(manager: JsManager) -> Self {
        match manager {
            JsManager::Pnpm | JsManager::Bun => Self::Pnpm(()),
            JsManager::Npm => Self::Npm,
            JsManager::YarnBerry => Self::YarnBerry(()),
            JsManager::YarnClassic => Self::YarnClassic,
        }
    }
}

impl<P, B> Js<P, B> {
    /// The command that runs the installed oakum. npm's `--offline` keeps a
    /// missing dependency from fetching the unrelated `oakum` package.
    pub(super) const fn exec(&self) -> &'static str {
        match self {
            Self::Pnpm(_) => "pnpm exec oakum",
            Self::Npm => "npm exec --offline -- oakum",
            Self::YarnBerry(_) | Self::YarnClassic => "yarn oakum",
        }
    }

    /// The command that pins `spec` as an exact root devDependency: npm saves
    /// a caret range without `-E`, and Yarn 1 refuses the root without `-W`.
    pub(super) fn add(&self, spec: &str) -> String {
        match self {
            Self::Pnpm(_) => format!("pnpm add -D {spec}"),
            Self::Npm => format!("npm install -D -E {spec}"),
            Self::YarnBerry(_) => format!("yarn add -D {spec}"),
            Self::YarnClassic => format!("yarn add -D -W {spec}"),
        }
    }

    const fn lockfiles(&self) -> &'static str {
        match self {
            Self::Pnpm(_) => "`pnpm-lock.yaml`",
            Self::Npm => "`package-lock.json` or `npm-shrinkwrap.json`",
            Self::YarnBerry(_) | Self::YarnClassic => "`yarn.lock`",
        }
    }

    const fn frozen_install(&self) -> &'static str {
        match self {
            Self::Pnpm(_) => "pnpm install --frozen-lockfile",
            Self::Npm => "npm ci",
            Self::YarnBerry(_) => "yarn install --immutable",
            Self::YarnClassic => "yarn install --frozen-lockfile",
        }
    }
}

/// The root's JavaScript package manager, chosen as discovery chooses it;
/// `None` outside a JavaScript workspace.
pub(super) fn js_manager(repo: &Repository) -> Result<Option<Js>, CliError> {
    let path = repo.ambient_path()?;
    if !npm_workspace(path) {
        return Ok(None);
    }
    match select_js(repo, path, path)? {
        Ok(manager) => Ok(Some(manager.into())),
        Err(err) if err.is_unverified() => Err(CliError::unverified(format!(
            "unverified: package manager: {err}"
        ))),
        Err(err) => Err(CliError::new(format!("package manager: {err}"))),
    }
}

/// A composite action, so an older release keeps running. Renovate bumps the
/// commit and the tag together (`.github/renovate.json`). Baked in so the Cargo
/// workflow costs no GitHub request beyond the JavaScript actions'.
const INSTALL_ACTION_PIN: &str = "81b89d44df846439960c6ad4e5581e1a72ab5ba7 # v2.91.16";

struct PnpmSetup {
    pin: String,
    /// `pnpm/action-setup` refuses to run with neither a `version` input nor a
    /// `packageManager` (or `devEngines.packageManager`) field, and refuses a
    /// `version` input that disagrees with `packageManager`. Set only when the
    /// action reads no version from `package.json`.
    version: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum PnpmDeclaration {
    ReadByAction,
    /// A version or range the action cannot read itself; its `version` input
    /// goes to `pnpm self-update`, which takes either.
    Input(String),
    /// The action reads it as no input; asking pnpm 11 instead writes a lockfile.
    Empty,
    /// Outside printable ASCII, which every pnpm version and range is written
    /// in; YAML forbids some such characters even quoted.
    Unprintable(String),
    Undeclared,
}

/// Why `init` and `migrate` reach GitHub, said when the lookup fails, since
/// nothing else about either command needs the network.
const PIN_LOOKUP_WHY: &str = "the workflow oakum prints pins `actions/checkout`, `actions/upload-artifact`, and `actions/download-artifact` (and `pnpm/action-setup` in a pnpm workspace, `actions/create-github-app-token` under `--app`) to the commits of their latest releases, looked up on GitHub, and nothing is written until it has them; rerun with network access, or set `GITHUB_API_URL` to a GitHub API this machine can reach";

fn action_pin(owner: &str, repo: &str) -> Result<String, CliError> {
    // Any failure leaves the pin unread, so every one is unverified.
    let pin = github::latest_release_pin(owner, repo).map_err(|err| {
        let anonymous = if matches!(err, github::Error::Unauthorized { .. })
            && github::token().is_some()
        {
            "; the lookup sent the token in `GITHUB_TOKEN` or `GH_TOKEN`, and unsetting both makes it anonymous"
        } else {
            ""
        };
        let detail = CliError::from(err).detail();
        CliError::unverified(format!("unverified: {detail}{anonymous}; {PIN_LOOKUP_WHY}"))
    })?;
    Ok(format!("{} # {}", pin.commit, pin.tag))
}

/// What the workflow's install steps need from the repository, read before
/// any prompt: a file swapped while the user answers must not change which
/// workflow prints.
pub(super) enum InstallFacts {
    Js {
        /// pnpm's arm holds `pnpm/action-setup`'s `version` input, when the
        /// action cannot read one; Yarn 2+'s whether corepack runs it.
        manager: Js<Option<String>, YarnDeclared>,
        has_oakum: bool,
    },
    Cargo,
}

/// Whether `packageManager` pins an exact Yarn, the only form corepack runs
/// (measured on 0.36: it refuses `yarn@4` and `yarn@stable`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum YarnDeclared {
    Declared,
    Undeclared,
}

impl InstallFacts {
    /// `js` is the caller's [`js_manager`], so this takes no second look.
    pub(super) fn read(dir: &Dir, repo: &Path, js: Option<Js>) -> Result<Self, CliError> {
        let Some(js) = js else {
            return Ok(Self::Cargo);
        };
        let manifest = root_manifest(dir)?;
        let manager = match js {
            Js::Pnpm(()) => Js::Pnpm(pnpm_input(manifest.as_ref(), repo)?),
            Js::Npm => Js::Npm,
            Js::YarnBerry(()) => Js::YarnBerry(yarn_declared(manifest.as_ref())),
            Js::YarnClassic => Js::YarnClassic,
        };
        Ok(Self::Js {
            manager,
            has_oakum: manifest.as_ref().is_some_and(lists_oakum),
        })
    }
}

/// Discovery chose Yarn 2+, so an exact `packageManager` Yarn is 2 or later.
fn yarn_declared(manifest: Option<&serde_json::Value>) -> YarnDeclared {
    let declared = manifest
        .and_then(|manifest| manifest.get("packageManager"))
        .and_then(serde_json::Value::as_str)
        .and_then(|spec| spec.strip_prefix("yarn@"))
        .is_some_and(|version| Version::parse(version.split('+').next().unwrap_or("")).is_ok());
    if declared {
        YarnDeclared::Declared
    } else {
        YarnDeclared::Undeclared
    }
}

/// `pnpm/action-setup`'s `version` input, or `None` when the action reads the
/// version from `package.json` itself.
fn pnpm_input(
    manifest: Option<&serde_json::Value>,
    repo: &Path,
) -> Result<Option<String>, CliError> {
    let declaration = manifest.map_or(PnpmDeclaration::Undeclared, pnpm_declaration);
    Ok(match declaration {
            PnpmDeclaration::ReadByAction => None,
            PnpmDeclaration::Input(version) => Some(version),
            PnpmDeclaration::Empty => {
                return Err(CliError::unverified(
                    "unverified: `devEngines.packageManager` in package.json gives pnpm an empty version, which `pnpm/action-setup` reads as none, and asking pnpm for one can write `pnpm-lock.yaml`; give it a version or a range there, or declare `packageManager` (`pnpm@<version>`)",
                ));
            }
            PnpmDeclaration::Unprintable(spec) => {
                return Err(CliError::unverified(format!(
                    "unverified: `devEngines.packageManager` in package.json gives pnpm the version {spec:?}, which holds characters outside printable ASCII that a workflow cannot carry; write the version or range in plain ASCII there"
                )));
            }
            PnpmDeclaration::Undeclared => Some(pnpm_version(repo).map_err(|err| {
                CliError::unverified(format!(
                    "unverified: pnpm version for the workflow: {err}; declare `packageManager` (`pnpm@<version>`) in package.json so the workflow needs no version input, or fix pnpm on PATH"
                ))
            })?),
    })
}

impl WorkflowPins {
    pub(super) fn lookup(facts: InstallFacts, token: Token) -> Result<Self, CliError> {
        let checkout = action_pin("actions", "checkout")?;
        let install = match facts {
            InstallFacts::Js { manager, has_oakum } => Install::Js {
                manager: match manager {
                    Js::Pnpm(version) => Js::Pnpm(PnpmSetup {
                        pin: action_pin("pnpm", "action-setup")?,
                        version,
                    }),
                    Js::Npm => Js::Npm,
                    Js::YarnBerry(declared) => Js::YarnBerry(declared),
                    Js::YarnClassic => Js::YarnClassic,
                },
                has_oakum,
            },
            InstallFacts::Cargo => Install::Cargo,
        };
        let upload = action_pin("actions", "upload-artifact")?;
        let download = action_pin("actions", "download-artifact")?;
        let app_token = match token {
            Token::App => Some(action_pin("actions", "create-github-app-token")?),
            Token::Default | Token::Named(_) => None,
        };
        Ok(Self {
            checkout,
            upload,
            download,
            install,
            token,
            app_token,
        })
    }

    fn token_value(&self) -> String {
        match &self.token {
            Token::Default => String::from("${{ secrets.GITHUB_TOKEN }}"),
            Token::Named(name) => format!("${{{{ secrets.{name} || github.token }}}}"),
            Token::App => String::from("${{ steps.app-token.outputs.token || github.token }}"),
        }
    }

    /// The App's mint step, asking only for what the job does: with no
    /// `permission-*` input the token carries every permission the App holds.
    fn mint(&self, permissions: &[(&str, &str)]) -> String {
        let Some(pin) = &self.app_token else {
            return String::new();
        };
        let asked = permissions
            .iter()
            .map(|(permission, level)| format!("          permission-{permission}: {level}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "      - id: app-token
        uses: actions/create-github-app-token@{pin}
        with:
          client-id: ${{{{ secrets.{APP_CLIENT_ID} }}}}
          private-key: ${{{{ secrets.{APP_PRIVATE_KEY} }}}}
{asked}
"
        )
    }

    /// The release job's push credential: a tag pushed with the run's own
    /// token starts no other workflow.
    fn pushing_checkout(&self) -> String {
        match self.token {
            Token::Default => String::new(),
            Token::Named(_) | Token::App => format!(
                "          persist-credentials: true\n          token: {}\n",
                self.token_value()
            ),
        }
    }

    fn tagger_step(&self) -> String {
        match &self.token {
            Token::Default => String::from(
                "      # Tags oakum pushes carry this as their tagger; it matches this job's
      # secrets.GITHUB_TOKEN. Swap the token and swap this too. The version
      # commit is written through the GitHub API and carries the token's own
      # account, which no git config here can change.
      - run: |
          git config user.name \"github-actions[bot]\"
          git config user.email \"41898282+github-actions[bot]@users.noreply.github.com\"
",
            ),
            Token::Named(name) => format!(
                "      # Tags oakum pushes carry this as their tagger: set it to the account
      # behind secrets.{name}. The version commit is written through the GitHub
      # API and carries that account, which no git config here can change.
      - run: |
          git config user.name \"github-actions[bot]\"
          git config user.email \"41898282+github-actions[bot]@users.noreply.github.com\"
"
            ),
            Token::App => String::from(
                "      # Tags oakum pushes carry the App's bot as their tagger.
      - env:
          GH_TOKEN: ${{ steps.app-token.outputs.token }}
          SLUG: ${{ steps.app-token.outputs.app-slug }}
        run: |
          id=\"$(gh api \"/users/${SLUG}%5Bbot%5D\" --jq .id)\"
          git config user.name \"${SLUG}[bot]\"
          git config user.email \"${id}+${SLUG}[bot]@users.noreply.github.com\"
",
            ),
        }
    }

    /// What the token shape needs that `init` cannot set up or check.
    fn token_step(&self) -> Option<String> {
        match &self.token {
            Token::Default => None,
            Token::Named(name) => Some(format!(
                "the printed workflow reads the `{name}` secret, falling back to the run's own token where it is empty: \
                 store it under that name, give it Actions read on a private repository so `release` can confirm \
                 the tag's workflow ran, and set the release job's `git config` to its account in place of \
                 `{VERSION_PR_AUTHOR}`"
            )),
            Token::App => Some(format!(
                "the printed workflow mints a GitHub App token, which needs the App installed on this repository and \
                 its client ID and private key stored as the `{APP_CLIENT_ID}` and `{APP_PRIVATE_KEY}` secrets; \
                 oakum cannot check either. The `post` job skips Dependabot's pull requests, whose runs get no \
                 Actions secrets; store the two as Dependabot secrets too and you can drop that clause"
            )),
        }
    }

    /// The `check --strict` skip for the version pull request. Only the default
    /// token's login is known here; for a named secret or an App the skip
    /// matches the branch and repository, since a same-repository pusher of
    /// that branch can edit this workflow anyway.
    fn version_pr_skip(&self) -> String {
        let oakum = self.oakum();
        match self.token {
            Token::Default => format!(
                "      # Identity, not a branch name: a fork, a person, another bot, and a push
      # to the bot's branch each fail one of these terms and get checked. The
      # login is the version job's token's account; swap that token for an App's
      # and swap this to the App's `<slug>[bot]`.
      - run: {oakum} check --strict
        if: >-
          github.head_ref != '{VERSION_BRANCH}'
          || github.event.pull_request.head.repo.full_name != github.repository
          || github.event.pull_request.user.login != '{VERSION_PR_AUTHOR}'
          || github.event.sender.login != '{VERSION_PR_AUTHOR}'
"
            ),
            Token::Named(_) | Token::App => format!(
                "      # The version pull request's branch in this repository: its author is the
      # token's account, which `oakum init` cannot know, and anyone who can push
      # this branch can edit this workflow too.
      - run: {oakum} check --strict
        if: >-
          github.head_ref != '{VERSION_BRANCH}'
          || github.event.pull_request.head.repo.full_name != github.repository
"
            ),
        }
    }

    /// The Cargo step is an install pin `check` reads; a JavaScript workflow's
    /// pin is the `package.json` entry, installed with no lifecycle script run.
    fn install_step(&self, binary: &Version) -> String {
        match &self.install {
            Install::Js { manager, .. } => {
                // Measured: Yarn 2.4.3 rejects `--mode=skip-build`; 3.0.0 takes it.
                let skip_scripts = match manager {
                    Js::YarnBerry(_) => "--mode=skip-build",
                    Js::Pnpm(_) | Js::Npm | Js::YarnClassic => "--ignore-scripts",
                };
                format!("      - run: {} {skip_scripts}\n", manager.frozen_install())
            }
            Install::Cargo => format!(
                "      - uses: taiki-e/install-action@{INSTALL_ACTION_PIN}\n        with:\n          tool: oakum@{binary}\n"
            ),
        }
    }

    const fn oakum(&self) -> &'static str {
        match &self.install {
            Install::Js { manager, .. } => manager.exec(),
            Install::Cargo => "oakum",
        }
    }

    /// Corepack runs the Yarn that `packageManager` declares, where the
    /// runner's own Yarn is 1.
    fn setup_steps(&self) -> String {
        match &self.install {
            Install::Js {
                manager: Js::Pnpm(PnpmSetup { pin, version: None }),
                ..
            } => format!("      - uses: pnpm/action-setup@{pin}\n"),
            Install::Js {
                manager:
                    Js::Pnpm(PnpmSetup {
                        pin,
                        version: Some(version),
                    }),
                ..
            } => format!(
                "      - uses: pnpm/action-setup@{pin}\n        with:\n          version: {}\n",
                yaml_version(version)
            ),
            Install::Js {
                manager: Js::YarnBerry(_) | Js::YarnClassic,
                ..
            } => String::from("      - run: corepack enable\n"),
            Install::Js {
                manager: Js::Npm, ..
            }
            | Install::Cargo => String::new(),
        }
    }

    /// The step a JavaScript repository owes before the printed workflow can
    /// run, whatever else pins oakum: no step of it puts oakum on `PATH`.
    pub(super) fn dependency_step(&self, binary: &Version) -> Option<String> {
        let Install::Js {
            manager,
            has_oakum: false,
        } = &self.install
        else {
            return None;
        };
        let lockfile = manager.lockfiles();
        // Measured: Yarn 1.22.22's `--frozen-lockfile` installs with no lockfile.
        let fails = match manager {
            Js::YarnClassic => String::new(),
            Js::Pnpm(_) | Js::Npm | Js::YarnBerry(_) => format!(
                "; the workflow's `{}` fails without a committed {lockfile}",
                manager.frozen_install()
            ),
        };
        Some(format!(
            "the printed workflow runs `{}`, which needs `{NPM_PACKAGE}` in `package.json`: \
             run `{}` and commit what it changes (`package.json` and {lockfile}){fails}. \
             Committed with the workflow, the pull request that adds them fails its `post` job once, which \
             installs from the base branch; its plan is still in the `check` job's summary",
            manager.exec(),
            manager.add(&format!("{NPM_PACKAGE}@{binary}")),
        ))
    }

    /// The step a Yarn 2+ repository owes when corepack would run Yarn 1.
    fn yarn_step(&self) -> Option<String> {
        matches!(
            self.install,
            Install::Js {
                manager: Js::YarnBerry(YarnDeclared::Undeclared),
                ..
            }
        )
        .then(|| {
            String::from(
                "the printed workflow's `corepack enable` runs the Yarn `packageManager` pins to an exact \
                 version, and `package.json` pins none: corepack may then run Yarn 1, which installs this \
                 Yarn 2+ repository only through a `.yarnrc.yml` `yarnPath` and otherwise rewrites \
                 `yarn.lock` and runs install scripts. Before any other `yarn` command, run \
                 `corepack use yarn@<version>` with the Yarn that wrote `yarn.lock`, and commit `package.json`",
            )
        })
    }

    /// The steps printed beside `workflow`. With nothing else
    /// pinning oakum, the missing dependency is the pin step, not a second one.
    pub(super) fn owed_steps(
        &self,
        owed: Option<&Owed>,
        binary: &Version,
        workflow: &str,
    ) -> Vec<String> {
        let dependency = self.dependency_step(binary);
        let pin = owed
            .filter(|owed| dependency.is_none() || owed.refusal().is_some())
            .map(|owed| owed.step(Some(workflow)));
        // The Yarn declaration first: the dependency step runs `yarn add`.
        pin.into_iter()
            .chain(self.yarn_step())
            .chain(dependency)
            .chain(self.token_step())
            .collect()
    }
}

const NPM_PACKAGE: &str = "@oakoss/oakum";

pub(super) fn npm_workspace(repo: &Path) -> bool {
    repo.join("package.json").is_file() || repo.join("pnpm-workspace.yaml").is_file()
}

/// The root `package.json`; a workspace declared only by `pnpm-workspace.yaml`
/// has none.
fn root_manifest(dir: &Dir) -> Result<Option<serde_json::Value>, CliError> {
    let Some(text) = read_resolved_text(dir, Path::new("package.json"))? else {
        return Ok(None);
    };
    serde_json::from_str(&text).map(Some).map_err(|err| {
        CliError::unverified(format!(
            "unverified: `package.json` is not valid JSON: {err}"
        ))
    })
}

/// Whether `package.json` declares a pnpm version the way `pnpm/action-setup`
/// reads one; anything else makes the action demand its `version` input.
fn pnpm_declaration(manifest: &serde_json::Value) -> PnpmDeclaration {
    if declares_pnpm(manifest) {
        return PnpmDeclaration::ReadByAction;
    }
    // The action trims its input, so blank is no input at all.
    match array_pnpm_spec(manifest).map(str::trim) {
        None => PnpmDeclaration::Undeclared,
        Some("") => PnpmDeclaration::Empty,
        Some(spec) if !spec.bytes().all(|byte| (b' '..=b'~').contains(&byte)) => {
            PnpmDeclaration::Unprintable(spec.to_owned())
        }
        // `+<integrity>` on one version, as the action strips it from
        // `packageManager`; a `+` inside a range belongs to one comparator.
        Some(spec) => PnpmDeclaration::Input(Version::parse(spec).map_or_else(
            |_| spec.to_owned(),
            |mut version| {
                version.build = semver::BuildMetadata::EMPTY;
                version.to_string()
            },
        )),
    }
}

fn lists_oakum(manifest: &serde_json::Value) -> bool {
    ["dependencies", "devDependencies"].iter().any(|section| {
        manifest
            .get(section)
            .and_then(|deps| deps.get(NPM_PACKAGE))
            .and_then(serde_json::Value::as_str)
            .is_some()
    })
}

/// A range such as `>=10` or `*` starts with a YAML indicator, so anything but
/// a plain version is a JSON string, which YAML reads as double-quoted.
fn yaml_version(version: &str) -> String {
    if Version::parse(version).is_ok() {
        version.to_owned()
    } else {
        serde_json::Value::from(version).to_string()
    }
}

/// The version a `devEngines.packageManager` array gives pnpm, which the action
/// ignores.
fn array_pnpm_spec(manifest: &serde_json::Value) -> Option<&str> {
    manifest
        .get("devEngines")?
        .get("packageManager")?
        .as_array()?
        .iter()
        .find(|pm| pm.get("name").and_then(serde_json::Value::as_str) == Some("pnpm"))?
        .get("version")?
        .as_str()
}

fn declares_pnpm(manifest: &serde_json::Value) -> bool {
    let top_level = manifest
        .get("packageManager")
        .and_then(serde_json::Value::as_str)
        .and_then(|spec| spec.strip_prefix("pnpm@"))
        .is_some_and(|version| !version.split('+').next().unwrap_or("").is_empty());
    let dev_engines = manifest
        .get("devEngines")
        .and_then(|engines| engines.get("packageManager"))
        .is_some_and(|pm| {
            pm.get("name").and_then(serde_json::Value::as_str) == Some("pnpm")
                && pm
                    .get("version")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|version| !version.is_empty())
        });
    top_level || dev_engines
}

const COMMENT_DIR: &str = "oakum-comment";

/// The workflow YAML, installing `binary` in a Cargo repository. `check` runs
/// pull-request code without a write token; `post` holds one on the base commit.
pub(super) fn workflow_text(binary: &Version, pins: &WorkflowPins) -> String {
    format!(
        "name: oakum\non:\n  pull_request:\n  push:\njobs:\n{}{}",
        pull_request_jobs(binary, pins),
        default_branch_jobs(binary, pins)
    )
}

fn pull_request_jobs(binary: &Version, pins: &WorkflowPins) -> String {
    let checkout = &pins.checkout;
    let upload = &pins.upload;
    let download = &pins.download;
    let setup = pins.setup_steps();
    let install = pins.install_step(binary);
    let oakum = pins.oakum();
    let mint = pins.mint(&[("pull-requests", "write")]);
    let token = pins.token_value();
    let skip = pins.version_pr_skip();
    format!(
        "  check:
    if: github.event_name == 'pull_request'
    runs-on: ubuntu-latest
    permissions:
      contents: read
    steps:
      - uses: actions/checkout@{checkout}
        with:
          fetch-depth: 0
          persist-credentials: false
{setup}{install}{skip}      - run: {oakum} ci pr-status --emit-comment {COMMENT_DIR}
        id: pr-status
        if: success() || failure()
        continue-on-error: true
      # A step that failed must not read as one that reported. The `post` job
      # still marks the comment stale from what the step left.
      - run: echo \"::warning title=oakum ci pr-status::the step failed, so its plan may not have reached the job summary or the pull request comment; the check above still decides\"
        if: (success() || failure()) && steps.pr-status.outcome == 'failure'
      - uses: actions/upload-artifact@{upload}
        if: always()
        with:
          name: {COMMENT_DIR}
          path: {COMMENT_DIR}/
  # Holds the write token and runs no pull-request code: it checks out the
  # base commit, and the artifact is data. A fork's token cannot post, nor
  # can a Dependabot run's (read-only, with no Actions secrets), so both skip
  # it and keep the plan in the `check` job's summary.
  post:
    needs: check
    if: >-
      always()
      && github.event_name == 'pull_request'
      && github.event.pull_request.head.repo.full_name == github.repository
      && github.actor != 'dependabot[bot]'
    runs-on: ubuntu-latest
    permissions:
      contents: read
      pull-requests: write
    steps:
      - uses: actions/checkout@{checkout}
        with:
          ref: ${{{{ github.event.pull_request.base.sha }}}}
          persist-credentials: false
{setup}{install}      - uses: actions/download-artifact@{download}
        with:
          name: {COMMENT_DIR}
          path: {COMMENT_DIR}
{mint}      - run: {oakum} ci post-comment {COMMENT_DIR}
        env:
          GITHUB_TOKEN: {token}
"
    )
}

fn default_branch_jobs(binary: &Version, pins: &WorkflowPins) -> String {
    let checkout = &pins.checkout;
    let setup = pins.setup_steps();
    let install = pins.install_step(binary);
    let oakum = pins.oakum();
    let version_mint = pins.mint(&[("contents", "write"), ("pull-requests", "write")]);
    // `release` reads the tag's workflow runs to confirm its handoff, which a
    // private repository refuses without Actions read.
    let release_mint = pins.mint(&[("contents", "write"), ("actions", "read")]);
    let release_checkout = pins.pushing_checkout();
    let tagger = pins.tagger_step();
    let token = pins.token_value();
    format!(
        "  version:
    if: github.event_name == 'push' && github.ref == format('refs/heads/{{0}}', github.event.repository.default_branch)
    runs-on: ubuntu-latest
    permissions:
      contents: write
      pull-requests: write
    steps:
      - uses: actions/checkout@{checkout}
        with:
          fetch-depth: 0
          persist-credentials: false
{setup}{install}{version_mint}      - run: {oakum} ci version-pr
        env:
          GITHUB_TOKEN: {token}
  release:
    if: github.event_name == 'push' && github.ref == format('refs/heads/{{0}}', github.event.repository.default_branch)
    runs-on: ubuntu-latest
    permissions:
      contents: write
      actions: read
    steps:
{release_mint}      - uses: actions/checkout@{checkout}
        with:
          fetch-depth: 0
{release_checkout}{setup}{install}{tagger}      - run: {oakum} release
        env:
          GITHUB_TOKEN: {token}"
    )
}

#[cfg(test)]
mod printed_pin {
    use semver::Version;

    use super::{workflow_text, Install, Js, PnpmSetup, Token, WorkflowPins, YarnDeclared};
    use crate::cli::install_pin::versions_in_workflow;

    fn npm(version: Option<&str>, has_oakum: bool) -> Install {
        Install::Js {
            manager: Js::Pnpm(PnpmSetup {
                pin: String::from("v8.8.8"),
                version: version.map(String::from),
            }),
            has_oakum,
        }
    }

    pub(super) fn pins(install: Install) -> WorkflowPins {
        pins_for(install, Token::Default)
    }

    pub(super) fn pins_for(install: Install, token: Token) -> WorkflowPins {
        let app_token = (token == Token::App)
            .then(|| String::from("5555555555555555555555555555555555555555 # v5.5.5"));
        WorkflowPins {
            checkout: String::from("9999999999999999999999999999999999999999 # v9.9.9"),
            upload: String::from("7777777777777777777777777777777777777777 # v7.7.7"),
            download: String::from("6666666666666666666666666666666666666666 # v6.6.6"),
            install,
            token,
            app_token,
        }
    }

    /// A pasted Cargo workflow passes `check` only if every job's install step
    /// is one `check` reads as the pin.
    #[test]
    fn check_reads_each_printed_cargo_install_step_as_the_pin() {
        let binary = Version::new(1, 2, 3);
        let workflow = workflow_text(&binary, &pins(Install::Cargo));
        assert_eq!(
            versions_in_workflow(&workflow),
            Ok(vec![binary.clone(); 4]),
            "{workflow}"
        );
    }

    #[test]
    fn a_range_reaches_the_version_input_as_written() {
        for version in [
            "12.15.0",
            "^12",
            ">=10 <12",
            "*",
            "11.x || 12.x",
            "it's",
            "\"12\" \\ #",
        ] {
            let text = workflow_text(&Version::new(1, 2, 3), &pins(npm(Some(version), true)));
            let workflow: serde_json::Value =
                serde_saphyr::from_str(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
            let setup = &job(&workflow, "check")["steps"][1];
            assert_eq!(setup["with"]["version"], version, "{text}");
        }
        let plain = workflow_text(&Version::new(1, 2, 3), &pins(npm(Some("12.15.0"), true)));
        assert!(plain.contains("          version: 12.15.0\n"), "{plain}");
    }

    fn job<'a>(workflow: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
        workflow["jobs"]
            .get(name)
            .unwrap_or_else(|| panic!("no `{name}` job: {workflow}"))
    }

    fn step_running<'a>(job: &'a serde_json::Value, command: &str) -> &'a serde_json::Value {
        job["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|step| {
                step["run"]
                    .as_str()
                    .is_some_and(|run| run.contains(command))
            })
            .unwrap_or_else(|| panic!("no step runs `{command}`: {job}"))
    }

    /// The pull request's code runs where no write token is, and the token is
    /// held only on the base commit, after the install.
    #[test]
    fn the_comment_is_emitted_by_check_and_posted_from_the_base_commit() {
        for install in [Install::Cargo, npm(None, true)] {
            let text = workflow_text(&Version::new(1, 2, 3), &pins(install));
            let workflow: serde_json::Value = serde_saphyr::from_str(&text).expect("YAML");
            let check = job(&workflow, "check");
            assert_eq!(
                check["permissions"]["pull-requests"],
                serde_json::Value::Null,
                "{text}"
            );
            assert_eq!(
                step_running(check, "ci pr-status")["run"]
                    .as_str()
                    .and_then(|run| run.split_once("ci pr-status")),
                Some((run_prefix(&text), " --emit-comment oakum-comment")),
                "{text}"
            );
            assert!(
                !text
                    .split("  post:\n")
                    .next()
                    .unwrap_or_default()
                    .contains("GITHUB_TOKEN"),
                "{text}"
            );

            let post = job(&workflow, "post");
            assert_eq!(post["needs"], "check", "{text}");
            let guard = post["if"].as_str().unwrap_or_default();
            for term in [
                "always()",
                "github.event_name == 'pull_request'",
                "github.event.pull_request.head.repo.full_name == github.repository",
                "github.actor != 'dependabot[bot]'",
            ] {
                assert!(guard.contains(term), "{term}: {guard}");
            }
            assert_eq!(post["permissions"]["pull-requests"], "write", "{text}");
            let steps = post["steps"].as_array().expect("steps");
            assert_eq!(
                steps[0]["with"]["ref"], "${{ github.event.pull_request.base.sha }}",
                "{text}"
            );
            let posting = steps
                .iter()
                .position(|step| {
                    step["run"]
                        .as_str()
                        .is_some_and(|run| run.ends_with("ci post-comment oakum-comment"))
                })
                .expect("a post-comment step");
            assert_eq!(posting, steps.len() - 1, "posting is the last step: {text}");
            assert!(steps[posting]["env"]["GITHUB_TOKEN"].is_string(), "{text}");
        }
    }

    fn run_prefix(text: &str) -> &'static str {
        if text.contains("pnpm exec oakum") {
            "pnpm exec oakum "
        } else {
            "oakum "
        }
    }

    /// The npm workflow names no version, so `package.json` stays the one pin.
    #[test]
    fn the_npm_workflow_runs_the_lockfile_pin_and_names_no_version() {
        let binary = Version::new(1, 2, 3);
        for install in [npm(None, true), npm(Some("12.5.1"), true)] {
            let workflow = workflow_text(&binary, &pins(install));
            assert_eq!(versions_in_workflow(&workflow), Ok(vec![]), "{workflow}");
            assert_eq!(
                workflow
                    .matches("      - run: pnpm install --frozen-lockfile --ignore-scripts\n")
                    .count(),
                4,
                "{workflow}"
            );
            for command in [
                "check --strict",
                "ci pr-status --emit-comment oakum-comment",
                "ci post-comment oakum-comment",
                "ci version-pr",
                "release",
            ] {
                assert!(
                    workflow.contains(&format!("      - run: pnpm exec oakum {command}\n")),
                    "{command}: {workflow}"
                );
            }
            assert!(!workflow.contains("run: oakum "), "{workflow}");
            assert!(!workflow.contains(" npm i"), "{workflow}");
            // The platform package carries the binary; nothing fetches it on first run.
            assert!(!workflow.contains("oakum --version"), "{workflow}");
        }
    }

    /// npm and Yarn install with their own frozen install and run their own
    /// oakum, and set up no pnpm; their workflows name no version either.
    #[test]
    fn npm_and_yarn_workflows_install_and_run_with_their_own_manager() {
        let binary = Version::new(1, 2, 3);
        for (manager, setup, install, exec) in [
            (
                Js::Npm,
                None,
                "npm ci --ignore-scripts",
                "npm exec --offline -- oakum",
            ),
            (
                Js::YarnBerry(YarnDeclared::Declared),
                Some("corepack enable"),
                "yarn install --immutable --mode=skip-build",
                "yarn oakum",
            ),
            (
                Js::YarnClassic,
                Some("corepack enable"),
                "yarn install --frozen-lockfile --ignore-scripts",
                "yarn oakum",
            ),
        ] {
            let workflow = workflow_text(
                &binary,
                &pins(Install::Js {
                    manager,
                    has_oakum: true,
                }),
            );
            assert_eq!(versions_in_workflow(&workflow), Ok(vec![]), "{workflow}");
            let steps = format!(
                "{}      - run: {install}\n",
                setup.map_or_else(String::new, |setup| format!("      - run: {setup}\n"))
            );
            assert_eq!(workflow.matches(&steps).count(), 4, "{workflow}");
            for command in ["check --strict", "ci version-pr", "release"] {
                assert!(
                    workflow.contains(&format!("      - run: {exec} {command}\n")),
                    "{command}: {workflow}"
                );
            }
            assert!(!workflow.contains("pnpm"), "{workflow}");
        }
    }

    /// Each manager's dependency step names its own exact add and lockfile;
    /// only Yarn 1's omits the frozen install's failure, since it installs
    /// without a lockfile, and only an undeclared Yarn 2+ owes `corepack use`.
    #[test]
    fn each_manager_owes_its_own_steps() {
        let binary = Version::new(1, 2, 3);
        for (manager, add, lockfile, fails, corepack_use) in [
            (
                Js::Npm,
                "npm install -D -E @oakoss/oakum@1.2.3",
                "`package-lock.json` or `npm-shrinkwrap.json`",
                true,
                false,
            ),
            (
                Js::YarnBerry(YarnDeclared::Declared),
                "yarn add -D @oakoss/oakum@1.2.3",
                "`yarn.lock`",
                true,
                false,
            ),
            (
                Js::YarnBerry(YarnDeclared::Undeclared),
                "yarn add -D @oakoss/oakum@1.2.3",
                "`yarn.lock`",
                true,
                true,
            ),
            (
                Js::YarnClassic,
                "yarn add -D -W @oakoss/oakum@1.2.3",
                "`yarn.lock`",
                false,
                false,
            ),
        ] {
            let steps = pins(Install::Js {
                manager,
                has_oakum: false,
            })
            .owed_steps(None, &binary, "");
            let dependency = steps.last().expect("dependency step");
            assert!(dependency.contains(&format!("run `{add}`")), "{dependency}");
            assert!(
                dependency.contains(&format!("(`package.json` and {lockfile})")),
                "{dependency}"
            );
            assert_eq!(
                dependency.contains("fails without a committed"),
                fails,
                "{dependency}"
            );
            assert_eq!(
                steps[0].contains("corepack use yarn@"),
                corepack_use,
                "{steps:?}"
            );
            assert_eq!(steps.len(), 1 + usize::from(corepack_use), "{steps:?}");
        }
    }

    #[test]
    fn a_missing_dependency_is_the_pin_step_only_when_nothing_else_pins() {
        use crate::cli::install_pin::Owed;
        use crate::cli::CliError;

        let binary = Version::new(1, 2, 3);
        let missing = Owed::Missing(CliError::unverified("unverified: no oakum install pin"));
        let unsettled = Owed::Unsettled(CliError::unverified("unverified: install pins disagree"));
        let owed =
            |install, owed: Option<&Owed>| pins(install).owed_steps(owed, &binary, "jobs: {}\n");

        let [step] = &owed(npm(None, false), Some(&missing))[..] else {
            panic!("no pin and no dependency is one step");
        };
        assert!(step.contains("pnpm add -D"), "{step}");
        let [refusal, step] = &owed(npm(None, false), Some(&unsettled))[..] else {
            panic!("unsettled pins and no dependency are two steps");
        };
        assert_eq!(refusal, "install pins disagree");
        assert!(step.contains("pnpm add -D"), "{step}");
        assert_eq!(
            owed(npm(None, true), Some(&missing)),
            ["no oakum install pin"]
        );
        assert_eq!(
            owed(Install::Cargo, Some(&missing)),
            ["no oakum install pin"]
        );
        assert_eq!(owed(npm(None, true), None), Vec::<String>::new());
    }

    #[test]
    fn only_an_npm_repository_without_the_dependency_is_told_to_add_it() {
        let binary = Version::new(1, 2, 3);
        let step = pins(npm(None, false))
            .dependency_step(&binary)
            .expect("a missing dependency is a step");
        assert!(step.contains("`pnpm add -D @oakoss/oakum@1.2.3`"), "{step}");
        assert_eq!(pins(npm(None, true)).dependency_step(&binary), None);
        assert_eq!(pins(Install::Cargo).dependency_step(&binary), None);
    }

    /// Only `release` pushes; every other job leaves no token behind for git.
    #[test]
    fn only_the_release_checkout_keeps_its_credential() {
        let workflow = workflow_text(&Version::new(1, 2, 3), &pins(Install::Cargo));
        let release = workflow.split("  release:\n").nth(1).expect("release job");
        let before = workflow.split("  release:\n").next().expect("other jobs");
        assert_eq!(
            before.matches("persist-credentials: false").count(),
            3,
            "{workflow}"
        );
        assert!(!release.contains("persist-credentials"), "{workflow}");
    }
}

#[cfg(test)]
mod token_shapes {
    use clap::Parser;
    use semver::Version;
    use serde_json::Value;

    use super::printed_pin::pins_for;
    use super::{workflow_text, Install, Token, TokenArgs};

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(flatten)]
        token: TokenArgs,
    }

    fn parse(args: &[&str]) -> Result<Token, clap::Error> {
        Cli::try_parse_from(std::iter::once("init").chain(args.iter().copied()))
            .map(|cli| cli.token.token())
    }

    fn workflow(token: Token) -> (String, Value) {
        let text = workflow_text(&Version::new(1, 2, 3), &pins_for(Install::Cargo, token));
        let value = serde_saphyr::from_str(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
        (text, value)
    }

    fn steps<'a>(workflow: &'a Value, job: &str) -> &'a [Value] {
        workflow["jobs"][job]["steps"]
            .as_array()
            .map_or(&[], Vec::as_slice)
    }

    fn position(steps: &[Value], matches: impl Fn(&Value) -> bool) -> usize {
        steps.iter().position(matches).expect("a matching step")
    }

    fn runs(step: &Value, command: &str) -> bool {
        step["run"]
            .as_str()
            .is_some_and(|run| run.contains(command))
    }

    const WRITERS: [(&str, &str); 3] = [
        ("post", "ci post-comment"),
        ("version", "ci version-pr"),
        ("release", "oakum release"),
    ];

    #[test]
    fn the_flags_name_a_secret_or_the_app_and_never_both() {
        assert_eq!(parse(&[]).expect("no flag"), Token::Default);
        assert_eq!(
            parse(&["--token", "GITHUB_TOKEN"]).expect("the default's name"),
            Token::Default
        );
        assert_eq!(
            parse(&["--token", "RELEASE_PAT"]).expect("a secret"),
            Token::Named(String::from("RELEASE_PAT"))
        );
        assert_eq!(parse(&["--app"]).expect("the App"), Token::App);
        let both = parse(&["--token", "RELEASE_PAT", "--app"]).expect_err("conflict");
        assert_eq!(both.kind(), clap::error::ErrorKind::ArgumentConflict);
        for name in ["1PAT", "MY-PAT", "MY PAT", "", "GITHUB_PAT", "github_app"] {
            assert!(parse(&["--token", name]).is_err(), "{name:?}");
        }
    }

    #[test]
    fn the_default_reads_the_runs_own_token_at_every_writer() {
        let (text, value) = workflow(Token::Default);
        for (job, command) in WRITERS {
            let step = &steps(&value, job)[position(steps(&value, job), |s| runs(s, command))];
            assert_eq!(
                step["env"]["GITHUB_TOKEN"], "${{ secrets.GITHUB_TOKEN }}",
                "{job}"
            );
        }
        for absent in [
            "github.token",
            "app-token",
            "persist-credentials: true",
            "token: $",
        ] {
            assert!(!text.contains(absent), "{absent}: {text}");
        }
    }

    #[test]
    fn a_named_secret_falls_back_to_the_runs_own_token_and_pushes_the_tags() {
        let (text, value) = workflow(Token::Named(String::from("RELEASE_PAT")));
        let expression = "${{ secrets.RELEASE_PAT || github.token }}";
        for (job, command) in WRITERS {
            let step = &steps(&value, job)[position(steps(&value, job), |s| runs(s, command))];
            assert_eq!(step["env"]["GITHUB_TOKEN"], expression, "{job}");
        }
        let checkout = &steps(&value, "release")[0];
        assert_eq!(checkout["with"]["token"], expression, "{text}");
        assert_eq!(checkout["with"]["persist-credentials"], true, "{text}");
        assert!(!text.contains("secrets.GITHUB_TOKEN"), "{text}");
        assert!(!text.contains("app-token"), "{text}");
    }

    /// Mint after the install, so no token exists while packages install,
    /// except in `release`, whose checkout needs the token to push with.
    #[test]
    fn the_app_mints_in_each_writing_job_with_only_its_permissions() {
        let (text, value) = workflow(Token::App);
        for (job, command, permissions) in [
            ("post", "ci post-comment", &[("pull-requests", "write")][..]),
            (
                "version",
                "ci version-pr",
                &[("contents", "write"), ("pull-requests", "write")][..],
            ),
            (
                "release",
                "oakum release",
                &[("actions", "read"), ("contents", "write")][..],
            ),
        ] {
            let steps = steps(&value, job);
            let mint = position(steps, |s| s["id"] == "app-token");
            let writer = position(steps, |s| runs(s, command));
            assert!(mint < writer, "{job}: {text}");
            assert_eq!(
                steps[writer]["env"]["GITHUB_TOKEN"],
                "${{ steps.app-token.outputs.token || github.token }}",
                "{job}"
            );
            let with = steps[mint]["with"].as_object().expect("with");
            assert_eq!(with["client-id"], "${{ secrets.APP_CLIENT_ID }}", "{job}");
            assert_eq!(
                with["private-key"], "${{ secrets.APP_PRIVATE_KEY }}",
                "{job}"
            );
            let mut asked: Vec<(&str, &str)> = with
                .iter()
                .filter_map(|(key, level)| {
                    Some((key.strip_prefix("permission-")?, level.as_str()?))
                })
                .collect();
            asked.sort_unstable();
            assert_eq!(asked, permissions, "{job}");
            let install = position(steps, |s| {
                s["uses"]
                    .as_str()
                    .is_some_and(|uses| uses.starts_with("taiki-e/"))
            });
            if job == "release" {
                assert_eq!(mint, 0, "{text}");
                assert_eq!(
                    steps[1]["with"]["token"],
                    "${{ steps.app-token.outputs.token || github.token }}",
                    "{text}"
                );
            } else {
                assert!(install < mint, "{job}: {text}");
            }
        }
        assert!(
            value["jobs"]["post"]["if"]
                .as_str()
                .is_some_and(|guard| guard.contains(
                    "github.event.pull_request.head.repo.full_name == github.repository"
                )),
            "{text}"
        );
        assert!(
            text.contains("git config user.name \"${SLUG}[bot]\""),
            "{text}"
        );
        assert!(!text.contains("secrets.GITHUB_TOKEN"), "{text}");
    }

    #[test]
    fn only_a_flag_owes_a_step_and_the_app_names_its_secrets() {
        let binary = Version::new(1, 2, 3);
        let owed = |token| pins_for(Install::Cargo, token).owed_steps(None, &binary, "");
        assert_eq!(owed(Token::Default), Vec::<String>::new());
        let [named] = &owed(Token::Named(String::from("RELEASE_PAT")))[..] else {
            panic!("one step for a named secret");
        };
        assert!(named.contains("`RELEASE_PAT` secret"), "{named}");
        let [app] = &owed(Token::App)[..] else {
            panic!("one step for the App");
        };
        assert!(
            app.contains("`APP_CLIENT_ID` and `APP_PRIVATE_KEY` secrets"),
            "{app}"
        );
        for step in [named, app] {
            assert!(
                !step.contains("check --strict"),
                "nothing to edit there: {step}"
            );
        }
    }

    /// The default token's login is known, so its skip trusts that identity;
    /// a named secret's or an App's is not, so theirs match branch and
    /// repository and run as pasted.
    #[test]
    fn the_version_pr_skip_names_a_login_only_for_the_default_token() {
        for (token, terms) in [
            (Token::Default, 4),
            (Token::Named(String::from("RELEASE_PAT")), 2),
            (Token::App, 2),
        ] {
            let (text, value) = workflow(token);
            let guard = steps(&value, "check")
                .iter()
                .find(|step| runs(step, "check --strict"))
                .and_then(|step| step["if"].as_str())
                .expect("a guarded check step")
                .to_owned();
            assert_eq!(guard.matches("||").count() + 1, terms, "{guard}");
            assert!(
                guard.starts_with("github.head_ref != 'oakum/version-packages'")
                    && guard.contains(
                        "github.event.pull_request.head.repo.full_name != github.repository"
                    ),
                "{guard}"
            );
            assert_eq!(guard.contains("github-actions[bot]"), terms == 4, "{text}");
        }
    }
}

#[cfg(test)]
mod oakum_dependency {
    use serde_json::json;

    #[test]
    fn a_dependency_or_dev_dependency_on_the_scoped_package_counts() {
        for listed in [
            json!({ "devDependencies": { "@oakoss/oakum": "1.2.3" } }),
            json!({ "dependencies": { "@oakoss/oakum": "^1" } }),
        ] {
            assert!(super::lists_oakum(&listed), "{listed}");
        }
        for unlisted in [
            json!({}),
            json!({ "devDependencies": { "oakum": "1.2.3" } }),
            json!({ "peerDependencies": { "@oakoss/oakum": "1.2.3" } }),
            json!({ "devDependencies": { "@oakoss/oakum": null } }),
            json!({ "dependencies": { "@oakoss/oakum": false } }),
        ] {
            assert!(!super::lists_oakum(&unlisted), "{unlisted}");
        }
    }
}

#[cfg(test)]
mod install_action_pin {
    /// Renovate bumps the constant, so the step has to print it, in every job.
    #[test]
    fn every_cargo_job_installs_with_the_baked_pin() {
        let pins = super::printed_pin::pins(super::Install::Cargo);
        let workflow = super::workflow_text(&semver::Version::new(1, 2, 3), &pins);
        let step = format!(
            "      - uses: taiki-e/install-action@{}\n",
            super::INSTALL_ACTION_PIN
        );
        assert_eq!(workflow.matches(&step).count(), 4, "{workflow}");
    }
}

#[cfg(test)]
mod package_manager_declaration {
    use std::fs;

    use cap_std::ambient_authority;
    use cap_std::fs::Dir;

    use crate::test_fixture::Fixture;

    /// Detection refuses this shape first, so only a `package.json` swapped
    /// after it (at `--interactive`'s prompt) reaches here; a FIFO swapped in
    /// there hung `pnpm --version`.
    #[test]
    fn a_package_json_that_is_not_a_regular_file_is_unverified() {
        let root = Fixture::new("init", "pm-not-regular");
        fs::create_dir(root.join("package.json")).expect("directory package.json");
        let dir = Dir::open_ambient_dir(&*root, ambient_authority()).expect("dir");
        let Err(err) = super::root_manifest(&dir) else {
            panic!("a directory package.json was read");
        };
        assert!(err.to_string().contains("is not a regular file"), "{err}");
    }
}

#[cfg(test)]
mod declaration_shapes {
    #[test]
    fn declares_pnpm_mirrors_action_setup() {
        use serde_json::json;
        for declared in [
            json!({ "packageManager": "pnpm@10.0.0" }),
            json!({ "packageManager": "pnpm@10.0.0+sha512.abc" }),
            json!({ "devEngines": { "packageManager": { "name": "pnpm", "version": "10" } } }),
        ] {
            assert!(super::declares_pnpm(&declared), "{declared}");
        }
        for undeclared in [
            json!({}),
            json!({ "packageManager": "" }),
            json!({ "packageManager": "pnpm" }),
            json!({ "packageManager": "pnpm@" }),
            json!({ "packageManager": "npm@10" }),
            json!({ "packageManager": 42 }),
            json!({ "devEngines": { "packageManager": null } }),
            json!({ "devEngines": { "packageManager": "" } }),
            json!({ "devEngines": { "packageManager": { "name": "pnpm" } } }),
            json!({ "devEngines": { "packageManager": { "version": "10" } } }),
            json!({ "devEngines": { "packageManager": [{ "name": "pnpm", "version": "10" }] } }),
        ] {
            assert!(!super::declares_pnpm(&undeclared), "{undeclared}");
        }
    }

    #[test]
    fn an_array_pnpm_version_or_range_is_the_input() {
        use super::PnpmDeclaration::{Empty, Input, ReadByAction, Undeclared, Unprintable};
        use serde_json::json;
        let array =
            |entries: serde_json::Value| json!({ "devEngines": { "packageManager": entries } });
        let input = |version: &str| Input(version.to_owned());
        for (manifest, read) in [
            (
                array(json!([{ "name": "pnpm", "version": "12.15.0" }])),
                input("12.15.0"),
            ),
            (
                array(
                    json!([{ "name": "npm", "version": "10.0.0" }, { "name": "pnpm", "version": "11.0.0-rc.1" }]),
                ),
                input("11.0.0-rc.1"),
            ),
            (
                array(json!([{ "name": "pnpm", "version": "^12" }])),
                input("^12"),
            ),
            (
                array(json!([{ "name": "pnpm", "version": ">=10 <12" }])),
                input(">=10 <12"),
            ),
            (
                array(json!([{ "name": "pnpm", "version": "v11.27.0" }])),
                input("v11.27.0"),
            ),
            (
                array(json!([{ "name": "pnpm", "version": "12.15.0+sha512.abc" }])),
                input("12.15.0"),
            ),
            (
                array(json!([{ "name": "pnpm", "version": ">=12.0.0+x <13" }])),
                input(">=12.0.0+x <13"),
            ),
            (
                array(json!([{ "name": "pnpm", "version": " 12.16.1 " }])),
                input("12.16.1"),
            ),
            (array(json!([{ "name": "pnpm", "version": "" }])), Empty),
            (array(json!([{ "name": "pnpm", "version": " " }])), Empty),
            (
                array(json!([{ "name": "pnpm", "version": ">=12\n<13" }])),
                Unprintable(String::from(">=12\n<13")),
            ),
            (
                array(json!([{ "name": "pnpm", "version": ">=10\u{7f}" }])),
                Unprintable(String::from(">=10\u{7f}")),
            ),
            (
                array(json!([{ "name": "pnpm", "version": "1\u{85}2" }])),
                Unprintable(String::from("1\u{85}2")),
            ),
            (array(json!([{ "name": "pnpm" }])), Undeclared),
            (
                array(json!([{ "name": "npm", "version": "10.0.0" }])),
                Undeclared,
            ),
            (
                json!({ "devEngines": { "packageManager": { "name": "pnpm", "version": "12.15.0" } } }),
                ReadByAction,
            ),
            (json!({}), Undeclared),
        ] {
            assert_eq!(super::pnpm_declaration(&manifest), read, "{manifest}");
        }
    }
}
