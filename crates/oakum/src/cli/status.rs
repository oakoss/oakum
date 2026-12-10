//! `oakum status`: emit versioned release state, never deliver it (ADR-0016).

use clap::Args;

use oakum::state::RenderTarget;

use super::config::load_config;
use super::git::Git;
use super::release_state::{open_for_state, release_state, CoverageMode};
use super::render::render_summary;
use super::repository;
use super::CliError;
use super::{deliver_out, deliver_report, say_err};

#[derive(Debug, Args)]
pub(super) struct StatusArgs {
    /// Print the versioned `ReleaseState` JSON document instead of a render.
    #[arg(long, conflicts_with = "template")]
    json: bool,
    /// Named render. Only `summary` is built in, and it is the default.
    #[arg(long, value_name = "NAME")]
    template: Option<String>,
    #[arg(long, value_name = "REF", help = super::FROM_PLAN)]
    from: Option<String>,
}

pub(super) fn run(args: &StatusArgs) -> Result<(), CliError> {
    let target = presentation(args)?;
    let repo = repository::discover()?;
    let config = load_config(&repo)?;
    if config.is_default() {
        say_err(super::config::DEFAULTS_NOTE);
    }
    let git = Git::at_repository(&repo)?;
    let invocation = open_for_state(&repo, &config, &git, args.from.as_deref())?;
    let (state, next) = release_state(&invocation, target, CoverageMode::Reported)?;
    if args.json {
        let report =
            serde_json::to_string_pretty(&state).map_err(|err| CliError::new(err.to_string()))?;
        deliver_out(&report).map_err(|err| CliError::undelivered("report", &err))?;
        return Ok(());
    }
    deliver_report(&render_summary(&state, Some(&next)))
        .map_err(|err| CliError::undelivered("report", &err))?;
    Ok(())
}

fn presentation(args: &StatusArgs) -> Result<RenderTarget, CliError> {
    if args.json {
        return Ok(RenderTarget::Status);
    }
    match args.template.as_deref().unwrap_or("summary") {
        "summary" => Ok(RenderTarget::Summary),
        name => Err(CliError::new(format!(
            "unknown template `{name}`; known: summary"
        ))),
    }
}
