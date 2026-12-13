//! The base a run compares against: the `--from` a user typed, or the default
//! base found once per [`Git`].

use super::git::{Git, Op};
use super::tags::{is_shallow, shell_quote};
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

    /// A `--from` git does not have, before any look reads it: exit 1 for one
    /// no fetch can supply, unverified for one a fetch can.
    pub(super) fn require(&self) -> Result<(), CliError> {
        match self.missing()? {
            None => Ok(()),
            Some(missing) => Err(missing.into_error()),
        }
    }

    /// [`Self::require`] for a run that reports a base it could not read as
    /// a look that did not run: only the `--from` no fetch can supply stops it.
    pub(super) fn refuse_unfetchable(&self) -> Result<(), CliError> {
        match self.missing() {
            Ok(Some(missing)) if !missing.fetchable => Err(missing.into_error()),
            _ => Ok(()),
        }
    }

    fn missing(&self) -> Result<Option<Missing>, CliError> {
        let Some(from) = self.explicit else {
            return Ok(None);
        };
        if names_a_ref(self.git, from)? {
            return Ok(None);
        }
        Missing::of(self.git, from).map(Some)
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
        match self.missing() {
            Ok(None) => Ok(base),
            Ok(Some(missing)) => Err(missing.detail),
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

/// Tried when `origin/HEAD` names no branch git has: `init` plus `fetch`, as
/// `actions/checkout` runs them, and a push to a new remote leave it unset
/// (measured, git 2.56). Full names, so a tag or a local branch called
/// `origin/main` cannot stand in for one.
const FALLBACK_BASES: [(&str, &str); 4] = [
    ("refs/remotes/origin/main", "main"),
    ("refs/remotes/origin/master", "master"),
    ("refs/heads/main", "main"),
    ("refs/heads/master", "master"),
];

/// Conditional: `set-head -a` fails until the default branch is fetched, which
/// a narrow fetch refspec never does (git 2.56).
const SET_HEAD: &str = "`git remote set-head origin -a` points `origin/HEAD` at origin's default branch once that branch is fetched";

fn default_base(git: &Git) -> Result<DefaultBase, CliError> {
    // git cannot rewrite an unparseable `origin/HEAD` (git 2.56).
    let remote_head = git.optional_text(Op::RemoteHead).map_err(|err| {
        err.recast(format!(
            "could not read `refs/remotes/origin/HEAD` ({}); pass `--from <ref>`",
            err.detail()
        ))
    })?;
    let named = remote_head
        .as_deref()
        .and_then(|target| Some((target, branch_of(target)?)));
    let passed_over = |target: &str| {
        let why = if named.is_some() {
            "which git lacks"
        } else {
            "outside `refs/remotes/origin/` and `refs/heads/`"
        };
        format!("`origin/HEAD` names `{target}`, {why}")
    };
    for (reference, branch) in named.into_iter().chain(FALLBACK_BASES) {
        if !git.predicate(Op::RefExists { reference })? {
            continue;
        }
        if let Some(target) = remote_head.as_deref().filter(|&target| target != reference) {
            git.note(&format!(
                "{}; using `{reference}` ({SET_HEAD})",
                passed_over(target)
            ));
        }
        // No common ancestor is a real answer (exit 1, empty streams);
        // fall back to the tip. A failure to look is an error.
        let base = match merge_base(git, reference)? {
            Some(base) => base,
            None => String::from(reference),
        };
        return Ok(DefaultBase {
            base,
            branch: branch.to_owned(),
        });
    }
    // A fetch can supply a default base, so not finding one is a look that
    // could not run.
    Err(CliError::unverified(match remote_head.as_deref() {
        Some(target) => format!(
            "could not find a default base ref: {}, and no fallback exists; pass `--from <ref>` ({SET_HEAD})",
            passed_over(target)
        ),
        None if git.remote_names()?.iter().any(|remote| remote == "origin") => {
            format!("could not find a default base ref; pass `--from <ref>` ({SET_HEAD})")
        }
        None => String::from("could not find a default base ref; pass `--from <ref>`"),
    }))
}

/// The branch a full ref `origin/HEAD` points at names; `None` for a tag or
/// another remote's branch.
fn branch_of(reference: &str) -> Option<&str> {
    reference
        .strip_prefix("refs/remotes/origin/")
        .or_else(|| reference.strip_prefix("refs/heads/"))
}

fn merge_base(git: &Git, tip: &str) -> Result<Option<String>, CliError> {
    git.optional_text(Op::MergeBase { tip })
}

/// A typed `--from` git lacks, and whether a fetch could supply it.
struct Missing {
    fetchable: bool,
    detail: String,
}

impl Missing {
    fn of(git: &Git, from: &str) -> Result<Self, CliError> {
        // No ref name holds `..` or starts with `-`; git has already said this
        // is no ref, so it is a range or an option.
        if from.contains("..") || from.starts_with('-') {
            return Ok(Self {
                fetchable: false,
                detail: format!("`{from}` is a range or an option, not one ref"),
            });
        }
        let remotes = git.remote_names()?;
        if is_object_id(from) {
            let detail = if remotes.iter().any(|remote| remote == "origin") {
                format!(
                    "git has no commit `{from}`; if `origin` has it, `git fetch origin {from}` fetches it"
                )
            } else {
                format!("git has no commit `{from}`")
            };
            return Ok(Self {
                fetchable: true,
                detail,
            });
        }
        if let Some((remote, branch)) = remote_branch(&remotes, from) {
            // A revision past the branch (`~1`, `:path`) or a name no branch
            // can have makes a refspec git rejects.
            if branch != "HEAD" && git.predicate(Op::ValidRefName { reference: branch })? {
                let refspec = format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}");
                return Ok(Self {
                    fetchable: true,
                    detail: format!(
                        "git has no `{from}`; if `{remote}` has `{branch}`, `git fetch {} {}` fetches it",
                        shell_quote(&remote),
                        shell_quote(&refspec)
                    ),
                });
            }
        }
        if is_shallow(git)? {
            return Ok(Self {
                fetchable: true,
                detail: format!(
                    "git has no `{from}` in this shallow clone; `git fetch --unshallow --tags` fetches the history and tags it lacks"
                ),
            });
        }
        // The suggestion is optional: a remote-tracking ref git could not read
        // leaves the refusal as it stands.
        let tracked = remotes.iter().find(|remote| {
            let tracking = format!("refs/remotes/{remote}/{from}");
            git.predicate(Op::RefExists {
                reference: &tracking,
            })
            .unwrap_or(false)
        });
        Ok(Self {
            fetchable: false,
            detail: match tracked {
                Some(remote) => {
                    format!("git has no `{from}`; did you mean `{remote}/{from}`?")
                }
                None => format!("git has no `{from}`"),
            },
        })
    }

    fn into_error(self) -> CliError {
        let message = format!("no base ref to diff from ({})", self.detail);
        if self.fetchable {
            CliError::unverified(message)
        } else {
            CliError::new(message)
        }
    }
}

/// The configured remote and branch a `<remote>/<branch>` names, by the longest
/// remote, since a remote's name can hold a `/`.
fn remote_branch<'f>(remotes: &[String], from: &'f str) -> Option<(String, &'f str)> {
    let name = from.strip_prefix("refs/remotes/").unwrap_or(from);
    remotes
        .iter()
        .filter_map(|remote| {
            let branch = name.strip_prefix(remote.as_str())?.strip_prefix('/')?;
            (!branch.is_empty()).then_some((remote, branch))
        })
        .max_by_key(|(remote, _)| remote.len())
        .map(|(remote, branch)| (remote.clone(), branch))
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
    use crate::cli::git::{Reply, Scripted};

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
        assert_eq!(from, "refs/remotes/origin/main");
    }

    /// The tip each script leaves as the base names the candidate that matched;
    /// passing over what `origin/HEAD` names is said.
    #[test]
    fn the_default_base_is_found_from_origin_head_then_the_fallbacks() {
        let develop = "refs/remotes/origin/develop";
        let main = "refs/remotes/origin/main";
        let set_head =
            "(`git remote set-head origin -a` points `origin/HEAD` at origin's default branch once that branch is fetched)";
        let gone = format!("`origin/HEAD` names `refs/remotes/origin/gone`, which git lacks; using `{main}` {set_head}");
        let tag = format!("`origin/HEAD` names `refs/tags/v1`, outside `refs/remotes/origin/` and `refs/heads/`; using `{main}` {set_head}");
        for (remote_head, missing, expected, note) in [
            (Reply::said(develop), 0, develop, None),
            (Reply::said("refs/remotes/origin/gone"), 1, main, Some(gone)),
            (Reply::said("refs/tags/v1"), 0, main, Some(tag)),
            (Reply::absent(), 0, main, None),
            (Reply::absent(), 1, "refs/remotes/origin/master", None),
            (Reply::absent(), 3, "refs/heads/master", None),
        ] {
            let mut script = vec![("symbolic-ref origin/HEAD", remote_head)];
            script.extend((0..missing).map(|_| ("rev-parse --verify", Reply::absent())));
            script.push(("rev-parse --verify", Reply::said("tipsha")));
            script.push(("merge-base", Reply::absent()));
            let git = Git::answering(script);
            let from = BaseRef::new(&git, None).resolve().expect("resolved");
            assert_eq!(from, expected);
            assert_eq!(git.said(), Vec::from_iter(note), "{expected}");
        }
    }

    /// A passed-over `origin/HEAD` is named when nothing stands in for it.
    #[test]
    fn no_default_base_is_refused() {
        let repair = "pass `--from <ref>` (`git remote set-head origin -a` points `origin/HEAD` at origin's default branch once that branch is fetched)";
        for (remote_head, remotes, missing, expected) in [
            (
                Reply::absent(),
                "",
                4,
                String::from("could not find a default base ref; pass `--from <ref>`"),
            ),
            (
                Reply::absent(),
                "origin",
                4,
                format!("could not find a default base ref; {repair}"),
            ),
            (
                Reply::said("refs/remotes/origin/gone"),
                "origin",
                5,
                format!("could not find a default base ref: `origin/HEAD` names `refs/remotes/origin/gone`, which git lacks, and no fallback exists; {repair}"),
            ),
            (
                Reply::said("refs/tags/v1"),
                "origin",
                4,
                format!("could not find a default base ref: `origin/HEAD` names `refs/tags/v1`, outside `refs/remotes/origin/` and `refs/heads/`, and no fallback exists; {repair}"),
            ),
        ] {
            let mut script = vec![
                ("symbolic-ref origin/HEAD", remote_head),
                ("remote", Reply::said(remotes)),
            ];
            script.extend((0..missing).map(|_| ("rev-parse --verify", Reply::absent())));
            let git = Git::answering(script);
            let err = BaseRef::new(&git, None).resolve().expect_err("none");
            assert_eq!(err.to_string(), expected);
            assert_eq!(err.exit_code(), 2, "{expected}");
            assert!(git.said().is_empty(), "{:?}", git.said());
        }
    }

    #[test]
    fn an_unanswered_origin_head_read_keeps_its_class() {
        let git = Git::scripted([("symbolic-ref origin/HEAD", Scripted::NoAnswer)]);
        let err = BaseRef::new(&git, None).resolve().expect_err("unanswered");
        assert!(err.is_unanswered(), "{err}");
        assert_eq!(err.exit_code(), 2, "{err}");
        assert!(err.to_string().ends_with("; pass `--from <ref>`"), "{err}");
    }

    #[test]
    fn a_failed_origin_head_read_is_an_error() {
        let git = Git::answering([(
            "symbolic-ref origin/HEAD",
            Reply::failed(128, "fatal: No such ref: refs/remotes/origin/HEAD"),
        )]);
        let err = BaseRef::new(&git, None).resolve().expect_err("failed");
        let message = err.to_string();
        assert!(
            message.ends_with("No such ref: refs/remotes/origin/HEAD); pass `--from <ref>`"),
            "{err}"
        );
        assert!(!message.contains("set-head"), "{err}");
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

    /// One `--from` git lacks, and how the repository answers about it.
    struct Row {
        from: &'static str,
        remotes: &'static str,
        /// Whether `check-ref-format` accepts what follows `<remote>/`.
        branch_name: bool,
        shallow: bool,
        tracking: fn() -> Reply,
        code: i32,
        detail: String,
    }

    fn row(from: &'static str, remotes: &'static str, code: i32, detail: String) -> Row {
        Row {
            from,
            remotes,
            branch_name: true,
            shallow: false,
            tracking: Reply::absent,
            code,
            detail,
        }
    }

    fn classification_rows() -> Vec<Row> {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let fetch_nope =
            "`git fetch origin '+refs/heads/nope:refs/remotes/origin/nope'` fetches it";
        let not_one_ref = |from: &str| format!("`{from}` is a range or an option, not one ref");
        vec![
            row("HEAD~1..HEAD", "origin", 1, not_one_ref("HEAD~1..HEAD")),
            row("origin/a..origin/b", "origin", 1, not_one_ref("origin/a..origin/b")),
            row("--all", "origin", 1, not_one_ref("--all")),
            row(
                "origin/nope",
                "origin",
                2,
                format!("git has no `origin/nope`; if `origin` has `nope`, {fetch_nope}"),
            ),
            row(
                "refs/remotes/origin/nope",
                "origin",
                2,
                format!("git has no `refs/remotes/origin/nope`; if `origin` has `nope`, {fetch_nope}"),
            ),
            row(
                "team/fork/nope",
                "origin\nteam\nteam/fork",
                2,
                String::from("git has no `team/fork/nope`; if `team/fork` has `nope`, `git fetch team/fork '+refs/heads/nope:refs/remotes/team/fork/nope'` fetches it"),
            ),
            row(
                "origin/a$b",
                "origin",
                2,
                String::from("git has no `origin/a$b`; if `origin` has `a$b`, `git fetch origin '+refs/heads/a$b:refs/remotes/origin/a$b'` fetches it"),
            ),
            Row {
                branch_name: false,
                ..row("origin/main~1", "origin", 1, String::from("git has no `origin/main~1`"))
            },
            row("origin/HEAD", "origin", 1, String::from("git has no `origin/HEAD`")),
            row(
                sha,
                "origin",
                2,
                format!("git has no commit `{sha}`; if `origin` has it, `git fetch origin {sha}` fetches it"),
            ),
            row(sha, "", 2, format!("git has no commit `{sha}`")),
            row("nope", "origin", 1, String::from("git has no `nope`")),
            Row {
                shallow: true,
                ..row(
                    "v0.1.0",
                    "origin",
                    2,
                    String::from("git has no `v0.1.0` in this shallow clone; `git fetch --unshallow --tags` fetches the history and tags it lacks"),
                )
            },
            Row {
                tracking: || Reply::said("tipsha"),
                ..row(
                    "release",
                    "origin",
                    1,
                    String::from("git has no `release`; did you mean `origin/release`?"),
                )
            },
            Row {
                tracking: || Reply::failed(128, "fatal: unreadable ref"),
                ..row("release", "origin", 1, String::from("git has no `release`"))
            },
            row("upstream/x", "origin", 1, String::from("git has no `upstream/x`")),
        ]
    }

    /// A typed `--from` git lacks, by whether a fetch could supply it: exit 2
    /// with the fetch that would, else exit 1.
    #[test]
    fn a_missing_from_is_classified_by_what_would_supply_it() {
        for Row {
            from,
            remotes,
            branch_name,
            shallow,
            tracking,
            code,
            detail,
        } in classification_rows()
        {
            let format_reply = || {
                if branch_name {
                    Reply::said("")
                } else {
                    Reply::absent()
                }
            };
            // Once for `require`, once for `refuse_unfetchable`; the shallow
            // answer is read once per `Git`.
            let git = Git::answering([
                ("rev-parse --verify", Reply::absent()),
                ("remote", Reply::said(remotes)),
                ("check-ref-format", format_reply()),
                (
                    "rev-parse --is-shallow-repository",
                    Reply::said(if shallow { "true" } else { "false" }),
                ),
                ("rev-parse --verify", tracking()),
                ("rev-parse --verify", Reply::absent()),
                ("remote", Reply::said(remotes)),
                ("check-ref-format", format_reply()),
                ("rev-parse --verify", tracking()),
            ]);
            let base = BaseRef::new(&git, Some(from));
            let err = base.require().expect_err(from);
            assert_eq!(err.exit_code(), code, "{from}: {err}");
            assert_eq!(
                err.to_string(),
                format!("no base ref to diff from ({detail})"),
                "{from}"
            );
            let refused = base.refuse_unfetchable();
            assert_eq!(refused.is_err(), code == 1, "{from}");
        }
    }

    #[test]
    fn a_confirmed_base_names_a_typed_ref_git_lacks() {
        let absent = Git::answering([
            ("rev-parse --verify", Reply::absent()),
            ("remote", Reply::said("")),
            ("rev-parse --is-shallow-repository", Reply::said("false")),
        ]);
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
