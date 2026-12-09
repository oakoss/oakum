//! What `version`'s planning refuses, and what stops it.

use std::io;

use oakum::plan::PackageId;
use oakum::state::BlockedReason;

use super::CliError;

/// Why planning produced no writes, as [`Refusals::collect`] returns it.
#[derive(Debug)]
pub(super) enum PlanningFailure {
    /// Content `version` refuses, every one the steps found, in step order.
    Refused {
        refusals: Vec<Refusal>,
        lifted: Vec<String>,
    },
    /// What ended planning, with the refusals found and lifted before it.
    Stopped {
        stop: Stop,
        kept: Vec<Refusal>,
        lifted: Vec<String>,
    },
}

/// What ended planning.
#[derive(Debug)]
pub(super) struct Stop {
    pub(super) err: Box<dyn std::error::Error>,
    /// The step's kind, when the stop came through [`Refusals::keep`].
    pub(super) reason: Option<BlockedReason>,
}

impl From<Box<dyn std::error::Error>> for Stop {
    fn from(err: Box<dyn std::error::Error>) -> Self {
        Self { err, reason: None }
    }
}

impl From<CliError> for Stop {
    fn from(err: CliError) -> Self {
        Self::from(Box::new(err) as Box<dyn std::error::Error>)
    }
}

/// One thing `version` refuses, and what it is about.
#[derive(Debug)]
pub(super) struct Refusal {
    pub(super) reason: BlockedReason,
    pub(super) package: Option<PackageId>,
    pub(super) err: Box<dyn std::error::Error>,
}

/// The refusals planning found without stopping, and the ones the merge's
/// provenance lifted.
pub(super) struct Refusals {
    kept: Vec<Refusal>,
    lifted: Vec<String>,
}

impl Refusals {
    /// Runs `plan`, returning its value and the lifted refusals unless a step
    /// kept a refusal or planning stopped.
    pub(super) fn collect<T>(
        plan: impl FnOnce(&mut Self) -> Result<T, Stop>,
    ) -> Result<(T, Vec<String>), PlanningFailure> {
        let mut refusals = Self {
            kept: Vec::new(),
            lifted: Vec::new(),
        };
        let Self { kept, lifted } = match plan(&mut refusals) {
            Ok(value) if refusals.kept.is_empty() => return Ok((value, refusals.lifted)),
            Ok(_) => refusals,
            Err(stop) => {
                return Err(PlanningFailure::Stopped {
                    stop,
                    kept: refusals.kept,
                    lifted: refusals.lifted,
                })
            }
        };
        Err(PlanningFailure::Refused {
            refusals: kept,
            lifted,
        })
    }

    pub(super) fn lift(&mut self, refused: String) {
        self.lifted.push(refused);
    }

    /// A read that failed, or a look that could not happen, stops planning; a
    /// file found absent was looked for. A repeated refusal is one cause.
    pub(super) fn keep<T>(
        &mut self,
        about: (BlockedReason, Option<&PackageId>),
        result: Result<T, Box<dyn std::error::Error>>,
    ) -> Result<Option<T>, Stop> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(err) => {
                let stops = match err.downcast_ref::<io::Error>() {
                    Some(io) => io.kind() != io::ErrorKind::NotFound,
                    None => err
                        .downcast_ref::<CliError>()
                        .is_some_and(|cli| cli.exit_code() == 2),
                };
                if stops {
                    return Err(Stop {
                        err,
                        reason: Some(about.0),
                    });
                }
                let said = err.to_string();
                if !self.kept.iter().any(|kept| kept.err.to_string() == said) {
                    self.kept.push(Refusal {
                        reason: about.0,
                        package: about.1.cloned(),
                        err,
                    });
                }
                Ok(None)
            }
        }
    }
}

/// Prefixes an error, keeping what [`Refusals::keep`] reads: an I/O error's
/// kind and an oakum error's outcome.
pub(super) fn in_context(
    err: Box<dyn std::error::Error>,
    context: &str,
) -> Box<dyn std::error::Error> {
    let err = match err.downcast::<io::Error>() {
        Ok(io) => return Box::new(io::Error::new(io.kind(), format!("{context}: {io}"))),
        Err(err) => err,
    };
    match err.downcast::<CliError>() {
        Ok(cli) => Box::new(cli.recast(format!("{context}: {cli}"))),
        Err(err) => format!("{context}: {err}").into(),
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use oakum::plan::{Ecosystem, PackageId};
    use oakum::state::BlockedReason;

    use super::{in_context, PlanningFailure, Refusals, Stop};
    use crate::cli::CliError;

    fn refused(text: &str) -> Result<(), Box<dyn std::error::Error>> {
        Err(text.into())
    }

    /// A file found absent was looked for; a read that failed, or a look that
    /// could not happen, was not, and stops planning instead of joining it.
    #[test]
    fn only_what_was_looked_at_is_a_refusal() {
        let boxed = |err: Box<dyn std::error::Error>| -> Result<(), _> { Err(err) };
        let collected = Refusals::collect(|refusals| {
            for refused in [
                boxed("bad key".into()),
                boxed(Box::new(io::Error::new(io::ErrorKind::NotFound, "gone"))),
                boxed(Box::new(CliError::new("refused"))),
            ] {
                assert!(refusals
                    .keep((BlockedReason::Manifest, None), refused)
                    .expect("kept")
                    .is_none());
            }
            for stopping in [
                boxed(Box::new(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "no",
                ))),
                boxed(Box::new(CliError::unverified("unverified: lost"))),
                boxed(in_context(
                    Box::new(io::Error::new(io::ErrorKind::InvalidData, "not a file")),
                    "extra-files `x` for `y`",
                )),
            ] {
                assert!(refusals
                    .keep((BlockedReason::Manifest, None), stopping)
                    .is_err());
            }
            assert_eq!(refusals.kept.len(), 3);
            Ok(())
        });
        assert!(matches!(
            collected,
            Err(PlanningFailure::Refused { refusals, .. }) if refusals.len() == 3
        ));
    }

    #[test]
    fn a_stop_carries_the_refusals_kept_and_lifted_before_it() {
        let collected = Refusals::collect(|refusals| -> Result<(), Stop> {
            refusals.keep((BlockedReason::Manifest, None), refused("bad key"))?;
            refusals.lift(String::from("lifted"));
            Err(Stop {
                err: "lost".into(),
                reason: Some(BlockedReason::Lockfile),
            })
        });
        let Err(PlanningFailure::Stopped { stop, kept, lifted }) = collected else {
            panic!("not a stop: {collected:?}");
        };
        assert_eq!(stop.err.to_string(), "lost");
        let kept: Vec<String> = kept.iter().map(|kept| kept.err.to_string()).collect();
        assert_eq!(kept, vec!["bad key"]);
        assert_eq!(lifted, vec!["lifted"]);
    }

    #[test]
    fn collecting_keeps_what_was_lifted_either_way() {
        let clean = Refusals::collect(|refusals| {
            refusals.lift(String::from("lifted"));
            Ok("planned")
        });
        assert_eq!(
            clean.expect("collected"),
            ("planned", vec![String::from("lifted")])
        );

        let refused = Refusals::collect(|refusals| {
            refusals.lift(String::from("lifted"));
            refusals.keep((BlockedReason::Manifest, None), refused("bad key"))
        });
        let Err(PlanningFailure::Refused { refusals, lifted }) = refused else {
            panic!("not refused: {refused:?}");
        };
        assert_eq!(refusals.len(), 1);
        assert_eq!(lifted, vec!["lifted"]);
    }

    #[test]
    fn a_refusal_said_twice_is_kept_once() {
        let collected = Refusals::collect(|refusals| {
            for package in [None, Some(&PackageId::new(Ecosystem::Cargo, "demo"))] {
                refusals.keep((BlockedReason::Manifest, package), refused("bad key"))?;
            }
            Ok(())
        });
        let Err(PlanningFailure::Refused { refusals, .. }) = collected else {
            panic!("not refused: {collected:?}");
        };
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusals[0].package, None);
    }
}
