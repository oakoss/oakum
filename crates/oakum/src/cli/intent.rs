//! Plan intent loader: change files or commits-only (ADR-0029 / `okm-64b.5`).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use clap::Args;
use oakum::changeset::{
    is_bump_file_name, load_bump_files, LoadAbort, MalformedBumpFile, UnknownPackage, UnknownReason,
};
use oakum::config::DependencyUpdates;
use oakum::plan::{BumpFile, BumpLevel, DependencyUpdate, Package, PackageId, Workspace};
use oakum::state::{ReleaseState, ReleasingCommit, UnresolvedScope};
use oakum::tags::{intent_base, IntentBase};
use serde::Serialize;

use super::base_ref::BaseRef;
use super::changelog::{has_version_section, Owner};
use super::config::{
    load_config, named_by_a_commit, tag_managed_ids, unresolved_scope_line, LoadedConfig,
    PlanIntentSource,
};
use super::coverage::Standing;
use super::deliver_out;
use super::fs::{
    dangling_link, link_chain, refuse_unfollowed, repo_path_display, resolve_capability_path,
    unfollowed_at, Absolute,
};
use super::generate::{commit_intents, CommitIntents, CommitRanges, CommitTypes};
use super::git::Git;
use super::repository::{self, Repository};
use super::retired::Absence;
use super::tags::TagHistory;
use super::update_release::dependency_update_releases;
use super::workspace::discover_validated;
use super::write_set::read_text;
use super::CliError;

#[derive(Debug, Args)]
pub(super) struct PlanIntentArgs {
    #[arg(long, value_name = "REF", help = super::FROM_INTENT)]
    from: Option<String>,
}

/// Hidden until `status`/`check` land; ADR-0029 plan intent for integration tests.
pub(super) fn run(args: &PlanIntentArgs) -> Result<(), CliError> {
    let repo = repository::discover()?;
    let config = load_config(&repo)?;
    let workspace = discover_validated(&repo, &config)?;
    let git = Git::at_repository(&repo)?;
    let files = load_plan_bump_files(
        &git,
        &TagHistory::default(),
        &repo,
        &workspace,
        &config,
        args.from.as_deref(),
    )?;
    let report: Vec<PlanIntentReportFile> = files.iter().map(PlanIntentReportFile::from).collect();
    let report =
        serde_json::to_string_pretty(&report).map_err(|err| CliError::new(err.to_string()))?;
    deliver_out(&report).map_err(|err| CliError::undelivered("report", &err))?;
    Ok(())
}

#[derive(Debug, Serialize)]
struct PlanIntentReportFile {
    id: String,
    entries: Vec<PlanIntentReportEntry>,
    note: String,
}

#[derive(Debug, Serialize)]
struct PlanIntentReportEntry {
    ecosystem: String,
    name: String,
    level: String,
}

impl From<&BumpFile> for PlanIntentReportFile {
    fn from(file: &BumpFile) -> Self {
        Self {
            id: file.id.clone(),
            entries: file
                .entries
                .iter()
                .map(|(id, level)| PlanIntentReportEntry {
                    ecosystem: id.ecosystem.to_string(),
                    name: id.name.clone(),
                    level: level.to_string(),
                })
                .collect(),
            note: file.note.clone(),
        }
    }
}

/// Plan bump-file inputs per ADR-0029 (change files, or one per commit). Does
/// not write.
///
/// `from` is the exclusive git base for commits-only mode (same default rules as
/// `oakum generate` when `None`).
pub(super) fn load_plan_bump_files(
    git: &Git,
    history: &TagHistory,
    repo: &Repository,
    workspace: &Workspace,
    config: &LoadedConfig,
    from: Option<&str>,
) -> Result<Vec<BumpFile>, Box<dyn std::error::Error>> {
    load_intent(git, history, repo, workspace, config, from, Updates::Skip)
        .map(|intent| intent.files)
}

/// The plan's inputs, and the release intent commits asked for that no plan
/// receives.
pub(super) struct PlanIntent {
    pub(super) files: Vec<BumpFile>,
    /// Releases dependency updates derive under `dependency-updates =
    /// "release"`; never consumed, linked or counted as pending.
    pub(super) updates: Vec<DependencyUpdate>,
    /// `Some` when `files` are commits, keyed by hash.
    pub(super) commit_types: Option<CommitTypes>,
    pub(super) dropped: DroppedIntent,
}

/// Intent the plan does not receive, which only a report shows. Change files
/// carry none: the plan refuses a file naming an unversioned package, a file
/// names packages, not scopes, and pending files are consumed, not reread.
#[derive(Clone, Debug, Default)]
pub(super) struct DroppedIntent {
    /// Packages the config keeps but cannot version. Excluded packages are left
    /// out, since an exclusion is a decision.
    pub(super) named_unmanaged: Vec<PackageId>,
    pub(super) unresolved: Vec<UnresolvedScope>,
    /// Released by `version` and not yet tagged, so commits before the branch
    /// are not read again.
    pub(super) awaiting_tag: Vec<PackageId>,
    /// Versioned packages whose dependency updates `"release"` does not read,
    /// since no tag records what they last released.
    pub(super) updates_unread: Vec<PackageId>,
    /// Packages whose every releasing contribution is a dependency update,
    /// set once the plan's intent is aggregated, so each surface that reports
    /// the plan marks them alike.
    pub(super) only_updates: BTreeSet<PackageId>,
}

impl DroppedIntent {
    /// Said by `check` and on stderr by `version`, so the two cannot differ.
    pub(super) fn lines(&self) -> Vec<String> {
        self.named_unmanaged
            .iter()
            .map(named_by_a_commit)
            .chain(self.unresolved.iter().map(unresolved_scope_line))
            .collect()
    }

    pub(super) fn report(&self, state: ReleaseState) -> ReleaseState {
        state
            .with_named_unmanaged(self.named_unmanaged.clone())
            .with_unresolved_scopes(self.unresolved.clone())
            .with_awaiting_tag(self.awaiting_tag.clone())
            .with_updates_unread(self.updates_unread.clone())
            .with_dependency_updates(&self.only_updates)
    }
}

/// [`load_plan_bump_files`], keeping what commits-only intent left out.
pub(super) fn load_plan_intent(
    git: &Git,
    history: &TagHistory,
    repo: &Repository,
    workspace: &Workspace,
    config: &LoadedConfig,
    from: Option<&str>,
) -> Result<PlanIntent, Box<dyn std::error::Error>> {
    load_intent(git, history, repo, workspace, config, from, Updates::Derive)
}

/// [`load_plan_intent`] for the coverage look, which counts only the branch's
/// own intent: commits after `base`, never one pending on the base branch.
/// Bump files come back whole; [`super::coverage::BranchBumpFiles::own`] keeps
/// the branch's.
pub(super) fn load_coverage_intent(
    git: &Git,
    repo: &Repository,
    workspace: &Workspace,
    config: &LoadedConfig,
    base: &str,
) -> Result<PlanIntent, Box<dyn std::error::Error>> {
    // With a base and no derived updates, nothing here reads a tag.
    let history = TagHistory::default();
    load_intent(
        git,
        &history,
        repo,
        workspace,
        config,
        Some(base),
        Updates::Skip,
    )
}

/// Whether a loader derives dependency-update releases: coverage reads only
/// intent, and a derived release covers nothing it does not already.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Updates {
    Derive,
    Skip,
}

/// With change files and conventional commits both on, the branch's commits
/// that release nothing, as `none` entries for coverage alone (ADR-0039): a
/// package is covered this way only when no commit on the branch that reaches
/// it releases. Empty when either mechanism is off, since a file then is the
/// only intent coverage reads.
///
/// # Errors
///
/// `unverified` on a shallow clone, whose listing would stop short of the base.
pub(super) fn releaseless_commits(
    git: &Git,
    workspace: &Workspace,
    config: &LoadedConfig,
    base: &str,
) -> Result<BranchCommits, Box<dyn std::error::Error>> {
    if !config.generate_allowed() {
        return Ok(BranchCommits::default());
    }
    super::coverage::refuse_shallow(git)?;
    let ranges = CommitRanges::from_base(base, workspace);
    let managed = |package: &oakum::plan::Package| config.version_managed(package);
    let CommitIntents {
        intents,
        merges,
        releasing,
        types,
        ..
    } = commit_intents(git, workspace, &ranges, managed)?;
    // A releasing commit blocks every package it reaches by scope and every
    // one its paths touch: `fix(b)` editing `a/` must not leave `a` covered.
    let mut released: BTreeMap<PackageId, Vec<ReleasingCommit>> = BTreeMap::new();
    let mut blocks = |id: PackageId, hash: &str, level: BumpLevel| {
        let by = released.entry(id).or_default();
        if by.iter().any(|seen| seen.commit == hash) {
            return;
        }
        let read = types.get(hash).cloned().unwrap_or_default();
        by.push(
            ReleasingCommit::new(hash.to_owned(), read.subject, read.kind, level)
                .expect("only a commit asking for a release blocks"),
        );
    };
    for (hash, intent) in &intents {
        if intent.level().is_release() {
            for id in intent.packages() {
                blocks(id.clone(), hash, intent.level());
            }
        }
    }
    // A releasing commit whose paths went unread blocks what nothing can name,
    // so coverage is unknown, as it was before its paths were read for scope.
    for (hash, level, touched) in releasing {
        for id in touched? {
            blocks(id, &hash, level);
        }
    }
    let files = intents
        .iter()
        .filter(|(hash, intent)| !intent.level().is_release() && !merges.contains(hash))
        .filter_map(|(hash, intent)| {
            let mut file = intent.bump_file(hash.clone());
            file.entries.retain(|(id, _)| !released.contains_key(id));
            (!file.entries.is_empty()).then_some(file)
        })
        .collect();
    Ok(BranchCommits {
        files,
        types,
        released,
    })
}

/// What the branch's commits say to the coverage look, read by
/// [`releaseless_commits`].
#[derive(Clone, Debug, Default)]
pub(super) struct BranchCommits {
    /// The commits that release nothing, as `none` entries.
    pub(super) files: Vec<BumpFile>,
    pub(super) types: CommitTypes,
    /// Each package a commit asks to release, with those commits in the order
    /// read: none of its commits that release nothing cover it.
    pub(super) released: BTreeMap<PackageId, Vec<ReleasingCommit>>,
}

fn load_intent(
    git: &Git,
    history: &TagHistory,
    repo: &Repository,
    workspace: &Workspace,
    config: &LoadedConfig,
    from: Option<&str>,
    updates: Updates,
) -> Result<PlanIntent, Box<dyn std::error::Error>> {
    let (updates, updates_unread) = match updates {
        Updates::Derive => release_updates(git, history, repo, workspace, config, from)?,
        Updates::Skip => (Vec::new(), Vec::new()),
    };
    match config.plan_intent_source()? {
        PlanIntentSource::ChangeFiles => Ok(PlanIntent {
            files: load_change_files(repo, workspace, |name| {
                history.absence(git, workspace, name)
            })?,
            updates,
            commit_types: None,
            dropped: DroppedIntent {
                updates_unread,
                ..DroppedIntent::default()
            },
        }),
        PlanIntentSource::CommitsOnly => {
            let (ranges, awaiting_tag) = match from {
                Some(from) => (
                    CommitRanges::from_base(&BaseRef::new(git, Some(from)).resolve()?, workspace),
                    Vec::new(),
                ),
                None => ranges_since_tags(git, history, repo, workspace, config)?,
            };
            // A commit is not a decision to release: one touching a package the
            // config does not version names nothing, rather than a package
            // every later step refuses.
            let CommitIntents {
                intents,
                left_out,
                unresolved,
                types,
                ..
            } = commit_intents(git, workspace, &ranges, |package| {
                config.version_managed(package)
            })?;
            let named_unmanaged = workspace
                .packages()
                .filter(|package| {
                    left_out.contains(package.id())
                        && config.standing(package) == Standing::Unmanaged
                })
                .map(|package| package.id().clone())
                .collect();
            let files = intents
                .into_iter()
                .map(|(hash, intent)| intent.bump_file(hash))
                .collect();
            Ok(PlanIntent {
                files,
                updates,
                commit_types: Some(types),
                dropped: DroppedIntent {
                    named_unmanaged,
                    unresolved,
                    awaiting_tag,
                    updates_unread,
                    only_updates: BTreeSet::new(),
                },
            })
        }
    }
}

/// The releases dependency updates derive, under `"release"` only: each
/// versioned package from its last tag, `--from` replacing every base. A
/// package oakum does not tag, one never tagged and one awaiting its tag read
/// nothing, since no tag records what their last release held (ADR-0040);
/// they are returned beside the releases, but for one awaiting its tag that
/// commits-only intent reports as that already.
fn release_updates(
    git: &Git,
    history: &TagHistory,
    repo: &Repository,
    workspace: &Workspace,
    config: &LoadedConfig,
    from: Option<&str>,
) -> Result<(Vec<DependencyUpdate>, Vec<PackageId>), Box<dyn std::error::Error>> {
    if config.dependency_updates() != DependencyUpdates::Release {
        return Ok((Vec::new(), Vec::new()));
    }
    let managed = |package: &Package| config.version_managed(package);
    let (bases, unread): (BTreeMap<PackageId, String>, Vec<PackageId>) = if let Some(from) = from {
        let base = BaseRef::new(git, Some(from)).resolve()?;
        let bases = workspace
            .packages()
            .filter(|package| managed(package))
            .map(|package| (package.id().clone(), base.clone()))
            .collect();
        (bases, Vec::new())
    } else {
        let tagged = tag_managed_ids(workspace, config);
        let (ranges, awaiting) =
            ranges_since(git, history, repo, workspace, config, Untagged::Skipped)?;
        let bases: BTreeMap<PackageId, String> = ranges
            .bases()
            .iter()
            .filter(|(id, _)| tagged.contains(*id))
            .filter(|(id, _)| workspace.get(id).is_some_and(managed))
            .filter_map(|(id, base)| Some((id.clone(), base.clone()?)))
            .collect();
        // Only commits-only intent reports a package awaiting its tag.
        let awaiting_reported = config.plan_intent_source()? == PlanIntentSource::CommitsOnly;
        let unread = workspace
            .packages()
            .filter(|package| managed(package))
            .map(|package| package.id().clone())
            .filter(|id| !bases.contains_key(id) && (!awaiting_reported || !awaiting.contains(id)))
            .collect();
        (bases, unread)
    };
    Ok((
        dependency_update_releases(git, workspace, managed, &bases)?,
        unread,
    ))
}

/// Each package's commits since its highest reachable tag, and the packages
/// awaiting a tag, which read nothing: only the tag records what a release
/// included. A package oakum does not tag keeps the merge-base range.
fn ranges_since_tags(
    git: &Git,
    history: &TagHistory,
    repo: &Repository,
    workspace: &Workspace,
    config: &LoadedConfig,
) -> Result<(CommitRanges, Vec<PackageId>), Box<dyn std::error::Error>> {
    ranges_since(git, history, repo, workspace, config, Untagged::MergeBase)
}

/// What a package oakum does not tag reads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Untagged {
    /// The merge-base range, which the default base ref names.
    MergeBase,
    /// Nothing: dependency updates read a range only from a tag.
    Skipped,
}

/// [`ranges_since_tags`], an untagged package reading what `untagged` says.
fn ranges_since(
    git: &Git,
    history: &TagHistory,
    repo: &Repository,
    workspace: &Workspace,
    config: &LoadedConfig,
    untagged: Untagged,
) -> Result<(CommitRanges, Vec<PackageId>), Box<dyn std::error::Error>> {
    let tag_managed = tag_managed_ids(workspace, config);
    let latest = if tag_managed.is_empty() {
        BTreeMap::new()
    } else {
        history.latest(git, workspace, config)?
    };
    let mut merge_base: Option<String> = None;
    let mut since_merge_base = || -> Result<Option<String>, Box<dyn std::error::Error>> {
        if merge_base.is_none() {
            merge_base = Some(BaseRef::new(git, None).resolve()?);
        }
        Ok(merge_base.clone())
    };
    let mut bases = BTreeMap::new();
    let mut awaiting_tag = Vec::new();
    for package in workspace.packages() {
        let base = if tag_managed.contains(package.id()) {
            match intent_base(package, latest.get(package.id()), || {
                has_version_section(repo.dir(), package, Owner::of(workspace, config, package))
            })? {
                IntentBase::Since(commit) => Some(commit),
                IntentBase::Root => None,
                IntentBase::AwaitingTag => {
                    if config.version_managed(package) {
                        awaiting_tag.push(package.id().clone());
                    }
                    continue;
                }
            }
        } else if untagged == Untagged::MergeBase {
            since_merge_base()?
        } else {
            continue;
        };
        bases.insert(package.id().clone(), base);
    }
    Ok((CommitRanges::new(bases), awaiting_tag))
}

/// `absence` says why a package a bump file names is absent from the workspace.
fn load_change_files(
    repo: &Repository,
    workspace: &Workspace,
    absence: impl Fn(&str) -> Result<Absence, CliError>,
) -> Result<Vec<BumpFile>, CliError> {
    let dir = repo.dir();
    match dir.symlink_metadata(".changeset") {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(CliError::new(format!(
                "failed to inspect `.changeset`: {err}"
            )));
        }
    }
    let changeset = resolve_capability_path(dir, repo.path(), Path::new(".changeset"))?;
    let entries = dir.read_dir(&changeset).map_err(|err| {
        CliError::new(format!(
            "failed to read `{}`: {err}",
            repo_path_display(&changeset)
        ))
    })?;

    let mut pairs: Vec<(String, String)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| {
            CliError::new(format!(
                "failed to read `{}`: {err}",
                repo_path_display(&changeset)
            ))
        })?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_bump_file_name(name) {
            continue;
        }
        let relative = changeset.join(name);
        match dir.metadata(&relative) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => continue,
            // Listed, so present: a link to nowhere, not a file gone mid-read.
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) && dir.symlink_metadata(&relative).is_ok() =>
            {
                return Err(CliError::new(dangling_link(
                    &relative,
                    &link_chain(dir, &relative),
                )));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(CliError::new(format!(
                    "failed to read `{}`: file disappeared",
                    repo_path_display(&relative)
                )));
            }
            Err(err) => {
                if let Some(unfollowed) = unfollowed_at(dir, &relative, Absolute::Unfollowed) {
                    return Err(refuse_unfollowed(&unfollowed, "reads bump files"));
                }
                return Err(CliError::new(format!(
                    "failed to inspect `{}`: {err}",
                    repo_path_display(&relative)
                )));
            }
        }
        let Some(body) = read_text(dir, &relative)? else {
            return Err(CliError::new(format!(
                "failed to read `{}`: file disappeared",
                repo_path_display(&relative)
            )));
        };
        pairs.push((String::from(name), body));
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0));

    let loaded = load_bump_files(
        pairs
            .iter()
            .map(|(name, body)| (name.as_str(), body.as_str())),
        workspace,
    )
    .map_err(|err| unknown_package_refusal(&err, &absence))?;

    refuse_malformed(&loaded.malformed)?;
    Ok(loaded.files)
}

/// The refusal stands whatever the lookup finds; it only says why.
fn unknown_package_refusal(
    err: &LoadAbort,
    absence: impl Fn(&str) -> Result<Absence, CliError>,
) -> CliError {
    if err.unknown.reason != UnknownReason::Missing {
        return CliError::new(err.to_string());
    }
    let also =
        |guess: Option<String>| guess.map_or_else(String::new, |guess| format!("; also {guess}"));
    let fix = match absence(&err.unknown.name) {
        Ok(Absence::Lost(lost)) => return CliError::new(format!("{err}; also {lost}")),
        Ok(Absence::Removed(guess)) => return CliError::new(format!("{err}{}", also(guess))),
        Ok(Absence::Unversioned(seen)) => seen,
        Ok(Absence::Untagged(guess)) => format!(
            "check the name, or, if it was removed, delete its line from the file, or the file when it names nothing else{}",
            also(guess)
        ),
        Err(unread) => {
            return CliError::new(format!(
                "{err}; also could not read `{}`'s tags: {}",
                err.unknown.name,
                unread.detail()
            ))
        }
    };
    let UnknownPackage { file, name, .. } = &err.unknown;
    let also: String = err
        .malformed
        .iter()
        .flat_map(|malformed| ["; also ".to_owned(), malformed.to_string()])
        .collect();
    CliError::new(format!(
        "bump file `{file}` names package `{name}`, which is not in the workspace; {fix}{also}"
    ))
}

/// The library collects malformed bodies; every command refuses them. A
/// skipped file turns a formatter's rewrite into a release that never happens.
pub(super) fn refuse_malformed(malformed: &[MalformedBumpFile]) -> Result<(), CliError> {
    if malformed.is_empty() {
        return Ok(());
    }
    let reports: Vec<String> = malformed.iter().map(ToString::to_string).collect();
    Err(CliError::new(reports.join("; also ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oakum::plan::Ecosystem;
    use oakum::state::ReleaseSource;

    /// Every surface that reports the plan goes through `report`, the
    /// version pull request's templates included, so it marks derived-only
    /// releases there and nowhere else.
    #[test]
    fn report_marks_releases_made_only_of_dependency_updates() {
        let state: ReleaseState = serde_json::from_str(
            r#"{"schema_version":1,"target":"status","uncovered":[],"packages":[
                {"name":"app","ecosystem":"cargo","from":"0.1.0","to":"0.1.1","bump":"patch","source":{"kind":"intent"}},
                {"name":"lib","ecosystem":"cargo","from":"0.1.0","to":"0.1.1","bump":"patch","source":{"kind":"intent"}}]}"#,
        )
        .expect("state");
        let dropped = DroppedIntent {
            only_updates: BTreeSet::from([PackageId::new(Ecosystem::Cargo, "app")]),
            ..DroppedIntent::default()
        };
        let state = dropped.report(state);
        let sources: Vec<&ReleaseSource> = state
            .packages()
            .iter()
            .map(oakum::state::PackageRelease::source)
            .collect();
        assert_eq!(
            sources,
            [&ReleaseSource::DependencyUpdate, &ReleaseSource::Intent]
        );
    }
}
