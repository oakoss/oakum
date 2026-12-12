//! A Cargo workspace's root files compared: its `Cargo.toml` and `Cargo.lock`
//! for [`root_changes`], each side read through its own links.

use std::collections::BTreeMap;

use oakum::manifest::{root_changes, RootFile, RootFiles};
use oakum::plan::{Package, PackageId, PackageManager, Reading, Workspace, WorkspaceFileKind};

use super::super::git::{Commit, Followed, Git};
use super::super::CliError;
use super::{cargo_packages, RootReach};

/// `manifest` and `lock` are where the root files lead now, which a diff
/// names; `in_place` is where they sit, which an earlier side is read
/// through, its own links followed there.
#[derive(Debug)]
pub(super) struct Paths {
    pub(super) manifest: String,
    pub(super) lock: String,
    in_place: (String, String),
}

impl Paths {
    pub(super) fn of(workspace: &Workspace) -> Option<Self> {
        let cargo = |reading| {
            let (mut manifest, mut lock) = (None, None);
            for file in workspace.workspace_files(reading) {
                match (file.manager, file.kind) {
                    (PackageManager::Cargo, WorkspaceFileKind::Manifest) => {
                        manifest = Some(file.path);
                    }
                    (PackageManager::Cargo, WorkspaceFileKind::Lock) => {
                        lock = Some(file.path);
                    }
                    _ => {}
                }
            }
            manifest.zip(lock)
        };
        let (manifest, lock) = cargo(Reading::Followed)?;
        Some(Self {
            manifest,
            lock,
            in_place: cargo(Reading::InPlace)?,
        })
    }

    pub(super) fn in_place<'a>(&'a self, path: &'a str) -> &'a str {
        if path == self.manifest {
            &self.in_place.0
        } else if path == self.lock {
            &self.in_place.1
        } else {
            path
        }
    }

    pub(super) fn linked(&self, path: &str) -> bool {
        path != self.in_place(path)
    }

    pub(super) fn path(&self, file: RootFile) -> &str {
        match file {
            RootFile::Manifest => &self.manifest,
            RootFile::Lock => &self.lock,
        }
    }
}

/// `texts` holds one entry per `wanted` path; a root file not wanted reads as
/// absent on both sides, which compares as unchanged.
fn side<'a>(paths: &Paths, wanted: &[&str], texts: &'a [Option<String>]) -> RootFiles<'a> {
    let text = |path: &str| {
        wanted
            .iter()
            .position(|wanted| *wanted == path)
            .and_then(|at| texts[at].as_deref())
    };
    RootFiles {
        manifest: text(&paths.manifest),
        lock: text(&paths.lock),
    }
}

/// The later side of a comparison, for reading the Cargo root files through
/// that side's own links.
pub(super) enum Head<'a> {
    Commit(&'a Commit),
    /// A file in `on_disk` is read by `read_disk`, a linked root file as
    /// [`root_files_read`] says, any other at `commit`.
    Worktree {
        commit: &'a Commit,
        on_disk: &'a [String],
        read_disk: &'a dyn Fn(&str) -> Result<Option<String>, CliError>,
    },
}

pub(super) fn compare_cargo(
    git: &Git,
    workspace: &Workspace,
    base: &Commit,
    changed: &[String],
    head: &Head<'_>,
) -> Result<RootReach, CliError> {
    // An empty list is a merge's: read through its first parent, a link would
    // credit it with the merged branch's lock change.
    let Some(paths) = Paths::of(workspace).filter(|_| !changed.is_empty()) else {
        return Ok(RootReach::default());
    };
    let listed = |path: &str| {
        changed
            .iter()
            .any(|changed| changed == path || changed == paths.in_place(path))
    };
    // A link is read on both sides whatever the diff names: a link along its
    // chain retargeted, or a file it led to then, changes what cargo read,
    // and neither is a path known here. One that reads the same changed nothing.
    let wanted: Vec<&str> = [paths.manifest.as_str(), paths.lock.as_str()]
        .into_iter()
        .filter(|path| paths.linked(path) || listed(path))
        .collect();
    if wanted.is_empty() {
        return Ok(RootReach::default());
    }
    let (base_reads, head_reads) = root_files_read(git, base, head, &paths, &wanted)?;
    let mut kept = Vec::new();
    let (mut base_texts, mut head_texts) = (Vec::new(), Vec::new());
    for ((path, base), head) in wanted.into_iter().zip(base_reads).zip(head_reads) {
        let named = listed(path);
        // Unnamed and unfollowable on both sides, a link is left unread, as an
        // unnamed root file in place is.
        if !named && base.is_err() && head.is_err() {
            continue;
        }
        let (base, head) = (base?, head?);
        if named || base != head {
            kept.push(path);
            base_texts.push(base);
            head_texts.push(head);
        }
    }
    let wanted = kept;
    if wanted.is_empty() {
        return Ok(RootReach::default());
    }
    // The manifest comparison reads these only to skip `version`'s own
    // retarget, so an unread base there skips nothing.
    let base_members = if wanted.contains(&paths.lock.as_str()) {
        declared_at(git, workspace, base)?
    } else {
        declared_at(git, workspace, base).unwrap_or_default()
    };
    let found = root_changes(
        workspace,
        &base_members,
        side(&paths, &wanted, &base_texts),
        side(&paths, &wanted, &head_texts),
    )
    .map_err(|err| {
        CliError::unverified(format!(
            "unverified: `{}` does not parse on one side of the comparison, so what it changed is unknown: {}",
            paths.path(err.file),
            err.message
        ))
    })?;
    Ok(RootReach {
        changes: found,
        paths: Some(paths),
        ..RootReach::default()
    })
}

/// One side's text of a root file, or why that side's link could not be
/// followed, which is `unverified`.
type SideText = Result<Option<String>, CliError>;

/// The root files each side holds, read where they sit and through that
/// side's own links: today's link would otherwise send an earlier commit to a
/// file it never read. Both commits are read by one child; the outer error is
/// a read that did not happen.
fn root_files_read(
    git: &Git,
    base: &Commit,
    head: &Head<'_>,
    paths: &Paths,
    wanted: &[&str],
) -> Result<(Vec<SideText>, Vec<SideText>), CliError> {
    let head_commit = match head {
        Head::Commit(commit) | Head::Worktree { commit, .. } => *commit,
    };
    // Followed always: whether a side holds a link is its own, so a link
    // removed since still leads somewhere at the base.
    let queries: Vec<(&Commit, &str)> = [base, head_commit]
        .into_iter()
        .flat_map(|commit| {
            wanted
                .iter()
                .map(move |path| (commit, paths.in_place(path)))
        })
        .collect();
    let mut texts: Vec<SideText> = queries
        .iter()
        .zip(git.followed_blobs(&queries)?)
        .map(|((commit, path), followed)| followed_text(commit, path, followed))
        .collect();
    let mut head_texts = texts.split_off(wanted.len());
    if let Head::Worktree {
        on_disk, read_disk, ..
    } = head
    {
        for (path, text) in wanted.iter().zip(&mut head_texts) {
            let in_place = paths.in_place(path);
            // A link git follows at `HEAD` is read where it leads on disk,
            // since a link along its chain may have changed there.
            if (paths.linked(path) && text.is_ok())
                || on_disk
                    .iter()
                    .any(|listed| listed == path || listed == in_place)
            {
                *text = Ok(read_disk(in_place)?);
            }
        }
    }
    Ok((texts, head_texts))
}

fn followed_text(commit: &Commit, path: &str, followed: Followed) -> SideText {
    match followed {
        Followed::File(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| {
            CliError::unverified(format!(
                "unverified: `{path}` at {} is not UTF-8, so what it changed is unknown",
                commit.as_str()
            ))
        }),
        Followed::Absent => Ok(None),
        Followed::Dangling => Err(CliError::unverified(format!(
            "unverified: `{path}` at {} is a link to no file there, so what it changed is unknown",
            commit.as_str()
        ))),
        Followed::Unfollowed(why) => Err(CliError::unverified(format!(
            "unverified: `{path}` at {} could not be read as a file ({why}), so what it changed is unknown",
            commit.as_str()
        ))),
    }
}

/// Each Cargo member as cargo reads it at `base`, run from the directory
/// HEAD's discovery ran from; none when the base holds no Cargo workspace.
pub(in crate::cli) fn declared_at(
    git: &Git,
    workspace: &Workspace,
    base: &Commit,
) -> Result<BTreeMap<PackageId, Package>, CliError> {
    let root = git.root();
    let start = super::super::workspace::cargo_start(root);
    let members: Vec<(&str, &str)> = cargo_packages(workspace)
        .map(|package| (package.manifest_dir(), package.id().name.as_str()))
        .collect();
    Ok(
        super::super::base_tree::base_workspace(git, base, &start, root, &members)?
            .map(|workspace| {
                cargo_packages(&workspace)
                    .map(|package| (package.id().clone(), package.clone()))
                    .collect()
            })
            .unwrap_or_default(),
    )
}
