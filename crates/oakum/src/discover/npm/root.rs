//! Which directory above a package is its workspace root, chosen as each
//! manager chooses it ([`RootChoice`]). A start reached only through a member
//! link is no member, as all three managers resolve the real directory
//! (measured).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::globs::{Dialect, RootChoice};
use super::workspaces::{
    canonical, holds_manifest, list_members, read_manifest, root_workspaces, spelled,
};
use crate::discover::DiscoverError;

/// A workspace root and its members.
type Found = (PathBuf, Vec<PathBuf>);

/// The nearest directory from `start` up to `repository_root` holding a
/// `package.json`, where npm and Yarn run as from `start`.
pub(super) fn nearest_package<E: From<DiscoverError>>(
    start: &Path,
    repository_root: &Path,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<Option<PathBuf>, E> {
    for dir in up_to(start, repository_root) {
        if holds_manifest(dir, follow)? {
            return Ok(Some(dir.to_path_buf()));
        }
    }
    Ok(None)
}

/// The workspace the package at `start` belongs to; `None` for a lone
/// package. Each directory read on the way has its `package.json` link judged
/// and its `workspaces` read, nearest first, only as far as the choice needs.
///
/// # Errors
///
/// As [`super::workspace_members`]; under Yarn, a `start` the chosen root does
/// not list, naming that root (npm runs it alone); under Classic, a root whose
/// `private` is not truthy.
pub(super) fn find_root<E: From<DiscoverError>>(
    start: &Path,
    repository_root: &Path,
    dialect: Dialect,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<Option<Found>, E> {
    match dialect.rules().root {
        RootChoice::NearestListing => nearest_listing(start, repository_root, dialect, follow),
        RootChoice::Project => project(start, repository_root, dialect, follow),
        RootChoice::Nearest => nearest(start, repository_root, dialect, follow),
    }
}

fn nearest_listing<E: From<DiscoverError>>(
    start: &Path,
    repository_root: &Path,
    dialect: Dialect,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<Option<Found>, E> {
    let mut own_list = None;
    for dir in up_to(start, repository_root) {
        holds_manifest(dir, follow)?;
        match root_workspaces(dir)? {
            Some(entries) if dir == start => own_list = Some(entries),
            Some(entries) => {
                if let Some(found) = lists(dir, &entries, start, dialect, follow)? {
                    return Ok(Some((dir.to_path_buf(), found)));
                }
            }
            None => {}
        }
    }
    match own_list {
        Some(entries) => Ok(lists(start, &entries, start, dialect, follow)?
            .map(|found| (start.to_path_buf(), found))),
        None => Ok(None),
    }
}

fn project<E: From<DiscoverError>>(
    start: &Path,
    repository_root: &Path,
    dialect: Dialect,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<Option<Found>, E> {
    let mut project = None;
    for dir in up_to(start, repository_root) {
        let has_manifest = holds_manifest(dir, follow)?;
        root_workspaces(dir)?;
        if has_manifest {
            project = Some(dir.to_path_buf());
        }
        if lockfile_in(dir)? {
            project = Some(dir.to_path_buf());
            break;
        }
    }
    let Some(project) = project else {
        return Ok(None);
    };
    match root_workspaces(&project)? {
        Some(entries) => match lists(&project, &entries, start, dialect, follow)? {
            Some(found) => Ok(Some((project, found))),
            None => Err(not_a_workspace(start, &project).into()),
        },
        None if project == start => Ok(None),
        None => Err(not_a_workspace(start, &project).into()),
    }
}

fn nearest<E: From<DiscoverError>>(
    start: &Path,
    repository_root: &Path,
    dialect: Dialect,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<Option<Found>, E> {
    for dir in up_to(start, repository_root) {
        holds_manifest(dir, follow)?;
        if let Some(entries) = root_workspaces(dir)? {
            return match lists(dir, &entries, start, dialect, follow)? {
                Some(found) => Ok(Some((dir.to_path_buf(), found))),
                None => Err(not_a_workspace(start, dir).into()),
            };
        }
    }
    Ok(None)
}

/// `start` and each directory above it, up to `repository_root`.
fn up_to<'a>(start: &'a Path, repository_root: &Path) -> Vec<&'a Path> {
    let mut dirs = Vec::new();
    for dir in start.ancestors() {
        dirs.push(dir);
        if dir == repository_root {
            break;
        }
    }
    dirs
}

fn not_a_workspace(start: &Path, root: &Path) -> DiscoverError {
    DiscoverError::NotAWorkspace {
        dir: start.to_path_buf(),
        root: root.to_path_buf(),
    }
}

/// Whether `dir` holds a `yarn.lock`, which marks Berry's project root.
fn lockfile_in(dir: &Path) -> Result<bool, DiscoverError> {
    let lock = dir.join("yarn.lock");
    match fs::symlink_metadata(&lock) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(DiscoverError::Unread { path: lock, source }),
    }
}

/// `dir`'s members when it is `start` or lists `start` through no link.
fn lists<E: From<DiscoverError>>(
    dir: &Path,
    entries: &[String],
    start: &Path,
    dialect: Dialect,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<Option<Vec<PathBuf>>, E> {
    let found = list_members(dir, entries, dialect, follow)?;
    let mut member = dir == start;
    for listed in &found {
        member |= !listed.linked && canonical(&listed.dir)? == start;
    }
    if !member {
        return Ok(None);
    }
    if dialect.rules().requires_private_root && !is_private(dir)? {
        return Err(DiscoverError::InvalidMetadata {
            message: format!(
                "{}: Yarn Classic reads `workspaces` only in a package whose `private` is truthy",
                dir.join("package.json").display()
            ),
        }
        .into());
    }
    Ok(Some(spelled(found, dialect)?))
}

/// `private` read as JavaScript reads it, as Yarn Classic does (measured:
/// `"false"` and `1` pass, `0` and `""` fail).
fn is_private(dir: &Path) -> Result<bool, DiscoverError> {
    Ok(
        match read_manifest(dir)?
            .as_ref()
            .and_then(|manifest| manifest.get("private"))
        {
            None | Some(Value::Null | Value::Bool(false)) => false,
            Some(Value::String(text)) => !text.is_empty(),
            Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
            Some(_) => true,
        },
    )
}
