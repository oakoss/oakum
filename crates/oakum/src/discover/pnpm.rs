//! pnpm adapter: `pnpm root -w` + `pnpm list -r --depth -1 --json`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use semver::Version;
use serde::Deserialize;

use super::paths::{ensure_contained, normalize_for_containment, repo_relative};
use super::DiscoverError;
use crate::plan::{Ecosystem, PackageId, PassThrough, Workspace};

mod map;

use map::{CatalogTable, PackageManifest};

/// Discover the pnpm workspace (or lone package) visible from `package_dir`.
///
/// Probes with `pnpm root -w`: not-in-a-workspace means a lone package; a path
/// inside `repository_root` is a workspace (subdirectory roots ok); a path
/// outside aborts (stray-ancestor). Then `pnpm list -r --depth -1 --json`.
/// Never `pnpm exec` (that installs).
///
/// Edges come from each member's `package.json`. An `optionalDependencies`
/// entry overrides a same-named `dependencies` entry (npm precedence), so
/// only the effective edge is mapped. `catalog:` / `catalog:<name>`
/// resolve against `pnpm-workspace.yaml` (ADR-0010). A `bin` field maps to
/// [`crate::plan::ResolvesDependenciesAt::Build`] with
/// [`crate::plan::BuildResolution::BinaryTarget`].
///
/// # Errors
///
/// Returns [`DiscoverError`] when pnpm fails, the workspace root escapes the
/// repository, JSON is unusable, a `catalog:` entry cannot be resolved, or
/// [`Workspace::new`] refuses the graph.
pub fn discover_pnpm(
    package_dir: impl AsRef<Path>,
    repository_root: impl AsRef<Path>,
) -> Result<Workspace, DiscoverError> {
    let package_dir = package_dir.as_ref();
    let repository_root = normalize_for_containment(repository_root.as_ref())?;
    let workspace_dir = probe_pnpm_root(package_dir, &repository_root)?;
    let catalogs = match &workspace_dir {
        Some(dir) => load_catalogs_at(dir)?,
        None => CatalogTable::empty(),
    };
    let json = run_pnpm_list(package_dir)?;
    // A lone package keeps its lockfile beside its own manifest.
    let lock_dir = match &workspace_dir {
        Some(dir) => repo_relative(dir, &repository_root)?,
        None => repo_relative(&normalize_for_containment(package_dir)?, &repository_root)?,
    };
    let entries: Vec<ListEntry> = serde_json::from_str(&json)?;
    workspace_from_projects(
        &entries,
        workspace_dir.as_deref(),
        lock_dir,
        &catalogs,
        &repository_root,
    )
}

/// The workspace a project list describes, whoever listed it: `workspace_dir`
/// is the workspace's root, `None` for a lone package, and `lock_dir` where
/// its lockfile sits, repository-relative.
fn workspace_from_projects(
    entries: &[ListEntry],
    workspace_dir: Option<&Path>,
    lock_dir: String,
    catalogs: &CatalogTable,
    repository_root: &Path,
) -> Result<Workspace, DiscoverError> {
    let packages = packages_from_list_entries(entries, repository_root)?;
    let (pass_through, unread) = match workspace_dir {
        Some(dir) => (
            pass_through(entries, repository_root, dir, catalogs, &packages)?,
            unread_manifests(entries, repository_root, dir)?,
        ),
        None => (Vec::new(), Vec::new()),
    };
    Ok(
        workspace_from_packages(packages, catalogs, repository_root)?
            .with_pnpm_lock_dir(lock_dir)
            .with_pnpm_projects(list_projects(entries, repository_root)?)
            .with_pass_through(pass_through)?
            .with_unread_manifests(unread),
    )
}

/// The manifest pnpm reads for each listed project, the root aside, when it is
/// not `package.json`: pnpm tries `package.json`, `package.json5`, then
/// `package.yaml`, passing over one that is not a file, and lists a project read
/// from either of the last two with no name or version.
fn unread_manifests(
    entries: &[ListEntry],
    repository_root: &Path,
    workspace_dir: &Path,
) -> Result<Vec<String>, DiscoverError> {
    let workspace_dir = normalize_for_containment(workspace_dir)?;
    let mut unread = BTreeSet::new();
    for path in entries.iter().filter_map(|entry| entry.path.as_deref()) {
        let dir = normalize_for_containment(Path::new(path))?;
        ensure_contained(&dir, repository_root)?;
        if dir == workspace_dir {
            continue;
        }
        for name in ["package.json", "package.json5", "package.yaml"] {
            let manifest = dir.join(name);
            match fs::metadata(&manifest) {
                Ok(found) if found.is_file() => {
                    if name != "package.json" {
                        unread.insert(repo_relative(&manifest, repository_root)?);
                    }
                    break;
                }
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(DiscoverError::Io {
                        path: manifest,
                        source,
                    })
                }
            }
        }
    }
    Ok(unread.into_iter().collect())
}

/// The workspace's projects with no version, as ADR-0045 keeps them: not the
/// workspace root, not one without a name, and not one whose name a package
/// or another such project also has. A manifest that does not read gives its
/// project no edges.
fn pass_through(
    entries: &[ListEntry],
    repository_root: &Path,
    workspace_dir: &Path,
    catalogs: &CatalogTable,
    packages: &[(String, Version, String, PackageManifest)],
) -> Result<Vec<PassThrough>, DiscoverError> {
    let members: BTreeMap<String, Version> = packages
        .iter()
        .map(|(name, version, _, _)| (name.clone(), version.clone()))
        .collect();
    let workspace_dir = normalize_for_containment(workspace_dir)?;
    let mut found: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for entry in entries {
        let (Some(name), Some(path), None) = (&entry.name, &entry.path, &entry.version) else {
            continue;
        };
        let path = normalize_for_containment(Path::new(path))?;
        if name.trim().is_empty() || path == workspace_dir || members.contains_key(name) {
            continue;
        }
        found.entry(name.clone()).or_default().push(path);
    }
    found.retain(|_, paths| paths.len() == 1);
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let unversioned: BTreeSet<String> = found.keys().cloned().collect();
    let links = |owner: &str, manifest: &PackageManifest| {
        map::runtime_links(owner, manifest, &members, &unversioned, catalogs)
    };
    let npm = |name: &str| PackageId::new(Ecosystem::Npm, name);
    let mut projects = Vec::with_capacity(found.len());
    for (name, paths) in &found {
        let path = &paths[0];
        let takes = read_package_json(path)
            .map_or_else(|_| BTreeSet::new(), |manifest| links(name, &manifest));
        projects.push(PassThrough {
            id: npm(name),
            dir: repo_relative(path, repository_root)?,
            takes: takes.iter().map(|on| npm(on)).collect(),
            taken_by: Vec::new(),
        });
    }
    for (name, _, _, manifest) in packages {
        for on in links(name, manifest) {
            if let Some(project) = projects.iter_mut().find(|project| project.id.name == on) {
                project.taken_by.push(npm(name));
            }
        }
    }
    Ok(projects)
}

/// Every listed project, versioned or not: the list has already applied the
/// workspace globs and their `!` exclusions.
fn list_projects(
    entries: &[ListEntry],
    repository_root: &Path,
) -> Result<Vec<String>, DiscoverError> {
    let mut projects = Vec::new();
    for path in entries.iter().filter_map(|entry| entry.path.as_deref()) {
        let path = normalize_for_containment(Path::new(path))?;
        ensure_contained(&path, repository_root)?;
        projects.push(repo_relative(&path, repository_root)?);
    }
    Ok(projects)
}

/// Build a [`Workspace`] from `pnpm list -r --depth -1 --json` output.
///
/// Reads each entry's `package.json` via `path`. Skips entries without a
/// `version` (typical of private workspace roots). Every member path must be
/// contained in `repository_root`, same rule as the `pnpm root -w` probe.
/// Both roots go through `normalize_for_containment`. Catalogs are loaded by
/// walking up from the first member to `pnpm-workspace.yaml` (prefer
/// [`discover_pnpm`], which loads from the probed workspace root).
///
/// # Errors
///
/// Same class as [`discover_pnpm`], except pnpm is not invoked.
pub fn workspace_from_pnpm_list(
    json: &str,
    repository_root: impl AsRef<Path>,
) -> Result<Workspace, DiscoverError> {
    let repository_root = normalize_for_containment(repository_root.as_ref())?;
    let entries: Vec<ListEntry> = serde_json::from_str(json)?;
    let packages = packages_from_list_entries(&entries, &repository_root)?;
    let catalogs = catalogs_for_members(&packages, &repository_root)?;
    workspace_from_packages(packages, &catalogs, &repository_root)
}

fn packages_from_list_entries(
    entries: &[ListEntry],
    repository_root: &Path,
) -> Result<Vec<(String, Version, String, PackageManifest)>, DiscoverError> {
    let mut by_name = BTreeMap::new();
    let mut packages = Vec::new();

    for entry in entries {
        let Some(path) = entry.path.as_deref() else {
            if entry.version.is_some() {
                let label = entry.name.as_deref().unwrap_or("<unnamed>");
                return Err(DiscoverError::InvalidMetadata {
                    message: format!("pnpm list entry {label} missing path"),
                });
            }
            continue;
        };
        let member_path = normalize_for_containment(Path::new(path))?;
        ensure_contained(&member_path, repository_root)?;

        let Some(version_text) = entry.version.as_deref() else {
            continue;
        };
        // pnpm lists a versioned package whose `name` is `""`, and every plan,
        // message and tag built on it reads as nameless.
        let Some(name) = entry.name.clone().filter(|name| !name.trim().is_empty()) else {
            return Err(DiscoverError::InvalidMetadata {
                message: format!(
                    "{} has version {version_text} but no `name`; name the package, or remove \
                     its `version` if it is not one to release",
                    member_path.join("package.json").display()
                ),
            });
        };
        let version = Version::parse(version_text).map_err(|err| DiscoverError::Version {
            package: name.clone(),
            message: err.to_string(),
        })?;
        let manifest = read_package_json(&member_path)?;
        if by_name.insert(name.clone(), path.to_owned()).is_some() {
            return Err(DiscoverError::InvalidMetadata {
                message: format!("duplicate package name {name} in pnpm list"),
            });
        }
        packages.push((name, version, path.to_owned(), manifest));
    }

    if packages.is_empty() {
        return Err(DiscoverError::InvalidMetadata {
            message: String::from("pnpm list reported no versioned packages"),
        });
    }
    Ok(packages)
}

fn workspace_from_packages(
    packages: Vec<(String, Version, String, PackageManifest)>,
    catalogs: &CatalogTable,
    repository_root: &Path,
) -> Result<Workspace, DiscoverError> {
    let mut workspace = map::workspace(packages, catalogs, |path| {
        repo_relative(
            &normalize_for_containment(Path::new(&path))?,
            repository_root,
        )
    })?;
    if let Some(path) = catalogs.path.as_deref() {
        workspace = workspace.with_catalog_file(repo_relative(
            &normalize_for_containment(path)?,
            repository_root,
        )?);
    }
    Ok(workspace)
}

/// Never `cmd /C pnpm`: that searches the inspected directory for `pnpm.cmd`.
fn pnpm_command() -> Command {
    if let Some(path) = super::child::find_program("pnpm").or_else(|| resolve_mise_install("pnpm"))
    {
        return Command::new(path);
    }
    Command::new("pnpm")
}

/// Runs `command` under the deadline, its failures worded for `tool`.
fn run_pnpm(tool: &'static str, command: &mut Command) -> Result<Output, DiscoverError> {
    let limit = super::child::deadline().map_err(DiscoverError::BadDeadline)?;
    super::child::output_within(command, limit).map_err(|failure| {
        DiscoverError::from_child(tool, failure, |source| DiscoverError::PnpmNotRunnable {
            source,
        })
    })
}

/// pnpm 12 writes `pnpm-lock.yaml` into a lock-free workspace that declares its
/// package manager, on any call, `--version` included. Every call carries this;
/// pnpm 8 rejects it before `--version`, so that call puts it after.
const NO_LOCKFILE: &str = "--config.lockfile=false";

/// pnpm 11 writes a lockfile despite [`NO_LOCKFILE`] when it resolves a declared
/// pnpm. Not on the version probe, which would then pin the running pnpm over the declared one.
const PM_ON_FAIL: (&str, &str) = ("pnpm_config_pm_on_fail", "ignore");

/// mise's install dir stays on `GITHUB_PATH`; `mise run` under Git Bash may drop
/// it from the child PATH. The zip is `pnpm.exe` at that root — measured.
fn resolve_mise_install(name: &str) -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    resolve_in_mise_installs(&PathBuf::from(local).join("mise").join("installs"), name)
}

fn resolve_in_mise_installs(installs: &Path, name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(installs.join(name))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    for dir in dirs.into_iter().rev() {
        let exe = dir.join(format!("{name}.exe"));
        if exe.is_file() {
            return Some(exe);
        }
        let bare = dir.join(name);
        if bare.is_file() {
            return Some(bare);
        }
    }
    None
}

/// `Some(workspace_dir)` for a contained workspace; `None` for a lone package.
fn probe_pnpm_root(
    package_dir: &Path,
    repository_root: &Path,
) -> Result<Option<PathBuf>, DiscoverError> {
    let output = run_pnpm(
        "pnpm root -w",
        pnpm_command()
            .args([NO_LOCKFILE, "root", "-w"])
            .env(PM_ON_FAIL.0, PM_ON_FAIL.1)
            .current_dir(package_dir),
    )?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = super::child::said(&output.stderr);

    if output.status.success() {
        // `pnpm root -w` prints the workspace `node_modules` directory, which
        // may not exist yet. Strip that leaf and normalize the workspace dir.
        // Join relative output to `package_dir`; `absolute` would use process cwd.
        let printed = Path::new(&stdout);
        let printed: PathBuf = if printed.is_absolute() {
            printed.to_path_buf()
        } else {
            package_dir.join(printed)
        };
        let workspace_dir = if printed
            .file_name()
            .is_some_and(|name| name == "node_modules")
        {
            printed.parent().unwrap_or(printed.as_path())
        } else {
            printed.as_path()
        };
        let root = normalize_for_containment(workspace_dir)?;
        ensure_contained(&root, repository_root)?;
        return Ok(Some(root));
    }

    if is_not_in_workspace(&stderr) {
        return Ok(None);
    }

    Err(DiscoverError::PnpmRoot {
        status: output.status.code(),
        message: super::child::complaint(&output),
    })
}

fn is_not_in_workspace(stderr: &str) -> bool {
    stderr.contains("may only be used inside a workspace")
}

fn run_pnpm_list(package_dir: &Path) -> Result<String, DiscoverError> {
    let output = run_pnpm(
        "pnpm list",
        pnpm_command()
            .args([NO_LOCKFILE, "list", "-r", "--depth", "-1", "--json"])
            .env(PM_ON_FAIL.0, PM_ON_FAIL.1)
            .current_dir(package_dir),
    )?;

    if !output.status.success() {
        return Err(DiscoverError::PnpmList {
            status: output.status.code(),
            message: super::child::complaint(&output),
        });
    }

    String::from_utf8(output.stdout).map_err(|err| DiscoverError::InvalidMetadata {
        message: format!("stdout was not utf-8: {err}"),
    })
}

/// `pnpm --version` from the binary discovery itself runs, in the repository
/// root so a per-directory version manager resolves the same pnpm, and
/// parsed as semver so the value is safe to print unquoted into YAML.
///
/// # Errors
///
/// pnpm cannot be spawned, exits non-zero, or prints something that is not
/// a version.
pub fn pnpm_version(repo: &Path) -> Result<String, DiscoverError> {
    let output = run_pnpm(
        "pnpm --version",
        pnpm_command()
            .args(["--version", NO_LOCKFILE])
            .current_dir(repo),
    )?;
    let stderr = super::child::said(&output.stderr);
    let detail = if stderr.is_empty() {
        String::new()
    } else {
        format!(" (stderr: {stderr})")
    };
    if !output.status.success() {
        return Err(DiscoverError::PnpmVersion {
            message: format!("exited with {}{detail}", output.status),
        });
    }
    parse_pnpm_version(&output.stdout).map_err(|err| match err {
        DiscoverError::PnpmVersion { message } => DiscoverError::PnpmVersion {
            message: format!("{message}{detail}"),
        },
        other => other,
    })
}

fn parse_pnpm_version(stdout: &[u8]) -> Result<String, DiscoverError> {
    let text = std::str::from_utf8(stdout).map_err(|err| DiscoverError::PnpmVersion {
        message: format!("printed bytes that are not utf-8: {err}"),
    })?;
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let Some(candidate) = lines.last() else {
        return Err(DiscoverError::PnpmVersion {
            message: String::from("printed nothing"),
        });
    };
    Version::parse(candidate)
        .map(|version| version.to_string())
        .map_err(|_| DiscoverError::PnpmVersion {
            message: if lines.len() > 1 {
                format!(
                    "printed `{candidate}` as the last of {} lines, not a version",
                    lines.len()
                )
            } else {
                format!("printed `{candidate}`, not a version")
            },
        })
}

fn read_package_json(package_dir: &Path) -> Result<PackageManifest, DiscoverError> {
    let path = package_dir.join("package.json");
    let text = fs::read_to_string(&path).map_err(|source| DiscoverError::Io {
        path: path.clone(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|err| DiscoverError::InvalidMetadata {
        message: format!("{}: {err}", path.display()),
    })
}

fn catalogs_for_members(
    packages: &[(String, Version, String, PackageManifest)],
    repository_root: &Path,
) -> Result<CatalogTable, DiscoverError> {
    // Prefer repository-root yaml (fixtures / list-only path) before walking up
    // from a member.
    let root_yaml = repository_root.join("pnpm-workspace.yaml");
    match fs::metadata(&root_yaml) {
        Ok(meta) if meta.is_file() => return load_pnpm_catalogs(&root_yaml),
        Ok(_) => {
            return Err(DiscoverError::InvalidMetadata {
                message: format!("{} exists but is not a regular file", root_yaml.display()),
            });
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(DiscoverError::Io {
                path: root_yaml,
                source,
            });
        }
    }

    let Some((_, _, path, _)) = packages.first() else {
        return Ok(CatalogTable::empty());
    };
    let member = normalize_for_containment(Path::new(path))?;
    match find_pnpm_workspace_yaml(&member, repository_root)? {
        Some(yaml) => load_pnpm_catalogs(&yaml),
        None => Ok(CatalogTable::expected(root_yaml)),
    }
}

fn load_catalogs_at(workspace_dir: &Path) -> Result<CatalogTable, DiscoverError> {
    let yaml = workspace_dir.join("pnpm-workspace.yaml");
    match fs::metadata(&yaml) {
        Ok(meta) if meta.is_file() => load_pnpm_catalogs(&yaml),
        Ok(_) => Err(DiscoverError::InvalidMetadata {
            message: format!("{} exists but is not a regular file", yaml.display()),
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(CatalogTable::expected(yaml)),
        Err(source) => Err(DiscoverError::Io { path: yaml, source }),
    }
}

fn find_pnpm_workspace_yaml(
    start: &Path,
    repository_root: &Path,
) -> Result<Option<PathBuf>, DiscoverError> {
    let mut current = start;
    loop {
        let candidate = current.join("pnpm-workspace.yaml");
        match fs::metadata(&candidate) {
            Ok(meta) if meta.is_file() => return Ok(Some(candidate)),
            Ok(_) => {
                return Err(DiscoverError::InvalidMetadata {
                    message: format!("{} exists but is not a regular file", candidate.display()),
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(DiscoverError::Io {
                    path: candidate,
                    source,
                });
            }
        }
        if current == repository_root {
            return Ok(None);
        }
        let Some(parent) = current.parent() else {
            return Ok(None);
        };
        if !parent.starts_with(repository_root) && parent != repository_root {
            return Ok(None);
        }
        current = parent;
    }
}

fn load_pnpm_catalogs(path: &Path) -> Result<CatalogTable, DiscoverError> {
    let text = fs::read_to_string(path).map_err(|source| DiscoverError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    CatalogTable::parse(path.to_path_buf(), &text)
}

#[derive(Debug, Deserialize)]
struct ListEntry {
    name: Option<String>,
    version: Option<String>,
    path: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::map::{
        npm_ships_library, parse_npm_declared_range, resolve_catalog_dependency,
        resolve_dependency_name,
    };
    use super::*;
    use std::ffi::OsStr;
    use std::path::PathBuf;

    use crate::plan::{
        Bounds, BuildResolution, DeclaredRange, DependencyKind, Ecosystem, NpmKind, Package,
        PackageId, PackageManager, ResolvesDependenciesAt, Tracking, UnlinkedDependency,
    };
    use crate::test_fixture::Fixture;

    fn fixture_dir(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/pnpm-discover")
            .join(name)
    }

    /// `Path::display` is not JSON-safe: Windows `D:\a\...` is an invalid `\a`
    /// escape. Returns the quoted JSON string (including quotes).
    fn json_path(path: &Path) -> String {
        serde_json::to_string(&path.to_string_lossy().as_ref()).expect("path is valid JSON")
    }

    #[test]
    fn json_path_escapes_windows_separators() {
        let encoded = json_path(Path::new(r"D:\a\oakum"));
        assert_eq!(encoded, r#""D:\\a\\oakum""#);
        assert_eq!(
            serde_json::from_str::<String>(&encoded).expect("round-trip"),
            r"D:\a\oakum"
        );
    }

    #[test]
    fn escaped_windows_member_path_is_not_an_invalid_escape() {
        let repo = scratch("win-json-escaped");
        let json = r#"[{"name":"pkg","version":"1.0.0","path":"D:\\a\\oakum"}]"#;
        let err = workspace_from_pnpm_list(json, &repo).expect_err("missing member");
        assert!(!err.to_string().contains("invalid escape"), "{err}");
    }

    #[test]
    fn unescaped_windows_member_path_is_invalid_json() {
        let repo = scratch("win-json-display");
        let json = r#"[{"name":"pkg","version":"1.0.0","path":"D:\a\oakum"}]"#;
        let err = workspace_from_pnpm_list(json, &repo).expect_err("json");
        assert!(matches!(err, DiscoverError::Json(_)), "{err}");
    }

    #[test]
    fn pnpm_command_does_not_use_cmd() {
        let cmd = pnpm_command();
        assert_ne!(cmd.get_program(), OsStr::new("cmd"));
        assert!(cmd.get_args().all(|arg| arg != OsStr::new("/C")));
    }

    #[test]
    fn resolve_in_mise_installs_prefers_exe() {
        let root = scratch("mise-installs");
        let version = root.join("pnpm").join("11.25.0");
        fs::create_dir_all(&version).expect("mkdir");
        fs::write(version.join("pnpm"), []).expect("bare");
        fs::write(version.join("pnpm.exe"), []).expect("exe");
        let found = resolve_in_mise_installs(&root, "pnpm").expect("hit");
        assert_eq!(found, version.join("pnpm.exe"));
    }

    /// `fixture`'s versioned members under `packages/`, mapped as `pnpm list`
    /// would report them, without running pnpm.
    fn mapped(fixture: &Path) -> Result<Workspace, DiscoverError> {
        let mut members = Vec::new();
        let mut dirs: Vec<_> = fs::read_dir(fixture.join("packages"))
            .expect("packages")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        dirs.sort();
        for dir in dirs {
            let dir = format!("packages/{}", dir.to_string_lossy());
            let text = fs::read_to_string(fixture.join(&dir).join("package.json")).expect("read");
            let value: serde_json::Value = serde_json::from_str(&text).expect("json");
            let Some(version) = value["version"].as_str() else {
                continue;
            };
            let name = value["name"].as_str().expect("name").to_owned();
            let manifest: PackageManifest = serde_json::from_str(&text).expect("manifest");
            members.push((
                name,
                Version::parse(version).expect("version"),
                dir,
                manifest,
            ));
        }
        let yaml = fixture.join("pnpm-workspace.yaml");
        let text = fs::read_to_string(&yaml).expect("yaml");
        let catalogs = CatalogTable::parse(yaml, &text)?;
        map::workspace(members, &catalogs, Ok)
    }

    /// A member's directory error is returned, never an empty directory, in
    /// member order: after an earlier member's mapping, before its own.
    #[test]
    fn a_member_directory_error_is_returned_in_member_order() {
        let member = |name: &str, deps: &str| {
            let manifest: PackageManifest =
                serde_json::from_str(&format!(r#"{{"dependencies":{{{deps}}}}}"#))
                    .expect("manifest");
            (
                name.to_owned(),
                Version::new(1, 0, 0),
                name.to_owned(),
                manifest,
            )
        };
        let outside = |at: String| {
            if at == "b" {
                Err(DiscoverError::InvalidMetadata {
                    message: String::from("b is outside the repository"),
                })
            } else {
                Ok(at)
            }
        };
        let err = map::workspace(
            vec![member("a", ""), member("b", "")],
            &CatalogTable::empty(),
            outside,
        )
        .expect_err("b's directory");
        assert!(
            err.to_string().contains("b is outside the repository"),
            "{err}"
        );

        let err = map::workspace(
            vec![member("a", r#""b":"npm:""#), member("b", "")],
            &CatalogTable::empty(),
            outside,
        )
        .expect_err("a maps first");
        assert!(matches!(err, DiscoverError::Range { .. }), "{err}");

        let err = map::workspace(
            vec![member("a", ""), member("b", r#""a":"npm:""#)],
            &CatalogTable::empty(),
            outside,
        )
        .expect_err("b's directory before b's mapping");
        assert!(
            err.to_string().contains("b is outside the repository"),
            "{err}"
        );
    }

    fn parse_range(dependency: &str, text: &str) -> Result<DeclaredRange, DiscoverError> {
        parse_npm_declared_range("app", dependency, text)
    }

    fn parse_range_with_catalogs(
        dependency: &str,
        text: &str,
        catalogs: &CatalogTable,
    ) -> Result<DeclaredRange, DiscoverError> {
        resolve_catalog_dependency("app", dependency, text, catalogs).map(|(_, range)| range)
    }

    #[test]
    fn private_package_is_not_publishable() {
        let root = fixture_dir("workspace");
        let workspace = mapped(&root).expect("discover");
        let config = workspace
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/config"))
            .expect("config");
        let core = workspace
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/core"))
            .expect("core");
        assert!(!config.publishable());
        assert!(core.publishable());
    }

    #[test]
    fn a_main_or_exports_entry_ships_a_library() {
        let read = |json: &str| -> bool {
            npm_ships_library(&serde_json::from_str::<PackageManifest>(json).expect("manifest"))
        };
        assert!(read(r#"{"main":"index.js"}"#));
        assert!(read(r#"{"exports":{".":"./index.js"}}"#));
        assert!(!read(r#"{"bin":"cli.js"}"#));
    }

    #[test]
    fn lone_package_with_bin_is_build_resolution() {
        let root = fixture_dir("lone");
        let workspace = discover_pnpm(&root, &root).expect("discover");
        assert_eq!(workspace.packages().count(), 1);
        let pkg = workspace
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/lone"))
            .expect("lone");
        assert_eq!(
            pkg.resolves_dependencies_at(),
            ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget)
        );
        assert!(!pkg.publishable());
        assert_eq!(pkg.dependencies(), []);
        assert_eq!(pkg.manifest_dir(), "");
        assert_eq!(workspace.catalog_file(), None);
        assert_eq!(
            workspace.lock(PackageManager::Pnpm).map(|lock| lock.dir()),
            Some("")
        );
    }

    /// A lone package below the repository root keeps its lockfile beside it.
    #[test]
    fn a_nested_lone_package_names_its_own_lock_dir() {
        let root = fixture_dir("lone");
        let repository = root.parent().expect("fixtures dir");
        let workspace = discover_pnpm(&root, repository).expect("discover");
        assert_eq!(
            workspace.lock(PackageManager::Pnpm).map(|lock| lock.dir()),
            Some("lone")
        );
    }

    #[test]
    fn workspace_star_edge_is_tracking_exact() {
        let root = fixture_dir("workspace");
        let workspace = discover_pnpm(&root, &root).expect("discover");
        assert_eq!(workspace.packages().count(), 3);
        assert_eq!(workspace.catalog_file(), Some("pnpm-workspace.yaml"));
        assert_eq!(
            workspace
                .get(&PackageId::new(Ecosystem::Npm, "@oakum/app"))
                .expect("app")
                .manifest_dir(),
            "packages/app"
        );
        assert_eq!(
            workspace
                .get(&PackageId::new(Ecosystem::Npm, "@oakum/core"))
                .expect("core")
                .manifest_dir(),
            "packages/core"
        );
        assert_eq!(
            workspace
                .get(&PackageId::new(Ecosystem::Npm, "@oakum/config"))
                .expect("config")
                .manifest_dir(),
            "packages/config"
        );
        let core = workspace
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/core"))
            .expect("core");
        assert_eq!(
            core.resolves_dependencies_at(),
            ResolvesDependenciesAt::Install
        );
        let app = workspace
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/app"))
            .expect("app");
        assert_eq!(
            app.resolves_dependencies_at(),
            ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget)
        );
        let edge = app
            .dependencies()
            .iter()
            .find(|d| d.on == "@oakum/core" && d.declared_as == "@oakum/core")
            .expect("edge");
        assert_eq!(edge.kind, DependencyKind::Npm(NpmKind::Normal));
        assert_eq!(
            edge.range,
            DeclaredRange::WorkspaceTracking(Tracking::Exact)
        );
    }

    #[test]
    fn aliased_workspace_dependency_keeps_declared_as() {
        let root = fixture_dir("workspace");
        let app = mapped(&root)
            .expect("discover")
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/app"))
            .expect("app")
            .clone();
        let edge = app
            .dependencies()
            .iter()
            .find(|d| d.declared_as == "core-alias")
            .expect("alias edge");
        assert_eq!(edge.on, "@oakum/core");
        assert_eq!(
            edge.range,
            DeclaredRange::WorkspaceTracking(Tracking::Exact)
        );
    }

    #[test]
    fn development_edge_resolves_default_catalog() {
        let root = fixture_dir("workspace");
        let app = mapped(&root)
            .expect("discover")
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/app"))
            .expect("app")
            .clone();
        let edge = app
            .dependencies()
            .iter()
            .find(|d| {
                d.on == "@oakum/config" && d.kind == DependencyKind::Npm(NpmKind::Development)
            })
            .expect("dev edge");
        assert_eq!(
            edge.range,
            DeclaredRange::Catalog {
                name: None,
                bounds: Bounds::from_npm_text("^1.0.0").expect("bounds"),
            }
        );
    }

    #[test]
    fn peer_and_optional_edges_keep_kind() {
        let root = fixture_dir("workspace");
        let app = mapped(&root)
            .expect("discover")
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/app"))
            .expect("app")
            .clone();
        let peer = app
            .dependencies()
            .iter()
            .find(|d| d.on == "@oakum/config" && d.kind == DependencyKind::Npm(NpmKind::Peer))
            .expect("peer edge");
        assert_eq!(
            peer.range,
            DeclaredRange::WorkspaceTracking(Tracking::Exact)
        );
        let optional = app
            .dependencies()
            .iter()
            .find(|d| d.on == "@oakum/config" && d.kind == DependencyKind::Npm(NpmKind::Optional))
            .expect("optional edge");
        assert_eq!(
            optional.range,
            DeclaredRange::Catalog {
                name: Some(String::from("pinned")),
                bounds: Bounds::from_npm_text("1.0.0").expect("bounds"),
            }
        );
    }

    #[test]
    fn optional_override_shadows_same_named_dependency() {
        let root = fixture_dir("optional-override");
        let app = mapped(&root)
            .expect("discover")
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/app"))
            .expect("app")
            .clone();
        let lib_edges: Vec<_> = app
            .dependencies()
            .iter()
            .filter(|d| d.declared_as == "@oakum/lib")
            .collect();
        assert_eq!(
            lib_edges.len(),
            1,
            "one effective edge for the shadowed key, got {lib_edges:?}"
        );
        assert_eq!(lib_edges[0].kind, DependencyKind::Npm(NpmKind::Optional));
        assert_eq!(
            lib_edges[0].range,
            DeclaredRange::Plain(Bounds::from_npm_text(">=0.1.0").expect("bounds")),
            "cascade input must be the effective optional range, not the shadowed exact one"
        );
    }

    #[test]
    fn optional_override_applies_when_the_optional_side_is_catalog_resolved() {
        let root = fixture_dir("optional-override");
        let app = mapped(&root)
            .expect("discover")
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/app"))
            .expect("app")
            .clone();
        let edges: Vec<_> = app
            .dependencies()
            .iter()
            .filter(|d| d.declared_as == "@oakum/other")
            .collect();
        assert_eq!(
            edges.len(),
            1,
            "the catalog-resolved optional entry must shadow the workspace \
             dependency, got {edges:?}"
        );
        assert_eq!(edges[0].kind, DependencyKind::Npm(NpmKind::Optional));
        assert_eq!(
            edges[0].range,
            DeclaredRange::Catalog {
                name: None,
                bounds: Bounds::from_npm_text("^0.1.0").expect("bounds"),
            }
        );
    }

    #[test]
    fn optional_override_by_a_non_member_drops_the_edge_entirely() {
        let root = fixture_dir("optional-override");
        let app = mapped(&root)
            .expect("discover")
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/app"))
            .expect("app")
            .clone();
        let edges: Vec<_> = app
            .dependencies()
            .iter()
            .filter(|d| d.declared_as == "ext-dep")
            .collect();
        assert!(
            edges.is_empty(),
            "a member edge shadowed by a non-member optional alias must \
             vanish, not fall back to the shadowed member edge: {edges:?}"
        );
    }

    #[test]
    fn optional_override_alias_targets_only_the_effective_package() {
        let root = fixture_dir("optional-override");
        let app = mapped(&root)
            .expect("discover")
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/app"))
            .expect("app")
            .clone();
        let alias_edges: Vec<_> = app
            .dependencies()
            .iter()
            .filter(|d| d.declared_as == "alias-dep")
            .collect();
        assert_eq!(
            alias_edges.len(),
            1,
            "one effective edge for the shadowed alias, got {alias_edges:?}"
        );
        assert_eq!(
            alias_edges[0].on, "@oakum/other",
            "the shadowed alias must not create an edge to @oakum/lib"
        );
        assert_eq!(alias_edges[0].kind, DependencyKind::Npm(NpmKind::Optional));
    }

    #[test]
    fn workspace_tilde_is_tracking_tilde() {
        let range = parse_range("core", "workspace:~").expect("parse");
        assert_eq!(range, DeclaredRange::WorkspaceTracking(Tracking::Tilde));
    }

    #[test]
    fn empty_workspace_protocol_is_tracking_exact() {
        let range = parse_range("core", "workspace:").expect("parse");
        assert_eq!(range, DeclaredRange::WorkspaceTracking(Tracking::Exact));
    }

    #[test]
    fn versioned_workspace_protocol_is_workspace_bounds() {
        let range = parse_range("core", "workspace:^1.2.3").expect("parse");
        assert_eq!(
            range,
            DeclaredRange::Workspace(Bounds::from_npm_text("^1.2.3").expect("bounds"))
        );
    }

    #[test]
    fn aliased_versioned_workspace_protocol_splits_name() {
        assert_eq!(
            resolve_dependency_name("core-alias", "workspace:@oakum/core@^1.0.0"),
            Some("@oakum/core")
        );
        let range = parse_range("core-alias", "workspace:@oakum/core@^1.0.0").expect("parse");
        assert_eq!(
            range,
            DeclaredRange::Workspace(Bounds::from_npm_text("^1.0.0").expect("bounds"))
        );
    }

    #[test]
    fn numeric_workspace_package_alias_splits_name() {
        assert_eq!(resolve_dependency_name("alias", "workspace:1@*"), Some("1"));
        let range = parse_range("alias", "workspace:1@*").expect("parse");
        assert_eq!(range, DeclaredRange::WorkspaceTracking(Tracking::Exact));
    }

    #[test]
    fn versionless_list_entry_outside_repository_is_rejected() {
        let repo = scratch("list-versionless-outside");
        let outside = scratch("list-versionless-outside-root");
        let inside = repo.join("pkg");
        fs::create_dir_all(&inside).expect("mkdir");
        fs::write(
            inside.join("package.json"),
            r#"{"name":"@oakum/inside","version":"1.0.0"}"#,
        )
        .expect("pkg");
        let json = format!(
            r#"[
              {{"name":"stray-root","path":{},"private":true}},
              {{"name":"@oakum/inside","version":"1.0.0","path":{}}}
            ]"#,
            json_path(&outside),
            json_path(&inside)
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("versionless outside");
        assert!(
            matches!(err, DiscoverError::WorkspaceRootOutsideRepository { .. }),
            "{err}"
        );
    }

    #[test]
    fn only_a_named_unversioned_project_passes_through() {
        let repo = scratch("pass-through");
        let project = |dir: &str, manifest: &str| {
            let path = repo.join(dir);
            fs::create_dir_all(&path).expect("mkdir");
            fs::write(path.join("package.json"), manifest).expect("manifest");
            path
        };
        let root = project("", r#"{"name":"root","private":true}"#);
        let app = project(
            "app",
            r#"{"name":"app","version":"1.0.0","bin":"cli.js","dependencies":{"glue":"workspace:*"}}"#,
        );
        let glue = project(
            "glue",
            r#"{"name":"glue","private":true,"dependencies":{"lib":"workspace:*","left-pad":"^1.0.0","other":"^9.0.0"},"devDependencies":{"app":"workspace:*"}}"#,
        );
        let lib = project(
            "lib",
            r#"{"name":"lib","version":"1.0.0","devDependencies":{"glue":"workspace:*"}}"#,
        );
        let nameless = project("nameless", r#"{"private":true}"#);
        let shadow = project("shadow", r#"{"name":"app","private":true}"#);
        let other = project(
            "other",
            r#"{"name":"other","version":"1.0.0","dependencies":{"glue":"link:../elsewhere"},"peerDependencies":{"glue":"^1.0.0"}}"#,
        );
        let dup_a = project("dup-a", r#"{"name":"dup","private":true}"#);
        let dup_b = project("dup-b", r#"{"name":"dup","private":true}"#);
        let json = format!(
            r#"[
              {{"name":"root","path":{},"private":true}},
              {{"name":"app","version":"1.0.0","path":{}}},
              {{"name":"glue","path":{},"private":true}},
              {{"name":"lib","version":"1.0.0","path":{}}},
              {{"path":{},"private":true}},
              {{"name":"app","path":{},"private":true}},
              {{"name":"other","version":"1.0.0","path":{}}},
              {{"name":"dup","path":{},"private":true}},
              {{"name":"dup","path":{},"private":true}}
            ]"#,
            json_path(&root),
            json_path(&app),
            json_path(&glue),
            json_path(&lib),
            json_path(&nameless),
            json_path(&shadow),
            json_path(&other),
            json_path(&dup_a),
            json_path(&dup_b),
        );
        let repo = normalize_for_containment(&repo).expect("normalize");
        let entries: Vec<ListEntry> = serde_json::from_str(&json).expect("json");
        let packages = packages_from_list_entries(&entries, &repo).expect("packages");
        let found = pass_through(&entries, &repo, &repo, &CatalogTable::empty(), &packages)
            .expect("pass-through");
        let npm = |name: &str| PackageId::new(Ecosystem::Npm, name);
        assert_eq!(
            found,
            vec![PassThrough {
                id: npm("glue"),
                dir: String::from("glue"),
                takes: vec![npm("lib")],
                taken_by: vec![npm("app")],
            }]
        );
    }

    /// `pnpm list` entries for `projects`, each `(dir, manifest, listed)`
    /// written under `repo`; `listed` is the entry's JSON without `path`.
    fn listed(repo: &Path, projects: &[(&str, &str, &str)]) -> (PathBuf, Vec<ListEntry>) {
        let mut rows = Vec::new();
        for (dir, manifest, entry) in projects {
            let path = repo.join(dir);
            fs::create_dir_all(&path).expect("mkdir");
            fs::write(path.join("package.json"), manifest).expect("manifest");
            rows.push(format!("{{{entry},\"path\":{}}}", json_path(&path)));
        }
        let repo = normalize_for_containment(repo).expect("normalize");
        let entries = serde_json::from_str(&format!("[{}]", rows.join(","))).expect("json");
        (repo, entries)
    }

    #[test]
    fn a_project_with_no_package_json_names_the_manifest_pnpm_reads() {
        let repo = scratch("unread-manifests");
        let mut rows = Vec::new();
        for (dir, files) in [
            ("", &["package.yaml"][..]),
            (
                "json",
                &["package.json", "package.json5", "package.yaml"][..],
            ),
            ("json5", &["package.json5", "package.yaml"][..]),
            ("yaml", &["package.yaml"][..]),
            ("dir", &["package.json/", "package.yaml"][..]),
        ] {
            let path = repo.join(dir);
            fs::create_dir_all(&path).expect("mkdir");
            for file in files {
                match file.strip_suffix('/') {
                    Some(dir) => fs::create_dir(path.join(dir)).expect("manifest dir"),
                    None => fs::write(path.join(file), "{}").expect("manifest"),
                }
            }
            rows.push(format!("{{\"path\":{}}}", json_path(&path)));
        }
        let repo = normalize_for_containment(&repo).expect("normalize");
        let entries: Vec<ListEntry> =
            serde_json::from_str(&format!("[{}]", rows.join(","))).expect("json");
        assert_eq!(
            unread_manifests(&entries, &repo, &repo).expect("read"),
            vec![
                "dir/package.yaml",
                "json5/package.json5",
                "yaml/package.yaml"
            ]
        );
    }

    /// A probe that fails for another reason than absence is no answer.
    #[cfg(unix)]
    #[test]
    fn a_manifest_that_cannot_be_probed_is_an_error() {
        let repo = scratch("unread-manifests-probe-fails");
        let file = repo.join("not-a-dir");
        fs::write(&file, "").expect("file");
        let repo = normalize_for_containment(&repo).expect("normalize");
        let entries: Vec<ListEntry> =
            serde_json::from_str(&format!("[{{\"path\":{}}}]", json_path(&file))).expect("json");
        let err = unread_manifests(&entries, &repo, &repo).expect_err("ENOTDIR");
        assert!(
            matches!(&err, DiscoverError::Io { path, .. } if path.ends_with("package.json")),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_manifest_link_to_nothing_is_passed_over_as_pnpm_does() {
        let repo = scratch("unread-manifests-dangling");
        let path = repo.join("glue");
        fs::create_dir_all(&path).expect("mkdir");
        std::os::unix::fs::symlink("missing.json", path.join("package.json")).expect("link");
        std::os::unix::fs::symlink("missing.json5", path.join("package.json5")).expect("link");
        fs::write(path.join("package.yaml"), "name: glue\n").expect("manifest");
        let repo = normalize_for_containment(&repo).expect("normalize");
        let entries: Vec<ListEntry> =
            serde_json::from_str(&format!("[{{\"path\":{}}}]", json_path(&path))).expect("json");
        assert_eq!(
            unread_manifests(&entries, &repo, &repo).expect("read"),
            vec!["glue/package.yaml"]
        );
    }

    /// A bad entry in a project with no version is no edge, and reading on
    /// past it keeps the good `workspace:` edge after it: each bad key sorts
    /// before `lib`, so a walk that stops at the first one loses `lib`.
    #[test]
    fn a_pass_through_s_bad_entry_is_no_edge_and_the_rest_still_link() {
        for (label, bad) in [
            ("alias", r#""a-alias":"npm:""#),
            ("catalog", r#""a-catalog":"catalog:""#),
        ] {
            let repo = scratch(&format!("pass-through-bad-{label}"));
            let glue = format!(
                r#"{{"name":"glue","private":true,"dependencies":{{{bad},"lib":"workspace:*"}}}}"#
            );
            let (repo, entries) = listed(
                &repo,
                &[
                    (
                        "",
                        r#"{"name":"root","private":true}"#,
                        r#""name":"root","private":true"#,
                    ),
                    (
                        "app",
                        r#"{"name":"app","version":"1.0.0","dependencies":{"glue":"workspace:*"}}"#,
                        r#""name":"app","version":"1.0.0""#,
                    ),
                    ("glue", &glue, r#""name":"glue","private":true"#),
                    (
                        "lib",
                        r#"{"name":"lib","version":"1.0.0"}"#,
                        r#""name":"lib","version":"1.0.0""#,
                    ),
                ],
            );
            let packages = packages_from_list_entries(&entries, &repo).expect("packages");
            let found = pass_through(&entries, &repo, &repo, &CatalogTable::empty(), &packages)
                .expect("pass-through");
            let npm = |name: &str| PackageId::new(Ecosystem::Npm, name);
            assert_eq!(found.len(), 1, "{label}: {found:?}");
            assert_eq!(found[0].takes, vec![npm("lib")], "{label}");
        }
    }

    /// Every versioned project that takes a pass-through at runtime is named,
    /// a peer as much as a dependency.
    #[test]
    fn every_versioned_dependent_takes_the_pass_through() {
        let repo = scratch("pass-through-taken-by");
        let (repo, entries) = listed(
            &repo,
            &[
                (
                    "",
                    r#"{"name":"root","private":true}"#,
                    r#""name":"root","private":true"#,
                ),
                (
                    "app",
                    r#"{"name":"app","version":"1.0.0","dependencies":{"glue":"workspace:*"}}"#,
                    r#""name":"app","version":"1.0.0""#,
                ),
                (
                    "plugin",
                    r#"{"name":"plugin","version":"1.0.0","peerDependencies":{"glue":"workspace:*"}}"#,
                    r#""name":"plugin","version":"1.0.0""#,
                ),
                (
                    "tool",
                    r#"{"name":"tool","version":"1.0.0","dependencies":{"glue":"workspace:*"}}"#,
                    r#""name":"tool","version":"1.0.0""#,
                ),
                (
                    "glue",
                    r#"{"name":"glue","private":true}"#,
                    r#""name":"glue","private":true"#,
                ),
            ],
        );
        let packages = packages_from_list_entries(&entries, &repo).expect("packages");
        let found = pass_through(&entries, &repo, &repo, &CatalogTable::empty(), &packages)
            .expect("pass-through");
        let npm = |name: &str| PackageId::new(Ecosystem::Npm, name);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found[0].taken_by,
            vec![npm("app"), npm("plugin"), npm("tool")]
        );
    }

    /// A member's bad entry refuses mapping, though pass-through reads the
    /// same manifest leniently for its edges.
    #[test]
    fn a_member_s_bad_entry_still_refuses_mapping() {
        let repo = scratch("member-bad-entry");
        let (repo, entries) = listed(
            &repo,
            &[
                (
                    "",
                    r#"{"name":"root","private":true}"#,
                    r#""name":"root","private":true"#,
                ),
                (
                    "app",
                    r#"{"name":"app","version":"1.0.0","dependencies":{"a-catalog":"catalog:","glue":"workspace:*"}}"#,
                    r#""name":"app","version":"1.0.0""#,
                ),
                (
                    "glue",
                    r#"{"name":"glue","private":true}"#,
                    r#""name":"glue","private":true"#,
                ),
            ],
        );
        let packages = packages_from_list_entries(&entries, &repo).expect("packages");
        pass_through(&entries, &repo, &repo, &CatalogTable::empty(), &packages)
            .expect("pass-through reads it leniently");
        workspace_from_packages(packages, &CatalogTable::empty(), &repo)
            .expect_err("the member's mapping refuses it");
    }

    #[test]
    fn npm_protocol_is_plain_bounds() {
        assert_eq!(
            resolve_dependency_name("core-alias", "npm:@oakum/core@^1.0.0"),
            Some("@oakum/core")
        );
        let range = parse_range("core-alias", "npm:@oakum/core@^1.0.0").expect("parse");
        assert_eq!(
            range,
            DeclaredRange::Plain(Bounds::from_npm_text("^1.0.0").expect("bounds"))
        );
    }

    #[test]
    fn npm_protocol_without_version_is_refused() {
        let err = parse_range("core-alias", "npm:@oakum/core").expect_err("version");
        assert!(matches!(err, DiscoverError::Range { .. }), "{err}");
    }

    #[test]
    fn malformed_npm_alias_to_member_is_refused_not_omitted() {
        let repo = scratch("malformed-npm");
        let pkg = repo.join("pkg");
        let app = repo.join("app");
        fs::create_dir_all(&pkg).expect("mkdir pkg");
        fs::create_dir_all(&app).expect("mkdir app");
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"@oakum/core","version":"1.0.0"}"#,
        )
        .expect("core");
        fs::write(
            app.join("package.json"),
            r#"{"name":"@oakum/app","version":"1.0.0","dependencies":{"core-alias":"npm:@oakum/core"}}"#,
        )
        .expect("app");
        let json = format!(
            r#"[
              {{"name":"@oakum/core","version":"1.0.0","path":{}}},
              {{"name":"@oakum/app","version":"1.0.0","path":{}}}
            ]"#,
            json_path(&pkg),
            json_path(&app)
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("malformed npm");
        assert!(matches!(err, DiscoverError::Range { .. }), "{err}");
    }

    /// pnpm 12.26.0 lists `"name": ""` as a versioned member; without this the
    /// plan names it ` (npm)` and tells the user to `git tag /v1.0.0`.
    #[test]
    fn a_versioned_member_without_a_name_is_refused_naming_its_manifest() {
        for name in [r#""name":"","#, r#""name":"  ","#, ""] {
            let repo = scratch("empty-name");
            let member = repo.join("b");
            fs::create_dir_all(&member).expect("mkdir");
            let json = format!(
                r#"[{{{name}"version":"1.0.0","path":{}}}]"#,
                json_path(&member)
            );
            let err = workspace_from_pnpm_list(&json, &repo).expect_err("nameless member");
            let message = err.to_string();
            assert!(
                matches!(err, DiscoverError::InvalidMetadata { .. })
                    && message.contains(&Path::new("b").join("package.json").display().to_string())
                    && message.contains("no `name`"),
                "{name}: {message}"
            );
        }
    }

    /// Two members under one name would otherwise resolve to whichever sorted
    /// last, and dependent bumping would target the wrong package.
    #[test]
    fn duplicate_package_name_is_refused() {
        let repo = scratch("duplicate-name");
        for dir in ["one", "two"] {
            let member = repo.join(dir);
            fs::create_dir_all(&member).expect("mkdir");
            fs::write(
                member.join("package.json"),
                r#"{"name":"@oakum/dup","version":"1.0.0"}"#,
            )
            .expect("pkg");
        }
        let json = format!(
            r#"[
              {{"name":"@oakum/dup","version":"1.0.0","path":{}}},
              {{"name":"@oakum/dup","version":"1.0.0","path":{}}}
            ]"#,
            json_path(&repo.join("one")),
            json_path(&repo.join("two"))
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("duplicate name");
        assert!(
            err.to_string()
                .contains("duplicate package name @oakum/dup"),
            "{err}"
        );
    }

    /// An empty workspace must be named, not returned: a release would
    /// otherwise proceed against nothing.
    #[test]
    fn a_list_of_only_versionless_entries_is_refused() {
        let repo = scratch("no-versioned");
        let member = repo.join("private");
        fs::create_dir_all(&member).expect("mkdir");
        fs::write(member.join("package.json"), r#"{"name":"@oakum/private"}"#).expect("pkg");
        let json = format!(
            r#"[{{"name":"@oakum/private","path":{}}}]"#,
            json_path(&member)
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("no versioned packages");
        assert!(err.to_string().contains("no versioned packages"), "{err}");
    }

    /// Skipping it silently would drop a package from the graph with no
    /// diagnostic — "we didn't look" collapsed into "it's fine".
    #[test]
    fn a_versioned_entry_without_a_path_is_refused() {
        let repo = scratch("versioned-no-path");
        let err = workspace_from_pnpm_list(r#"[{"name":"@oakum/ghost","version":"1.0.0"}]"#, &repo)
            .expect_err("missing path");
        assert!(
            err.to_string()
                .contains("pnpm list entry @oakum/ghost missing path"),
            "{err}"
        );
    }

    #[test]
    fn catalog_protocol_resolves_from_catalog_table() {
        let catalogs = CatalogTable::loaded(
            PathBuf::from("pnpm-workspace.yaml"),
            BTreeMap::from([("@oakum/core".into(), "^1.0.0".into())]),
            BTreeMap::from([(
                "pinned".into(),
                BTreeMap::from([("@oakum/core".into(), "1.5.0".into())]),
            )]),
        );
        let bare = parse_range_with_catalogs("@oakum/core", "catalog:", &catalogs).expect("bare");
        assert_eq!(
            bare,
            DeclaredRange::Catalog {
                name: None,
                bounds: Bounds::from_npm_text("^1.0.0").expect("bounds"),
            }
        );
        let default_alias = parse_range_with_catalogs("@oakum/core", "catalog:default", &catalogs)
            .expect("default");
        assert_eq!(
            default_alias,
            DeclaredRange::Catalog {
                name: None,
                bounds: Bounds::from_npm_text("^1.0.0").expect("bounds"),
            }
        );
        let named =
            parse_range_with_catalogs("@oakum/core", "catalog:pinned", &catalogs).expect("named");
        assert_eq!(
            named,
            DeclaredRange::Catalog {
                name: Some(String::from("pinned")),
                bounds: Bounds::from_npm_text("1.5.0").expect("bounds"),
            }
        );
    }

    #[test]
    fn catalog_protocol_missing_entry_names_yaml_path() {
        let catalogs = CatalogTable::loaded(
            PathBuf::from("/repo/pnpm-workspace.yaml"),
            BTreeMap::new(),
            BTreeMap::new(),
        );
        let err =
            parse_range_with_catalogs("@oakum/core", "catalog:", &catalogs).expect_err("missing");
        assert!(
            matches!(
                err,
                DiscoverError::UnresolvedCatalog {
                    catalog_name: None,
                    path: Some(ref p),
                    ..
                } if p.ends_with("pnpm-workspace.yaml")
            ),
            "{err}"
        );
        assert!(
            err.to_string().contains("/repo/pnpm-workspace.yaml"),
            "{err}"
        );
    }

    #[test]
    fn catalog_protocol_missing_named_entry_is_refused() {
        let catalogs = CatalogTable::loaded(
            PathBuf::from("/repo/pnpm-workspace.yaml"),
            BTreeMap::new(),
            BTreeMap::from([("pinned".into(), BTreeMap::new())]),
        );
        let err = parse_range_with_catalogs("@oakum/core", "catalog:pinned", &catalogs)
            .expect_err("missing named");
        assert!(
            matches!(
                err,
                DiscoverError::UnresolvedCatalog {
                    catalog_name: Some(ref n),
                    path: Some(_),
                    ..
                } if n == "pinned"
            ),
            "{err}"
        );
    }

    #[test]
    fn catalog_protocol_invalid_range_names_yaml_path() {
        let catalogs = CatalogTable::loaded(
            PathBuf::from("/repo/pnpm-workspace.yaml"),
            BTreeMap::from([("@oakum/core".into(), "!!!".into())]),
            BTreeMap::new(),
        );
        let err =
            parse_range_with_catalogs("@oakum/core", "catalog:", &catalogs).expect_err("bad range");
        assert!(matches!(err, DiscoverError::Range { .. }), "{err}");
        let message = err.to_string();
        assert!(
            message.contains("catalog entry for @oakum/core"),
            "{message}"
        );
        assert!(message.contains("/repo/pnpm-workspace.yaml"), "{message}");
    }

    #[test]
    fn catalog_protocol_without_yaml_is_refused() {
        let bare = parse_range_with_catalogs("core", "catalog:", &CatalogTable::empty())
            .expect_err("catalog");
        assert!(
            matches!(
                bare,
                DiscoverError::UnresolvedCatalog {
                    catalog_name: None,
                    path: None,
                    ..
                }
            ),
            "{bare}"
        );
        let named = parse_range_with_catalogs("core", "catalog:foo", &CatalogTable::empty())
            .expect_err("catalog");
        assert!(
            matches!(
                named,
                DiscoverError::UnresolvedCatalog {
                    catalog_name: Some(ref n),
                    path: None,
                    ..
                } if n == "foo"
            ),
            "{named}"
        );
    }

    #[test]
    fn catalog_edge_without_workspace_yaml_is_refused() {
        let repo = scratch("catalog-no-yaml");
        let pkg = repo.join("pkg");
        let app = repo.join("app");
        fs::create_dir_all(&pkg).expect("mkdir pkg");
        fs::create_dir_all(&app).expect("mkdir app");
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"@oakum/core","version":"1.0.0"}"#,
        )
        .expect("core");
        fs::write(
            app.join("package.json"),
            r#"{"name":"@oakum/app","version":"1.0.0","dependencies":{"@oakum/core":"catalog:"}}"#,
        )
        .expect("app");
        let json = format!(
            r#"[
              {{"name":"@oakum/core","version":"1.0.0","path":{}}},
              {{"name":"@oakum/app","version":"1.0.0","path":{}}}
            ]"#,
            json_path(&pkg),
            json_path(&app)
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("no yaml");
        assert!(
            matches!(
                err,
                DiscoverError::UnresolvedCatalog {
                    path: Some(ref p),
                    ..
                } if p.ends_with("pnpm-workspace.yaml")
            ),
            "{err}"
        );
        assert!(err.to_string().contains("pnpm-workspace.yaml"), "{err}");
    }

    #[test]
    fn invalid_workspace_yaml_is_refused() {
        let repo = scratch("catalog-bad-yaml");
        let pkg = repo.join("pkg");
        let app = repo.join("app");
        fs::create_dir_all(&pkg).expect("mkdir pkg");
        fs::create_dir_all(&app).expect("mkdir app");
        fs::write(repo.join("pnpm-workspace.yaml"), "catalog: [\n").expect("yaml");
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"@oakum/core","version":"1.0.0"}"#,
        )
        .expect("core");
        fs::write(
            app.join("package.json"),
            r#"{"name":"@oakum/app","version":"1.0.0","dependencies":{"@oakum/core":"catalog:"}}"#,
        )
        .expect("app");
        let json = format!(
            r#"[
              {{"name":"@oakum/core","version":"1.0.0","path":{}}},
              {{"name":"@oakum/app","version":"1.0.0","path":{}}}
            ]"#,
            json_path(&pkg),
            json_path(&app)
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("bad yaml");
        assert!(
            matches!(err, DiscoverError::InvalidMetadata { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("pnpm-workspace.yaml"), "{err}");
    }

    #[test]
    fn catalogs_default_is_default_catalog() {
        let repo = scratch("catalogs-default");
        let pkg = repo.join("pkg");
        let dep = repo.join("dep");
        fs::create_dir_all(&pkg).expect("mkdir pkg");
        fs::create_dir_all(&dep).expect("mkdir dep");
        fs::write(
            repo.join("pnpm-workspace.yaml"),
            "packages:\n  - '*'\ncatalogs:\n  default:\n    '@oakum/dep': '^1.0.0'\n",
        )
        .expect("yaml");
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"@oakum/pkg","version":"1.0.0","dependencies":{"@oakum/dep":"catalog:"}}"#,
        )
        .expect("pkg");
        fs::write(
            dep.join("package.json"),
            r#"{"name":"@oakum/dep","version":"1.0.0"}"#,
        )
        .expect("dep");
        let json = format!(
            r#"[{{"name":"@oakum/pkg","version":"1.0.0","path":{}}},{{"name":"@oakum/dep","version":"1.0.0","path":{}}}]"#,
            json_path(&pkg),
            json_path(&dep)
        );
        let workspace = workspace_from_pnpm_list(&json, &repo).expect("discover");
        let edge = workspace
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/pkg"))
            .expect("pkg")
            .dependencies()
            .iter()
            .find(|d| d.on == "@oakum/dep")
            .expect("edge");
        assert!(matches!(
            &edge.range,
            DeclaredRange::Catalog { name: None, .. }
        ));
    }

    #[test]
    fn dual_default_catalog_definition_is_refused() {
        let repo = scratch("dual-default");
        let pkg = repo.join("pkg");
        fs::create_dir_all(&pkg).expect("mkdir");
        fs::write(
            repo.join("pnpm-workspace.yaml"),
            "packages:\n  - 'pkg'\ncatalog:\n  lodash: '^4.0.0'\ncatalogs:\n  default:\n    lodash: '^4.0.0'\n",
        )
        .expect("yaml");
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"@oakum/pkg","version":"1.0.0","dependencies":{"lodash":"catalog:"}}"#,
        )
        .expect("pkg");
        let json = format!(
            r#"[{{"name":"@oakum/pkg","version":"1.0.0","path":{}}}]"#,
            json_path(&pkg)
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("dual default");
        assert!(
            matches!(err, DiscoverError::InvalidMetadata { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("defined multiple times"), "{err}");
    }

    #[test]
    fn null_named_catalog_table_is_refused() {
        let repo = scratch("null-named-catalog");
        let pkg = repo.join("pkg");
        fs::create_dir_all(&pkg).expect("mkdir");
        fs::write(
            repo.join("pnpm-workspace.yaml"),
            "packages:\n  - 'pkg'\ncatalogs:\n  default: null\n",
        )
        .expect("yaml");
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"@oakum/pkg","version":"1.0.0","dependencies":{"lodash":"catalog:"}}"#,
        )
        .expect("pkg");
        let json = format!(
            r#"[{{"name":"@oakum/pkg","version":"1.0.0","path":{}}}]"#,
            json_path(&pkg)
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("null named");
        assert!(
            matches!(err, DiscoverError::InvalidMetadata { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("named catalog is null"), "{err}");
    }

    #[test]
    fn null_non_default_named_catalog_table_is_refused() {
        let repo = scratch("null-pinned-catalog");
        let pkg = repo.join("pkg");
        fs::create_dir_all(&pkg).expect("mkdir");
        fs::write(
            repo.join("pnpm-workspace.yaml"),
            "packages:\n  - 'pkg'\ncatalog:\n  lodash: '^4.0.0'\ncatalogs:\n  pinned: null\n",
        )
        .expect("yaml");
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"@oakum/pkg","version":"1.0.0","dependencies":{"lodash":"catalog:"}}"#,
        )
        .expect("pkg");
        let json = format!(
            r#"[{{"name":"@oakum/pkg","version":"1.0.0","path":{}}}]"#,
            json_path(&pkg)
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("null pinned");
        assert!(
            matches!(err, DiscoverError::InvalidMetadata { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("named catalog is null"), "{err}");
    }

    /// The edges `b` gets on member `is-number` 1.0.0 from `declared`. `b` is
    /// 7.0.0 so a range checked against the dependent reads differently.
    fn edges_on_is_number(
        label: &str,
        declared: &str,
        catalog: &str,
    ) -> Vec<(DependencyKind, String)> {
        beside_is_number(label, declared, catalog)
            .dependencies()
            .iter()
            .map(|d| (d.kind.clone(), format!("{:?}", d.range)))
            .collect()
    }

    /// Package `b` at 7.0.0, declaring `declared`, beside member `is-number`
    /// at 1.0.0.
    fn beside_is_number(label: &str, declared: &str, catalog: &str) -> Package {
        let repo = scratch(label);
        let b = repo.join("b");
        let member = repo.join("is-number");
        fs::create_dir_all(&b).expect("mkdir b");
        fs::create_dir_all(&member).expect("mkdir member");
        fs::write(
            repo.join("pnpm-workspace.yaml"),
            format!("packages:\n  - '*'\n{catalog}"),
        )
        .expect("yaml");
        fs::write(
            b.join("package.json"),
            format!(r#"{{"name":"b","version":"7.0.0",{declared}}}"#),
        )
        .expect("b");
        fs::write(
            member.join("package.json"),
            r#"{"name":"is-number","version":"1.0.0"}"#,
        )
        .expect("member");
        let json = format!(
            r#"[{{"name":"b","version":"7.0.0","path":{}}},{{"name":"is-number","version":"1.0.0","path":{}}}]"#,
            json_path(&b),
            json_path(&member)
        );
        workspace_from_pnpm_list(&json, &repo)
            .expect("discover")
            .get(&PackageId::new(Ecosystem::Npm, "b"))
            .expect("b")
            .clone()
    }

    /// pnpm installs these from the registry, so a rewrite would point them
    /// at a version of the member nobody chose.
    #[test]
    fn a_range_the_member_does_not_satisfy_is_no_edge() {
        for (label, declared, catalog) in [
            ("pin", r#""dependencies":{"is-number":"7.0.0"}"#, ""),
            (
                "alias",
                r#""dependencies":{"num":"npm:is-number@7.0.0"}"#,
                "",
            ),
            (
                "catalog",
                r#""dependencies":{"is-number":"catalog:"}"#,
                "catalog:\n  is-number: '7.0.0'\n",
            ),
            (
                "catalog-alias",
                r#""dependencies":{"num":"catalog:"}"#,
                "catalog:\n  num: 'npm:is-number@7.0.0'\n",
            ),
        ] {
            assert_eq!(edges_on_is_number(label, declared, catalog), [], "{label}");
        }
    }

    #[test]
    fn a_dropped_edge_is_kept_as_unlinked() {
        let seven = Bounds::from_npm_text("7.0.0").expect("bounds");
        for (label, declared, catalog, declared_as, range) in [
            (
                "unlinked-pin",
                r#""devDependencies":{"is-number":"7.0.0"}"#,
                "",
                "is-number",
                DeclaredRange::Plain(seven.clone()),
            ),
            (
                "unlinked-alias",
                r#""devDependencies":{"num":"npm:is-number@7.0.0"}"#,
                "",
                "num",
                DeclaredRange::Plain(seven.clone()),
            ),
            (
                "unlinked-catalog",
                r#""devDependencies":{"is-number":"catalog:"}"#,
                "catalog:\n  is-number: '7.0.0'\n",
                "is-number",
                DeclaredRange::Catalog {
                    name: None,
                    bounds: seven.clone(),
                },
            ),
        ] {
            assert_eq!(
                beside_is_number(label, declared, catalog).unlinked_dependencies(),
                [UnlinkedDependency {
                    on: "is-number".to_owned(),
                    declared_as: declared_as.to_owned(),
                    kind: NpmKind::Development,
                    range,
                }],
                "{label}"
            );
        }
        let linked = beside_is_number("linked", r#""dependencies":{"is-number":"^1.0.0"}"#, "");
        assert_eq!(linked.unlinked_dependencies(), []);
    }

    /// Settings pnpm applies are read from the lockfile (`status_cli`).
    #[test]
    fn a_declaration_pnpm_sets_aside_is_not_unlinked() {
        for (label, declared, yaml) in [
            (
                "set-aside-dev",
                r#""dependencies":{"is-number":"workspace:*"},"devDependencies":{"is-number":"7.0.0"}"#,
                "",
            ),
            (
                "set-aside-peer",
                r#""devDependencies":{"is-number":"workspace:*"},"peerDependencies":{"is-number":"7.0.0"}"#,
                "",
            ),
            (
                "set-aside-dev-by-optional",
                r#""optionalDependencies":{"is-number":"workspace:*"},"devDependencies":{"is-number":"7.0.0"}"#,
                "",
            ),
            (
                "set-aside-peer-by-ordinary",
                r#""dependencies":{"is-number":"workspace:*"},"peerDependencies":{"is-number":"7.0.0"}"#,
                "",
            ),
            (
                "set-aside-peer-by-optional",
                r#""optionalDependencies":{"is-number":"workspace:*"},"peerDependencies":{"is-number":"7.0.0"}"#,
                "",
            ),
        ] {
            assert_eq!(
                beside_is_number(label, declared, yaml).unlinked_dependencies(),
                [],
                "{label}"
            );
        }
    }

    #[test]
    fn the_declaration_pnpm_installs_stays_unlinked() {
        for (label, declared, yaml, kind) in [
            (
                "kept-ordinary",
                r#""dependencies":{"is-number":"7.0.0"},"devDependencies":{"is-number":"workspace:*"}"#,
                "",
                DependencyKind::Npm(NpmKind::Normal),
            ),
            (
                "kept-ordinary-over-dev",
                r#""dependencies":{"is-number":"7.0.0"},"devDependencies":{"is-number":"6.0.0"}"#,
                "",
                DependencyKind::Npm(NpmKind::Normal),
            ),
            (
                "kept-lone-peer",
                r#""peerDependencies":{"is-number":"7.0.0"}"#,
                "",
                DependencyKind::Npm(NpmKind::Peer),
            ),
        ] {
            let package = beside_is_number(label, declared, yaml);
            let kinds: Vec<_> = package
                .unlinked_dependencies()
                .iter()
                .map(|dependency| DependencyKind::Npm(dependency.kind))
                .collect();
            assert_eq!(kinds, [kind], "{label}");
        }
    }

    #[test]
    fn a_registry_pin_beside_a_workspace_declaration_leaves_only_the_workspace_edge() {
        let edges = edges_on_is_number(
            "pin-and-workspace",
            r#""dependencies":{"is-number":"7.0.0"},"devDependencies":{"is-number":"workspace:^1.0.0"}"#,
            "",
        );
        assert_eq!(edges.len(), 1, "{edges:?}");
        assert_eq!(
            edges[0].0,
            DependencyKind::Npm(NpmKind::Development),
            "{edges:?}"
        );
    }

    #[test]
    fn a_range_the_member_satisfies_stays_an_edge() {
        let bounds = |text| Bounds::from_npm_text(text).expect("bounds");
        for (label, declared, range) in [
            (
                "satisfied",
                r#""dependencies":{"is-number":"^1.0.0"}"#,
                DeclaredRange::Plain(bounds("^1.0.0")),
            ),
            (
                "workspace-unsatisfied",
                r#""dependencies":{"is-number":"workspace:^7.0.0"}"#,
                DeclaredRange::Workspace(bounds("^7.0.0")),
            ),
        ] {
            assert_eq!(
                edges_on_is_number(label, declared, ""),
                [(DependencyKind::Npm(NpmKind::Normal), format!("{range:?}"))],
                "{label}"
            );
        }
    }

    #[test]
    fn catalog_npm_alias_to_member_keeps_edge() {
        let repo = scratch("catalog-alias");
        let pkg = repo.join("pkg");
        let core = repo.join("core");
        fs::create_dir_all(&pkg).expect("mkdir pkg");
        fs::create_dir_all(&core).expect("mkdir core");
        fs::write(
            repo.join("pnpm-workspace.yaml"),
            "packages:\n  - '*'\ncatalog:\n  core-legacy: 'npm:@oakum/core@^1.0.0'\n",
        )
        .expect("yaml");
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"@oakum/pkg","version":"1.0.0","dependencies":{"core-legacy":"catalog:"}}"#,
        )
        .expect("pkg");
        fs::write(
            core.join("package.json"),
            r#"{"name":"@oakum/core","version":"1.0.0"}"#,
        )
        .expect("core");
        let json = format!(
            r#"[{{"name":"@oakum/pkg","version":"1.0.0","path":{}}},{{"name":"@oakum/core","version":"1.0.0","path":{}}}]"#,
            json_path(&pkg),
            json_path(&core)
        );
        let workspace = workspace_from_pnpm_list(&json, &repo).expect("discover");
        let edge = workspace
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/pkg"))
            .expect("pkg")
            .dependencies()
            .iter()
            .find(|d| d.on == "@oakum/core")
            .expect("aliased edge");
        assert_eq!(edge.declared_as, "core-legacy");
        assert!(matches!(
            &edge.range,
            DeclaredRange::Catalog { name: None, .. }
        ));
    }

    #[test]
    fn external_catalog_edge_still_resolves() {
        let repo = scratch("catalog-external");
        let pkg = repo.join("pkg");
        fs::create_dir_all(&pkg).expect("mkdir");
        fs::write(
            repo.join("pnpm-workspace.yaml"),
            "packages:\n  - 'pkg'\ncatalog:\n  lodash: '^4.0.0'\n",
        )
        .expect("yaml");
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"@oakum/pkg","version":"1.0.0","dependencies":{"lodash":"catalog:"}}"#,
        )
        .expect("pkg");
        let json = format!(
            r#"[{{"name":"@oakum/pkg","version":"1.0.0","path":{}}}]"#,
            json_path(&pkg)
        );
        let workspace = workspace_from_pnpm_list(&json, &repo).expect("discover");
        let pkg = workspace
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/pkg"))
            .expect("pkg");
        assert_eq!(pkg.dependencies(), []);
    }

    #[test]
    fn external_catalog_missing_entry_is_refused() {
        let repo = scratch("catalog-external-miss");
        let pkg = repo.join("pkg");
        fs::create_dir_all(&pkg).expect("mkdir");
        fs::write(
            repo.join("pnpm-workspace.yaml"),
            "packages:\n  - 'pkg'\ncatalog: {}\n",
        )
        .expect("yaml");
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"@oakum/pkg","version":"1.0.0","dependencies":{"lodash":"catalog:"}}"#,
        )
        .expect("pkg");
        let json = format!(
            r#"[{{"name":"@oakum/pkg","version":"1.0.0","path":{}}}]"#,
            json_path(&pkg)
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("missing external");
        assert!(
            matches!(err, DiscoverError::UnresolvedCatalog { .. }),
            "{err}"
        );
    }

    #[test]
    fn relative_workspace_protocol_is_refused() {
        for declared in ["workspace:../core", "workspace:/abs/core"] {
            let err = parse_range("core", declared).expect_err("relative");
            assert!(
                matches!(err, DiscoverError::Range { .. }),
                "{declared}: {err}"
            );
        }
    }

    #[test]
    fn list_member_outside_repository_is_rejected() {
        let repo = scratch("list-outside");
        let outside = scratch("list-outside-member");
        fs::write(
            outside.join("package.json"),
            r#"{"name":"@oakum/escaped","version":"1.0.0"}"#,
        )
        .expect("pkg");
        let json = format!(
            r#"[{{"name":"@oakum/escaped","version":"1.0.0","path":{}}}]"#,
            json_path(&outside)
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("outside member");
        assert!(
            matches!(err, DiscoverError::WorkspaceRootOutsideRepository { .. }),
            "{err}"
        );
    }

    #[test]
    fn list_member_parent_escape_is_rejected() {
        let repo = scratch("list-dotdot");
        let escaped = repo
            .join("..")
            .join(format!("pnpm-escaped-{}", std::process::id()));
        // Path must not exist so normalize takes the absolute+lexical fallback.
        assert!(!escaped.exists());
        let json = format!(
            r#"[{{"name":"@oakum/escaped","version":"1.0.0","path":{}}}]"#,
            json_path(&escaped)
        );
        let err = workspace_from_pnpm_list(&json, &repo).expect_err("dotdot escape");
        assert!(
            matches!(err, DiscoverError::WorkspaceRootOutsideRepository { .. }),
            "{err}"
        );
    }

    #[test]
    fn subdirectory_workspace_is_accepted_under_repo_root() {
        let repo = scratch("subdir");
        let js = repo.join("js");
        fs::create_dir_all(js.join("packages").join("pkg")).expect("mkdir");
        fs::write(
            js.join("pnpm-workspace.yaml"),
            "packages:\n  - \"packages/*\"\n",
        )
        .expect("workspace yaml");
        fs::write(
            js.join("package.json"),
            r#"{"name":"js-root","private":true}"#,
        )
        .expect("root pkg");
        fs::write(
            js.join("packages").join("pkg").join("package.json"),
            r#"{"name":"@oakum/pkg","version":"1.0.0"}"#,
        )
        .expect("pkg");

        let workspace = discover_pnpm(&js, &repo).expect("subdir workspace");
        assert_eq!(workspace.packages().count(), 1);
        let pkg = workspace
            .get(&PackageId::new(Ecosystem::Npm, "@oakum/pkg"))
            .expect("pkg");
        assert_eq!(pkg.manifest_dir(), "js/packages/pkg");
    }

    #[test]
    fn stray_ancestor_aborts() {
        let stray = scratch("stray");
        let nested = stray.join("deep").join("nested");
        fs::create_dir_all(stray.join("packages").join("a")).expect("mkdir");
        fs::create_dir_all(&nested).expect("mkdir nested");
        // The stray workspace must claim `nested`: from pnpm 12.6, a directory
        // its ancestor's globs do not match is outside any workspace.
        fs::write(
            stray.join("pnpm-workspace.yaml"),
            "packages:\n  - \"packages/*\"\n  - \"deep/*\"\n",
        )
        .expect("workspace yaml");
        fs::write(
            stray.join("package.json"),
            r#"{"name":"stray-root","private":true}"#,
        )
        .expect("root pkg");
        fs::write(
            stray.join("packages").join("a").join("package.json"),
            r#"{"name":"pkg-a","version":"1.0.0"}"#,
        )
        .expect("pkg-a");
        fs::write(
            nested.join("package.json"),
            r#"{"name":"nested-lone","version":"9.9.9","private":true}"#,
        )
        .expect("nested");

        let err = discover_pnpm(&nested, &nested).expect_err("stray");
        assert!(
            matches!(err, DiscoverError::WorkspaceRootOutsideRepository { .. }),
            "{err}"
        );
    }

    /// Red only under pnpm 12 (the repository pin): 10 and 11 write nothing
    /// here with or without the flag. `packageManager` must name the running
    /// pnpm, or pnpm may switch binaries under the test.
    #[test]
    fn discovery_writes_no_lockfile_into_a_lock_free_workspace() {
        let root = scratch("lock-free");
        fs::create_dir_all(root.join("packages").join("a")).expect("mkdir");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - packages/*\n",
        )
        .expect("workspace yaml");
        fs::write(
            root.join("packages").join("a").join("package.json"),
            r#"{"name":"a","version":"1.0.0"}"#,
        )
        .expect("member");
        fs::write(
            root.join("package.json"),
            r#"{"name":"root","private":true}"#,
        )
        .expect("root pkg");
        let running = pnpm_version(&root).expect("pnpm version");
        fs::write(
            root.join("package.json"),
            format!(r#"{{"name":"root","private":true,"packageManager":"pnpm@{running}"}}"#),
        )
        .expect("root pkg");

        discover_pnpm(&root, &root).expect("discover");

        assert!(
            !root.join("pnpm-lock.yaml").exists(),
            "discovery wrote a lockfile under pnpm {running}"
        );
    }

    /// pnpm 12 switches to the 11 this names, and 11 writes a lockfile.
    #[test]
    fn discovery_writes_no_lockfile_under_a_dev_engines_declaration_of_another_pnpm() {
        let root = scratch("lock-free-other");
        fs::create_dir_all(root.join("packages").join("a")).expect("mkdir");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - packages/*\n",
        )
        .expect("workspace yaml");
        fs::write(
            root.join("packages").join("a").join("package.json"),
            r#"{"name":"a","version":"1.0.0"}"#,
        )
        .expect("member");
        fs::write(
            root.join("package.json"),
            r#"{"name":"root","private":true,"devEngines":{"packageManager":{"name":"pnpm","version":"11.25.0"}}}"#,
        )
        .expect("root pkg");

        let workspace = discover_pnpm(&root, &root).expect("discover");

        assert!(
            !root.join("pnpm-lock.yaml").exists(),
            "discovery wrote a lockfile"
        );
        assert_eq!(workspace.packages().count(), 1);
    }

    /// pnpm 11 and 12 refuse to switch for the array form; members are read anyway.
    #[test]
    fn discovery_lists_members_under_an_array_declaration_of_another_pnpm() {
        let root = scratch("array-other");
        fs::create_dir_all(root.join("packages").join("a")).expect("mkdir");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - packages/*\n",
        )
        .expect("workspace yaml");
        fs::write(
            root.join("packages").join("a").join("package.json"),
            r#"{"name":"a","version":"1.0.0"}"#,
        )
        .expect("member");
        fs::write(
            root.join("package.json"),
            r#"{"name":"root","private":true,"devEngines":{"packageManager":[{"name":"pnpm","version":"10.34.5"}]}}"#,
        )
        .expect("root pkg");

        let workspace = discover_pnpm(&root, &root).expect("discover");

        assert_eq!(workspace.packages().count(), 1);
        assert!(
            matches!(pnpm_version(&root), Err(DiscoverError::PnpmVersion { .. })),
            "the version probe answered for a pnpm the declaration names otherwise"
        );
    }

    /// `devEngines.packageManager` as an array is a declaration to pnpm 12 but
    /// not to `declares_pnpm`, so `init` still asks for the version.
    /// Red under pnpm 11 whatever the flag: 11 writes here with it. The
    /// repository pins 12.
    #[test]
    fn the_version_probe_writes_no_lockfile_under_an_array_declaration() {
        let root = scratch("lock-free-array");
        fs::create_dir_all(root.join("packages").join("a")).expect("mkdir");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - packages/*\n",
        )
        .expect("workspace yaml");
        fs::write(
            root.join("packages").join("a").join("package.json"),
            r#"{"name":"a","version":"1.0.0"}"#,
        )
        .expect("member");
        fs::write(
            root.join("package.json"),
            r#"{"name":"root","private":true}"#,
        )
        .expect("root pkg");
        let running = pnpm_version(&root).expect("pnpm version");
        fs::write(
            root.join("package.json"),
            format!(
                r#"{{"name":"root","private":true,"devEngines":{{"packageManager":[{{"name":"pnpm","version":"{running}"}}]}}}}"#
            ),
        )
        .expect("root pkg");

        pnpm_version(&root).expect("pnpm version");

        assert!(
            !root.join("pnpm-lock.yaml").exists(),
            "the version probe wrote a lockfile under pnpm {running}"
        );
    }

    fn scratch(label: &str) -> Fixture {
        Fixture::new("discover", label)
    }

    #[test]
    fn parse_pnpm_version_accepts_a_semver_line() {
        assert_eq!(
            parse_pnpm_version(b"11.25.0\n").expect("version"),
            "11.25.0"
        );
        assert_eq!(
            parse_pnpm_version(b"WARN something\n10.4.1\n").expect("last line wins"),
            "10.4.1"
        );
    }

    #[test]
    fn parse_pnpm_version_rejects_non_versions() {
        for stdout in [
            &b""[..],
            b"  \n",
            b"not a version\n",
            b"-\n",
            b"null\n",
            b"true\n",
        ] {
            let err = parse_pnpm_version(stdout).expect_err("rejected");
            assert!(matches!(err, DiscoverError::PnpmVersion { .. }), "{err}");
        }
        let err = parse_pnpm_version(b"11.25.0\nWARN trailing\n").expect_err("last line wins");
        assert!(err.to_string().contains("as the last of 2 lines"), "{err}");
    }
}
