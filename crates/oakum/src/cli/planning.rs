//! `version`'s planning over a run's pending plan, and what each command makes
//! of it: `version` writes or refuses, `status` reports, `check` looks.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use oakum::state::{Blocked, BlockedReason};

use super::invocation::Invocation;
use super::refusals::PlanningFailure;
use super::version::{consumed_ids, planned_writes, MergeInto, PlannedWrites, PlanningInput};
use super::CliError;

/// One planning run, built from the run's [`Invocation`] so every command
/// plans the same pending plan.
pub(super) struct Planning {
    outcome: Result<(PlannedWrites, Vec<String>), PlanningFailure>,
}

impl Planning {
    /// Reads the intent and the pending plan before planning; the caller
    /// settles where the merge comes from first, in its own order.
    ///
    /// # Errors
    ///
    /// The intent or the pending plan could not be read.
    pub(super) fn of(
        invocation: &Invocation<'_>,
        merge_into: MergeInto<'_>,
        notes_file: Option<&Path>,
    ) -> Result<Self, CliError> {
        let intent = invocation.intent()?;
        let pending = invocation.pending()?;
        let consume_ids = consumed_ids(invocation.config, &intent.files)?;
        let outcome = planned_writes(
            &PlanningInput {
                repo: invocation.repo,
                config: invocation.config,
                workspace: &invocation.workspace,
                git: invocation.git,
                intent: &pending.intent,
                plan: &pending.plan,
                consume_ids: &consume_ids,
                merge_into,
            },
            notes_file,
        );
        Ok(Self { outcome })
    }

    /// `version`'s: the writes, or the error it refuses with.
    pub(super) fn writes(self) -> Result<PlannedWrites, Box<dyn std::error::Error>> {
        self.outcome.map(|(writes, _)| writes).map_err(refused)
    }

    /// `status`'s and `check`'s: what `version` would refuse, lift, and where
    /// it stopped.
    pub(super) fn look(self) -> PlanningLook {
        match self.outcome {
            Ok((_, lifted)) => PlanningLook {
                changelogs: BTreeSet::new(),
                blocked: Vec::new(),
                lifted,
                stopped: None,
            },
            Err(failure) => looked(failure),
        }
    }
}

/// `version`'s error: a lone refusal or stop is returned as itself.
fn refused(failure: PlanningFailure) -> Box<dyn std::error::Error> {
    let (mut refusals, _, stop) = failure.into_parts();
    match stop {
        Some(stop) if refusals.is_empty() => stop.err,
        Some(stop) => {
            let stopped = CliError::from_boxed(stop.err);
            let before: Vec<String> = refusals.iter().map(|kept| kept.err.to_string()).collect();
            Box::new(stopped.recast(format!("{stopped}{}", before_it(&before))))
        }
        None if refusals.len() == 1 => refusals.remove(0).err,
        None => {
            let lines: Vec<String> = refusals.iter().map(|kept| kept.err.to_string()).collect();
            format!(
                "the plan has {} problems to fix before it can be versioned:\n  {}",
                lines.len(),
                lines.join("\n  ")
            )
            .into()
        }
    }
}

fn looked(failure: PlanningFailure) -> PlanningLook {
    let changelogs = failure.changelogs().iter().cloned().collect();
    let (refusals, lifted, stop) = failure.into_parts();
    PlanningLook {
        changelogs,
        blocked: refusals
            .into_iter()
            .map(|refusal| Blocked::new(refusal.reason, refusal.package, refusal.err.to_string()))
            .collect(),
        lifted,
        stopped: stop.map(|stop| {
            // A file looked for and not found, as `Refusals::keep` reads one,
            // is refused; any other stop is a look that did not finish.
            let refused = stop
                .err
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound);
            let detail = CliError::from_boxed(stop.err).detail();
            (
                stop.reason,
                if refused {
                    CliError::new(format!(
                        "{detail}; reading what `oakum version` would refuse"
                    ))
                } else {
                    CliError::unverified(format!(
                        "unverified: {detail}; reading what `oakum version` would refuse"
                    ))
                },
            )
        }),
    }
}

/// How a stop names the refusals found before it.
fn before_it<S: AsRef<str>>(before: &[S]) -> String {
    let lines: Vec<&str> = before.iter().map(AsRef::as_ref).collect();
    format!(
        "; before it, `oakum version` would refuse:\n  {}",
        lines.join("\n  ")
    )
}

/// What `status` and `check` report of [`Planning`].
#[derive(Clone)]
pub(super) struct PlanningLook {
    /// The changelog files whose write a refusal or the stop is about,
    /// which the changelogs look leaves to this one.
    pub(super) changelogs: BTreeSet<PathBuf>,
    /// Every refusal `version` would make.
    pub(super) blocked: Vec<Blocked>,
    /// Changelog entries refused as the tree stands that the merge's
    /// provenance renders.
    pub(super) lifted: Vec<String>,
    /// What ended planning, leaving the plan unverified past it, and the
    /// kind of step it ended in.
    pub(super) stopped: Option<(Option<BlockedReason>, CliError)>,
}

impl PlanningLook {
    /// A stop as the caller's error, naming the refusals found before it.
    pub(super) fn or_unverified(self) -> Result<Self, CliError> {
        let Some((_, stop)) = self.stopped else {
            return Ok(self);
        };
        if self.blocked.is_empty() {
            return Err(stop);
        }
        let before: Vec<&str> = self.blocked.iter().map(Blocked::detail).collect();
        Err(CliError::unverified(format!(
            "unverified: {}{}",
            stop.detail(),
            before_it(&before)
        )))
    }
}

#[cfg(test)]
mod tests {
    use oakum::state::{Blocked, BlockedReason};

    use super::Planning;
    use crate::cli::refusals::{Refusals, Stop};
    use crate::cli::version::PlannedWrites;
    use crate::cli::write_set::Consume;
    use crate::cli::CliError;

    fn nothing_written() -> PlannedWrites {
        PlannedWrites {
            writes: Vec::new(),
            consume: Consume::default(),
            lockfile_left: Vec::new(),
            anchor_notes: Vec::new(),
            release_notes: Vec::new(),
        }
    }

    fn planning(refused: &[&str], stop: Option<&str>) -> Planning {
        Planning {
            outcome: Refusals::collect(|refusals| {
                refusals.lift(String::from("stood in"));
                for text in refused {
                    refusals.keep(
                        (BlockedReason::Manifest, None),
                        Err::<(), _>(Box::<dyn std::error::Error>::from(*text)),
                    )?;
                }
                match stop {
                    Some(text) => Err(Stop {
                        err: Box::new(CliError::unverified(format!("unverified: {text}"))),
                        reason: Some(BlockedReason::Changelog),
                    }),
                    None => Ok(nothing_written()),
                }
            }),
        }
    }

    fn written(planning: Planning) -> Result<(), String> {
        planning.writes().map(|_| ()).map_err(|err| err.to_string())
    }

    #[test]
    fn version_refuses_one_problem_as_itself_and_several_as_a_list() {
        assert_eq!(written(planning(&[], None)), Ok(()));
        assert_eq!(written(planning(&["bad key"], None)), Err("bad key".into()));
        assert_eq!(
            written(planning(&["bad key", "bad path"], None)),
            Err(
                "the plan has 2 problems to fix before it can be versioned:\n  bad key\n  bad path"
                    .into()
            )
        );
    }

    #[test]
    fn version_names_what_it_would_refuse_before_a_stop() {
        assert_eq!(
            written(planning(&[], Some("lost"))),
            Err("unverified: lost".into())
        );
        assert_eq!(
            written(planning(&["bad key", "bad path"], Some("lost"))),
            Err(
                "unverified: lost; before it, `oakum version` would refuse:\n  bad key\n  bad path"
                    .into()
            )
        );
        for refused in [&[][..], &["bad key"][..]] {
            let err = planning(refused, Some("lost"))
                .writes()
                .err()
                .expect("a stop");
            assert_eq!(CliError::from_boxed(err).exit_code(), 2, "{refused:?}");
        }
    }

    #[test]
    fn the_look_keeps_refusals_lifted_entries_and_the_stop() {
        let clean = planning(&[], None).look();
        assert!(clean.blocked.is_empty() && clean.stopped.is_none());
        assert_eq!(clean.lifted, vec!["stood in"]);

        let stopped = planning(&["bad key"], Some("lost")).look();
        let blocked: Vec<&str> = stopped.blocked.iter().map(Blocked::detail).collect();
        assert_eq!(blocked, vec!["bad key"]);
        assert_eq!(stopped.lifted, vec!["stood in"]);
        let Some((reason, stop)) = &stopped.stopped else {
            panic!("no stop");
        };
        assert_eq!(*reason, Some(BlockedReason::Changelog));
        assert_eq!(stop.exit_code(), 2);
        assert_eq!(
            stop.detail(),
            "lost; reading what `oakum version` would refuse"
        );
    }

    #[test]
    fn status_reads_a_stop_as_unverified_naming_what_came_before() {
        let refused = planning(&["bad key"], None).look().or_unverified();
        assert_eq!(refused.map(|look| look.blocked.len()).ok(), Some(1));

        let alone = planning(&[], Some("lost")).look().or_unverified();
        let err = alone.err().expect("a stop");
        assert_eq!(err.exit_code(), 2);
        assert_eq!(
            err.detail(),
            "lost; reading what `oakum version` would refuse"
        );

        let after = planning(&["bad key"], Some("lost")).look().or_unverified();
        let err = after.err().expect("a stop");
        assert_eq!(err.exit_code(), 2);
        assert_eq!(
            err.detail(),
            "lost; reading what `oakum version` would refuse; before it, `oakum version` would refuse:\n  bad key"
        );
    }
}
