//! The base a run compares against: the `--from` a user typed, or the default
//! base found once per [`Git`].

use super::git::{Git, Op};
use super::version::MergeInto;
use super::CliError;

/// The `--from` a run was given, and the base it stands for.
#[derive(Clone, Copy)]
pub(super) struct BaseRef<'a> {
    git: &'a Git,
    explicit: Option<&'a str>,
}

impl<'a> BaseRef<'a> {
    pub(super) fn new(git: &'a Git, explicit: Option<&'a str>) -> Self {
        Self { git, explicit }
    }

    /// A `--from` git does not have, refused in `check`'s words before any
    /// look reads it.
    pub(super) fn require(&self) -> Result<(), CliError> {
        let Some(from) = self.explicit else {
            return Ok(());
        };
        if names_a_ref(self.git, from)? {
            return Ok(());
        }
        Err(CliError::new(format!(
            "no base ref to diff from (git has no `{from}`)"
        )))
    }

    /// The `--from` as typed, or the default base.
    pub(super) fn resolve(&self) -> Result<String, CliError> {
        if let Some(from) = self.explicit {
            return Ok(String::from(from));
        }
        Ok(self.default()?.base)
    }

    fn default(&self) -> Result<DefaultBase, CliError> {
        self.git.default_base(|| default_base(self.git))
    }

    /// The base as a report quotes it, confirmed first: a typed `--from` git
    /// lacks is named rather than announced and then failed on.
    pub(super) fn confirmed(&self) -> Result<String, String> {
        let base = self.resolve().map_err(|err| err.detail())?;
        // A default base is a merge-base or a ref git has already verified; only
        // one the user typed can be missing.
        if self.explicit.is_none() {
            return Ok(base);
        }
        match names_a_ref(self.git, &base) {
            Ok(true) => Ok(base),
            Ok(false) => Err(format!("git has no `{base}`")),
            Err(err) => Err(err.detail()),
        }
    }

    /// Where `status` and `check` read provenance from; the branch is asked
    /// only once a base resolved, so a directory git cannot open reports as
    /// before.
    pub(super) fn merge_into<'b>(
        &self,
        base: Result<&'b str, &'b str>,
    ) -> Result<MergeInto<'b>, CliError> {
        Ok(match base {
            Ok(_) if self.on_base_branch()? => MergeInto::BaseBranch,
            base => MergeInto::Base(base),
        })
    }

    /// CI's detached pull-request checkout is on no branch, so never on the base.
    fn on_base_branch(&self) -> Result<bool, CliError> {
        let Some(branch) = self.git.optional_text(Op::CurrentBranch)? else {
            return Ok(false);
        };
        Ok(match self.explicit {
            Some(base) => {
                if base.strip_prefix("refs/heads/") == Some(branch.as_str()) {
                    return Ok(true);
                }
                let base = base.strip_prefix("refs/remotes/").unwrap_or(base);
                base == branch || base.split_once('/').is_some_and(|(_, rest)| rest == branch)
            }
            None => self.default()?.branch == branch,
        })
    }
}

/// The default base, and the branch whose ref it was found from.
#[derive(Clone)]
pub(super) struct DefaultBase {
    base: String,
    branch: String,
}

/// Tried when `origin/HEAD` names no ref git has: `init` plus `fetch`, as
/// `actions/checkout` runs them, and a push to a new remote leave it unset
/// (measured, git 2.56).
const FALLBACK_BASES: [&str; 4] = ["origin/main", "origin/master", "main", "master"];

fn default_base(git: &Git) -> Result<DefaultBase, CliError> {
    let remote_head = git.optional_text(Op::RemoteHead)?;
    for candidate in remote_head.as_deref().into_iter().chain(FALLBACK_BASES) {
        if git.predicate(Op::RefExists {
            reference: candidate,
        })? {
            // No common ancestor is a real answer (exit 1, empty streams);
            // fall back to the tip. A failure to look is an error.
            let base = match merge_base(git, candidate)? {
                Some(base) => base,
                None => String::from(candidate),
            };
            return Ok(DefaultBase {
                base,
                branch: branch_of(candidate).to_owned(),
            });
        }
    }
    Err(CliError::new(
        "could not find a default base ref; pass `--from <ref>`",
    ))
}

fn branch_of(reference: &str) -> &str {
    ["refs/heads/", "refs/remotes/origin/", "origin/"]
        .into_iter()
        .find_map(|prefix| reference.strip_prefix(prefix))
        .unwrap_or(reference)
}

fn merge_base(git: &Git, tip: &str) -> Result<Option<String>, CliError> {
    git.optional_text(Op::MergeBase { tip })
}

/// Whether git has the `--from` a user typed.
fn names_a_ref(git: &Git, from: &str) -> Result<bool, CliError> {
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

#[cfg(test)]
mod tests {
    use super::{merge_base, BaseRef, Git, MergeInto};
    use crate::cli::git::Reply;

    #[test]
    fn an_explicit_ref_is_kept_as_typed() {
        let git = Git::answering([]);
        let from = BaseRef::new(&git, Some("v1.0.0"))
            .resolve()
            .expect("explicit");
        assert_eq!(from, "v1.0.0");
        assert!(git.asked().is_empty(), "{:?}", git.asked());
    }

    #[test]
    fn the_default_base_is_the_merge_base_when_one_exists() {
        // `--quiet` still prints the object id on success.
        let git = Git::answering([
            ("symbolic-ref origin/HEAD", Reply::absent()),
            ("rev-parse --verify", Reply::said("tipsha")),
            ("merge-base", Reply::said("abc123")),
        ]);
        let from = BaseRef::new(&git, None).resolve().expect("resolved");
        assert_eq!(from, "abc123");
        assert_eq!(
            git.asked(),
            vec![
                String::from("symbolic-ref origin/HEAD"),
                String::from("rev-parse --verify"),
                String::from("merge-base"),
            ]
        );
    }

    #[test]
    fn the_default_base_falls_back_to_the_tip_when_histories_are_unrelated() {
        // Measured: unrelated histories → exit 1, empty streams (`said_no`).
        let git = Git::answering([
            ("symbolic-ref origin/HEAD", Reply::absent()),
            ("rev-parse --verify", Reply::said("tipsha")),
            ("merge-base", Reply::absent()),
        ]);
        let from = BaseRef::new(&git, None).resolve().expect("resolved");
        assert_eq!(from, "origin/main");
    }

    /// The tip each script leaves as the base names the candidate that matched.
    #[test]
    fn the_default_base_is_found_from_origin_head_then_the_fallbacks() {
        let develop = "refs/remotes/origin/develop";
        for (remote_head, missing, expected) in [
            (Reply::said(develop), 0, develop),
            // A dangling `origin/HEAD` still names its target.
            (Reply::said("refs/remotes/origin/gone"), 1, "origin/main"),
            (Reply::absent(), 0, "origin/main"),
            (Reply::absent(), 1, "origin/master"),
            (Reply::absent(), 3, "master"),
        ] {
            let mut script = vec![("symbolic-ref origin/HEAD", remote_head)];
            script.extend((0..missing).map(|_| ("rev-parse --verify", Reply::absent())));
            script.push(("rev-parse --verify", Reply::said("tipsha")));
            script.push(("merge-base", Reply::absent()));
            let git = Git::answering(script);
            let from = BaseRef::new(&git, None).resolve().expect("resolved");
            assert_eq!(from, expected);
        }
    }

    #[test]
    fn no_default_base_is_refused() {
        let mut script = vec![("symbolic-ref origin/HEAD", Reply::absent())];
        script.extend((0..4).map(|_| ("rev-parse --verify", Reply::absent())));
        let git = Git::answering(script);
        let err = BaseRef::new(&git, None).resolve().expect_err("none");
        assert_eq!(
            err.to_string(),
            "could not find a default base ref; pass `--from <ref>`"
        );
    }

    #[test]
    fn a_failed_origin_head_read_is_an_error() {
        let git = Git::answering([(
            "symbolic-ref origin/HEAD",
            Reply::failed(128, "fatal: not a git repository"),
        )]);
        let err = BaseRef::new(&git, None).resolve().expect_err("failed");
        assert!(err.to_string().contains("not a git repository"), "{err}");
        assert_eq!(git.asked(), vec![String::from("symbolic-ref origin/HEAD")]);
    }

    #[test]
    fn a_diagnosed_merge_base_failure_is_an_error() {
        let git = Git::answering([
            ("symbolic-ref origin/HEAD", Reply::absent()),
            ("rev-parse --verify", Reply::said("tipsha")),
            (
                "merge-base",
                Reply::failed(128, "fatal: Not a valid object name origin/main"),
            ),
        ]);
        let err = BaseRef::new(&git, None)
            .resolve()
            .expect_err("diagnosed failure");
        assert!(
            err.to_string().contains("merge-base") || err.to_string().contains("valid object"),
            "{err}"
        );
    }

    #[test]
    fn only_a_typed_ref_git_lacks_is_refused() {
        let absent = Git::answering([("rev-parse --verify", Reply::absent())]);
        let err = BaseRef::new(&absent, Some("no-such-ref"))
            .require()
            .expect_err("refused");
        assert_eq!(
            err.to_string(),
            "no base ref to diff from (git has no `no-such-ref`)"
        );

        let present = Git::answering([("rev-parse --verify", Reply::said("tipsha"))]);
        BaseRef::new(&present, Some("main"))
            .require()
            .expect("present");

        let untyped = Git::answering([]);
        BaseRef::new(&untyped, None)
            .require()
            .expect("nothing typed");
        assert!(untyped.asked().is_empty(), "{:?}", untyped.asked());
    }

    #[test]
    fn a_confirmed_base_names_a_typed_ref_git_lacks() {
        let absent = Git::answering([("rev-parse --verify", Reply::absent())]);
        assert_eq!(
            BaseRef::new(&absent, Some("gone")).confirmed(),
            Err(String::from("git has no `gone`"))
        );

        let present = Git::answering([("rev-parse --verify", Reply::said("tipsha"))]);
        assert_eq!(
            BaseRef::new(&present, Some("v1.0.0")).confirmed(),
            Ok(String::from("v1.0.0"))
        );
    }

    /// Whether `HEAD` is on the base: a typed ref by its branch name, local or
    /// remote-tracking; the default by the branch it was found from (here
    /// `origin/main` when `origin/HEAD` is unset); never detached.
    #[test]
    fn the_base_branch_is_read_from_the_typed_ref_or_the_default() {
        let master = Some("refs/remotes/origin/master");
        for (from, remote_head, branch, on) in [
            (Some("main"), None, Some("main"), true),
            (Some("refs/heads/main"), None, Some("main"), true),
            (Some("refs/remotes/origin/main"), None, Some("main"), true),
            (Some("origin/main"), None, Some("main"), true),
            (Some("origin/release"), None, Some("main"), false),
            (Some("v1.0.0"), None, Some("main"), false),
            (None, None, Some("main"), true),
            (None, None, Some("master"), false),
            (None, master, Some("master"), true),
            (None, master, Some("main"), false),
            (None, Some("refs/heads/trunk"), Some("trunk"), true),
            (None, None, None, false),
        ] {
            let git = Git::answering([
                (
                    "symbolic-ref HEAD",
                    branch.map_or_else(Reply::absent, Reply::said),
                ),
                (
                    "symbolic-ref origin/HEAD",
                    remote_head.map_or_else(Reply::absent, Reply::said),
                ),
                ("rev-parse --verify", Reply::said("tipsha")),
                ("merge-base", Reply::said("abc123")),
            ]);
            let merge_into = BaseRef::new(&git, from)
                .merge_into(Ok("base"))
                .expect("asked");
            assert_eq!(
                matches!(merge_into, MergeInto::BaseBranch),
                on,
                "{from:?} ({remote_head:?}) on {branch:?}"
            );
        }
    }

    /// The branch is asked only once a base resolved.
    #[test]
    fn a_base_that_failed_to_resolve_asks_no_branch() {
        let git = Git::answering([]);
        let merge_into = BaseRef::new(&git, None)
            .merge_into(Err("no default base"))
            .expect("not asked");
        assert!(matches!(
            merge_into,
            MergeInto::Base(Err("no default base"))
        ));
        assert!(git.asked().is_empty(), "{:?}", git.asked());
    }

    #[test]
    fn merge_base_distinguishes_no_ancestor_from_a_failed_look() {
        let unrelated = Git::answering([("merge-base", Reply::absent())]);
        assert_eq!(
            merge_base(&unrelated, "main").expect("looked"),
            None,
            "no common ancestor is Ok(None)"
        );

        let diagnosed = Git::answering([(
            "merge-base",
            Reply::failed(128, "fatal: Not a valid object name main"),
        )]);
        let err = merge_base(&diagnosed, "main").expect_err("failed look");
        assert!(
            err.to_string().contains("merge-base") || err.to_string().contains("valid object"),
            "{err}"
        );
    }
}
