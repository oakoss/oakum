//! Shared `_config.toml` load for CLI commands.

use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use cap_std::fs::{Dir, File};
use oakum::config::{self, OakumConfig};
use oakum::plan::{BumpLevel, PackageId};
use oakum::state::UnresolvedScope;

use super::coverage::Standing;
use super::fs::{open_read_only, refuse_dangling, resolve_capability_path, unreadable};
use super::repository::Repository;
use super::CliError;

pub(super) const CONFIG_PATH: &str = ".changeset/_config.toml";

/// Both keys that could manage the package, in one voice: `status` and `check`
/// meet this state on different paths and must name the same fix.
pub(super) const UNMANAGED_FIX: &str =
    "adjust `include`/`exclude` or set `private-packages.version = true`";

/// Written three times otherwise — by `status` composing a plan, and by `check`
/// printing and then returning the same refusal.
pub(super) fn intent_names_unmanaged(name: &str) -> String {
    format!("`{name}` is named by intent but is not version-managed; {UNMANAGED_FIX}")
}

/// Said by `check` and `version` alike, so the two cannot describe it differently.
pub(super) fn named_by_a_commit(id: &PackageId) -> String {
    format!("{id}: named by a commit but not version-managed; {UNMANAGED_FIX}")
}

/// Said by `status`, `check`, `version` and `generate` alike.
pub(super) fn unresolved_scope_line(unresolved: &UnresolvedScope) -> String {
    let short = unresolved.commit.get(..7).unwrap_or(&unresolved.commit);
    let line = format!(
        "commit {short} asks for a release under scope {}, which names no workspace package, so nothing releases from it",
        code_span(&unresolved.scope)
    );
    match &unresolved.cause {
        Some(cause) => format!("{line}; {cause}"),
        None => format!("{line}; a scope names one package"),
    }
}

/// The scope is commit text, and the line reaches a pull-request comment: a
/// backtick in it must not close the span and render the rest as Markdown.
fn code_span(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// Stderr line for the readers that keep their defaults (ADR-0007).
pub(super) const DEFAULTS_NOTE: &str =
    "`.changeset/_config.toml` not found; defaults in effect (run `oakum init` or `oakum migrate`)";

/// Stderr line for a config that still carries the retired key (ADR-0038).
const TOOL_VERSION_NOTE: &str =
    "`.changeset/_config.toml` sets `tool-version`, which oakum no longer reads; run `oakum upgrade` to remove it";

/// Said by `check` when it refuses, and by `init` when it has just written a
/// config in that state. One string so the warning and the refusal cannot
/// describe the same condition differently.
pub(super) const ALL_PRIVATE_GUIDANCE: &str =
    "every selected package is private, so no plan can name one and a release \
     would do nothing; set `private-packages.version = true` to version them, \
     and `private-packages.tag = true` to tag them";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LoadedConfig {
    inner: OakumConfig,
    /// No `_config.toml`; defaults stand in. ADR-0007 decides which commands
    /// refuse that state.
    from_defaults: bool,
    /// The file's `#:schema` line names the committed `_schema.json`, which
    /// decides whether `check` reports a missing one. Kept from the one read
    /// so `check` does not reread the config to learn it.
    names_committed_schema: bool,
}

/// The parsed config, plus what the CLI learned reading it.
impl std::ops::Deref for LoadedConfig {
    type Target = OakumConfig;

    fn deref(&self) -> &OakumConfig {
        &self.inner
    }
}

/// What feeds the plan (ADR-0029 single-artifact table).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlanIntentSource {
    ChangeFiles,
    /// Commit-derived intent; never writes a bump file.
    CommitsOnly,
}

impl LoadedConfig {
    /// ADR-0029: `generate` needs both mechanisms enabled.
    pub(super) fn generate_allowed(&self) -> bool {
        self.inner.change_files() && self.inner.conventional_commits()
    }

    /// ADR-0029 plan input.
    ///
    /// # Errors
    ///
    /// When both `change-files` and `conventional-commits` are disabled.
    pub(super) fn plan_intent_source(&self) -> Result<PlanIntentSource, CliError> {
        match (self.inner.change_files(), self.inner.conventional_commits()) {
            (true, _) => Ok(PlanIntentSource::ChangeFiles),
            (false, true) => Ok(PlanIntentSource::CommitsOnly),
            (false, false) => Err(CliError::new(
                "both `change-files` and `conventional-commits` are disabled; enable one so the plan has intent to read (ADR-0019 / ADR-0029)",
            )),
        }
    }

    pub(super) fn is_default(&self) -> bool {
        self.from_defaults
    }

    /// `text` is what `inner` was parsed from, so the `#:schema` line is read
    /// from the same bytes; empty for defaults that no file holds.
    pub(super) fn from_parsed(
        repo: &Repository,
        inner: OakumConfig,
        text: &str,
    ) -> Result<Self, CliError> {
        contain_template_sources(repo, &inner)?;
        warn_deprecated_keys(&inner);
        Ok(Self {
            inner,
            from_defaults: false,
            names_committed_schema: config::names_committed_schema(text),
        })
    }

    pub(super) fn names_committed_schema(&self) -> bool {
        self.names_committed_schema
    }

    /// Whether a bump-file entry is one `status` and `version` refuse while
    /// planning (`compose_managed`): a release for a package this config does
    /// not version, an excluded one included. `none` plans no change, so it
    /// passes. Must agree with the closure `status` and `version` hand
    /// `compose_managed`, which does not call this.
    pub(super) fn refuses_intent(
        &self,
        workspace: &oakum::plan::Workspace,
        id: &PackageId,
        level: BumpLevel,
    ) -> bool {
        level != BumpLevel::None
            && workspace
                .get(id)
                .is_some_and(|package| !self.version_managed(package))
    }

    /// [`OakumConfig::version_managed`] ANDs the written decision with the
    /// derived one, so it cannot tell an exclusion someone wrote from an opt-in
    /// nobody set.
    pub(super) fn standing(&self, package: &oakum::plan::Package) -> Standing {
        if self.version_managed(package) {
            Standing::Managed
        } else if self.selected(&package.id().name) {
            Standing::Unmanaged
        } else {
            Standing::Excluded
        }
    }

    pub(super) fn validate_selection_names<'a>(
        &self,
        known: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), CliError> {
        self.inner
            .validate_selection_names(known)
            .map_err(|err| CliError::new(err.to_string()))
    }

    /// Every command that reads the selection refuses one naming no package,
    /// and names the file and the packages there are to choose from.
    pub(super) fn validate_workspace_selection(
        &self,
        workspace: &oakum::plan::Workspace,
    ) -> Result<(), CliError> {
        let names: BTreeSet<&str> = workspace
            .packages()
            .map(|package| package.id().name.as_str())
            .collect();
        self.validate_selection_names(names.iter().copied())
            .map_err(|err| {
                let found = names
                    .iter()
                    .take(NAMES_SHOWN)
                    .copied()
                    .collect::<Vec<_>>()
                    .join(", ");
                let more = match names.len().saturating_sub(NAMES_SHOWN) {
                    0 => String::new(),
                    rest => format!(" … and {rest} more"),
                };
                err.recast(format!(
                    "{err} in `{CONFIG_PATH}`; the workspace has: {found}{more}. A removed package needs no entry, since its tags are read as history: delete the name"
                ))
            })
    }
}

/// A large monorepo's package list must not bury the refusal it explains.
const NAMES_SHOWN: usize = 20;

/// Package ids that may own a bare tag / default write shape (ADR-0030).
pub(super) fn tag_managed_ids(
    workspace: &oakum::plan::Workspace,
    config: &LoadedConfig,
) -> BTreeSet<PackageId> {
    workspace
        .packages()
        .filter(|package| config.tag_managed(package))
        .map(|package| package.id().clone())
        .collect()
}

/// One line per read, appended to the file `OAKUM_TEST_CONFIG_READS` names,
/// so a test can count reads per run — `ci pr-status` read the config twice,
/// and nothing else could observe it. Debug builds only; the shipped binary
/// carries no hook.
#[cfg(debug_assertions)]
fn note_config_read() {
    use std::io::Write;
    let Ok(path) = std::env::var("OAKUM_TEST_CONFIG_READS") else {
        return;
    };
    if let Ok(mut log) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
    {
        let _ = writeln!(log, "read");
    }
}

/// Missing `.changeset/_config.toml` → both intent mechanisms on.
pub(super) fn load_config(repo: &Repository) -> Result<LoadedConfig, CliError> {
    #[cfg(debug_assertions)]
    note_config_read();
    let Some(mut file) = open_config(repo.dir(), repo.path())? else {
        return Ok(LoadedConfig {
            inner: OakumConfig::defaults(),
            from_defaults: true,
            names_committed_schema: false,
        });
    };
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|err| config_error(format!("failed to read `{CONFIG_PATH}`: {err}")))?;
    let inner = config::parse(&text).map_err(|err| {
        config_error(format!(
            "`{CONFIG_PATH}` is not a valid oakum config: {err}"
        ))
    })?;
    LoadedConfig::from_parsed(repo, inner, &text)
}

/// Once per process: `release` loads the config several times in one run.
fn warn_deprecated_keys(inner: &OakumConfig) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    if inner.deprecated_tool_version() {
        WARNED.call_once(|| super::say_err(TOOL_VERSION_NOTE));
    }
}

/// A repository with no config has not adopted oakum; the writers refuse
/// rather than run on defaults.
///
/// # Errors
///
/// `unverified`, naming the file and the commands that write it.
pub(super) fn require_config(config: &LoadedConfig) -> Result<(), CliError> {
    if config.is_default() {
        return Err(CliError::unverified(format!(
            "unverified: `{CONFIG_PATH}` not found; run `oakum init` or `oakum migrate`"
        )));
    }
    Ok(())
}

pub(super) fn contain_template_sources(
    repo: &Repository,
    inner: &OakumConfig,
) -> Result<(), CliError> {
    for (key, source) in inner.template_sources() {
        super::template::load_template_body(repo.dir(), repo.path(), source)
            .map_err(|err| err.recast(format!("{key}: {err}")))?;
    }
    Ok(())
}

fn open_config(dir: &Dir, repo_path: &Path) -> Result<Option<File>, CliError> {
    open_config_before_open(dir, repo_path, || {})
}

/// Raw config text plus capability-resolved write targets for `upgrade`
/// (ADR-0023). `init` writes the same filenames through the repository `Dir`.
/// Resolution shares the read path's containment rules, so a symlinked
/// config cannot redirect the write outside the repository.
pub(super) struct ConfigSource {
    text: String,
    changeset_path: PathBuf,
    config_path: PathBuf,
}

impl ConfigSource {
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// Resolved `.changeset` directory, relative to the repository capability.
    pub(super) fn changeset_path(&self) -> &Path {
        &self.changeset_path
    }

    /// Resolved `_config.toml`, relative to the repository capability.
    pub(super) fn config_path(&self) -> &Path {
        &self.config_path
    }
}

pub(super) fn read_config_source(repo: &Repository) -> Result<Option<ConfigSource>, CliError> {
    let dir = repo.dir();
    let repo_path = repo.path();
    let Some(mut file) = open_config(dir, repo_path)? else {
        return Ok(None);
    };
    let config = Path::new(CONFIG_PATH);
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(|err| {
        unread(
            dir,
            config,
            &err,
            format!("failed to read `{CONFIG_PATH}`: {err}"),
        )
    })?;
    let changeset_path = resolve_capability_path(dir, repo_path, Path::new(".changeset"))
        .map_err(|err| unresolved(dir, Path::new(".changeset"), err))?;
    let config_path = resolve_capability_path(dir, repo_path, &changeset_path.join("_config.toml"))
        .map_err(|err| unresolved(dir, config, err))?;
    Ok(Some(ConfigSource {
        text,
        changeset_path,
        config_path,
    }))
}

/// Capability-resolved location for a file `upgrade` writes next to the
/// config. A missing file resolves to its literal path (it will be created);
/// an existing one goes through symlink containment like every read.
pub(super) fn resolve_sibling_write_target(
    repo: &Repository,
    changeset_path: &Path,
    file_name: &str,
) -> Result<PathBuf, CliError> {
    let literal = changeset_path.join(file_name);
    match repo.dir().symlink_metadata(&literal) {
        Ok(_) => resolve_capability_path(repo.dir(), repo.path(), &literal).map_err(|err| {
            let shown = Path::new(".changeset").join(file_name);
            refuse_dangling(repo.dir(), &shown, "writes beside its config")
                .err()
                .unwrap_or(err)
        }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(literal),
        Err(err) => Err(unread(
            repo.dir(),
            &literal,
            &err,
            format!("failed to inspect `.changeset/{file_name}` within the repository: {err}"),
        )),
    }
}

fn open_config_before_open(
    dir: &Dir,
    repo_path: &Path,
    before_open: impl FnOnce(),
) -> Result<Option<File>, CliError> {
    let changeset_link = Path::new(".changeset");
    let config = Path::new(CONFIG_PATH);
    match dir.symlink_metadata(changeset_link) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(unread(
                dir,
                changeset_link,
                &err,
                format!("failed to inspect `.changeset` within the repository: {err}"),
            ));
        }
    }
    let changeset_path = resolve_capability_path(dir, repo_path, changeset_link)
        .map_err(|err| unresolved(dir, changeset_link, err))?;
    let changeset = dir.open_dir(&changeset_path).map_err(|err| {
        unread(
            dir,
            changeset_link,
            &err,
            format!("failed to open `.changeset` within the repository: {err}"),
        )
    })?;
    match changeset.symlink_metadata("_config.toml") {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(unread(
                dir,
                config,
                &err,
                format!("failed to inspect `{CONFIG_PATH}` within the repository: {err}"),
            ));
        }
    }
    let config_link = changeset_path.join("_config.toml");
    let config_path = resolve_capability_path(dir, repo_path, &config_link)
        .map_err(|err| unresolved(dir, config, err))?;
    let metadata = dir.metadata(&config_path).map_err(|err| {
        unread(
            dir,
            config,
            &err,
            format!("failed to inspect `{CONFIG_PATH}` within the repository: {err}"),
        )
    })?;
    if !metadata.is_file() {
        return Err(config_error(format!(
            "`{CONFIG_PATH}` does not resolve to a regular file"
        )));
    }
    before_open();
    let file = open_read_only(dir, &config_path).map_err(|err| {
        unread(
            dir,
            config,
            &err,
            format!("failed to open `{CONFIG_PATH}` within the repository: {err}"),
        )
    })?;
    let metadata = file.metadata().map_err(|err| {
        unread(
            dir,
            config,
            &err,
            format!("failed to inspect `{CONFIG_PATH}`: {err}"),
        )
    })?;
    if !metadata.is_file() {
        return Err(config_error(format!(
            "`{CONFIG_PATH}` does not resolve to a regular file"
        )));
    }
    Ok(Some(file))
}

fn unread(dir: &Dir, path: &Path, err: &io::Error, detail: impl std::fmt::Display) -> CliError {
    unreadable(dir, path, "reads its config", err, detail)
}

/// The resolver classifies its own failures; a link to nothing on the way is
/// named as the config reader names one.
fn unresolved(dir: &Dir, path: &Path, err: CliError) -> CliError {
    refuse_dangling(dir, path, "reads its config")
        .err()
        .unwrap_or(err)
}

fn config_error(message: impl Into<String>) -> CliError {
    CliError::new(message)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Read;
    use std::path::{Path, PathBuf};
    #[cfg(unix)]
    use std::process::{Command, Stdio};
    #[cfg(unix)]
    use std::time::{Duration, Instant};

    use cap_std::ambient_authority;

    use crate::test_fixture::Fixture;

    #[test]
    fn a_scope_with_backticks_stays_one_code_span() {
        assert_eq!(super::code_span("gamma"), "`gamma`");
        assert_eq!(super::code_span("x` @y"), "``x` @y``");
        assert_eq!(super::code_span("`a``"), "``` `a`` ```");
        assert_eq!(super::code_span("x`"), "`` x` ``");
        assert_eq!(super::code_span("`x"), "`` `x ``");
    }

    #[cfg(unix)]
    use super::super::repository;
    use super::{open_config, open_config_before_open, Dir};

    fn symlink(original: impl AsRef<Path>, link: impl AsRef<Path>) -> std::io::Result<()> {
        let original = original.as_ref();
        let link = link.as_ref();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(original, link)
        }
        #[cfg(windows)]
        {
            // A dangling link takes its kind from its name: `_config.toml` is
            // a file, anything else (`.changeset` included) a directory.
            let target = link
                .parent()
                .map_or_else(|| original.to_path_buf(), |parent| parent.join(original));
            if target.is_file() || link.file_name().is_some_and(|name| name == "_config.toml") {
                std::os::windows::fs::symlink_file(original, link)
            } else {
                std::os::windows::fs::symlink_dir(original, link)
            }
        }
    }

    /// NTFS directory junction via `mklink /J` — no symlink privilege required.
    #[cfg(windows)]
    fn junction(target: &Path, link: &Path) -> std::io::Result<()> {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "mklink /J failed with {status}"
            )))
        }
    }

    fn fixture(label: &str) -> Fixture {
        Fixture::new("open-config", label)
    }

    fn open_root(root: &Path) -> Dir {
        Dir::open_ambient_dir(root, ambient_authority()).expect("repository capability")
    }

    fn canonical_root(root: &Path) -> PathBuf {
        fs::canonicalize(root).expect("canonical root")
    }

    fn read_config(root: &Path) -> String {
        let mut config = open_config(&open_root(root), &canonical_root(root))
            .expect("open config")
            .expect("config file");
        let mut text = String::new();
        config.read_to_string(&mut text).expect("read config");
        text
    }

    #[test]
    fn absent_config_in_existing_changeset_selects_defaults() {
        let root = fixture("absent");
        fs::create_dir(root.join(".changeset")).expect("changeset");

        let config =
            open_config(&open_root(&root), &canonical_root(&root)).expect("inspect config");

        assert!(config.is_none());
    }

    #[test]
    fn a_directory_config_is_not_a_regular_file() {
        let root = fixture("dir-config");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        fs::create_dir(root.join(".changeset/_config.toml")).expect("config dir");

        let error = open_config(&open_root(&root), &canonical_root(&root))
            .expect_err("a directory must not look like a missing config");
        assert!(error.to_string().contains("regular file"), "{error}");
    }

    #[test]
    fn external_changeset_symlink_is_not_missing_config() {
        let root = fixture("external-ancestor");
        let external = fixture("external-target");
        fs::write(
            external.join("_config.toml"),
            "secret = \"must-not-be-read\"\n",
        )
        .expect("external config");
        symlink(&external, root.join(".changeset")).expect("changeset symlink");

        let error = open_config(&open_root(&root), &canonical_root(&root))
            .expect_err("external ancestor must fail");
        // Not the bare word "repository": every wrapper message in this module
        // carries it, so a generic open failure would satisfy that assertion.
        assert!(
            error.to_string().contains("`.changeset` is a symlink to")
                && error.to_string().contains("which leaves the repository"),
            "{error}"
        );
        assert!(!error.is_unverified(), "{error}");
    }

    /// The `..`-above-root branch is otherwise reached only from
    /// `cli::template`'s suite, so narrowing that one would strand it here.
    #[test]
    fn changeset_symlink_climbing_above_the_root_is_refused() {
        let root = fixture("climbing-ancestor");
        symlink("../..", root.join(".changeset")).expect("climbing symlink");

        let error = open_config(&open_root(&root), &canonical_root(&root))
            .expect_err("climbing ancestor must fail");
        let named = format!(
            "`.changeset` is a symlink to `{}`, which leaves the repository",
            Path::new("..").join("..").display()
        );
        assert!(error.to_string().contains(&named), "{error}");
        assert!(!error.is_unverified(), "{error}");
    }

    #[test]
    fn dangling_changeset_symlink_is_not_missing_config() {
        let root = fixture("dangling-ancestor");
        symlink("missing-changeset", root.join(".changeset")).expect("changeset symlink");

        let error = open_config(&open_root(&root), &canonical_root(&root))
            .expect_err("dangling ancestor must fail");
        assert!(
            error
                .to_string()
                .contains("`.changeset` is a symlink to `missing-changeset`, which does not exist"),
            "{error}"
        );
    }

    #[test]
    fn internal_config_symlink_opens_its_target() {
        let root = fixture("internal-config");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        fs::write(
            root.join("oakum-config.toml"),
            "tool-version = \"0.0.0\"\ntitle = \"leaf-symlink-loaded\"\n",
        )
        .expect("config");
        symlink("../oakum-config.toml", root.join(".changeset/_config.toml"))
            .expect("config symlink");

        let text = read_config(&root);

        assert!(text.contains("leaf-symlink-loaded"), "{text}");
    }

    #[test]
    fn internal_changeset_symlink_opens_its_target() {
        let root = fixture("internal-changeset");
        let changeset = root.join("config/changeset");
        fs::create_dir_all(&changeset).expect("changeset");
        fs::write(
            changeset.join("_config.toml"),
            "tool-version = \"0.0.0\"\ntitle = \"ancestor-symlink-loaded\"\n",
        )
        .expect("config");
        symlink("config/changeset", root.join(".changeset")).expect("changeset symlink");

        let text = read_config(&root);

        assert!(text.contains("ancestor-symlink-loaded"), "{text}");
    }

    #[test]
    fn absolute_internal_config_symlink_opens_its_target() {
        let root = fixture("absolute-internal-config");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        let target = root.join("oakum-config.toml");
        fs::write(
            &target,
            "tool-version = \"0.0.0\"\ntitle = \"absolute-leaf-loaded\"\n",
        )
        .expect("config");
        symlink(&target, root.join(".changeset/_config.toml")).expect("config symlink");

        let text = read_config(&root);

        assert!(text.contains("absolute-leaf-loaded"), "{text}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn absolute_internal_symlink_accepts_filesystem_alias() {
        let root = fixture("absolute-alias");
        let canonical_root = fs::canonicalize(&root).expect("canonical root");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        let target = root.join("oakum-config.toml");
        fs::write(
            &target,
            "tool-version = \"0.0.0\"\ntitle = \"absolute-alias-loaded\"\n",
        )
        .expect("config");
        symlink(&target, root.join(".changeset/_config.toml")).expect("config symlink");

        let mut config = open_config(&open_root(&root), &canonical_root)
            .expect("open config")
            .expect("config file");
        let mut text = String::new();
        config.read_to_string(&mut text).expect("read config");

        assert!(text.contains("absolute-alias-loaded"), "{text}");
    }

    #[test]
    fn absolute_internal_changeset_symlink_opens_its_target() {
        let root = fixture("absolute-internal-changeset");
        let changeset = root.join("config/changeset");
        fs::create_dir_all(&changeset).expect("changeset");
        fs::write(
            changeset.join("_config.toml"),
            "tool-version = \"0.0.0\"\ntitle = \"absolute-ancestor-loaded\"\n",
        )
        .expect("config");
        symlink(&changeset, root.join(".changeset")).expect("changeset symlink");

        let text = read_config(&root);

        assert!(text.contains("absolute-ancestor-loaded"), "{text}");
    }

    #[test]
    fn changeset_symlink_to_repository_root_opens_its_target() {
        let root = fixture("changeset-to-root");
        fs::write(
            root.join("_config.toml"),
            "tool-version = \"0.0.0\"\ntitle = \"repository-root-loaded\"\n",
        )
        .expect("config");
        symlink(&root, root.join(".changeset")).expect("changeset symlink");

        let text = read_config(&root);

        assert!(text.contains("repository-root-loaded"), "{text}");
    }

    #[test]
    fn nested_absolute_internal_symlink_opens_its_target() {
        let root = fixture("nested-absolute-internal");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        let target = root.join("config-target");
        fs::create_dir(&target).expect("target directory");
        fs::write(
            target.join("oakum.toml"),
            "tool-version = \"0.0.0\"\ntitle = \"nested-absolute-loaded\"\n",
        )
        .expect("config");
        symlink(&target, root.join("absolute-hop")).expect("absolute symlink");
        symlink(
            "../absolute-hop/oakum.toml",
            root.join(".changeset/_config.toml"),
        )
        .expect("config symlink");

        let text = read_config(&root);

        assert!(text.contains("nested-absolute-loaded"), "{text}");
    }

    #[test]
    fn parent_component_applies_after_symlink_resolution() {
        let root = fixture("symlink-parent");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        fs::create_dir_all(root.join("nested/deep")).expect("nested target");
        fs::write(
            root.join("nested/oakum.toml"),
            "tool-version = \"0.0.0\"\ntitle = \"resolved-parent-loaded\"\n",
        )
        .expect("resolved config");
        fs::write(
            root.join("oakum.toml"),
            "tool-version = \"0.0.0\"\ntitle = \"lexical-parent-wrong\"\n",
        )
        .expect("lexical config");
        symlink("nested/deep", root.join("jump")).expect("intermediate symlink");
        symlink(
            "../jump/../oakum.toml",
            root.join(".changeset/_config.toml"),
        )
        .expect("config symlink");

        let text = read_config(&root);

        assert!(text.contains("resolved-parent-loaded"), "{text}");
        assert!(!text.contains("lexical-parent-wrong"), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn repository_capability_survives_root_replacement() {
        let root = fixture("stable-root");
        fs::create_dir(root.join(".git")).expect("git marker");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        fs::write(
            root.join(".changeset/_config.toml"),
            "tool-version = \"0.0.0\"\ntitle = \"original-root\"\n",
        )
        .expect("original config");
        let repository = repository::discover_from(&root).expect("discover repository");
        // A sibling of the root, so it lands in the fixture's container and is
        // reclaimed with it.
        let moved = root.with_file_name("moved");
        fs::rename(&root, &moved).expect("rename repository");
        fs::create_dir(&root).expect("replacement root");
        fs::create_dir(root.join(".git")).expect("replacement git marker");
        fs::create_dir(root.join(".changeset")).expect("replacement changeset");
        fs::write(
            root.join(".changeset/_config.toml"),
            "tool-version = \"0.0.0\"\ntitle = \"replacement-root\"\n",
        )
        .expect("replacement config");

        let mut config = open_config(repository.dir(), repository.path())
            .expect("open config")
            .expect("config file");
        let mut text = String::new();
        config.read_to_string(&mut text).expect("read config");

        assert!(text.contains("original-root"), "{text}");
        assert!(!text.contains("replacement-root"), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn parent_step_reads_the_held_root_after_replacement() {
        let root = fixture("stable-root-parent");
        fs::create_dir(root.join(".git")).expect("git marker");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        fs::write(
            root.join("real.toml"),
            "tool-version = \"0.0.0\"\ntitle = \"original-root\"\n",
        )
        .expect("original config");
        std::os::unix::fs::symlink("../real.toml", root.join(".changeset/_config.toml"))
            .expect("config symlink");
        let repository = repository::discover_from(&root).expect("discover repository");
        let moved = root.with_file_name("moved-parent");
        fs::rename(&root, &moved).expect("rename repository");
        fs::create_dir(&root).expect("replacement root");

        let mut config = open_config(repository.dir(), repository.path())
            .expect("open config")
            .expect("config file");
        let mut text = String::new();
        config.read_to_string(&mut text).expect("read config");

        assert!(text.contains("original-root"), "{text}");
    }

    #[test]
    fn raced_external_config_symlink_is_rejected() {
        let root = fixture("raced-external-config");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        let config_path = root.join(".changeset/_config.toml");
        fs::write(&config_path, "tool-version = \"0.0.0\"\n").expect("config");
        let external = fixture("raced-external-config-target");
        let external_config = external.join("config.toml");
        fs::write(
            &external_config,
            "secret = \"raced-external-must-not-be-read\"\n",
        )
        .expect("external config");
        let dir = open_root(&root);

        let result = open_config_before_open(&dir, &canonical_root(&root), || {
            fs::remove_file(&config_path).expect("remove regular config");
            symlink(&external_config, &config_path).expect("external config symlink");
        });

        let error = result.expect_err("external symlink must fail");
        // cap-std's sandbox refuses this one before oakum's own check sees it;
        // naming the link as absolute proves the refusal was for containment.
        assert!(
            error
                .to_string()
                .contains("an absolute path, which oakum does not follow"),
            "{error}"
        );
        assert!(!error.is_unverified(), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn raced_external_changeset_symlink_is_rejected() {
        let root = fixture("raced-external-changeset");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        fs::write(
            root.join(".changeset/_config.toml"),
            "tool-version = \"0.0.0\"\n",
        )
        .expect("config");
        let external = fixture("raced-external-changeset-target");
        fs::write(
            external.join("_config.toml"),
            "secret = \"raced-ancestor-must-not-be-read\"\n",
        )
        .expect("external config");
        let dir = open_root(&root);

        let result = open_config_before_open(&dir, &canonical_root(&root), || {
            fs::remove_file(root.join(".changeset/_config.toml")).expect("remove config");
            fs::remove_dir(root.join(".changeset")).expect("remove changeset");
            symlink(&external, root.join(".changeset")).expect("external changeset symlink");
        });

        let error = result.expect_err("external ancestor must fail");
        assert!(
            error
                .to_string()
                .contains("an absolute path, which oakum does not follow"),
            "{error}"
        );
        assert!(!error.is_unverified(), "{error}");
    }

    #[test]
    fn symlink_cycle_is_rejected() {
        let root = fixture("symlink-cycle");
        symlink("loop-a", root.join(".changeset")).expect("changeset symlink");
        symlink(".changeset", root.join("loop-a")).expect("loop symlink");

        let error =
            open_config(&open_root(&root), &canonical_root(&root)).expect_err("cycle must fail");

        assert!(
            error.to_string().contains("`.changeset` is a symlink loop"),
            "{error}"
        );
        assert!(!error.is_unverified(), "{error}");
    }

    /// The kernel reports the loop before the resolver's own count can.
    #[cfg(unix)]
    #[test]
    fn an_absolute_link_to_itself_is_refused_as_a_loop() {
        let root = fixture("absolute-self-loop");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        let config = root.join(".changeset/_config.toml");
        symlink(&config, &config).expect("absolute self link");

        let error =
            open_config(&open_root(&root), &canonical_root(&root)).expect_err("a loop must fail");

        assert!(
            error
                .to_string()
                .contains("`.changeset/_config.toml` is a symlink loop"),
            "{error}"
        );
        assert!(!error.is_unverified(), "{error}");
    }

    /// An absolute link into the repository is followed, so a fault past it
    /// names the link that has it, not the absolute one.
    #[cfg(unix)]
    #[test]
    fn a_fault_past_a_followed_absolute_link_names_its_own_link() {
        for (label, link_target, named) in [
            ("loop", "x", "`x` is a symlink loop"),
            (
                "leaves",
                "../../outside.toml",
                "`sub/x` is a symlink to `../../outside.toml`, which leaves the repository",
            ),
        ] {
            let root = fixture(&format!("past-absolute-{label}"));
            fs::create_dir(root.join(".changeset")).expect("changeset");
            let at = if label == "loop" {
                root.join("x")
            } else {
                fs::create_dir(root.join("sub")).expect("sub");
                root.join("sub/x")
            };
            symlink(link_target, &at).expect("faulty link");
            symlink(&at, root.join(".changeset/_config.toml")).expect("absolute link");

            let error = open_config(&open_root(&root), &canonical_root(&root))
                .expect_err("the fault must refuse");

            assert!(error.to_string().contains(named), "{label}: {error}");
            assert!(
                !error.to_string().contains("absolute path"),
                "{label}: {error}"
            );
            assert!(!error.is_unverified(), "{label}: {error}");
        }
    }

    #[test]
    fn an_absolute_link_is_followed_however_it_reaches_the_repository() {
        let fixture = fixture("absolute-reach");
        let repo = fixture.join("repo");
        let out = fixture.join("out");
        fs::create_dir_all(repo.join(".changeset")).expect("changeset");
        fs::create_dir(repo.join("sub")).expect("sub");
        fs::create_dir(&out).expect("outside");
        fs::write(repo.join("sub/_config.toml"), "tool-version = \"0.0.0\"\n").expect("config");
        symlink(repo.join("sub"), out.join("alias")).expect("outside link");
        let repo_name = repo
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        let link = repo.join(".changeset/_config.toml");
        symlink(repo.join("sub/_config.toml"), out.join("file-alias")).expect("file alias");
        for target in [
            out.join("alias/_config.toml"),
            out.join("file-alias"),
            repo.join(format!("../{repo_name}/sub/_config.toml")),
            repo.join(format!("sub/../../{repo_name}/sub/_config.toml")),
        ] {
            let _ = fs::remove_file(&link);
            symlink(&target, &link).expect("absolute link");

            let config = open_config(&open_root(&repo), &canonical_root(&repo));

            assert!(
                matches!(config, Ok(Some(_))),
                "{}: {:?}",
                target.display(),
                config.err()
            );
        }
    }

    // Windows folds `..` in an absolute link target as text, so `away` is
    // never walked there.
    #[cfg(unix)]
    #[test]
    fn a_link_inside_that_leaves_is_named_past_an_absolute_link() {
        let fixture = fixture("absolute-past-leaving");
        let repo = fixture.join("repo");
        let out = fixture.join("out");
        fs::create_dir_all(repo.join(".changeset")).expect("changeset");
        fs::create_dir(repo.join("sub")).expect("sub");
        fs::create_dir_all(out.join("deep")).expect("outside");
        fs::write(repo.join("sub/_config.toml"), "tool-version = \"0.0.0\"\n").expect("config");
        symlink(out.join("deep"), repo.join("away")).expect("leaving link");
        let repo_name = repo
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        symlink(
            repo.join(format!("away/../../{repo_name}/sub/_config.toml")),
            repo.join(".changeset/_config.toml"),
        )
        .expect("absolute link");

        let error = open_config(&open_root(&repo), &canonical_root(&repo))
            .expect_err("a link inside that leaves is refused");

        assert!(
            error.to_string().contains("`away` is a symlink to")
                && error.to_string().contains("which leaves the repository"),
            "{error}"
        );
    }

    // Only the Unix walk requires a directory before a trailing separator.
    #[cfg(unix)]
    #[test]
    fn an_absolute_link_the_kernel_cannot_follow_is_named_for_why() {
        let fixture = fixture("absolute-why");
        let repo = fixture.join("repo");
        let out = fixture.join("out");
        fs::create_dir_all(repo.join(".changeset")).expect("changeset");
        fs::create_dir(repo.join("sub")).expect("sub");
        fs::create_dir(&out).expect("outside");
        fs::write(repo.join("sub/file"), "tool-version = \"0.0.0\"\n").expect("file");
        symlink("loopy", out.join("loopy")).expect("outside loop");
        fs::write(out.join("plain"), "").expect("outside file");
        let repo_name = repo
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        let link = repo.join(".changeset/_config.toml");
        for (target, named) in [
            (repo.join("sub/file/"), "which does not exist"),
            (repo.join("sub/file/."), "which does not exist"),
            (
                out.join(format!("loopy/../../{repo_name}/sub/file")),
                "is a symlink loop",
            ),
            (
                out.join(format!("plain/../../{repo_name}/sub/file")),
                "which does not exist",
            ),
        ] {
            let _ = fs::remove_file(&link);
            symlink(&target, &link).expect("absolute link");

            let error = open_config(&open_root(&repo), &canonical_root(&repo))
                .expect_err("the kernel cannot follow it");

            let shown = target.display();
            assert!(error.to_string().contains(named), "{shown}: {error}");
            assert!(
                !error.to_string().contains("leaves the repository"),
                "{shown}: {error}"
            );
            assert!(!error.is_unverified(), "{shown}: {error}");
        }
    }

    #[test]
    fn excessive_symlink_depth_is_rejected() {
        let root = fixture("symlink-depth");
        let target = root.join("target");
        fs::create_dir(&target).expect("target");
        fs::write(target.join("_config.toml"), "tool-version = \"0.0.0\"\n").expect("config");
        symlink("link-0", root.join(".changeset")).expect("changeset symlink");
        for index in 0..41 {
            let next = if index == 40 {
                String::from("target")
            } else {
                format!("link-{}", index + 1)
            };
            symlink(next, root.join(format!("link-{index}"))).expect("chain symlink");
        }

        let error = open_config(&open_root(&root), &canonical_root(&root))
            .expect_err("deep chain must fail");

        assert!(
            error
                .to_string()
                .contains("is a symlink loop, or a chain of more than 40 links"),
            "{error}"
        );
        assert!(!error.is_unverified(), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn raced_fifo_is_opened_nonblocking_and_rejected() {
        let root = fixture("raced-fifo-parent");
        let mut child = Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "cli::config::tests::raced_fifo_helper",
                "--ignored",
                "--nocapture",
            ])
            .env("OAKUM_RACED_FIFO_ROOT", &root)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("race helper");
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll race helper") {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().expect("kill blocked race helper");
                child.wait().expect("reap race helper");
                panic!("config open blocked after a regular file became a FIFO");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .expect("race helper stderr")
            .read_to_string(&mut stderr)
            .expect("read race helper stderr");

        assert!(status.success(), "race helper failed: {stderr}");
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "run by raced_fifo_is_opened_nonblocking_and_rejected"]
    fn raced_fifo_helper() {
        let root = PathBuf::from(std::env::var_os("OAKUM_RACED_FIFO_ROOT").expect("fixture root"));
        fs::create_dir(root.join(".changeset")).expect("changeset");
        let config_path = root.join(".changeset/_config.toml");
        fs::write(&config_path, "tool-version = \"0.0.0\"\n").expect("config");
        let dir = open_root(&root);

        let result = open_config_before_open(&dir, &canonical_root(&root), || {
            fs::remove_file(&config_path).expect("remove regular config");
            let status = Command::new("mkfifo")
                .arg(&config_path)
                .status()
                .expect("mkfifo");
            assert!(status.success(), "mkfifo: {status}");
        });

        let error = result.expect_err("FIFO must fail");
        assert!(error.to_string().contains("regular file"), "{error}");
    }

    #[cfg(windows)]
    fn flipped_drive_case(path: &Path) -> PathBuf {
        let mut text = path.to_string_lossy().into_owned();
        let pos = text
            .char_indices()
            .find_map(|(idx, ch)| ch.is_ascii_alphabetic().then_some(idx))
            .unwrap_or_else(|| panic!("no drive letter in {}", path.display()));
        assert_eq!(
            text.as_bytes().get(pos + 1),
            Some(&b':'),
            "no drive colon in {}",
            path.display()
        );
        let ch = text.as_bytes()[pos];
        let flipped = if ch.is_ascii_uppercase() {
            ch.to_ascii_lowercase()
        } else {
            ch.to_ascii_uppercase()
        };
        text.replace_range(pos..=pos, std::str::from_utf8(&[flipped]).expect("ascii"));
        PathBuf::from(text)
    }

    /// Flip ASCII letter case after the drive (`C:` / `\\?\C:`). NTFS treats
    /// `Users` and `users` as the same path; containment must too (okm-3l8.3).
    #[cfg(windows)]
    fn flipped_path_body_case(path: &Path) -> PathBuf {
        let chars: Vec<char> = path.to_string_lossy().chars().collect();
        let mut out = String::with_capacity(chars.len());
        let mut after_drive = false;
        let mut i = 0;
        while i < chars.len() {
            let ch = chars[i];
            if !after_drive
                && ch == ':'
                && chars
                    .get(i + 1)
                    .is_some_and(|next| *next == '\\' || *next == '/')
            {
                out.push(ch);
                after_drive = true;
            } else if after_drive && ch.is_ascii_alphabetic() {
                out.push(if ch.is_ascii_uppercase() {
                    ch.to_ascii_lowercase()
                } else {
                    ch.to_ascii_uppercase()
                });
            } else {
                out.push(ch);
            }
            i += 1;
        }
        assert!(after_drive, "expected a drive path, got {}", path.display());
        PathBuf::from(out)
    }

    #[cfg(windows)]
    fn verbatim_prefix(path: &Path) -> PathBuf {
        let text = path.to_string_lossy();
        if text.starts_with(r"\\?\") {
            path.to_path_buf()
        } else {
            PathBuf::from(format!(r"\\?\{text}"))
        }
    }

    #[cfg(windows)]
    fn loopback_admin_unc(path: &Path) -> PathBuf {
        let normalized = super::super::fs::normalized_windows_path(path);
        assert!(
            normalized.len() >= 3 && normalized.as_bytes()[1] == b':',
            "expected a drive path, got {normalized}"
        );
        let drive = normalized.chars().next().expect("drive");
        let tail = &normalized[2..];
        PathBuf::from(format!(r"\\localhost\{drive}${tail}"))
    }

    #[cfg(windows)]
    fn read_config_at(root: &Path, repo_path: &Path) -> String {
        let mut config = open_config(&open_root(root), repo_path)
            .expect("open config")
            .expect("config file");
        let mut text = String::new();
        config.read_to_string(&mut text).expect("read config");
        text
    }

    #[cfg(windows)]
    fn write_absolute_internal_config(root: &Path, title: &str) {
        fs::create_dir(root.join(".changeset")).expect("changeset");
        let target = root.join("oakum-config.toml");
        fs::write(
            &target,
            format!("tool-version = \"0.0.0\"\ntitle = \"{title}\"\n"),
        )
        .expect("config");
        symlink(&target, root.join(".changeset/_config.toml")).expect("config symlink");
    }

    #[cfg(windows)]
    #[test]
    fn drive_letter_case_does_not_escape_an_internal_config() {
        let root = fixture("drive-case");
        write_absolute_internal_config(&root, "drive-case-loaded");
        let canonical = canonical_root(&root);
        let flipped = flipped_drive_case(&canonical);
        assert_ne!(
            flipped.to_string_lossy(),
            canonical.to_string_lossy(),
            "need a case difference to exercise ignore-ascii"
        );

        let text = read_config_at(&root, &flipped);
        assert!(text.contains("drive-case-loaded"), "{text}");
    }

    /// NTFS folds path components (`Users` ≡ `users`). The discovery-time
    /// `repo_path` may not match the casing `canonicalize` returns for a
    /// symlink target; containment must still accept the pair (okm-3l8.3).
    #[cfg(windows)]
    #[test]
    fn path_component_case_does_not_escape_an_internal_config() {
        let root = fixture("path-case");
        write_absolute_internal_config(&root, "path-case-loaded");
        let canonical = canonical_root(&root);
        let flipped = flipped_path_body_case(&canonical);
        assert_ne!(
            flipped.to_string_lossy(),
            canonical.to_string_lossy(),
            "need a path-body case difference to exercise NTFS ignore-ascii"
        );

        let text = read_config_at(&root, &flipped);
        assert!(text.contains("path-case-loaded"), "{text}");
    }

    /// Directory junction (mklink /J) is the common Windows stand-in for an
    /// in-repo directory symlink and does not need `SeCreateSymbolicLinkPrivilege`
    /// (okm-3l8.4).
    #[cfg(windows)]
    #[test]
    fn internal_changeset_junction_opens_its_target() {
        let root = fixture("changeset-junction");
        let changeset = root.join("config").join("changeset");
        fs::create_dir_all(&changeset).expect("changeset");
        fs::write(
            changeset.join("_config.toml"),
            "tool-version = \"0.0.0\"\ntitle = \"junction-loaded\"\n",
        )
        .expect("config");
        junction(&changeset, &root.join(".changeset")).expect("changeset junction");

        let text = read_config(&root);
        assert!(text.contains("junction-loaded"), "{text}");

        let resolved = super::super::fs::resolve_capability_path(
            &open_root(&root),
            &canonical_root(&root),
            Path::new(".changeset/_config.toml"),
        )
        .expect("resolve through junction");
        assert_eq!(
            resolved,
            Path::new("config/changeset/_config.toml"),
            "resolve must follow the junction to the real target, got {resolved:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn absolute_internal_file_symlink_opens_its_target() {
        let root = fixture("windows-abs-file-symlink");
        write_absolute_internal_config(&root, "windows-abs-file-loaded");

        let text = read_config(&root);
        assert!(text.contains("windows-abs-file-loaded"), "{text}");

        let resolved = super::super::fs::resolve_capability_path(
            &open_root(&root),
            &canonical_root(&root),
            Path::new(".changeset/_config.toml"),
        )
        .expect("resolve through absolute file symlink");
        assert_eq!(
            resolved,
            Path::new("oakum-config.toml"),
            "resolve must follow the absolute file symlink, got {resolved:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn verbatim_prefix_does_not_escape_an_internal_config() {
        let root = fixture("verbatim");
        write_absolute_internal_config(&root, "verbatim-loaded");

        let text = read_config_at(&root, &verbatim_prefix(root.as_ref()));
        assert!(text.contains("verbatim-loaded"), "{text}");
    }

    #[cfg(windows)]
    #[test]
    fn absolute_internal_config_survives_a_unc_repo_prefix() {
        let root = fixture("unc-absolute-internal");
        fs::create_dir(root.join(".changeset")).expect("changeset");
        let target = root.join("oakum-config.toml");
        fs::write(
            &target,
            "tool-version = \"0.0.0\"\ntitle = \"unc-absolute-loaded\"\n",
        )
        .expect("config");
        symlink(&target, root.join(".changeset/_config.toml")).expect("config symlink");

        let text = read_config_at(&root, &loopback_admin_unc(&canonical_root(&root)));
        assert!(text.contains("unc-absolute-loaded"), "{text}");
    }

    #[cfg(windows)]
    #[test]
    fn external_unc_target_is_rejected() {
        let root = fixture("unc-external");
        let external = fixture("unc-external-target");
        fs::write(
            external.join("_config.toml"),
            "secret = \"unc-must-not-be-read\"\n",
        )
        .expect("external config");
        symlink(loopback_admin_unc(&external), root.join(".changeset")).expect("changeset symlink");

        let error = open_config(
            &open_root(&root),
            &loopback_admin_unc(&canonical_root(&root)),
        )
        .expect_err("external UNC ancestor must fail");
        assert!(
            error.to_string().contains("`.changeset` is a symlink to `")
                && error.to_string().contains("which leaves the repository"),
            "{error}"
        );
        assert!(!error.is_unverified(), "{error}");
    }
}
