//! What one command run reads: its workspace, tags, intent and plan, each read
//! once and shared across the run.

use std::cell::OnceCell;

use oakum::plan::Workspace;

use super::base_ref::BaseRef;
use super::config::LoadedConfig;
use super::git::Git;
use super::intent::{load_plan_intent, PlanIntent};
use super::release_state::PendingPlan;
use super::repository::Repository;
use super::tags::TagHistory;
use super::workspace::discover_validated;
use super::CliError;

/// The private fields make [`Self::open`] the only way in: a struct literal
/// would skip the selection check discovery carries, which was measured turning
/// an unknown `include` from a refusal into `versioned nothing` at exit 0.
pub(super) struct Invocation<'a> {
    pub(super) repo: &'a Repository,
    pub(super) config: &'a LoadedConfig,
    /// Opened by the command, offline or not as it decides.
    pub(super) git: &'a Git,
    pub(super) workspace: Workspace,
    pub(super) history: TagHistory,
    from: Option<&'a str>,
    intent: OnceCell<Result<PlanIntent, CliError>>,
    pending: OnceCell<Result<PendingPlan, CliError>>,
}

impl<'a> Invocation<'a> {
    /// # Errors
    ///
    /// Discovery, or a selection naming a package the workspace does not have.
    pub(super) fn open(
        repo: &'a Repository,
        config: &'a LoadedConfig,
        git: &'a Git,
        from: Option<&'a str>,
    ) -> Result<Self, CliError> {
        Ok(Self {
            workspace: discover_validated(repo, config)?,
            repo,
            config,
            git,
            history: TagHistory::default(),
            from,
            intent: OnceCell::new(),
            pending: OnceCell::new(),
        })
    }

    pub(super) fn from(&self) -> Option<&'a str> {
        self.from
    }

    pub(super) fn base(&self) -> BaseRef<'a> {
        BaseRef::new(self.git, self.from)
    }

    pub(super) fn intent(&self) -> Result<&PlanIntent, CliError> {
        self.intent
            .get_or_init(|| {
                load_plan_intent(
                    self.git,
                    &self.history,
                    self.repo,
                    &self.workspace,
                    self.config,
                    self.from,
                )
                .map_err(CliError::from)
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    pub(super) fn pending(&self) -> Result<&PendingPlan, CliError> {
        self.pending
            .get_or_init(|| {
                let intent = self.intent()?;
                PendingPlan::compose(
                    self.config,
                    &self.workspace,
                    intent.files.clone(),
                    intent.updates.clone(),
                    intent.dropped.clone(),
                )
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}
