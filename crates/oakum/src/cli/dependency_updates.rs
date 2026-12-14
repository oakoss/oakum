//! Which of a change's origins are dependency updates (ADR-0040): one verdict
//! per member, read from both sides, and each changed path or root reason
//! classified by it.

use std::collections::{BTreeMap, BTreeSet};

use oakum::commits::{changed_packages, path_crate_changes};
use oakum::manifest::{
    changed_outside_dependencies, npm_declaration_changes, npm_member_keys, parses_equal, NpmMoved,
    NpmSide,
};
use oakum::plan::{
    cargo_move_level, declaration_changes, feature_changes, npm_move_level, BumpLevel, Change,
    Ecosystem, Moved, NoteChange, NoteLine, Outside, Package, PackageId, PackageManager, Reading,
    UnreadManifests, Workspace, WorkspaceFileKind,
};

use super::git::{Commit, Followed, Git};
use super::root_files::{self, Reason, RootReach};
use super::CliError;

/// What one origin asks of the packages it reaches, ordered so the strongest
/// of a package's origins wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Ask {
    Nothing,
    Update,
    Intent,
}

/// An entry whose declaration moved, as its ecosystem compares it.
#[derive(Debug)]
pub(super) enum MovedEntry {
    Cargo(Box<Moved>),
    Npm(NpmMoved),
}

impl MovedEntry {
    fn key(&self) -> &str {
        match self {
            Self::Cargo(moved) => &moved.after.declared_as,
            Self::Npm(moved) => &moved.declared_as,
        }
    }

    /// The level this move adds to a library that declares it (ADR-0040).
    pub(super) fn level(&self) -> BumpLevel {
        match self {
            Self::Cargo(moved) => cargo_move_level(moved),
            Self::Npm(moved) => npm_move_level(moved.kind, &moved.before, &moved.after),
        }
    }

    /// What the note says of this move: the requirement or source from one
    /// side to the other, and each features change.
    pub(super) fn lines(&self) -> Vec<NoteLine> {
        match self {
            Self::Cargo(moved) => {
                let (before, after) = (&moved.before, &moved.after);
                let line = |change| NoteLine {
                    name: after.name.clone(),
                    qualifier: after.declaration.target.clone(),
                    change,
                };
                let shown = |dependency: &oakum::plan::ExternalDependency| {
                    dependency
                        .declaration
                        .path
                        .clone()
                        .or_else(|| {
                            (before.source != after.source)
                                .then(|| dependency.source.clone())
                                .flatten()
                        })
                        .map_or_else(
                            || dependency.req.to_string(),
                            |at| format!("{} ({at})", dependency.req),
                        )
                };
                let mut lines = Vec::new();
                if before.req != after.req
                    || before.source != after.source
                    || before.declaration.path != after.declaration.path
                {
                    lines.push(line(NoteChange::Moved {
                        from: shown(before),
                        to: shown(after),
                    }));
                }
                lines.extend(
                    feature_changes(&before.declaration, &after.declaration)
                        .into_iter()
                        .map(line),
                );
                lines
            }
            Self::Npm(moved) => vec![NoteLine {
                name: moved.declared_as.clone(),
                qualifier: None,
                change: NoteChange::Moved {
                    from: moved.before.clone(),
                    to: moved.after.clone(),
                },
            }],
        }
    }
}

#[derive(Debug)]
struct Verdict {
    change: Change,
    /// Both sides of its own manifest parse to the same thing.
    untouched: bool,
    /// Every entry whose declaration moved, as [`oakum::plan::DeclarationChanges`] keeps them.
    moved: Vec<MovedEntry>,
    /// Keys whose entry names a member on either side.
    member_keys: BTreeSet<String>,
}

#[derive(Debug, Default)]
pub(super) struct Verdicts(BTreeMap<PackageId, Verdict>);

impl Verdicts {
    /// A missing verdict asks for intent: a package nothing compared is
    /// never taken to have moved only dependencies.
    fn own_manifest(&self, id: &PackageId) -> Ask {
        let Some(verdict) = self.0.get(id) else {
            return Ask::Intent;
        };
        // A comment or formatting edit keeps asking as any other edit does;
        // entries that resolve the same but are written differently ask nothing.
        match verdict.change {
            Change::NeedsIntent => Ask::Intent,
            Change::Unchanged if verdict.untouched => Ask::Intent,
            Change::DependencyUpdate => Ask::Update,
            Change::DevelopmentOnly | Change::Unchanged => Ask::Nothing,
        }
    }

    /// Every moved entry, by the package that declares it.
    pub(super) fn moved_entries(&self) -> impl Iterator<Item = (&PackageId, &MovedEntry)> {
        self.0
            .iter()
            .flat_map(|(id, verdict)| verdict.moved.iter().map(move |moved| (id, moved)))
    }

    pub(super) fn reason(&self, id: &PackageId, reason: &Reason<'_>) -> Ask {
        let Some(verdict) = self.0.get(id) else {
            return Ask::Intent;
        };
        match reason {
            Reason::Entry(key) if verdict.member_keys.contains(*key) => Ask::Intent,
            Reason::Entry(key) if verdict.moved.iter().any(|moved| moved.key() == *key) => {
                Ask::Update
            }
            Reason::Entry(_) if verdict.change == Change::NeedsIntent => Ask::Intent,
            Reason::Entry(_) => Ask::Nothing,
            // Rows a declaration added or removed come with that manifest
            // edit, which asks for intent on its own.
            Reason::Locked => Ask::Update,
            Reason::Other => Ask::Intent,
        }
    }
}

/// The root files a lockfile or catalog update reaches packages through by
/// their entries, never as files in the directory of a package holding them.
fn read_by_entries(workspace: &Workspace) -> BTreeSet<String> {
    workspace
        .workspace_files(Reading::Followed)
        .into_iter()
        .filter(|file| file.kind != WorkspaceFileKind::Manifest)
        .map(|file| file.path)
        .collect()
}

/// What each package a change starts at asks: its own paths, and the root
/// reasons that name it, the strongest winning.
pub(super) fn asks(
    workspace: &Workspace,
    paths: &[String],
    root: &RootReach,
    verdicts: &Verdicts,
    managed: impl Fn(&Package) -> bool,
) -> Result<BTreeMap<PackageId, Ask>, UnreadManifests> {
    let mut asks = owned(workspace, paths, verdicts);
    for (id, asked) in root.changed(workspace, managed, |id, reason| verdicts.reason(id, reason))? {
        let at = asks.entry(id).or_insert(Ask::Nothing);
        *at = (*at).max(asked);
    }
    Ok(asks)
}

/// Whether any changed path is a package's manifest, which only then needs a
/// verdict besides those the root files name.
pub(super) fn names_a_manifest(workspace: &Workspace, paths: &[String]) -> bool {
    workspace
        .packages()
        .map(Package::manifest_path)
        .chain(
            workspace
                .pass_through()
                .iter()
                .filter_map(|project| manifest_path(workspace, &project.id)),
        )
        .any(|manifest| paths.contains(&manifest))
}

/// What one commit's own paths reach, against its first parent.
#[derive(Debug, Default)]
pub(super) struct CommitReach {
    /// The packages its paths that need intent start at, to walk from.
    pub(super) intent: BTreeSet<PackageId>,
    /// The packages it reaches only by dependency updates and
    /// development-only edits: the managed ones they reach, and the unmanaged
    /// ones on the way, so an unmanaged scope among those gives way too.
    pub(super) update_only: BTreeSet<PackageId>,
    /// Some path belongs to a package or names one, even if it asks nothing,
    /// so the commit is not one naming nothing.
    pub(super) touched: bool,
}

/// The inner `Err` is a walk that could not finish: a commit's message must
/// not stand in for it, as it may for paths that could not be read.
///
/// # Errors
///
/// The commit, its first parent, or a root file of it cannot be read; a
/// failed [`verdicts`] read falls back to the commit's message instead.
pub(super) fn commit_reach(
    git: &Git,
    workspace: &Workspace,
    hash: &str,
    paths: &[String],
    managed: impl Fn(&Package) -> bool,
) -> Result<Result<CommitReach, UnreadManifests>, CliError> {
    let crates = path_crate_changes(paths, workspace);
    let root_touched = root_files::touched(workspace, paths);
    let (root, verdicts) = if root_touched || names_a_manifest(workspace, paths) {
        let commit = Commit::from_log(hash)?;
        let base = git.first_parent_or_empty(&commit)?;
        let root = if root_touched {
            root_files::between_commits(git, workspace, &base, &commit, paths)?
        } else {
            RootReach::default()
        };
        let read = |wanted: &[&str]| followed(git, &commit, wanted);
        let sides = (&base, HeadPackages::Commit(&commit));
        // A commit whose sides cannot be read, such as one that left the
        // workspace broken, is read as before ADR-0040: by its message.
        let verdicts = verdicts(git, workspace, sides, paths, &root, &read).unwrap_or_default();
        (root, verdicts)
    } else {
        (RootReach::default(), Verdicts::default())
    };
    Ok(walked(workspace, paths, &root, &verdicts, &crates, managed))
}

fn walked(
    workspace: &Workspace,
    paths: &[String],
    root: &RootReach,
    verdicts: &Verdicts,
    crates: &BTreeMap<PackageId, BTreeSet<String>>,
    managed: impl Fn(&Package) -> bool,
) -> Result<CommitReach, UnreadManifests> {
    let asks = asks(workspace, paths, root, verdicts, &managed)?;
    let origins = |wanted: Ask| {
        asks.iter()
            .filter(move |(_, asked)| **asked == wanted)
            .map(|(id, _)| id.clone())
    };
    let intent: BTreeSet<PackageId> = origins(Ask::Intent).chain(crates.keys().cloned()).collect();
    let reached = oakum::plan::reach(workspace, &intent, &managed)?.managed;
    let passed = unmanaged_on_the_way(workspace, &intent, &managed)?;
    let updates: BTreeSet<PackageId> = origins(Ask::Update).chain(origins(Ask::Nothing)).collect();
    let update_only = oakum::plan::reach(workspace, &updates, &managed)?
        .managed
        .into_keys()
        .chain(unmanaged_on_the_way(workspace, &updates, &managed)?)
        .filter(|id| !reached.contains_key(id) && !passed.contains(id))
        .collect();
    // A lock row naming only libraries reaches no package, yet is still an update.
    let touched = !asks.is_empty() || !crates.is_empty() || root.named().next().is_some();
    Ok(CommitReach {
        intent,
        update_only,
        touched,
    })
}

/// `origins` and every unmanaged package above them along runtime edges, up
/// to the managed packages [`oakum::plan::reach`] stops at, along every path.
fn unmanaged_on_the_way(
    workspace: &Workspace,
    origins: &BTreeSet<PackageId>,
    managed: impl Fn(&Package) -> bool,
) -> Result<BTreeSet<PackageId>, UnreadManifests> {
    let mut seen = origins.clone();
    let mut queue: std::collections::VecDeque<PackageId> = origins
        .iter()
        .filter(|id| workspace.get(id).is_some_and(|package| !managed(package)))
        .cloned()
        .collect();
    while let Some(at) = queue.pop_front() {
        for (dependent, package) in workspace.runtime_dependent_nodes(&at)? {
            if !package.is_some_and(&managed) && seen.insert(dependent.clone()) {
                queue.push_back(dependent);
            }
        }
    }
    // Crossed, but a project with no version is no package to report.
    seen.retain(|id| !workspace.is_pass_through(id));
    Ok(seen)
}

/// Each package owning a changed path, with what its paths ask: any path but
/// its own manifest asks for intent, the manifest what its verdict says.
fn owned(workspace: &Workspace, paths: &[String], verdicts: &Verdicts) -> BTreeMap<PackageId, Ask> {
    let mut asks = BTreeMap::new();
    for (id, only_manifest) in owners(workspace, paths) {
        let ask = if only_manifest {
            verdicts.own_manifest(&id)
        } else {
            Ask::Intent
        };
        asks.insert(id, ask);
    }
    asks
}

/// Each owner of a changed path, and whether its manifest is all it changed.
fn owners(workspace: &Workspace, paths: &[String]) -> BTreeMap<PackageId, bool> {
    let skipped = read_by_entries(workspace);
    let mut out: BTreeMap<PackageId, bool> = BTreeMap::new();
    for path in paths.iter().filter(|path| !skipped.contains(*path)) {
        for id in changed_packages(std::slice::from_ref(path), workspace) {
            let is_manifest = manifest_path(workspace, &id).is_some_and(|own| own == *path);
            let only = out.entry(id).or_insert(true);
            *only = *only && is_manifest;
        }
    }
    out
}

/// A package's manifest, or a project with no version's `package.json`.
fn manifest_path(workspace: &Workspace, id: &PackageId) -> Option<String> {
    workspace.get(id).map(Package::manifest_path).or_else(|| {
        workspace
            .pass_through_dir(id)
            .map(|dir| format!("{dir}/{}", PackageManager::Pnpm.manifest_name()))
    })
}

/// Reads one side's text of each path, `None` where absent.
pub(super) type Read<'a> = dyn Fn(&[&str]) -> Result<Vec<Option<String>>, CliError> + 'a;

/// Each path's text at `commit`, read through its links, as [`Read`] reads it.
///
/// # Errors
///
/// Unverified when the read failed, or a path is a link git cannot follow
/// there or is not UTF-8: what that side held is then unknown.
pub(super) fn followed(
    git: &Git,
    commit: &Commit,
    paths: &[&str],
) -> Result<Vec<Option<String>>, CliError> {
    let queries: Vec<(&Commit, &str)> = paths.iter().map(|path| (commit, *path)).collect();
    git.followed_blobs(&queries)?
        .into_iter()
        .zip(paths)
        .map(|(followed, path)| {
            let why = match followed {
                Followed::File(bytes) => match String::from_utf8(bytes) {
                    Ok(text) => return Ok(Some(text)),
                    Err(_) => "it is not UTF-8",
                },
                Followed::Absent => return Ok(None),
                Followed::Dangling => "it is a link to no file there",
                Followed::Unfollowed(why) => why,
            };
            Err(unreadable(path, commit.as_str(), why))
        })
        .collect()
}

fn unreadable(path: &str, side: &str, why: &str) -> CliError {
    CliError::unverified(format!(
        "unverified: `{path}` at {side} cannot be read ({why}), so whether it moved only dependencies is unknown"
    ))
}

/// The side the head texts were read from, for its Cargo packages.
#[derive(Clone, Copy)]
pub(super) enum HeadPackages<'a> {
    Worktree,
    Commit(&'a Commit),
}

/// A verdict for each package whose manifest is the only path it changed,
/// and for each a root reason names. Cargo's sides are read by one cargo run
/// each, and only when a package's manifest did not already change outside
/// its dependency tables. A package absent on one side asks for intent.
///
/// # Errors
///
/// Unverified when a side cannot be read or parsed, or cargo cannot read it
/// (ADR-0040): what it changed is then unknown.
pub(super) fn verdicts(
    git: &Git,
    workspace: &Workspace,
    sides: (&Commit, HeadPackages<'_>),
    paths: &[String],
    root: &RootReach,
    head: &Read<'_>,
) -> Result<Verdicts, CliError> {
    verdicts_for(git, workspace, sides, paths, root, head, Scope::Coverage)
}

/// Which manifests a reading compares.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    /// Those that are the only path their package changed: another path asks
    /// for intent whatever the manifest says.
    Coverage,
    /// Every changed manifest, its moved entries kept beside any other edit:
    /// each adds its level under `"release"` (ADR-0040).
    Release,
}

/// As [`verdicts`], for `scope`.
///
/// # Errors
///
/// As [`verdicts`].
pub(super) fn verdicts_for(
    git: &Git,
    workspace: &Workspace,
    (base, head_packages): (&Commit, HeadPackages<'_>),
    paths: &[String],
    root: &RootReach,
    head: &Read<'_>,
    scope: Scope,
) -> Result<Verdicts, CliError> {
    let manifest_changed: BTreeSet<PackageId> = owners(workspace, paths)
        .into_iter()
        .filter_map(|(id, only)| match scope {
            Scope::Coverage => only.then_some(id),
            // A project with no version's moves reach `version` through its
            // lock rows (`update_release`), which name what was resolved.
            Scope::Release => workspace
                .get(&id)
                .is_some_and(|package| paths.contains(&package.manifest_path()))
                .then_some(id),
        })
        .collect();
    let wanted: BTreeSet<PackageId> = manifest_changed
        .iter()
        .cloned()
        .chain(root.named())
        .collect();
    if wanted.is_empty() {
        return Ok(Verdicts::default());
    }
    let manifests: Vec<(&PackageId, String)> = wanted
        .iter()
        .filter_map(|id| Some((id, manifest_path(workspace, id)?)))
        .collect();
    let mut files: Vec<String> = manifests.iter().map(|(_, path)| path.clone()).collect();
    let catalog = workspace.catalog_file();
    files.extend(catalog.map(str::to_owned));
    let wanted_paths: Vec<&str> = files.iter().map(String::as_str).collect();
    let base_texts = followed(git, base, &wanted_paths)?;
    let head_texts = head(&wanted_paths)?;
    let text = |texts: &[Option<String>], path: &str| {
        wanted_paths
            .iter()
            .position(|wanted| *wanted == path)
            .and_then(|at| texts[at].clone())
    };
    let catalog_sides = catalog.map(|path| (text(&base_texts, path), text(&head_texts, path)));

    let mut out = Verdicts::default();
    let mut cargo_pending = Vec::new();
    for (id, path) in manifests {
        let names = member_names(workspace, id);
        let sides = (text(&base_texts, &path), text(&head_texts, &path));
        let (Some(before), Some(after)) = sides else {
            out.0.insert(id.clone(), intent());
            continue;
        };
        let own = manifest_changed.contains(id);
        let not_compared = |why: String| {
            CliError::unverified(format!(
                "unverified: `{path}` cannot be compared ({why}), so whether it moved only dependencies is unknown"
            ))
        };
        let (outside, untouched) =
            compare_text(id.ecosystem, &before, &after, own, &names).map_err(not_compared)?;
        if outside == Outside::Changed && scope == Scope::Coverage {
            out.0.insert(id.clone(), intent());
        } else if id.ecosystem == Ecosystem::Npm {
            let (base_yaml, head_yaml) = catalog_sides.clone().unwrap_or_default();
            let sides = (
                NpmSide {
                    manifest: &before,
                    workspace_file: base_yaml.as_deref(),
                },
                NpmSide {
                    manifest: &after,
                    workspace_file: head_yaml.as_deref(),
                },
            );
            let mut verdict =
                npm_verdict(sides, outside, untouched, &names).map_err(not_compared)?;
            // No release names a project with no version's declarations: one it
            // adds or drops updates the packages above, as its lock rows do.
            if workspace.is_pass_through(id) && verdict.change == Change::NeedsIntent {
                verdict.change = Change::DependencyUpdate;
            }
            out.0.insert(id.clone(), verdict);
        } else if let Some(package) = workspace.get(id) {
            cargo_pending.push((package, outside, untouched));
        }
    }
    if cargo_pending.is_empty() {
        return Ok(out);
    }
    let at_base = root_files::declared_at(git, workspace, base)?;
    let at_head = match head_packages {
        HeadPackages::Commit(commit)
            if !worktree_matches(git, workspace, commit, &cargo_pending)? =>
        {
            Some(root_files::declared_at(git, workspace, commit)?)
        }
        _ => None,
    };
    for (package, outside, untouched) in cargo_pending {
        let now = at_head
            .as_ref()
            .map_or(Some(package), |at| at.get(package.id()));
        let names = member_names(workspace, package.id());
        let verdict = match (at_base.get(package.id()), now) {
            (Some(was), Some(now)) => cargo_verdict(was, now, outside, untouched, &names),
            _ => intent(),
        };
        out.0.insert(package.id().clone(), verdict);
    }
    Ok(out)
}

/// Whether the manifests the pending packages' declarations come from, their
/// own and the workspace root's, read the same on disk as at `commit`: then
/// discovery's packages are that commit's, and cargo need not run again.
fn worktree_matches(
    git: &Git,
    workspace: &Workspace,
    commit: &Commit,
    pending: &[(&Package, Outside, bool)],
) -> Result<bool, CliError> {
    let mut paths: Vec<String> = pending
        .iter()
        .map(|(package, ..)| package.manifest_path())
        .collect();
    // Where it sits, too: a link retargeted on disk leads elsewhere than at
    // `commit` though the file it leads to now is unchanged.
    for reading in [Reading::Followed, Reading::InPlace] {
        paths.extend(
            workspace
                .workspace_files(reading)
                .into_iter()
                .filter(|file| file.kind == WorkspaceFileKind::Manifest)
                .map(|file| file.path),
        );
    }
    let wanted: Vec<&str> = paths.iter().map(String::as_str).collect();
    let committed = followed(git, commit, &wanted)?;
    Ok(wanted
        .iter()
        .zip(committed)
        .all(|(path, committed)| std::fs::read_to_string(git.root().join(path)).ok() == committed))
}

/// Where the package's own manifest did not change, nothing outside it did.
fn compare_text(
    ecosystem: Ecosystem,
    before: &str,
    after: &str,
    own: bool,
    names: &BTreeSet<String>,
) -> Result<(Outside, bool), String> {
    let outside = if own {
        changed_outside_dependencies(ecosystem, before, after, names)?
    } else {
        Outside::Same
    };
    Ok((outside, parses_equal(ecosystem, before, after)?))
}

fn npm_verdict(
    (base, head): (NpmSide<'_>, NpmSide<'_>),
    outside: Outside,
    untouched: bool,
    names: &BTreeSet<String>,
) -> Result<Verdict, String> {
    let changes = npm_declaration_changes(base, head, names)?;
    let mut member_keys = npm_member_keys(base, names)?;
    member_keys.extend(npm_member_keys(head, names)?);
    Ok(Verdict {
        change: changes.change(outside),
        untouched,
        moved: changes
            .moved()
            .iter()
            .cloned()
            .map(MovedEntry::Npm)
            .collect(),
        member_keys,
    })
}

fn cargo_verdict(
    was: &Package,
    package: &Package,
    outside: Outside,
    untouched: bool,
    names: &BTreeSet<String>,
) -> Verdict {
    let changes = declaration_changes(
        was.external_dependencies(),
        package.external_dependencies(),
        names,
    );
    let member_keys = [was, package]
        .into_iter()
        .flat_map(|side| {
            let edges = side
                .dependencies()
                .iter()
                .map(|edge| edge.declared_as.clone());
            let patched = side
                .external_dependencies()
                .iter()
                .filter(|dependency| names.contains(&dependency.name))
                .map(|dependency| dependency.declared_as.clone());
            edges.chain(patched).collect::<Vec<_>>()
        })
        .collect();
    Verdict {
        change: changes.change(outside),
        untouched,
        moved: changes
            .moved()
            .iter()
            .cloned()
            .map(|moved| MovedEntry::Cargo(Box::new(moved)))
            .collect(),
        member_keys,
    }
}

fn intent() -> Verdict {
    Verdict {
        change: Change::NeedsIntent,
        untouched: false,
        moved: Vec::new(),
        member_keys: BTreeSet::new(),
    }
}

/// Every key `package` declares a member under: a member's name, or a rename
/// or alias one of its own edges carries, which elsewhere may name another
/// package.
fn member_names(workspace: &Workspace, id: &PackageId) -> BTreeSet<String> {
    let declared: Vec<String> = workspace
        .get(id)
        .map(|package| {
            package
                .dependencies()
                .iter()
                .map(|edge| edge.declared_as.clone())
                .collect()
        })
        .unwrap_or_default();
    workspace
        .packages()
        .map(|member| member.id().name.clone())
        .chain(declared)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use oakum::plan::{
        Ecosystem, Package, PackageId, PassThrough, ResolvesDependenciesAt, Workspace,
    };
    use semver::Version;

    use super::{unmanaged_on_the_way, Ask};

    #[test]
    fn the_strongest_ask_wins() {
        assert_eq!(Ask::Nothing.max(Ask::Update), Ask::Update);
        assert_eq!(Ask::Update.max(Ask::Intent), Ask::Intent);
    }

    #[test]
    fn a_project_with_no_version_is_crossed_but_not_reported() {
        let npm = |name: &str| PackageId::new(Ecosystem::Npm, name);
        let package = |name: &str| {
            Package::new(
                npm(name),
                Version::new(1, 0, 0),
                ResolvesDependenciesAt::Install,
                true,
                Vec::new(),
            )
        };
        let workspace = Workspace::new([package("cli"), package("lib")])
            .expect("workspace")
            .with_pass_through(vec![PassThrough {
                id: npm("glue"),
                dir: "glue".into(),
                takes: vec![npm("lib")],
                taken_by: vec![npm("cli")],
            }])
            .expect("pass-through");
        let got = unmanaged_on_the_way(&workspace, &BTreeSet::from([npm("lib")]), |package| {
            package.id().name == "cli"
        });
        assert_eq!(got, Ok(BTreeSet::from([npm("lib")])));
    }
}
