//! Which package manager reads a JavaScript workspace, decided from what the
//! repository declares, without running one (ADR-0012).
//! Each rule was measured on npm 11, Yarn 4.5.0 and 1.22.22 through corepack.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::npm::{contained, judged_metadata, read_manifest, Dialect};
use super::DiscoverError;

/// The manager that reads a JavaScript workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsManager {
    Pnpm,
    Bun,
    Npm,
    YarnBerry,
    YarnClassic,
}

impl JsManager {
    /// How [`super::discover_npm`] reads its `workspaces`; `None` for a manager
    /// pnpm discovers.
    #[must_use]
    pub fn dialect(self) -> Option<Dialect> {
        match self {
            Self::Pnpm | Self::Bun => None,
            Self::Npm => Some(Dialect::Npm),
            Self::YarnBerry => Some(Dialect::YarnBerry),
            Self::YarnClassic => Some(Dialect::YarnClassic),
        }
    }
}

/// A lockfile as found on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lockfile {
    Pnpm,
    /// `package-lock.json` or `npm-shrinkwrap.json`.
    Npm,
    /// A `yarn.lock` not yet read: only a decision it settles reads it.
    Yarn,
    /// A `yarn.lock` with a `__metadata` block.
    YarnBerry,
    /// A `yarn.lock` headed `# yarn lockfile v1`.
    YarnClassic,
    /// A `yarn.lock` that is neither.
    YarnUnknown,
    Bun,
}

/// What a repository declares above a JavaScript package.
#[derive(Debug, Default)]
pub(super) struct Facts {
    /// The nearest `packageManager`, as corepack reads it, with the
    /// `package.json` declaring it.
    pub(super) package_manager: Option<(Value, PathBuf)>,
    /// The lockfiles in the nearest directory holding any.
    pub(super) lockfiles: Vec<(Lockfile, String)>,
    pub(super) lock_dir: Option<PathBuf>,
    pub(super) pnpm_workspace: bool,
}

/// `packageManager` first, then the lockfiles (refusing several), then
/// `pnpm-workspace.yaml`, then the one lockfile, then npm. `tell` reads the
/// `yarn.lock`, and is called only when its format decides.
pub(super) fn decide(
    facts: &Facts,
    tell: &mut dyn FnMut() -> Result<Lockfile, DiscoverError>,
) -> Result<JsManager, DiscoverError> {
    match &facts.package_manager {
        Some((Value::String(declared), manifest)) => {
            return declared_manager(declared, manifest, facts, tell)
        }
        Some((other, _)) => {
            return Err(DiscoverError::UnsupportedPackageManager {
                declared: other.to_string(),
            })
        }
        None => {}
    }
    let mut kinds: Vec<Lockfile> = facts.lockfiles.iter().map(|(kind, _)| *kind).collect();
    kinds.dedup();
    if kinds.len() > 1 {
        return Err(DiscoverError::SeveralLockfiles {
            dir: facts.lock_dir.clone().unwrap_or_default(),
            names: facts
                .lockfiles
                .iter()
                .map(|(_, name)| name.clone())
                .collect(),
        });
    }
    if facts.pnpm_workspace {
        return Ok(JsManager::Pnpm);
    }
    match kinds.first() {
        None | Some(Lockfile::Npm) => Ok(JsManager::Npm),
        Some(Lockfile::Pnpm) => Ok(JsManager::Pnpm),
        Some(Lockfile::Bun) => Ok(JsManager::Bun),
        Some(&yarn) => yarn_manager(yarn, facts, tell),
    }
}

fn yarn_manager(
    kind: Lockfile,
    facts: &Facts,
    tell: &mut dyn FnMut() -> Result<Lockfile, DiscoverError>,
) -> Result<JsManager, DiscoverError> {
    let kind = if kind == Lockfile::Yarn {
        tell()?
    } else {
        kind
    };
    match kind {
        Lockfile::YarnBerry => Ok(JsManager::YarnBerry),
        Lockfile::YarnClassic => Ok(JsManager::YarnClassic),
        _ => Err(DiscoverError::UnknownYarn {
            lock: facts.lock_dir.clone().unwrap_or_default().join("yarn.lock"),
        }),
    }
}

/// A `packageManager` string: its name picks the manager, and for Yarn its
/// major version picks Berry (2 and later) or Classic (measured: corepack
/// runs the declared Yarn whatever the lockfile's format).
fn declared_manager(
    declared: &str,
    manifest: &Path,
    facts: &Facts,
    tell: &mut dyn FnMut() -> Result<Lockfile, DiscoverError>,
) -> Result<JsManager, DiscoverError> {
    let (name, version) = declared.split_once('@').unwrap_or((declared, ""));
    match name {
        "pnpm" => Ok(JsManager::Pnpm),
        "npm" => Ok(JsManager::Npm),
        "bun" => Ok(JsManager::Bun),
        "yarn" => match version
            .split('.')
            .next()
            .and_then(|major| major.parse::<u64>().ok())
        {
            // Measured: corepack runs `yarn@0.28.4`, Classic's lineage.
            Some(0 | 1) => Ok(JsManager::YarnClassic),
            Some(_) => Ok(JsManager::YarnBerry),
            None => {
                let yarn = facts.lockfiles.iter().map(|(kind, _)| *kind).find(|kind| {
                    matches!(
                        kind,
                        Lockfile::Yarn
                            | Lockfile::YarnBerry
                            | Lockfile::YarnClassic
                            | Lockfile::YarnUnknown
                    )
                });
                match yarn {
                    Some(yarn) => yarn_manager(yarn, facts, tell),
                    None => Err(DiscoverError::UndecidedYarn {
                        manifest: manifest.to_path_buf(),
                        declared: declared.to_owned(),
                        lock_dir: facts.lock_dir.clone(),
                    }),
                }
            }
        },
        _ => Err(DiscoverError::UnsupportedPackageManager {
            declared: declared.to_owned(),
        }),
    }
}

/// The manager for the JavaScript package at `start`, from what `start` and
/// each directory above it up to `repository_root` declare. `follow` judges
/// a `package.json` or lockfile that is a link before it is read, with
/// paths under the canonical repository root, as [`super::discover_npm`]
/// gives them.
///
/// # Errors
///
/// An unsupported or non-string `packageManager`, lockfiles of several
/// managers in one directory, a `yarn.lock` that names neither Yarn, a link
/// `follow` refuses, or [`DiscoverError::Unread`] where a look could not
/// finish.
pub fn select_package_manager<E: From<DiscoverError>>(
    start: &Path,
    repository_root: &Path,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<JsManager, E> {
    let (start, repository_root) = contained(start, repository_root)?;
    let facts = gather(&start, &repository_root, follow)?;
    let lock = facts.lock_dir.clone().unwrap_or_default().join("yarn.lock");
    Ok(decide(&facts, &mut || yarn_kind(&lock))?)
}

fn gather<E: From<DiscoverError>>(
    start: &Path,
    repository_root: &Path,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<Facts, E> {
    let mut facts = Facts::default();
    for dir in start.ancestors() {
        if facts.package_manager.is_none() && present(&dir.join("package.json"), follow)? {
            if let Some(manifest) = read_manifest(dir)? {
                facts.package_manager = manifest
                    .get("packageManager")
                    .map(|declared| (declared.clone(), dir.join("package.json")));
            }
        }
        if facts.lock_dir.is_none() {
            let found = lockfiles_in(dir, follow)?;
            if !found.is_empty() {
                facts.lockfiles = found;
                facts.lock_dir = Some(dir.to_path_buf());
            }
        }
        facts.pnpm_workspace |= exists(&dir.join("pnpm-workspace.yaml"))?;
        if dir == repository_root {
            break;
        }
    }
    Ok(facts)
}

fn lockfiles_in<E: From<DiscoverError>>(
    dir: &Path,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<Vec<(Lockfile, String)>, E> {
    let mut found = Vec::new();
    for (name, kind) in [
        ("pnpm-lock.yaml", Lockfile::Pnpm),
        ("package-lock.json", Lockfile::Npm),
        ("npm-shrinkwrap.json", Lockfile::Npm),
        ("yarn.lock", Lockfile::Yarn),
        ("bun.lock", Lockfile::Bun),
        ("bun.lockb", Lockfile::Bun),
    ] {
        let path = dir.join(name);
        // Measured: Bun installs past a lockfile that is a directory, and
        // hangs on one that is a FIFO.
        if present_or(&path, follow, kind == Lockfile::Bun)? {
            found.push((kind, name.to_owned()));
        }
    }
    Ok(found)
}

/// Whether `path` is there, judged as discovery judges a manifest: one that
/// links to nothing is not, and one that is no file is refused, as npm, pnpm
/// and Yarn pass over the first and fail on the second (measured).
fn present<E: From<DiscoverError>>(
    path: &Path,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<bool, E> {
    present_or(path, follow, false)
}

/// [`present`], with a directory read as absent when `directory_absent`.
fn present_or<E: From<DiscoverError>>(
    path: &Path,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
    directory_absent: bool,
) -> Result<bool, E> {
    match judged_metadata(path, follow)? {
        Some(meta) if meta.is_file() => Ok(true),
        Some(meta) if directory_absent && meta.is_dir() => Ok(false),
        Some(_) => Err(DiscoverError::InvalidMetadata {
            message: format!("{} is not a regular file", path.display()),
        }
        .into()),
        None => Ok(false),
    }
}

fn yarn_kind(lock: &Path) -> Result<Lockfile, DiscoverError> {
    let text = fs::read_to_string(lock).map_err(|source| DiscoverError::Unread {
        path: lock.to_path_buf(),
        source,
    })?;
    Ok(if text.lines().any(|line| line == "__metadata:") {
        Lockfile::YarnBerry
    } else if text.lines().any(|line| line == "# yarn lockfile v1") {
        Lockfile::YarnClassic
    } else {
        Lockfile::YarnUnknown
    })
}

fn exists(path: &Path) -> Result<bool, DiscoverError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(DiscoverError::Unread {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use serde_json::{json, Value};

    use super::{decide, select_package_manager, Facts, JsManager, Lockfile};
    use crate::discover::DiscoverError;
    use crate::test_fixture::Fixture;

    fn facts(package_manager: Option<Value>, locks: &[(Lockfile, &str)], pnpm: bool) -> Facts {
        Facts {
            package_manager: package_manager
                .map(|declared| (declared, PathBuf::from("/repo/package.json"))),
            lockfiles: locks
                .iter()
                .map(|(kind, name)| (*kind, (*name).to_owned()))
                .collect(),
            lock_dir: (!locks.is_empty()).then(|| PathBuf::from("/repo")),
            pnpm_workspace: pnpm,
        }
    }

    #[test]
    fn each_declaration_picks_its_manager() {
        use JsManager::{Bun, Npm, Pnpm, YarnBerry, YarnClassic};
        use Lockfile as L;
        let pm = |s: &str| Some(json!(s));
        let cases: [(Facts, Result<JsManager, &str>); 21] = [
            (facts(None, &[], false), Ok(Npm)),
            (
                facts(None, &[(L::Npm, "package-lock.json")], false),
                Ok(Npm),
            ),
            (facts(None, &[(L::Pnpm, "pnpm-lock.yaml")], false), Ok(Pnpm)),
            (facts(None, &[], true), Ok(Pnpm)),
            (facts(None, &[(L::Bun, "bun.lock")], false), Ok(Bun)),
            (
                facts(None, &[(L::YarnBerry, "yarn.lock")], false),
                Ok(YarnBerry),
            ),
            (
                facts(None, &[(L::YarnClassic, "yarn.lock")], false),
                Ok(YarnClassic),
            ),
            (
                facts(None, &[(L::Yarn, "yarn.lock")], false),
                Err("neither a Yarn Berry"),
            ),
            (
                facts(
                    None,
                    &[(L::Npm, "package-lock.json"), (L::YarnClassic, "yarn.lock")],
                    false,
                ),
                Err("more than one package manager"),
            ),
            (
                facts(None, &[(L::Bun, "bun.lock"), (L::Bun, "bun.lockb")], false),
                Ok(Bun),
            ),
            (
                facts(pm("yarn@1.22.22"), &[(L::YarnBerry, "yarn.lock")], false),
                Ok(YarnClassic),
            ),
            (
                facts(pm("yarn@4.5.0"), &[(L::YarnClassic, "yarn.lock")], false),
                Ok(YarnBerry),
            ),
            (
                facts(pm("yarn"), &[(L::YarnBerry, "yarn.lock")], false),
                Ok(YarnBerry),
            ),
            (
                facts(pm("yarn"), &[(L::Npm, "package-lock.json")], false),
                Err("/repo/package.json declares `packageManager` as `yarn`, which names no Yarn major version, and the lockfiles in /repo include no `yarn.lock`"),
            ),
            (facts(pm("yarn@0.28.4"), &[], false), Ok(YarnClassic)),
            (
                facts(pm("npm@11.0.0"), &[(L::YarnClassic, "yarn.lock")], false),
                Ok(Npm),
            ),
            (
                facts(pm("pnpm@10.0.0"), &[(L::Npm, "package-lock.json")], false),
                Ok(Pnpm),
            ),
            (facts(pm("bun@1.2.0"), &[], true), Ok(Bun)),
            (
                facts(pm("deno@2.0.0"), &[], false),
                Err("reads only pnpm, npm, Yarn and Bun"),
            ),
            (
                facts(Some(json!(42)), &[(L::Pnpm, "pnpm-lock.yaml")], false),
                Err("`packageManager` is `42`"),
            ),
            (
                facts(pm(""), &[(L::YarnClassic, "yarn.lock")], false),
                Err("`packageManager` is ``"),
            ),
        ];
        for (index, (given, want)) in cases.iter().enumerate() {
            match (decide(given, &mut || Ok(L::YarnUnknown)), want) {
                (Ok(got), Ok(want)) => assert_eq!(got, *want, "case {index}"),
                (Err(err), Err(want)) => {
                    assert!(err.to_string().contains(want), "case {index}: {err}");
                }
                (got, want) => panic!("case {index}: got {got:?}, want {want:?}"),
            }
        }
    }

    /// A `yarn.lock` is read only where its format decides, so a stale one
    /// that cannot be read does not stop a manager decided above it.
    #[test]
    fn a_yarn_lock_is_read_only_when_it_decides() {
        use Lockfile as L;
        let mut unread = || -> Result<Lockfile, DiscoverError> { panic!("yarn.lock read") };
        let npm = facts(Some(json!("npm@11.0.0")), &[(L::Yarn, "yarn.lock")], false);
        assert_eq!(decide(&npm, &mut unread).expect("npm"), JsManager::Npm);
        let several = facts(
            None,
            &[(L::Npm, "package-lock.json"), (L::Yarn, "yarn.lock")],
            false,
        );
        assert!(matches!(
            decide(&several, &mut unread),
            Err(DiscoverError::SeveralLockfiles { .. })
        ));
        let alone = facts(None, &[(L::Yarn, "yarn.lock")], false);
        assert_eq!(
            decide(&alone, &mut || Ok(L::YarnClassic)).expect("classic"),
            JsManager::YarnClassic
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_declaration_is_judged_before_it_is_read() {
        let outer = Fixture::new("select", "linked");
        file(&outer, "away.json", r#"{ "packageManager": "deno@2.0.0" }"#);
        let repo = outer.join("repo");
        fs::create_dir_all(&repo).expect("repo");
        let real = fs::canonicalize(&repo).expect("canonical");
        for name in ["package.json", "yarn.lock"] {
            let link = repo.join(name);
            std::os::unix::fs::symlink("../away.json", &link).expect("link");
            let mut judged = Vec::new();
            let refused = select_package_manager(&repo, &repo, &mut |path: &std::path::Path| {
                judged.push(path.to_path_buf());
                Err(DiscoverError::InvalidMetadata {
                    message: String::from("refused"),
                })
            });
            assert!(
                matches!(&refused, Err(DiscoverError::InvalidMetadata { message }) if message == "refused"),
                "{name}: {refused:?}"
            );
            assert_eq!(judged, [real.join(name)], "{name}");
            fs::remove_file(&link).expect("unlink");
        }
    }

    fn select(start: &std::path::Path, root: &std::path::Path) -> Result<JsManager, DiscoverError> {
        select_package_manager(start, root, &mut |_: &std::path::Path| {
            Ok::<(), DiscoverError>(())
        })
    }

    fn file(dir: &std::path::Path, name: &str, body: &str) {
        fs::create_dir_all(dir).expect("mkdir");
        fs::write(dir.join(name), body).expect("write");
    }

    /// Measured through corepack: the nearest `packageManager` runs, and a
    /// `yarn.lock` is told by its header.
    #[test]
    fn the_nearest_declaration_and_lockfile_decide() {
        let root = Fixture::new("select", "nearest");
        file(
            &root,
            "package.json",
            r#"{ "packageManager": "yarn@4.5.0" }"#,
        );
        file(&root, "yarn.lock", "# yarn lockfile v1\n");
        let own = root.join("packages/own");
        file(
            &own,
            "package.json",
            r#"{ "packageManager": "yarn@1.22.22" }"#,
        );
        let plain = root.join("packages/plain");
        file(&plain, "package.json", "{}");
        let pick = |dir: &std::path::Path| select(dir, &root);
        assert_eq!(pick(&root).expect("root"), JsManager::YarnBerry);
        assert_eq!(pick(&own).expect("own"), JsManager::YarnClassic);
        assert_eq!(pick(&plain).expect("plain"), JsManager::YarnBerry);

        let bare = Fixture::new("select", "lockfiles");
        file(&bare, "package.json", "{}");
        file(&bare, "yarn.lock", "# yarn lockfile v1\n");
        assert_eq!(pick_in(&bare), JsManager::YarnClassic);
        file(&bare, "yarn.lock", "__metadata:\n  version: 8\n");
        assert_eq!(pick_in(&bare), JsManager::YarnBerry);
        file(&bare, "package-lock.json", "{}");
        assert!(matches!(
            select(&bare, &bare),
            Err(DiscoverError::SeveralLockfiles { .. })
        ));
    }

    fn pick_in(dir: &std::path::Path) -> JsManager {
        select(dir, dir).expect("a manager")
    }

    /// A declaration above the repository root is another repository's.
    #[test]
    fn nothing_above_the_repository_root_is_read() {
        let outer = Fixture::new("select", "outer");
        file(
            &outer,
            "package.json",
            r#"{ "packageManager": "yarn@4.5.0" }"#,
        );
        file(&outer, "pnpm-workspace.yaml", "packages: []\n");
        let repo = outer.join("repo");
        file(&repo, "package.json", "{}");
        assert_eq!(pick_in(&repo), JsManager::Npm);
    }

    /// Refused as discovery refuses it, before anything above it is read.
    #[cfg(unix)]
    #[test]
    fn a_start_linked_out_of_the_repository_is_refused() {
        let outer = Fixture::new("select", "linked-start");
        file(
            &outer,
            "package.json",
            r#"{ "packageManager": "yarn@4.5.0" }"#,
        );
        let repo = outer.join("repo");
        file(&repo, "package.json", "{}");
        fs::create_dir_all(outer.join("other/pkg")).expect("other");
        std::os::unix::fs::symlink("../other/pkg", repo.join("member")).expect("link");
        assert!(matches!(
            select(&repo.join("member"), &repo),
            Err(DiscoverError::WorkspaceRootOutsideRepository { .. })
        ));
    }

    /// Measured with npm 11.21.3 and Yarn 4.5.0 and 1.22.22: each installs
    /// past a lockfile that links to nothing as though it were absent.
    #[cfg(unix)]
    #[test]
    fn a_lockfile_linked_to_nothing_is_absent() {
        let root = Fixture::new("select", "dangling-lock");
        file(&root, "package.json", "{}");
        file(&root, "package-lock.json", "{}");
        std::os::unix::fs::symlink("nowhere", root.join("yarn.lock")).expect("link");
        assert_eq!(pick_in(&root), JsManager::Npm);
    }

    /// The error names the `package.json` whose `packageManager` decided and
    /// the lockfiles it looked at, which a nearer member's can hide.
    #[test]
    fn an_undecided_yarn_names_the_declaration_and_the_lockfiles_read() {
        let root = Fixture::new("select", "undecided");
        file(
            &root,
            "package.json",
            r#"{ "packageManager": "yarn@stable" }"#,
        );
        file(&root, "yarn.lock", "# yarn lockfile v1\n");
        let member = root.join("packages/a");
        file(&member, "package.json", "{}");
        file(&member, "package-lock.json", "{}");
        let real = fs::canonicalize(&root).expect("real");
        let err = select(&member, &root).expect_err("undecided");
        assert!(
            matches!(
                &err,
                DiscoverError::UndecidedYarn { manifest, declared, lock_dir }
                    if *manifest == real.join("package.json")
                        && declared == "yarn@stable"
                        && lock_dir.as_deref() == Some(real.join("packages/a").as_path())
            ),
            "{err:?}"
        );
        assert!(
            err.to_string()
                .contains("declares `packageManager` as `yarn@stable`, which"),
            "{err}"
        );
    }

    /// Measured: Bun 1.5.0 installs past a `bun.lock` or `bun.lockb` that is
    /// a directory.
    #[test]
    fn a_bun_lockfile_that_is_a_directory_is_absent() {
        let root = Fixture::new("select", "bun-lock-dir");
        file(&root, "package.json", "{}");
        file(&root, "package-lock.json", "{}");
        fs::create_dir_all(root.join("bun.lock")).expect("dir");
        assert_eq!(pick_in(&root), JsManager::Npm);
        #[cfg(unix)]
        {
            fs::create_dir_all(root.join("real")).expect("dir");
            std::os::unix::fs::symlink("real", root.join("bun.lockb")).expect("link");
            assert_eq!(pick_in(&root), JsManager::Npm);
        }
    }

    /// Measured: npm 11.21.3, pnpm 12.29.0, Yarn 1.22.22 and 4.5.0 each fail
    /// on a lockfile that is a directory.
    #[test]
    fn a_lockfile_that_is_a_directory_is_refused() {
        for name in ["yarn.lock", "package-lock.json", "pnpm-lock.yaml"] {
            let root = Fixture::new("select", &format!("lock-dir-{name}"));
            file(&root, "package.json", "{}");
            fs::create_dir_all(root.join(name)).expect("dir");
            let err = select(&root, &root).expect_err(name);
            assert!(
                matches!(&err, DiscoverError::InvalidMetadata { message } if message.contains("is not a regular file")),
                "{name}: {err}"
            );
        }
    }
}
