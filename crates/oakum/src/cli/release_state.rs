//! The one path from a repository to a [`ReleaseState`] for `status` and
//! `ci pr-status`, and the plan pipeline `version` shares with it.

use std::collections::{BTreeMap, BTreeSet};

use oakum::manifest::PnpmInstalled;
use oakum::plan::{
    aggregate_with_updates, compose_managed, declared_range, explain_plan, AggregatedBump,
    BumpFile, CascadeAs, ComposeError, DependencyUpdate, Explain, Origin, PackageId, Plan,
    Workspace,
};
use oakum::state::{Blocked, Coverage, CoverageOutcome, ReleaseState, RenderTarget, Unlinked};

use super::config::{intent_names_unmanaged, LoadedConfig, PlanIntentSource};
use super::coverage::{self, CoverageReading};
use super::generate::resolve_from_ref;
use super::git::{Git, Op};
use super::intent::{load_plan_intent, DroppedIntent, PlanIntent};
use super::lockfiles;
use super::preconditions;
use super::render::NextStep;
use super::repository;
use super::say_err;
use super::tags::TagHistory;
use super::verdict::verdict_line;
use super::version::MergeInto;
use super::workspace::discover_validated;
use super::CliError;

/// The workspace, the git handle and the bump files, discovered once for a
/// caller about to plan. Named apart from `preconditions::Loaded`, which is
/// `check`'s config-and-workspace pair: these are the three a planner needs.
///
/// The selection check rides here rather than at each call site, because a
/// caller that discovers a workspace and forgets to validate it against the
/// config plans over packages the config never named.
pub(super) struct Discovered {
    workspace: Workspace,
    git: Git,
    history: TagHistory,
    files: Vec<BumpFile>,
    updates: Vec<DependencyUpdate>,
    dropped: DroppedIntent,
}

impl Discovered {
    /// # Errors
    ///
    /// Discovery, a selection naming a package the workspace does not have,
    /// a git handle that cannot open, or bump files that cannot be read.
    pub(super) fn read(
        repo: &repository::Repository,
        config: &LoadedConfig,
        from: Option<&str>,
    ) -> Result<Self, CliError> {
        let workspace = discover_validated(repo, config)?;
        let git = Git::at_repository(repo)?;
        let history = TagHistory::default();
        let PlanIntent {
            files,
            updates,
            dropped,
            ..
        } = load_plan_intent(&git, &history, repo, &workspace, config, from)?;
        Ok(Self {
            workspace,
            git,
            history,
            files,
            updates,
            dropped,
        })
    }

    /// The parts, for a caller about to plan. Private fields plus this are
    /// what make [`Self::read`] the only way in: a struct literal elsewhere
    /// would skip the selection check this type exists to carry, which was
    /// measured turning an unknown `include` from a refusal into `versioned
    /// nothing` at exit 0.
    pub(super) fn into_parts(
        self,
    ) -> (
        Workspace,
        Git,
        TagHistory,
        Vec<BumpFile>,
        Vec<DependencyUpdate>,
        DroppedIntent,
    ) {
        (
            self.workspace,
            self.git,
            self.history,
            self.files,
            self.updates,
            self.dropped,
        )
    }
}

/// The pending intent, aggregated and composed. Every planner composes here, so
/// [`DroppedIntent::only_updates`] is set wherever a plan exists.
pub(super) struct PendingPlan {
    pub(super) intent: BTreeMap<PackageId, AggregatedBump>,
    pub(super) plan: Plan,
    pub(super) dropped: DroppedIntent,
}

impl PendingPlan {
    /// # Errors
    ///
    /// The plan does not compose under the config.
    pub(super) fn compose(
        config: &LoadedConfig,
        workspace: &Workspace,
        files: Vec<BumpFile>,
        updates: Vec<DependencyUpdate>,
        dropped: DroppedIntent,
    ) -> Result<Self, CliError> {
        let intent = aggregate_with_updates(files, updates);
        let plan = compose_plan(config, workspace, &intent)?;
        let dropped = DroppedIntent {
            only_updates: only_dependency_updates(&intent),
            ..dropped
        };
        Ok(Self {
            intent,
            plan,
            dropped,
        })
    }
}

/// What a caller does when the coverage look fails. Named rather than implied:
/// left to whichever of `match` or `?` a call site happens to write, the
/// disposition is inherited rather than chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CoverageMode {
    /// A failed look refuses — the caller cannot answer without it.
    Required,
    /// A failed look is recorded as not run, and the report goes out saying so.
    Reported,
}

/// The one path from a repository to a [`ReleaseState`], for `status` and `ci
/// pr-status`. Building it twice is how two renderers of the same state come to
/// disagree. The version-PR body is not here: `ci::pr_body` renders a plan it
/// already holds, with no repository to look at, which is why its coverage is
/// `NotAsked` rather than a look that failed.
///
/// Takes the config rather than loading one, so the config that chose the
/// channel is the config that built the plan; the workspace is discovered
/// here, once. Measured before this: `ci pr-status` opened `_config.toml`
/// twice.
pub(super) fn release_state(
    repo: &repository::Repository,
    config: &LoadedConfig,
    from: Option<&str>,
    target: RenderTarget,
    mode: CoverageMode,
) -> Result<(ReleaseState, NextStep), CliError> {
    if let Some(from) = from {
        require_ref(&Git::at_repository(repo)?, from)?;
    }
    let Discovered {
        workspace,
        git,
        history,
        files,
        updates,
        dropped,
    } = Discovered::read(repo, config, from)?;
    let mut generate_from = None;
    let coverage = resolve_coverage(
        resolve_from_ref(&git, from)
            .map_err(CliError::from)
            .and_then(|base| CoverageReading::read(&git, repo, &workspace, config, &base))
            .and_then(|reading| {
                generate_from = reading.generate_from(config);
                coverage::changed_by_standing(
                    &git,
                    &workspace,
                    &reading.covering,
                    from,
                    |package| config.standing(package),
                )
            }),
        mode,
    )?;
    let next = match config.plan_intent_source()? {
        PlanIntentSource::ChangeFiles => NextStep::BumpFiles {
            pending: files.len(),
            generate: config.generate_allowed(),
            generate_from,
        },
        PlanIntentSource::CommitsOnly => NextStep::Commits,
    };
    let consume_ids = super::version::consumed_ids(config, &files)?;
    let PendingPlan {
        intent,
        plan,
        dropped,
    } = PendingPlan::compose(config, &workspace, files, updates, dropped)?;
    let hand_set =
        preconditions::hand_set_versions(&git, &history, repo, config, &workspace, plan.changes())?
            .reported()?;
    let mut blocked: Vec<Blocked> = hand_set.iter().map(Blocked::hand_set).collect();
    if matches!(
        target,
        RenderTarget::Status | RenderTarget::Comment | RenderTarget::Summary
    ) {
        let base = resolve_from_ref(&git, from).map_err(|err| err.to_string());
        let merge_into = merge_into(&git, from, base.as_deref().map_err(String::as_str))?;
        blocked.extend(
            super::version::blocked_by_planning(
                &super::version::PlanningInput {
                    repo,
                    config,
                    workspace: &workspace,
                    git: &git,
                    intent: &intent,
                    plan: &plan,
                    consume_ids: &consume_ids,
                    merge_into,
                },
                None,
            )
            .or_unverified()?
            .blocked,
        );
    }
    let state = dropped
        .report(ReleaseState::from_plan(&plan, coverage, target))
        .with_hand_set(hand_set)
        .with_blocked(blocked)
        .with_retired(preconditions::retired_packages(
            &git, &history, config, &workspace,
        ));
    let state = if matches!(target, RenderTarget::Status | RenderTarget::Summary) {
        state.with_unlinked(unlinked(repo, config, &workspace))
    } else {
        state
    };
    let state = if preconditions::manages_nothing(config, &workspace) {
        state.managing_nothing()
    } else if preconditions::selection_is_empty(config, &workspace) {
        state.selection_emptied()
    } else {
        state
    };
    Ok((state, next))
}

/// There `version` runs on this tree, with no merge to supply provenance; CI's
/// detached pull-request checkout is not on it.
/// Where `status` and `check` read provenance from; the branch is asked only
/// once a base resolved, so a directory git cannot open reports as before.
pub(super) fn merge_into<'a>(
    git: &Git,
    from: Option<&str>,
    base: Result<&'a str, &'a str>,
) -> Result<MergeInto<'a>, CliError> {
    Ok(match base {
        Ok(_) if on_base_branch(git, from)? => MergeInto::BaseBranch,
        base => MergeInto::Base(base),
    })
}

fn on_base_branch(git: &Git, from: Option<&str>) -> Result<bool, CliError> {
    let Some(branch) = git.optional_text(Op::CurrentBranch)? else {
        return Ok(false);
    };
    Ok(match from {
        Some(base) => {
            if base.strip_prefix("refs/heads/") == Some(branch.as_str()) {
                return Ok(true);
            }
            let base = base.strip_prefix("refs/remotes/").unwrap_or(base);
            base == branch || base.split_once('/').is_some_and(|(_, rest)| rest == branch)
        }
        None => matches!(branch.as_str(), "main" | "master"),
    })
}

/// A `--from` git does not have is refused in `check`'s words before any
/// look reads it, whatever the config reads intent from.
pub(super) fn require_ref(git: &Git, from: &str) -> Result<(), CliError> {
    if names_a_ref(git, from)? {
        return Ok(());
    }
    Err(CliError::new(format!(
        "no base ref to diff from (git has no `{from}`)"
    )))
}

/// Whether git has the `--from` a user typed; `check` asks the same.
pub(super) fn names_a_ref(git: &Git, from: &str) -> Result<bool, CliError> {
    // `rev-parse --verify` echoes a full object id without looking it up;
    // `^{object}` does. Only for an id: after `:/` it would join the pattern.
    let lookup = if is_object_id(from) {
        format!("{from}^{{object}}")
    } else {
        from.to_owned()
    };
    git.predicate(Op::RefExists { reference: &lookup })
}

/// A full SHA-1 or SHA-256 object id.
fn is_object_id(from: &str) -> bool {
    matches!(from.len(), 40 | 64) && from.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// For `status` alone: on a pull request's comment or job summary a deliberate
/// registry pin would be reported on every run. Excluded dependents are left
/// out, since an exclusion is a decision. Discovery names the candidates; the
/// lockfile says which pnpm fetched.
fn unlinked(
    repo: &repository::Repository,
    config: &LoadedConfig,
    workspace: &Workspace,
) -> Result<Vec<Unlinked>, String> {
    let candidates: Vec<(&str, Unlinked)> = workspace
        .packages()
        .filter(|package| config.standing(package) != coverage::Standing::Excluded)
        .flat_map(|package| {
            package
                .unlinked_dependencies()
                .iter()
                .filter_map(move |dependency| {
                    let member =
                        workspace.get(&PackageId::new(package.id().ecosystem, &dependency.on))?;
                    Some((
                        package.manifest_dir(),
                        Unlinked::new(package.id().clone(), dependency, member.version().clone()),
                    ))
                })
        })
        .collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let wanted: Vec<(&str, &str)> = candidates
        .iter()
        .map(|(dir, entry)| (*dir, entry.declared_as()))
        .collect();
    let installed = lockfiles::pnpm_installs(repo, workspace, &wanted)?;
    Ok(candidates
        .into_iter()
        .zip(installed)
        .filter(|(_, installed)| *installed == PnpmInstalled::Fetched)
        .map(|((_, entry), _)| entry)
        .collect())
}

/// One plan pipeline for every renderer, under the config's version selection.
/// Measured before this: `version` carried its own copy, so two pipelines fed
/// one renderer.
pub(super) fn compose_plan(
    config: &LoadedConfig,
    workspace: &Workspace,
    intent: &BTreeMap<PackageId, AggregatedBump>,
) -> Result<Plan, CliError> {
    compose_managed(
        workspace,
        intent,
        |id| config.versioning_for(&id.name),
        CASCADE_AS,
        |package| config.version_managed(package),
    )
    .map_err(|err| match err {
        ComposeError::Unmanaged(id) => CliError::new(intent_names_unmanaged(&id.name)),
        err => CliError::new(err.to_string()),
    })
}

/// The cascade level [`compose_plan`] plans with, and so the one
/// [`explain`] must trace under.
const CASCADE_AS: CascadeAs = CascadeAs::Patch;

/// The packages whose every releasing contribution is a dependency update.
pub(super) fn only_dependency_updates(
    intent: &BTreeMap<PackageId, AggregatedBump>,
) -> BTreeSet<PackageId> {
    intent
        .iter()
        .filter(|(_, bump)| {
            let mut releasing = bump
                .contributions()
                .iter()
                .filter(|contribution| contribution.level().is_release())
                .peekable();
            releasing.peek().is_some()
                && releasing.all(|contribution| contribution.origin() == Origin::DependencyUpdate)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// The trace of a plan [`compose_plan`] built, for `check --explain`. The
/// adapters are the ones `compose` itself uses, so the trace describes that plan.
pub(super) fn explain(workspace: &Workspace, plan: &Plan) -> Explain {
    explain_plan(workspace, plan, CASCADE_AS, declared_range)
}

/// What a failed look becomes, given the caller's disposition. Pure, so the one
/// distinction [`CoverageMode`] exists to draw is testable without a repository
/// — the alternative is a shallow-clone fixture and a subprocess, which is how
/// the disposition went unguarded in the first place.
fn resolve_coverage(
    look: Result<Coverage, CliError>,
    mode: CoverageMode,
) -> Result<CoverageOutcome, CliError> {
    match look {
        Ok(coverage) => Ok(CoverageOutcome::Ran(coverage)),
        Err(err) if mode == CoverageMode::Required => Err(err),
        Err(err) => {
            say_err(&format!(
                "unverified: coverage not checked: {}",
                verdict_line(&err.detail())
            ));
            Ok(CoverageOutcome::Failed)
        }
    }
}

pub(super) fn apply_package_overrides(
    workspace: &Workspace,
    config: &LoadedConfig,
) -> Result<Workspace, Box<dyn std::error::Error>> {
    let packages: Vec<_> = workspace
        .packages()
        .cloned()
        .map(
            |pkg| match config.resolves_dependencies_at(&pkg.id().name) {
                Some(at) => pkg.with_resolves_dependencies_at(at),
                None => pkg,
            },
        )
        .collect();
    Workspace::new(packages)
        .map(|built| built.with_discovery_paths(workspace))
        .map_err(|err| CliError::new(err.to_string()).into())
}

/// The disposition [`CoverageMode`] names, at unit level. The same distinction
/// costs a shallow-clone fixture and a subprocess to observe end to end.
#[cfg(test)]
mod disposition {
    use oakum::state::{Coverage, CoverageOutcome};

    use super::{resolve_coverage, CoverageMode};
    use crate::cli::CliError;

    fn failed_look() -> Result<Coverage, CliError> {
        Err(CliError::unverified("unverified: shallow clone"))
    }

    #[test]
    fn a_required_look_that_failed_refuses() {
        assert!(resolve_coverage(failed_look(), CoverageMode::Required).is_err());
    }

    #[test]
    fn a_reported_look_that_failed_is_recorded_not_refused() {
        assert_eq!(
            resolve_coverage(failed_look(), CoverageMode::Reported).expect("reported"),
            CoverageOutcome::Failed
        );
    }

    #[test]
    fn a_look_that_ran_carries_its_answers_under_either_disposition() {
        for mode in [CoverageMode::Required, CoverageMode::Reported] {
            let outcome = resolve_coverage(Ok(Coverage::default()), mode).expect("ran");
            assert_eq!(outcome, CoverageOutcome::Ran(Coverage::default()));
        }
    }
}
