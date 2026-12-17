//! Both sides of a workspace's root files, read for the comparisons in
//! ADR-0039, and what a change to them reached: a Cargo workspace's in
//! [`cargo`], a pnpm workspace's in [`pnpm`].

use std::collections::{BTreeMap, BTreeSet};

use oakum::manifest::{RootChanges, RootFile, RootReason};
use oakum::plan::{Ecosystem, Package, PackageId, PackageManager, UnreadManifests, Workspace};
use oakum::state::Through;

use super::dependency_updates::Ask;
use super::git::{Commit, Git};
use super::CliError;

mod cargo;
mod pnpm;

pub(super) use cargo::declared_at;
use cargo::{compare_cargo, Head, Paths};
use pnpm::{catalog_reach, lock_reach};

/// What a change to the root files reached; empty when neither changed.
#[derive(Debug, Default)]
pub(super) struct RootReach {
    changes: RootChanges,
    paths: Option<Paths>,
    /// Each npm member a pnpm root file reached, with what reached it.
    pnpm: BTreeMap<PackageId, BTreeSet<Through>>,
    /// Counts only toward the packages that build it in ([`built_into`]).
    locked: BTreeMap<PackageId, BTreeSet<LockedEntry>>,
}

/// A `pnpm-lock.yaml` entry that moved under `importer`, which is the member
/// it reached or, through the projects `via` names, an unversioned project
/// that member links to.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct LockedEntry {
    file: String,
    importer: String,
    via: Vec<String>,
    /// The project with no version that owns `importer`, by its own name: a
    /// link may name it by an alias, and its declared notes use this one.
    project: Option<String>,
    name: String,
}

impl LockedEntry {
    fn through(&self) -> Through {
        let mut name = self.via.join(" > ");
        if !name.is_empty() {
            name.push_str(" > ");
        }
        name.push_str(&self.name);
        Through {
            file: self.file.clone(),
            name,
        }
    }
}

/// A lockfile row or entry a change reached `origin` through. `owner` names
/// the package that locks `name`.
pub(super) struct LockHit {
    pub(super) origin: PackageId,
    pub(super) owner: String,
    pub(super) lock: HitLock,
    pub(super) name: String,
}

pub(super) enum HitLock {
    Cargo,
    /// `importer` locks the entry; `through` is the unversioned project
    /// `origin` links to on the way there, if any.
    Pnpm {
        importer: String,
        through: Option<String>,
    },
}

/// What a root change reached a member through, for ADR-0040's classification.
#[derive(Debug)]
pub(super) enum Reason<'a> {
    /// A `[workspace.dependencies]` or catalog entry, by its key.
    Entry(&'a str),
    /// A lockfile row.
    Locked,
    Other,
}

impl RootReach {
    /// The packages to walk [`fn@oakum::plan::reach`] from, split by what their
    /// reasons ask: the members a root change named, the build-resolving
    /// packages a lock change reached, and for a workspace-wide one every
    /// Cargo package `managed` accepts, which always asks for intent.
    pub(super) fn changed(
        &self,
        workspace: &Workspace,
        managed: impl Fn(&Package) -> bool,
        ask: impl Fn(&PackageId, &Reason<'_>) -> Ask,
    ) -> Result<BTreeMap<PackageId, Ask>, UnreadManifests> {
        let mut out: BTreeMap<PackageId, Ask> = BTreeMap::new();
        let mut add = |id: PackageId, asked: Ask| {
            let at = out.entry(id).or_insert(Ask::Nothing);
            *at = (*at).max(asked);
        };
        let strongest = |id: &PackageId, reasons: &mut dyn Iterator<Item = Reason<'_>>| {
            reasons
                .map(|reason| ask(id, &reason))
                .max()
                .unwrap_or(Ask::Intent)
        };
        for (id, reasons) in &self.changes.members {
            add(
                id.clone(),
                strongest(id, &mut reasons.iter().map(cargo_reason)),
            );
            if reasons.iter().any(|reason| reason.file == RootFile::Lock) {
                let asked = strongest(id, &mut std::iter::once(Reason::Locked));
                for build in builds_above(workspace, id, &managed)? {
                    add(build, asked);
                }
            }
        }
        for (id, reasons) in &self.pnpm {
            add(
                id.clone(),
                strongest(
                    id,
                    &mut reasons.iter().map(|through| Reason::Entry(&through.name)),
                ),
            );
        }
        for (origin, reasons) in &self.locked {
            let asked = strongest(origin, &mut reasons.iter().map(|_| Reason::Locked));
            for id in built_into(workspace, origin, &managed)? {
                add(id, asked);
            }
        }
        if !self.changes.everywhere.is_empty() {
            for package in cargo_packages(workspace).filter(|package| managed(package)) {
                add(package.id().clone(), Ask::Intent);
            }
        }
        Ok(out)
    }

    /// Each lockfile row or entry a change reached a package through:
    /// `Cargo.lock` by member, `pnpm-lock.yaml` by importer.
    pub(super) fn lock_hits(&self) -> Vec<LockHit> {
        let cargo = self.changes.members.iter().flat_map(|(id, reasons)| {
            reasons
                .iter()
                .filter(|reason| reason.file == RootFile::Lock)
                .map(move |reason| LockHit {
                    origin: id.clone(),
                    owner: id.name.clone(),
                    lock: HitLock::Cargo,
                    name: reason.name.clone(),
                })
        });
        let pnpm = self.locked.iter().flat_map(|(id, entries)| {
            entries.iter().map(move |entry| LockHit {
                origin: id.clone(),
                owner: entry
                    .project
                    .as_ref()
                    .or(entry.via.last())
                    .unwrap_or(&id.name)
                    .clone(),
                lock: HitLock::Pnpm {
                    importer: entry.importer.clone(),
                    through: entry.via.first().cloned(),
                },
                name: entry.name.clone(),
            })
        });
        cargo.chain(pnpm).collect()
    }

    /// The members a root change named, each needing a verdict.
    pub(super) fn named(&self) -> impl Iterator<Item = PackageId> + '_ {
        self.changes
            .members
            .keys()
            .chain(self.pnpm.keys())
            .chain(self.locked.keys())
            .cloned()
    }

    /// Each managed package a root change reached, with every reason that
    /// reached it: a lock row through one internal crate and a manifest entry
    /// through another both land on the package that ships them.
    pub(super) fn through(
        &self,
        workspace: &Workspace,
        managed: impl Fn(&Package) -> bool,
    ) -> Result<BTreeMap<PackageId, Vec<Through>>, UnreadManifests> {
        let mut out: BTreeMap<PackageId, BTreeSet<Through>> = BTreeMap::new();
        for (origin, reasons) in &self.pnpm {
            for hit in oakum::plan::reach(workspace, [origin], &managed)?
                .managed
                .into_keys()
            {
                out.entry(hit).or_default().extend(reasons.iter().cloned());
            }
        }
        for (origin, entries) in &self.locked {
            for hit in built_into(workspace, origin, &managed)? {
                out.entry(hit)
                    .or_default()
                    .extend(entries.iter().map(LockedEntry::through));
            }
        }
        let Some(paths) = &self.paths else {
            return Ok(out
                .into_iter()
                .map(|(id, through)| (id, through.into_iter().collect()))
                .collect());
        };
        let through = |reason: &RootReason| Through {
            file: paths.path(reason.file).to_owned(),
            name: reason.name.clone(),
        };
        for (origin, reasons) in &self.changes.members {
            for hit in oakum::plan::reach(workspace, [origin], &managed)?
                .managed
                .into_keys()
            {
                out.entry(hit)
                    .or_default()
                    .extend(reasons.iter().map(through));
            }
            let locked = || {
                reasons
                    .iter()
                    .filter(|reason| reason.file == RootFile::Lock)
                    .map(through)
            };
            if locked().next().is_some() {
                for hit in builds_above(workspace, origin, &managed)? {
                    out.entry(hit).or_default().extend(locked());
                }
            }
        }
        if !self.changes.everywhere.is_empty() {
            for package in cargo_packages(workspace).filter(|package| managed(package)) {
                out.entry(package.id().clone())
                    .or_default()
                    .extend(self.changes.everywhere.iter().map(through));
            }
        }
        Ok(out
            .into_iter()
            .map(|(id, through)| (id, through.into_iter().collect()))
            .collect())
    }
}

fn cargo_reason(reason: &RootReason) -> Reason<'_> {
    match reason.file {
        RootFile::Lock => Reason::Locked,
        RootFile::Manifest => reason
            .name
            .strip_prefix("[workspace.dependencies] ")
            .map_or(Reason::Other, Reason::Entry),
    }
}

/// Managed build-resolving packages at or above `origin` along runtime edges,
/// past managed libraries too: a published library ships no lockfile, a build
/// bakes in what it resolved.
fn built_into(
    workspace: &Workspace,
    origin: &PackageId,
    managed: impl Fn(&Package) -> bool,
) -> Result<BTreeSet<PackageId>, UnreadManifests> {
    let mut seen = BTreeSet::from([origin.clone()]);
    let mut queue = std::collections::VecDeque::from([origin.clone()]);
    let mut out = BTreeSet::new();
    while let Some(at) = queue.pop_front() {
        if let Some(package) = workspace.get(&at) {
            if managed(package) && oakum::plan::takes_build_rule(package) {
                out.insert(at.clone());
            }
        }
        for (dependent, _) in workspace.runtime_dependent_nodes(&at)? {
            if seen.insert(dependent.clone()) {
                queue.push_back(dependent);
            }
        }
    }
    Ok(out)
}

/// The builds [`built_into`] finds above a member a `Cargo.lock` row reached
/// that [`fn@oakum::plan::reach`] from it does not, as past a managed library.
fn builds_above(
    workspace: &Workspace,
    member: &PackageId,
    managed: impl Fn(&Package) -> bool,
) -> Result<BTreeSet<PackageId>, UnreadManifests> {
    let reached = oakum::plan::reach(workspace, [member], &managed)?.managed;
    Ok(built_into(workspace, member, &managed)?
        .into_iter()
        .filter(|id| !reached.contains_key(id))
        .collect())
}

/// The managed packages a lock hit on `origin` reaches, each with the
/// managed library it was reached past, if any: for Cargo, those
/// [`fn@oakum::plan::reach`] reaches and the builds above them; for pnpm, the
/// builds that take it in, as [`RootReach::changed`] counts them.
pub(super) fn lock_targets(
    workspace: &Workspace,
    origin: &PackageId,
    managed: impl Fn(&Package) -> bool,
) -> Result<BTreeMap<PackageId, Option<PackageId>>, UnreadManifests> {
    let mut out: BTreeMap<PackageId, Option<PackageId>> = BTreeMap::new();
    match origin.ecosystem {
        Ecosystem::Cargo => {
            let reached: Vec<PackageId> = oakum::plan::reach(workspace, [origin], &managed)?
                .managed
                .into_keys()
                .collect();
            for library in &reached {
                out.insert(library.clone(), None);
            }
            for library in &reached {
                for build in built_into(workspace, library, &managed)? {
                    out.entry(build).or_insert_with(|| Some(library.clone()));
                }
            }
        }
        Ecosystem::Npm => {
            let origin_managed = workspace.get(origin).is_some_and(&managed);
            for build in built_into(workspace, origin, &managed)? {
                let via = (build != *origin && origin_managed).then(|| origin.clone());
                out.insert(build, via);
            }
        }
    }
    Ok(out)
}

/// Whether `changed` lists a root file a comparison reads, or a root file is a
/// link, which [`compare_cargo`] reads whatever a non-empty diff names; asked
/// before the reads that compare them.
pub(super) fn touched(workspace: &Workspace, changed: &[String]) -> bool {
    let listed = |wanted: &str| changed.iter().any(|path| path == wanted);
    Paths::of(workspace).is_some_and(|paths| {
        [&paths.manifest, &paths.lock]
            .into_iter()
            .any(|path| paths.linked(path) || listed(path) || listed(paths.in_place(path)))
    }) || workspace.catalog_file().is_some_and(listed)
        || workspace
            .lock(PackageManager::Pnpm)
            .is_some_and(|lock| listed(&lock.read_path()))
}

fn cargo_packages(workspace: &Workspace) -> impl Iterator<Item = &Package> {
    workspace
        .packages()
        .filter(|package| package.id().ecosystem == Ecosystem::Cargo)
}

/// `base` against `head` for the root files among `changed`.
///
/// # Errors
///
/// A read git could not answer, or a side that does not parse: `unverified`,
/// since what the file changed is then unknown.
pub(super) fn between_commits(
    git: &Git,
    workspace: &Workspace,
    base: &Commit,
    head: &Commit,
    changed: &[String],
) -> Result<RootReach, CliError> {
    compare(
        git,
        workspace,
        base,
        changed,
        &Head::Commit(head),
        |wanted| git.blobs_or_absent(head, wanted),
    )
}

/// `base` against the working tree: a root file in `on_disk` is read by
/// `read_disk`, a linked one as `cargo::root_files_read` says, any other at
/// `head`.
///
/// # Errors
///
/// As [`between_commits`], or `read_disk`'s own failure.
pub(super) fn against_worktree(
    git: &Git,
    workspace: &Workspace,
    base: &Commit,
    head: &Commit,
    changed: &[String],
    on_disk: &[String],
    read_disk: impl Fn(&str) -> Result<Option<String>, CliError>,
) -> Result<RootReach, CliError> {
    let side = Head::Worktree {
        commit: head,
        on_disk,
        read_disk: &read_disk,
    };
    compare(git, workspace, base, changed, &side, |wanted| {
        let committed = git.blobs_or_absent(head, wanted)?;
        wanted
            .iter()
            .zip(committed)
            .map(|(path, committed)| {
                if on_disk.iter().any(|listed| listed == path) {
                    read_disk(path)
                } else {
                    Ok(committed)
                }
            })
            .collect()
    })
}

fn compare(
    git: &Git,
    workspace: &Workspace,
    base: &Commit,
    changed: &[String],
    head_side: &Head<'_>,
    head: impl Fn(&[&str]) -> Result<Vec<Option<String>>, CliError>,
) -> Result<RootReach, CliError> {
    let mut reach = compare_cargo(git, workspace, base, changed, head_side)?;
    reach.pnpm = catalog_reach(git, workspace, base, changed, &head)?;
    reach.locked = lock_reach(git, workspace, base, changed, &head)?;
    Ok(reach)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn npm(name: &str) -> PackageId {
        PackageId::new(Ecosystem::Npm, name)
    }

    #[test]
    fn a_hit_through_unversioned_projects_is_owned_by_the_last() {
        let reach = RootReach {
            locked: BTreeMap::from([(
                npm("cli"),
                BTreeSet::from([LockedEntry {
                    file: String::from("pnpm-lock.yaml"),
                    importer: String::from("packages/lib"),
                    via: vec![String::from("glue"), String::from("l")],
                    project: Some(String::from("lib")),
                    name: String::from("is-odd"),
                }]),
            )]),
            ..RootReach::default()
        };
        let hits = reach.lock_hits();
        let [hit] = hits.as_slice() else {
            panic!("one hit");
        };
        assert_eq!(hit.owner, "lib");
        let HitLock::Pnpm { importer, through } = &hit.lock else {
            panic!("a pnpm hit");
        };
        assert_eq!(importer, "packages/lib");
        assert_eq!(through.as_deref(), Some("glue"));
    }
}
