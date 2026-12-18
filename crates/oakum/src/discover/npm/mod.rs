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
#[expect(
    clippy::disallowed_methods,
    reason = "walks the workspace root's directories and reads members' package.json"
)]
mod workspaces;

pub use globs::Dialect;
use map::{CatalogTable, PackageManifest};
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
}
