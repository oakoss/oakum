//! What `version`'s planning refuses, and what stops it.

use std::io;

use oakum::plan::PackageId;
use oakum::state::BlockedReason;

use super::CliError;

/// Why planning produced no writes.
#[derive(Debug)]
pub(super) enum PlanningFailure {
    /// Content `version` refuses, every one the steps found, in step order.
    Refused {
        refusals: Vec<Refusal>,
        lifted: Vec<String>,
    },
    /// A read that failed or a look that could not happen, which ends planning.
    Stopped(Stop),
}

/// What ended planning, and the refusals found and lifted before it.
#[derive(Debug)]
pub(super) struct Stop {
    pub(super) err: Box<dyn std::error::Error>,
    /// The step's kind, when a step stopped rather than its setup.
    pub(super) reason: Option<BlockedReason>,
    pub(super) kept: Vec<Refusal>,
    pub(super) lifted: Vec<String>,
}

impl From<Box<dyn std::error::Error>> for PlanningFailure {
    fn from(err: Box<dyn std::error::Error>) -> Self {
        Self::Stopped(Stop {
            err,
            reason: None,
            kept: Vec::new(),
            lifted: Vec::new(),
        })
    }
}

impl From<CliError> for PlanningFailure {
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
#[derive(Default)]
pub(super) struct Refusals {
    kept: Vec<Refusal>,
    lifted: Vec<String>,
}

impl Refusals {
    pub(super) fn lift(&mut self, refused: String) {
        self.lifted.push(refused);
    }

    #[cfg(test)]
    pub(super) fn into_kept(self) -> Vec<Box<dyn std::error::Error>> {
        self.kept.into_iter().map(|kept| kept.err).collect()
    }

    /// The lifted refusals, unless anything was refused.
    pub(super) fn settle(self) -> Result<Vec<String>, PlanningFailure> {
        if !self.kept.is_empty() {
            return Err(PlanningFailure::Refused {
                refusals: self.kept,
                lifted: self.lifted,
            });
        }
        Ok(self.lifted)
    }

    /// A stop, carrying the refusals found and lifted before it.
    pub(super) fn stopped(self, stop: Stop) -> PlanningFailure {
        PlanningFailure::Stopped(Stop {
            kept: self.kept,
            lifted: self.lifted,
            ..stop
        })
    }

    /// A read that failed, or a look that could not happen, stops planning; a
    /// file found absent was looked for. A repeated refusal is one cause.
    pub(super) fn keep<T>(
        &mut self,
        about: (BlockedReason, Option<&PackageId>),
        result: Result<T, Box<dyn std::error::Error>>,
    ) -> Result<Option<T>, PlanningFailure> {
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
                    return Err(PlanningFailure::Stopped(Stop {
                        err,
                        reason: Some(about.0),
                        kept: Vec::new(),
                        lifted: Vec::new(),
                    }));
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

    use oakum::state::BlockedReason;

    use super::{in_context, PlanningFailure, Refusals, Stop};
    use crate::cli::CliError;

    /// A file found absent was looked for; a read that failed, or a look that
    /// could not happen, was not, and stops planning instead of joining it.
    #[test]
    fn only_what_was_looked_at_is_a_refusal() {
        let boxed = |err: Box<dyn std::error::Error>| -> Result<(), _> { Err(err) };
        let mut refusals = Refusals::default();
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
        assert_eq!(refusals.kept.len(), 3);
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
            assert!(matches!(
                refusals.keep((BlockedReason::Manifest, None), stopping),
                Err(PlanningFailure::Stopped(_))
            ));
        }
        assert_eq!(refusals.kept.len(), 3);
    }

    #[test]
    fn a_stop_carries_the_refusals_kept_and_lifted_before_it() {
        let mut refusals = Refusals::default();
        refusals
            .keep(
                (BlockedReason::Manifest, None),
                Err::<(), _>("bad key".into()),
            )
            .expect("kept");
        refusals.lift(String::from("lifted"));
        let stopped = refusals.stopped(Stop {
            err: "lost".into(),
            reason: Some(BlockedReason::Lockfile),
            kept: Vec::new(),
            lifted: Vec::new(),
        });
        let PlanningFailure::Stopped(stop) = stopped else {
            panic!("not a stop: {stopped:?}");
        };
        assert_eq!(stop.err.to_string(), "lost");
        let kept: Vec<String> = stop.kept.iter().map(|kept| kept.err.to_string()).collect();
        assert_eq!(kept, vec!["bad key"]);
        assert_eq!(stop.lifted, vec!["lifted"]);
    }

    #[test]
    fn settling_keeps_what_was_lifted_either_way() {
        let mut clean = Refusals::default();
        clean.lift(String::from("lifted"));
        assert_eq!(clean.settle().expect("settled"), vec!["lifted"]);

        let mut refused = Refusals::default();
        refused.lift(String::from("lifted"));
        refused
            .keep(
                (BlockedReason::Manifest, None),
                Err::<(), _>("bad key".into()),
            )
            .expect("kept");
        let Err(PlanningFailure::Refused { refusals, lifted }) = refused.settle() else {
            panic!("not refused");
        };
        assert_eq!(refusals.len(), 1);
        assert_eq!(lifted, vec!["lifted"]);
    }
}
