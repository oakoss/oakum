//! The npm ecosystem's workspace, built from a list of its projects whoever
//! listed them: each project's `package.json`, the unversioned projects
//! ADR-0045 passes a cascade through, and the catalogs the members resolve.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use semver::Version;
use serde::Deserialize;

use super::paths::{ensure_contained, normalize_for_containment, repo_relative};
use super::DiscoverError;
use crate::plan::{Ecosystem, PackageId, PassThrough, Workspace};

mod globs;
pub(in crate::discover) mod map;
mod root;
#[expect(
    clippy::disallowed_methods,
    reason = "walks the workspace root's directories and reads members' package.json"
)]
mod workspaces;

pub use globs::Dialect;
use map::{CatalogTable, PackageManifest};
pub(in crate::discover) use workspaces::{judged_metadata, read_manifest};
pub use workspaces::{root_workspaces, workspace_members};

/// The workspace a project list describes, whoever listed it: `workspace_dir`
/// is the workspace's root, `None` for a lone package, and `lock_dir` where
/// its lockfile sits, repository-relative.
pub(in crate::discover) fn workspace_from_projects(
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
#[expect(
    clippy::disallowed_methods,
    reason = "stats each listed project's manifest files"
)]
pub(in crate::discover) fn unread_manifests(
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
pub(in crate::discover) fn pass_through(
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
    let mut found: BTreeMap<String, Vec<(PathBuf, Option<PackageManifest>)>> = BTreeMap::new();
    for entry in entries {
        let (Some(name), Some(path), None) = (&entry.name, &entry.path, &entry.version) else {
            continue;
        };
        let path = normalize_for_containment(Path::new(path))?;
        if name.trim().is_empty() || path == workspace_dir || members.contains_key(name) {
            continue;
        }
        found
            .entry(name.clone())
            .or_default()
            .push((path, entry.manifest.clone()));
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
        let (path, read) = &paths[0];
        let takes = read
            .clone()
            .map_or_else(|| read_package_json(path), Ok)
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

pub(in crate::discover) fn packages_from_list_entries(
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
        let manifest = match &entry.manifest {
            Some(manifest) => manifest.clone(),
            None => read_package_json(&member_path)?,
        };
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

pub(in crate::discover) fn workspace_from_packages(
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

#[expect(
    clippy::disallowed_methods,
    reason = "reads a listed project's package.json for its edges"
)]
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

#[derive(Debug, Deserialize)]
pub(in crate::discover) struct ListEntry {
    name: Option<String>,
    version: Option<String>,
    path: Option<String>,
    /// The manifest at `path`, already read by whoever listed the project;
    /// `None` reads it again.
    #[serde(skip)]
    manifest: Option<PackageManifest>,
}

impl ListEntry {
    /// The project at `dir`, with the manifest read from there.
    fn read(
        dir: &Path,
        name: Option<String>,
        version: Option<String>,
        manifest: Option<PackageManifest>,
    ) -> Result<Self, DiscoverError> {
        let path = dir.to_str().ok_or_else(|| DiscoverError::InvalidMetadata {
            message: format!("package directory {} is not valid UTF-8", dir.display()),
        })?;
        Ok(Self {
            name,
            version,
            path: Some(path.to_owned()),
            manifest,
        })
    }
}

/// `package_dir` and `repository_root` canonical, refused when the directory
/// lies outside the repository.
pub(in crate::discover) fn contained(
    package_dir: &Path,
    repository_root: &Path,
) -> Result<(PathBuf, PathBuf), DiscoverError> {
    let repository_root = workspaces::canonical(repository_root)?;
    let below = workspaces::canonical(package_dir)?;
    ensure_contained(&below, &repository_root)?;
    Ok((below, repository_root))
}

/// The npm ecosystem's workspace as npm or Yarn reads it from `package.json`
/// `workspaces`, without running either: the workspace `package_dir` belongs
/// to, its root and every member, or `package_dir` alone when it belongs to
/// none.
///
/// # Errors
///
/// As [`workspace_members`]; a directory outside `repository_root`, two
/// packages sharing a name, and the builder's own refusals.
pub fn discover_npm<E: From<DiscoverError>>(
    package_dir: &Path,
    repository_root: &Path,
    dialect: Dialect,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<Workspace, E> {
    let (below, repository_root) = contained(package_dir, repository_root)?;
    let Some(start) = root::nearest_package(&below, &repository_root, follow)? else {
        return Err(DiscoverError::InvalidMetadata {
            message: format!(
                "no package.json at or above {} within the repository",
                below.display()
            ),
        }
        .into());
    };
    let (dirs, workspace_dir) = match root::find_root(&start, &repository_root, dialect, follow)? {
        Some((root, members)) => {
            let mut dirs = vec![root.clone()];
            dirs.extend(members);
            (dirs, Some(root))
        }
        None => (vec![start.clone()], None),
    };
    let lock_dir = repo_relative(workspace_dir.as_deref().unwrap_or(&start), &repository_root)?;
    let root_real = workspaces::canonical(workspace_dir.as_deref().unwrap_or(&start))?;
    let mut named: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut entries = Vec::with_capacity(dirs.len());
    for (at, dir) in dirs.into_iter().enumerate() {
        if at > 0 && workspaces::canonical(&dir)? == root_real {
            return Err(DiscoverError::InvalidMetadata {
                message: format!(
                    "{} is the workspace root itself, which its `workspaces` cannot list",
                    dir.display()
                ),
            }
            .into());
        }
        let bytes = workspaces::read_manifest_bytes(&dir)?;
        let manifest = match &bytes {
            Some(bytes) => workspaces::parse_manifest(&dir, bytes)?,
            None => serde_json::Value::Null,
        };
        let (name, version) = project_fields(&manifest, &dir)?;
        refuse_workspace_protocol(&manifest, &dir, dialect)?;
        if let Some(name) = &name {
            if let Some(first) = named.insert(name.clone(), dir.clone()) {
                return Err(DiscoverError::DuplicateWorkspaceName {
                    name: name.clone(),
                    first,
                    second: dir,
                }
                .into());
            }
        }
        // Refused here: an unversioned member's builder read drops a failure
        // as no edges. An unversioned root is in no edge and is left untyped,
        // since Classic reads its `private` by truthiness.
        let typed = bytes
            .filter(|_| at > 0 || version.is_some())
            .map(|bytes| serde_json::from_slice(&bytes))
            .transpose()
            .map_err(|err| DiscoverError::InvalidMetadata {
                message: format!("{}: {err}", dir.join("package.json").display()),
            })?;
        entries.push(ListEntry::read(&dir, name, version, typed)?);
    }
    if entries.iter().all(|entry| entry.version.is_none()) {
        return Err(DiscoverError::InvalidMetadata {
            message: format!(
                "no package in the workspace at {} has a `version` to release",
                root_real.display()
            ),
        }
        .into());
    }
    let workspace = workspace_from_projects(
        &entries,
        workspace_dir.as_deref(),
        lock_dir,
        &CatalogTable::empty(),
        &repository_root,
    )?;
    Ok(match dialect {
        Dialect::YarnBerry => workspace.with_yarn_lock(),
        Dialect::Npm | Dialect::YarnClassic => workspace,
    })
}

/// Refuses a `workspace:` range in a field the manager installs. Measured:
/// npm fails `EUNSUPPORTEDPROTOCOL` in all four fields; Classic fails in
/// all but `peerDependencies`, which it does not install; Berry installs it.
fn refuse_workspace_protocol(
    manifest: &serde_json::Value,
    dir: &Path,
    dialect: Dialect,
) -> Result<(), DiscoverError> {
    let (manager, fields): (_, &[&'static str]) = match dialect {
        Dialect::YarnBerry => return Ok(()),
        Dialect::Npm => (
            "npm",
            &[
                "dependencies",
                "devDependencies",
                "optionalDependencies",
                "peerDependencies",
            ],
        ),
        Dialect::YarnClassic => (
            "Yarn Classic",
            &["dependencies", "devDependencies", "optionalDependencies"],
        ),
    };
    for &field in fields {
        let Some(declared) = manifest.get(field).and_then(serde_json::Value::as_object) else {
            continue;
        };
        for (dependency, range) in declared {
            if let Some(range) = range
                .as_str()
                .filter(|range| range.trim().starts_with("workspace:"))
            {
                return Err(DiscoverError::WorkspaceProtocol {
                    manifest: dir.join("package.json"),
                    field,
                    dependency: dependency.clone(),
                    range: range.to_owned(),
                    manager,
                });
            }
        }
    }
    Ok(())
}

/// A project's `name` and `version`, `None` when absent or `null`. Classic
/// refuses one that is not a string (measured); read as absent, a release
/// would silently skip the package.
fn project_fields(
    manifest: &serde_json::Value,
    dir: &Path,
) -> Result<(Option<String>, Option<String>), DiscoverError> {
    let text = |key: &str| match manifest.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(DiscoverError::InvalidMetadata {
            message: format!(
                "{}: `{key}` is not a string",
                dir.join("package.json").display()
            ),
        }),
    };
    let version = text("version")?;
    let name = text("name")?.filter(|name| !name.trim().is_empty());
    Ok((name, version))
}

#[cfg(test)]
#[expect(clippy::disallowed_methods, reason = "tests build fixture trees")]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::{discover_npm, workspace_from_projects, CatalogTable, ListEntry};
    use crate::discover::{Dialect, DiscoverError};
    use crate::plan::{Ecosystem, PackageId, PackageManager, PassThrough, Workspace};
    use crate::test_fixture::Fixture;

    const ALL: [Dialect; 3] = [Dialect::Npm, Dialect::YarnBerry, Dialect::YarnClassic];

    /// A workspace's lock directory, or `None` where discovery refuses.
    type Lock = Option<&'static str>;

    fn write(dir: &Path, body: &str) {
        fs::create_dir_all(dir).expect("mkdir");
        fs::write(dir.join("package.json"), body).expect("manifest");
    }

    fn discover(start: &Path, repo: &Path, dialect: Dialect) -> Result<Workspace, DiscoverError> {
        discover_npm(start, repo, dialect, &mut |_: &Path| {
            Ok::<(), DiscoverError>(())
        })
    }

    /// M2's layout, the same for every manager but the `packageManager` pin.
    fn m2(label: &str) -> Fixture {
        let root = Fixture::new("npm-discover", label);
        write(
            &root,
            r#"{ "name": "root", "private": true, "workspaces": ["packages/*", "tools/*"] }"#,
        );
        write(
            &root.join("packages/core"),
            r#"{ "name": "@x/core", "version": "1.0.0" }"#,
        );
        write(
            &root.join("packages/app"),
            r#"{ "name": "@x/app", "version": "1.0.0", "dependencies": { "@x/core": "^1.0.0" } }"#,
        );
        write(
            &root.join("tools/config"),
            r#"{ "name": "@x/config", "private": true, "dependencies": { "@x/core": "^1.0.0" } }"#,
        );
        root
    }

    /// What pnpm 12 discovered on M2 from the root, measured: `pnpm list`'s
    /// entries, in its order, with no workspace found, since `pnpm root -w`
    /// does not read `package.json` `workspaces`.
    fn pnpm_12(root: &Path) -> Workspace {
        let real = fs::canonicalize(root).expect("canonical");
        let entry = |name: &str, version: Option<&str>, dir: &str| ListEntry {
            name: Some(name.to_owned()),
            version: version.map(str::to_owned),
            path: Some(real.join(dir).to_string_lossy().into_owned()),
            manifest: None,
        };
        let entries = [
            entry("root", None, ""),
            entry("@x/core", Some("1.0.0"), "packages/core"),
            entry("@x/config", None, "tools/config"),
            entry("@x/app", Some("1.0.0"), "packages/app"),
        ];
        workspace_from_projects(&entries, None, String::new(), &CatalogTable::empty(), &real)
            .expect("builds")
    }

    #[test]
    fn a_workspace_reads_as_pnpm_12_read_it_from_its_root_and_now_from_a_member() {
        let root = m2("m2");
        let reference = pnpm_12(&root);
        let npm = |name: &str| PackageId::new(Ecosystem::Npm, name);
        // pnpm found no workspace, so it kept no pass-through projects; the
        // private, unversioned `@x/config` is one, as ADR-0045 keeps them.
        let expected = reference
            .clone()
            .with_pass_through(vec![PassThrough {
                id: npm("@x/config"),
                dir: String::from("tools/config"),
                takes: vec![npm("@x/core")],
                taken_by: Vec::new(),
            }])
            .expect("pass-through");
        let mut listed: Vec<String> = reference.pnpm_projects().to_vec();
        listed.sort();
        for dialect in ALL {
            for start in [root.to_path_buf(), root.join("packages/app")] {
                let found = discover(&start, &root, dialect).expect("discovers");
                let mut projects = found.pnpm_projects().to_vec();
                projects.sort();
                assert_eq!(projects, listed, "{dialect:?} from {}", start.display());
                let expected = match dialect {
                    Dialect::YarnBerry => expected.clone().with_yarn_lock(),
                    Dialect::Npm | Dialect::YarnClassic => expected.clone(),
                };
                assert_eq!(
                    found.with_pnpm_projects(expected.pnpm_projects().to_vec()),
                    expected,
                    "{dialect:?} from {}",
                    start.display()
                );
            }
        }
    }

    #[test]
    fn a_package_in_no_workspace_is_discovered_alone() {
        let root = Fixture::new("npm-discover", "lone");
        write(&root, r#"{ "name": "solo", "version": "1.0.0" }"#);
        for dialect in ALL {
            let found = discover(&root, &root, dialect).expect("discovers");
            let names: Vec<&str> = found
                .packages()
                .map(|package| package.id().name.as_str())
                .collect();
            assert_eq!(names, ["solo"], "{dialect:?}");
        }
    }

    /// Measured: npm runs a package under a workspace that does not list it on
    /// its own; Berry and Classic refuse to.
    #[test]
    fn a_package_its_workspace_does_not_list_is_alone_for_npm_and_refused_by_yarn() {
        let root = m2("unlisted");
        write(
            &root.join("scripts/x"),
            r#"{ "name": "x", "version": "2.0.0" }"#,
        );
        let start = root.join("scripts/x");
        let found = discover(&start, &root, Dialect::Npm).expect("npm");
        let names: Vec<&str> = found
            .packages()
            .map(|package| package.id().name.as_str())
            .collect();
        assert_eq!(names, ["x"]);
        for dialect in [Dialect::YarnBerry, Dialect::YarnClassic] {
            let err = discover(&start, &root, dialect).expect_err("refused");
            assert!(
                matches!(err, DiscoverError::NotAWorkspace { .. }),
                "{dialect:?}: {err}"
            );
        }
    }

    /// Measured: from a member with its own `workspaces`, npm and Berry take
    /// the outer workspace.
    #[test]
    fn a_member_with_its_own_list_belongs_to_the_outer_workspace() {
        let root = m2("nested");
        write(
            &root.join("packages/inner"),
            r#"{ "name": "@x/inner", "version": "1.0.0", "workspaces": ["sub/*"] }"#,
        );
        for dialect in [Dialect::Npm, Dialect::YarnBerry] {
            let found = discover(&root.join("packages/inner"), &root, dialect).expect("discovers");
            assert!(
                found.pnpm_projects().iter().any(String::is_empty),
                "{dialect:?}"
            );
            assert!(
                found
                    .packages()
                    .any(|package| package.id().name == "@x/app"),
                "{dialect:?}"
            );
        }
    }

    /// Measured: npm, Berry and Classic all refuse two packages of one name.
    #[test]
    fn two_packages_of_one_name_are_refused() {
        let root = m2("duplicate");
        write(
            &root.join("tools/again"),
            r#"{ "name": "@x/core", "version": "2.0.0" }"#,
        );
        for dialect in ALL {
            let err = discover(&root, &root, dialect).expect_err("refused");
            assert!(
                matches!(&err, DiscoverError::DuplicateWorkspaceName { name, .. } if name == "@x/core"),
                "{dialect:?}: {err}"
            );
        }
    }

    /// A member that links back to the root, named or not, is refused; Berry,
    /// which follows members' own lists, meets it as a loop first. Measured:
    /// Berry refuses it; npm lists the root as its own member.
    #[cfg(unix)]
    #[test]
    fn a_member_linking_to_the_root_is_refused() {
        for (label, manifest) in [
            ("uproot", None),
            (
                "uproot-unnamed",
                Some(r#"{ "private": true, "workspaces": ["packages/*", "tools/*"] }"#),
            ),
        ] {
            let root = m2(label);
            if let Some(manifest) = manifest {
                write(&root, manifest);
            }
            std::os::unix::fs::symlink("..", root.join("packages/up")).expect("link");
            for dialect in [Dialect::Npm, Dialect::YarnClassic] {
                let err = discover(&root, &root, dialect).expect_err("refused");
                assert!(
                    matches!(&err, DiscoverError::InvalidMetadata { message } if message.contains("workspace root itself")),
                    "{label} {dialect:?}: {err}"
                );
            }
            let err = discover(&root, &root, Dialect::YarnBerry).expect_err("refused");
            assert!(
                matches!(err, DiscoverError::WorkspacesLinkLoop { .. }),
                "{label}: {err}"
            );
        }
    }

    /// Measured: npm and Classic skip a member whose manifest is `[]`, Berry
    /// lists it; none fails, and it is no package either way.
    #[test]
    fn a_manifest_that_is_not_an_object_is_no_package_and_one_that_is_not_a_file_is_refused() {
        let root = m2("array");
        fs::write(root.join("tools/config/package.json"), "[]").expect("manifest");
        for dialect in ALL {
            let found = discover(&root, &root, dialect).expect("discovers");
            assert!(found
                .packages()
                .all(|package| package.id().name != "@x/config"));
            assert!(found.pass_through().is_empty(), "{dialect:?}");
        }
        let root = m2("dir");
        let config = root.join("tools/config/package.json");
        fs::remove_file(&config).expect("unlink");
        fs::create_dir(&config).expect("mkdir");
        let err = discover(&root, &root, Dialect::Npm).expect_err("a directory");
        assert!(
            matches!(&err, DiscoverError::InvalidMetadata { message }
                if message.contains(&Path::new("config").join("package.json").display().to_string())),
            "{err}"
        );
    }

    /// A repeated top-level key is refused, as the typed read refuses it.
    #[test]
    fn a_manifest_repeating_a_field_is_refused() {
        let root = m2("repeated");
        write(
            &root.join("tools/odd"),
            r#"{ "name": "@x/odd", "version": "1.0.0", "dependencies": { "@x/core": "^1.0.0" }, "dependencies": {} }"#,
        );
        for dialect in ALL {
            let err = discover(&root, &root, dialect).expect_err("repeated");
            assert!(
                matches!(&err, DiscoverError::InvalidMetadata { message } if message.contains("duplicate field")),
                "{dialect:?}: {err}"
            );
        }
    }

    /// Measured with npm 11.21.3, Yarn 1.22.22 and 4.5.0.
    #[test]
    fn a_workspace_range_is_refused_where_its_manager_cannot_install_it() {
        for (field, refused) in [
            ("dependencies", [true, true, false]),
            ("devDependencies", [true, true, false]),
            ("optionalDependencies", [true, true, false]),
            ("peerDependencies", [true, false, false]),
        ] {
            let root = m2(&format!("protocol-{field}"));
            write(
                &root.join("packages/app"),
                &format!(
                    r#"{{ "name": "@x/app", "version": "1.0.0", "{field}": {{ "@x/core": "workspace:^" }} }}"#
                ),
            );
            for (dialect, refused) in [Dialect::Npm, Dialect::YarnClassic, Dialect::YarnBerry]
                .into_iter()
                .zip(refused)
            {
                match discover(&root, &root, dialect) {
                    Err(DiscoverError::WorkspaceProtocol { dependency, .. }) => {
                        assert!(refused, "{field} {dialect:?}: refused");
                        assert_eq!(dependency, "@x/core");
                    }
                    Ok(_) => assert!(!refused, "{field} {dialect:?}: accepted"),
                    Err(err) => panic!("{field} {dialect:?}: {err}"),
                }
            }
        }
    }

    #[test]
    fn project_fields_read_strings_and_refuse_every_other_value() {
        let dir = Path::new("pkg");
        let read =
            |body: &str| super::project_fields(&serde_json::from_str(body).expect("json"), dir);
        let field = |name: Option<&str>, version: Option<&str>| {
            (name.map(str::to_owned), version.map(str::to_owned))
        };
        for (body, want) in [
            (
                r#"{ "name": "a", "version": "1.0.0" }"#,
                field(Some("a"), Some("1.0.0")),
            ),
            (r#"{ "name": "a" }"#, field(Some("a"), None)),
            (r#"{ "name": null, "version": null }"#, field(None, None)),
            (
                r#"{ "name": "  ", "version": "1.0.0" }"#,
                field(None, Some("1.0.0")),
            ),
            ("{}", field(None, None)),
        ] {
            assert_eq!(read(body).expect(body), want, "{body}");
        }
        for body in [
            r#"{ "version": 1 }"#,
            r#"{ "name": 5 }"#,
            r#"{ "name": ["a"] }"#,
            r#"{ "version": true }"#,
        ] {
            assert!(
                matches!(read(body), Err(DiscoverError::InvalidMetadata { message }) if message.contains("is not a string")),
                "{body}"
            );
        }
    }

    /// Measured: Classic refuses a `name` or `version` that is not a string.
    #[test]
    fn a_name_or_version_that_is_not_a_string_is_refused() {
        for (label, body) in [
            ("numver", r#"{ "name": "@x/num", "version": 1 }"#),
            ("numname", r#"{ "name": 5, "version": "1.0.0" }"#),
        ] {
            let root = m2(label);
            write(&root.join("tools/odd"), body);
            for dialect in ALL {
                let err = discover(&root, &root, dialect).expect_err(label);
                assert!(
                    matches!(&err, DiscoverError::InvalidMetadata { message } if message.contains("is not a string")),
                    "{label} {dialect:?}: {err}"
                );
            }
        }
    }

    /// Measured: from below a package all three run as from the package.
    #[test]
    fn a_start_below_its_package_reads_as_the_package() {
        let root = m2("below");
        fs::create_dir_all(root.join("packages/app/src")).expect("mkdir");
        let reference = discover(&root, &root, Dialect::Npm).expect("root");
        for dialect in ALL {
            let found =
                discover(&root.join("packages/app/src"), &root, dialect).expect("discovers");
            assert_eq!(
                found.packages().count(),
                reference.packages().count(),
                "{dialect:?}"
            );
        }
    }

    #[test]
    fn a_lone_package_keeps_its_own_lock_directory_and_needs_a_version() {
        let root = Fixture::new("npm-discover", "lone-deep");
        write(
            &root.join("scripts/x"),
            r#"{ "name": "x", "version": "1.0.0" }"#,
        );
        for dialect in ALL {
            let found = discover(&root.join("scripts/x"), &root, dialect).expect("discovers");
            assert_eq!(
                found.lock(PackageManager::Pnpm).map(|lock| lock.dir()),
                Some("scripts/x"),
                "{dialect:?}"
            );
        }
        write(&root.join("scripts/y"), r#"{ "name": "y" }"#);
        let err = discover(&root.join("scripts/y"), &root, Dialect::Npm).expect_err("no version");
        assert!(
            matches!(&err, DiscoverError::InvalidMetadata { message } if message.contains("has a `version`")),
            "{err}"
        );
    }

    /// Measured: a start reached only through a member link resolves to its
    /// real directory, which npm runs alone and Berry and Classic refuse.
    #[cfg(unix)]
    #[test]
    fn a_start_reached_only_through_a_member_link_is_no_member() {
        let root = m2("linked-start");
        write(
            &root.join("elsewhere/l"),
            r#"{ "name": "l", "version": "1.0.0" }"#,
        );
        std::os::unix::fs::symlink("../elsewhere/l", root.join("packages/l")).expect("link");
        let start = root.join("packages/l");
        let names: Vec<String> = discover(&start, &root, Dialect::Npm)
            .expect("npm")
            .packages()
            .map(|package| package.id().name.clone())
            .collect();
        assert_eq!(names, ["l"]);
        for dialect in [Dialect::YarnBerry, Dialect::YarnClassic] {
            let err = discover(&start, &root, dialect).expect_err("refused");
            assert!(
                matches!(err, DiscoverError::NotAWorkspace { .. }),
                "{dialect:?}: {err}"
            );
        }
    }

    /// Measured: from a member with its own list, Classic takes that member as
    /// the root, and refuses it unless it is private.
    #[test]
    fn classic_takes_the_nearest_root_and_needs_it_private() {
        let root = m2("classic-nested");
        write(
            &root.join("packages/inner"),
            r#"{ "name": "@x/inner", "version": "1.0.0", "private": true, "workspaces": ["sub/*"] }"#,
        );
        write(
            &root.join("packages/inner/sub/s"),
            r#"{ "name": "@x/s", "version": "1.0.0" }"#,
        );
        let found =
            discover(&root.join("packages/inner"), &root, Dialect::YarnClassic).expect("inner");
        assert_eq!(
            found.lock(PackageManager::Pnpm).map(|lock| lock.dir()),
            Some("packages/inner")
        );
        write(
            &root.join("packages/inner"),
            r#"{ "name": "@x/inner", "version": "1.0.0", "workspaces": ["sub/*"] }"#,
        );
        let err = discover(&root.join("packages/inner"), &root, Dialect::YarnClassic)
            .expect_err("public");
        assert!(
            matches!(&err, DiscoverError::InvalidMetadata { message } if message.contains("private")),
            "{err}"
        );
    }

    /// Measured (M11) with the root listing `packages/*`, `packages/n/sub/*`
    /// and `packages/n/other/*`, and private `packages/n` listing `sub/*`: npm
    /// takes the nearest listing above the start, Berry the outermost, and
    /// Classic only the nearest, refusing when it does not list the start.
    #[test]
    fn each_manager_picks_its_workspace_among_overlapping_lists() {
        let root = Fixture::new("npm-discover", "overlap");
        write(
            &root,
            r#"{ "name": "root", "private": true, "workspaces": ["packages/*", "packages/n/sub/*", "packages/n/other/*"] }"#,
        );
        write(
            &root.join("packages/a"),
            r#"{ "name": "pa", "version": "1.0.0" }"#,
        );
        write(
            &root.join("packages/n"),
            r#"{ "name": "pn", "version": "1.0.0", "private": true, "workspaces": ["sub/*"] }"#,
        );
        write(
            &root.join("packages/n/sub/c"),
            r#"{ "name": "pc", "version": "1.0.0" }"#,
        );
        write(
            &root.join("packages/n/other/d"),
            r#"{ "name": "pd", "version": "1.0.0" }"#,
        );
        // (start, npm, Berry, Classic): the lock directory, or `None` refused.
        let cases: [(&str, Lock, Lock, Lock); 3] = [
            ("packages/n", Some(""), Some(""), Some("packages/n")),
            (
                "packages/n/sub/c",
                Some("packages/n"),
                Some(""),
                Some("packages/n"),
            ),
            ("packages/n/other/d", Some(""), Some(""), None),
        ];
        for (start, npm, berry, classic) in cases {
            for (dialect, want) in [
                (Dialect::Npm, npm),
                (Dialect::YarnBerry, berry),
                (Dialect::YarnClassic, classic),
            ] {
                let found = discover(&root.join(start), &root, dialect);
                match want {
                    Some(lock) => assert_eq!(
                        found
                            .expect("discovers")
                            .lock(PackageManager::Pnpm)
                            .map(|lock| lock.dir().to_owned()),
                        Some(lock.to_owned()),
                        "{start} {dialect:?}"
                    ),
                    None => assert!(
                        matches!(found, Err(DiscoverError::NotAWorkspace { .. })),
                        "{start} {dialect:?}"
                    ),
                }
            }
        }
    }

    /// Measured on Yarn 4.5.0: Berry's project is the nearest `yarn.lock`, else
    /// the outermost `package.json`, listing or not; a start it does not list
    /// is refused, naming that root.
    #[test]
    fn berry_takes_its_project_root_and_refuses_naming_it() {
        let root = Fixture::new("npm-discover", "berry-project");
        write(&root, r#"{ "name": "outer", "private": true }"#);
        write(
            &root.join("sub"),
            r#"{ "name": "sub", "private": true, "workspaces": ["packages/*"] }"#,
        );
        write(
            &root.join("sub/packages/a"),
            r#"{ "name": "pa", "version": "1.0.0" }"#,
        );
        let err = discover(&root.join("sub/packages/a"), &root, Dialect::YarnBerry)
            .expect_err("no lockfile");
        let real = fs::canonicalize(&root).expect("real");
        assert!(
            matches!(&err, DiscoverError::NotAWorkspace { root: refused, .. } if *refused == real),
            "{err}"
        );
        fs::write(root.join("sub/yarn.lock"), "").expect("lockfile");
        let found = discover(&root.join("sub/packages/a"), &root, Dialect::YarnBerry)
            .expect("project at sub");
        assert_eq!(
            found
                .lock(PackageManager::Pnpm)
                .map(|lock| lock.dir().to_owned()),
            Some(String::from("sub"))
        );
    }

    /// Measured on Yarn 4.5.0: a member's `yarn.lock` that links to nothing
    /// is no project boundary, where a real one makes the member its own.
    #[cfg(unix)]
    #[test]
    fn berry_looks_past_a_yarn_lock_linking_to_nothing() {
        let root = m2("berry-dangling-lock");
        fs::write(root.join("yarn.lock"), "__metadata:\n  version: 8\n").expect("lock");
        std::os::unix::fs::symlink("nowhere", root.join("packages/app/yarn.lock")).expect("link");
        let found = discover(&root.join("packages/app"), &root, Dialect::YarnBerry)
            .expect("the whole workspace");
        let whole = discover(&root, &root, Dialect::YarnBerry).expect("from the root");
        assert_eq!(found, whole);
        fs::remove_file(root.join("packages/app/yarn.lock")).expect("unlink");
        std::os::unix::fs::symlink("nowhere", root.join("packages/yarn.lock")).expect("link");
        let above = discover(&root.join("packages/app"), &root, Dialect::YarnBerry)
            .expect("past a dangling lock above the start");
        assert_eq!(above, whole);
    }

    /// Berry's search for its project root judges a linked `yarn.lock`
    /// before it follows it.
    #[cfg(unix)]
    #[test]
    fn berry_judges_a_linked_yarn_lock() {
        let root = m2("berry-linked-lock");
        fs::write(root.join("away.lock"), "__metadata:\n  version: 8\n").expect("lock");
        std::os::unix::fs::symlink("../../away.lock", root.join("packages/app/yarn.lock"))
            .expect("link");
        let real = fs::canonicalize(&root).expect("real");
        let mut judged = Vec::new();
        let err = discover_npm(
            &root.join("packages/app"),
            &root,
            Dialect::YarnBerry,
            &mut |link: &Path| {
                judged.push(link.to_path_buf());
                Err(DiscoverError::InvalidMetadata {
                    message: String::from("refused"),
                })
            },
        )
        .expect_err("refused");
        assert!(
            matches!(&err, DiscoverError::InvalidMetadata { message } if message == "refused"),
            "{err}"
        );
        assert_eq!(judged, [real.join("packages/app/yarn.lock")]);
    }

    /// A repository root that cannot be resolved is a look that did not
    /// finish, not a start outside it.
    #[test]
    fn an_unresolvable_repository_root_is_unverified() {
        let root = m2("missing-root");
        let err = discover(&root.join("packages/app"), &root.join("gone"), Dialect::Npm)
            .expect_err("missing root");
        assert!(err.is_unverified(), "{err}");
    }

    /// A member's `private` must be a boolean or `null`: npm publish reads
    /// other values by JavaScript truthiness and pnpm's listing counts only
    /// `true` (measured), so oakum refuses rather than picking one.
    #[test]
    fn a_private_npm_and_pnpm_read_differently_is_refused() {
        for (private, refused) in [
            ("true", false),
            ("false", false),
            ("null", false),
            ("1", true),
            (r#""true""#, true),
            (r#""""#, true),
        ] {
            let root = m2(&format!("private-{}", private.replace('"', "q")));
            write(
                &root.join("packages/core"),
                &format!(r#"{{ "name": "@x/core", "version": "1.0.0", "private": {private} }}"#),
            );
            let found = discover(&root, &root, Dialect::Npm);
            match (found, refused) {
                (Ok(_), false) => {}
                (Err(DiscoverError::InvalidMetadata { message }), true) => assert!(
                    message.contains(&format!("`private` is `{private}`"))
                        && message.contains("write `true` or `false`"),
                    "{private}: {message}"
                ),
                (other, _) => panic!("{private}: {other:?}"),
            }
        }
    }

    /// An unversioned member is refused on the same `private` a versioned one
    /// is, not kept with its edges dropped.
    #[test]
    fn an_unversioned_member_with_an_unread_private_is_refused() {
        let root = m2("private-unversioned");
        write(
            &root.join("packages/glue"),
            r#"{ "name": "glue", "private": "false", "dependencies": { "@x/core": "1.0.0" } }"#,
        );
        let found = discover(&root, &root, Dialect::Npm);
        assert!(
            matches!(&found, Err(DiscoverError::InvalidMetadata { message }) if message.contains("`private` is `\"false\"`")),
            "{found:?}"
        );
    }

    /// A member linked to a directory whose real path is not UTF-8 is refused,
    /// not recorded under a path with the bytes replaced. Linux only: APFS
    /// cannot name such a directory.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_member_whose_real_path_is_not_utf8_is_refused() {
        use std::os::unix::ffi::OsStrExt;

        let root = m2("not-utf8");
        let real = root.join(std::ffi::OsStr::from_bytes(b"real-\xff"));
        write(&real, r#"{ "name": "odd", "version": "1.0.0" }"#);
        std::os::unix::fs::symlink(&real, root.join("tools/odd")).expect("link");
        let found = discover(&root, &root, Dialect::Npm);
        assert!(
            matches!(&found, Err(DiscoverError::InvalidMetadata { message }) if message.contains("not valid UTF-8")),
            "{found:?}"
        );
    }

    /// An unversioned root is in no edge, so a `private` Classic accepts by
    /// truthiness is not typed and refused.
    #[test]
    fn an_unversioned_root_is_left_untyped() {
        let root = m2("private-root");
        write(
            &root,
            r#"{ "name": "root", "private": "false", "workspaces": ["packages/*", "tools/*"] }"#,
        );
        let found = discover(&root, &root, Dialect::YarnClassic);
        assert!(found.is_ok(), "{found:?}");
    }

    /// Measured: Classic reads `private` as JavaScript does.
    #[test]
    fn classic_reads_private_as_javascript_does() {
        for (value, accepted) in [
            ("true", true),
            (r#""false""#, true),
            ("1", true),
            ("0", false),
            (r#""""#, false),
            ("false", false),
        ] {
            let root = Fixture::new("npm-discover", "private");
            write(
                &root,
                &format!(
                    r#"{{ "name": "root", "private": {value}, "workspaces": ["packages/*"] }}"#
                ),
            );
            write(
                &root.join("packages/a"),
                r#"{ "name": "pa", "version": "1.0.0" }"#,
            );
            for start in [root.to_path_buf(), root.join("packages/a")] {
                let found = discover(&start, &root, Dialect::YarnClassic);
                assert_eq!(
                    found.is_ok(),
                    accepted,
                    "private {value} from {}",
                    start.display()
                );
            }
        }
    }

    /// The members of a nested workspace reached through a link are reached
    /// through it too, so a start in its real directory is no member.
    #[cfg(unix)]
    #[test]
    fn a_member_of_a_linked_nested_workspace_is_no_member_from_its_real_directory() {
        let root = m2("linked-nested");
        write(
            &root.join("elsewhere/inner"),
            r#"{ "name": "@x/inner", "version": "1.0.0", "workspaces": ["sub/*"] }"#,
        );
        write(
            &root.join("elsewhere/inner/sub/s"),
            r#"{ "name": "@x/s", "version": "1.0.0" }"#,
        );
        std::os::unix::fs::symlink("../elsewhere/inner", root.join("packages/inner"))
            .expect("link");
        let err = discover(
            &root.join("elsewhere/inner/sub/s"),
            &root,
            Dialect::YarnBerry,
        )
        .expect_err("refused");
        assert!(matches!(err, DiscoverError::NotAWorkspace { .. }), "{err}");
    }

    /// The link check judges an ancestor's linked `package.json` before the
    /// root search reads it.
    #[cfg(unix)]
    #[test]
    fn an_ancestor_manifest_link_is_judged_before_it_is_read() {
        let root = m2("ancestor-link");
        fs::rename(root.join("package.json"), root.join("real.json")).expect("move");
        std::os::unix::fs::symlink("real.json", root.join("package.json")).expect("link");
        let err = discover_npm(
            &root.join("packages/app"),
            &root,
            Dialect::Npm,
            &mut |link: &Path| {
                if link.ends_with("package.json")
                    && link.parent() == Some(&*fs::canonicalize(&root).expect("real"))
                {
                    Err(DiscoverError::WorkspacesLinkLoop {
                        link: link.to_path_buf(),
                    })
                } else {
                    Ok(())
                }
            },
        )
        .expect_err("judged");
        assert!(
            matches!(err, DiscoverError::WorkspacesLinkLoop { .. }),
            "{err}"
        );
    }
}
