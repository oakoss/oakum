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

    /// A `--from` git does not have, before any look reads it, in the outcome
    /// [`Missing`] gives it.
    pub(super) fn require(&self) -> Result<(), CliError> {
        match self.missing() {
            None => Ok(()),
            Some(missing) => Err(missing.into_error()),
        }
    }

    /// [`Self::require`] for a run that reports a base it could not read as
    /// a look that did not run: only the `--from` no fetch can supply stops it.
    pub(super) fn refuse_unfetchable(&self) -> Result<(), CliError> {
        match self.missing() {
            Some(missing @ Missing::Refused(_)) => Err(missing.into_error()),
            _ => Ok(()),
        }
    }

    /// A read that fails on the way is a look that did not finish.
    fn missing(&self) -> Option<Missing> {
        let from = self.explicit?;
        match object_of(self.git, from) {
            Ok(Some(object)) => self.not_a_commit(from, &object),
            Ok(None) => Some(Missing::of(self.git, from).unwrap_or_else(|err| {
                Missing::Unverified(format!(
                    "git has no `{from}`, and reading what would supply it failed: {}",
                    err.detail()
                ))
            })),
            Err(err) => Some(self.unread(from, &err)),
        }
    }

    /// A failed read stays unverified unless git, asked again, says the
    /// reflog entry is past the log's end.
    fn unread(&self, from: &str, err: &CliError) -> Missing {
        if from.contains("@{") {
            if let Ok(Some(reason)) = self.git.reflog_shortfall(from) {
                return Missing::Refused(format!("git has no `{from}`: {reason}"));
            }
        }
        Missing::Unverified(format!(
            "could not read whether git has `{from}`: {}",
            err.detail()
        ))
    }

    /// `rev-parse --verify` accepts a path's blob or tree as present; reading
    /// the resolved id, not the text, keeps a `:/search` pattern intact.
    fn not_a_commit(&self, from: &str, object: &str) -> Option<Missing> {
        match self.git.object_type(object) {
            Ok(Some(kind)) if kind == "commit" => None,
            Ok(Some(kind)) => Some(Missing::Refused(format!(
                "`{from}` names a {kind}, not a commit"
            ))),
            Ok(None) => Some(self.lacked(from, object)),
            Err(err) => Some(Missing::Unverified(format!(
                "could not read whether `{from}` names a commit: {}",
                err.detail()
            ))),
        }
    }

    /// An object this repository lacks is a submodule's commit only when its
    /// tree entry says so; a partial clone lacks objects a fetch supplies.
    fn lacked(&self, from: &str, object: &str) -> Missing {
        let entry = path_split(from).filter(|(revision, _)| !revision.is_empty());
        match entry.map(|(revision, path)| self.git.is_gitlink(revision, path)) {
            Some(Ok(true)) => Missing::Refused(format!(
                "`{from}` names submodule commit `{object}`, which only the submodule holds"
            )),
            Some(Err(err)) => Missing::Unverified(format!(
                "could not read whether `{from}` is a submodule: {}",
                err.detail()
            )),
            _ => Missing::Unverified(format!(
                "could not read whether `{from}` names a commit: this repository lacks `{object}`"
            )),
        }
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
            None => Ok(base),
            Some(Missing::Refused(detail) | Missing::Unverified(detail)) => Err(detail),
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

/// A typed `--from` git lacks.
enum Missing {
    /// No fetch could supply it.
    Refused(String),
    /// A fetch could supply it, or a read failed on the way.
    Unverified(String),
}

/// What the ref under a `--from`'s steps names; [`Missing::of`] asks git the
/// rest.
#[derive(Debug, PartialEq, Eq)]
enum Typed<'f> {
    RemoteBranch {
        name: &'f str,
        remote: &'f str,
        branch: &'f str,
    },
    ObjectId(&'f str),
    Name(&'f str),
}

/// What the text alone says, decided before any git read so no failed read
/// can stand in for it. The `~` and `^` steps are cut here alone.
#[derive(Debug, PartialEq, Eq)]
enum Text<'f> {
    /// No ref name holds `..` or starts with `-`.
    NotOneRef,
    BadSuffix,
    /// `:/search` or `<rev>:<path>`, whose `~` and `^` may be the pattern's.
    Path,
    Ref(&'f str),
}

fn read(from: &str) -> Text<'_> {
    if from.contains("..") || from.starts_with('-') {
        return Text::NotOneRef;
    }
    if has_path_colon(from) {
        return Text::Path;
    }
    let name = from.split(['~', '^']).next().unwrap_or(from);
    if is_revision_suffix(&from[name.len()..]) {
        Text::Ref(name)
    } else {
        Text::BadSuffix
    }
}

/// git's own split of `<rev>:<path>` (`object-name.c`): only an `@{` or `^{`
/// opens a brace, so a `:` inside one is the revision's.
fn has_path_colon(from: &str) -> bool {
    path_split(from).is_some()
}

/// The revision and path either side of git's split, when there is one.
fn path_split(from: &str) -> Option<(&str, &str)> {
    let bytes = from.as_bytes();
    let mut depth = 0_usize;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'@' | b'^' if bytes.get(at + 1) == Some(&b'{') => {
                depth += 1;
                at += 1;
            }
            b'}' if depth > 0 => depth -= 1,
            b':' if depth == 0 => return Some((&from[..at], &from[at + 1..])),
            _ => {}
        }
        at += 1;
    }
    None
}

fn kind<'f>(name: &'f str, remotes: &'f [String]) -> Typed<'f> {
    // git makes no branch `HEAD`.
    if let Some((remote, branch)) = remote_branch(remotes, name).filter(|(_, b)| *b != "HEAD") {
        return Typed::RemoteBranch {
            name,
            remote,
            branch,
        };
    }
    if is_object_id(name) {
        return Typed::ObjectId(name);
    }
    Typed::Name(name)
}

impl Missing {
    fn of(git: &Git, from: &str) -> Result<Self, CliError> {
        let name = match read(from) {
            Text::NotOneRef => {
                return Ok(Self::Refused(format!(
                    "`{from}` is a range or an option, not one ref"
                )))
            }
            Text::BadSuffix => {
                return Ok(Self::Refused(format!(
                    "`{from}` is no revision git can read"
                )))
            }
            Text::Path => None,
            Text::Ref(name) => Some(name),
        };
        let remotes = git.remote_names()?;
        Ok(
            match name.map_or(Typed::Name(from), |name| kind(name, &remotes)) {
                Typed::RemoteBranch {
                    name,
                    remote,
                    branch,
                } => {
                    // A name check-ref-format refuses makes a refspec git rejects.
                    if !git.predicate(Op::ValidRefName { reference: branch })? {
                        return Self::named(git, from, name, &remotes);
                    }
                    let tracking = format!("refs/remotes/{remote}/{branch}");
                    // A fetched branch may be stale, so fetching it can still
                    // supply its revisions, except history past a shallow edge.
                    if is_shallow(git)?
                        && git.predicate(Op::RefExists {
                            reference: &tracking,
                        })?
                    {
                        Self::shallow(from)
                    } else {
                        Self::Unverified(format!(
                            "git has no `{from}`; if `{remote}` has `{branch}`, `{}` fetches it",
                            fetch_branch(remote, branch)
                        ))
                    }
                }
                // A commit git has lacks history, not the commit.
                Typed::ObjectId(id) if names_a_ref(git, id)? => {
                    if is_shallow(git)? {
                        Self::shallow(from)
                    } else {
                        Self::Refused(format!("git has no `{from}`"))
                    }
                }
                Typed::ObjectId(id) => {
                    Self::Unverified(if remotes.iter().any(|remote| remote == "origin") {
                        format!(
                        "git has no commit `{from}`; if `origin` has it, `git fetch origin {id}` fetches it"
                    )
                    } else {
                        format!("git has no commit `{from}`")
                    })
                }
                Typed::Name(name) => return Self::named(git, from, name, &remotes),
            },
        )
    }

    /// A name only a remote has is a typo, shallow clone or not; a name git
    /// has is missing only the history its steps reach.
    fn named(git: &Git, from: &str, name: &str, remotes: &[String]) -> Result<Self, CliError> {
        let has_name = name != from && names_a_ref(git, name)?;
        for remote in remotes.iter().filter(|_| !has_name) {
            let tracking = format!("refs/remotes/{remote}/{name}");
            if git.predicate(Op::RefExists {
                reference: &tracking,
            })? {
                return Ok(Self::Refused(format!(
                    "git has no `{from}`; did you mean `{remote}/{from}`?"
                )));
            }
        }
        Ok(if is_shallow(git)? {
            Self::shallow(from)
        } else {
            Self::Refused(format!("git has no `{from}`"))
        })
    }

    fn shallow(from: &str) -> Self {
        Self::Unverified(format!(
            "git has no `{from}` in this shallow clone; `git fetch --unshallow --tags` fetches the history and tags it lacks"
        ))
    }

    fn into_error(self) -> CliError {
        match self {
            Self::Refused(detail) => CliError::new(format!("no base ref to diff from ({detail})")),
            Self::Unverified(detail) => {
                CliError::unverified(format!("no base ref to diff from ({detail})"))
            }
        }
    }
}

/// `~N`, `^N` and `^{…}` steps, any number of them; no ref name holds `~` or
/// `^`, so anything else after one is no revision a fetch could make readable.
fn is_revision_suffix(suffix: &str) -> bool {
    let bytes = suffix.as_bytes();
    let len = bytes.len();
    // `steps[i]`: whether `suffix[i..]` is a run of steps, each tail decided
    // once from the end. A `/regex` may hold `}`, so any `}` may close a brace.
    let mut steps = vec![false; len + 1];
    steps[len] = true;
    for at in (0..len).rev() {
        steps[at] = match bytes[at] {
            b'^' if bytes.get(at + 1) == Some(&b'{') => {
                (at + 2..len).any(|end| bytes[end] == b'}' && steps[end + 1])
            }
            b'~' | b'^' => {
                let digits = bytes[at + 1..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
                steps[at + 1 + digits]
            }
            _ => false,
        };
    }
    steps[0]
}

/// Creates `<remote>/<branch>` in a single-branch or shallow clone too (git
/// 2.56). Quoted only for a name that needs it: cmd.exe keeps the quotes.
fn fetch_branch(remote: &str, branch: &str) -> String {
    let refspec = format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}");
    let refspec = if shell_quote(remote) == remote && shell_quote(branch) == branch {
        refspec
    } else {
        shell_quote(&refspec)
    };
    format!("git fetch {} {refspec}", shell_quote(remote))
}

/// The configured remote and branch a `<remote>/<branch>` names, by the longest
/// remote, since a remote's name can hold a `/`.
fn remote_branch<'f>(remotes: &'f [String], from: &'f str) -> Option<(&'f str, &'f str)> {
    let name = from.strip_prefix("refs/remotes/").unwrap_or(from);
    remotes
        .iter()
        .filter_map(|remote| {
            let branch = name.strip_prefix(remote.as_str())?.strip_prefix('/')?;
            (!branch.is_empty()).then_some((remote.as_str(), branch))
        })
        .max_by_key(|(remote, _)| remote.len())
}

/// Whether git has the `--from` a user typed.
fn names_a_ref(git: &Git, from: &str) -> Result<bool, CliError> {
    git.predicate(Op::RefExists {
        reference: &lookup(from),
    })
}

/// The object id the `--from` a user typed names, if git has it.
fn object_of(git: &Git, from: &str) -> Result<Option<String>, CliError> {
    git.optional_text(Op::RefExists {
        reference: &lookup(from),
    })
}

/// `rev-parse --verify` echoes a full object id without looking it up;
/// `^{object}` does. Only for an id: after `:/` it would join the pattern.
fn lookup(from: &str) -> String {
    if is_object_id(from) {
        format!("{from}^{{object}}")
    } else {
        from.to_owned()
    }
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
        let present = Git::answering([
            ("rev-parse --verify", Reply::said("tipsha")),
            ("cat-file -t", Reply::said("commit")),
        ]);
        BaseRef::new(&present, Some("main"))
            .require()
            .expect("present");
        assert_eq!(present.asked(), ["rev-parse --verify", "cat-file -t"]);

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
        let fetch_nope = "`git fetch origin +refs/heads/nope:refs/remotes/origin/nope` fetches it";
        let not_one_ref = |from: &str| format!("`{from}` is a range or an option, not one ref");
        vec![
            row("HEAD~1..HEAD", "origin", 1, not_one_ref("HEAD~1..HEAD")),
            row("--all", "origin", 1, not_one_ref("--all")),
            row(
                "origin/main~oops",
                "origin",
                1,
                String::from("`origin/main~oops` is no revision git can read"),
            ),
            row(
                "origin/nope",
                "origin",
                2,
                format!("git has no `origin/nope`; if `origin` has `nope`, {fetch_nope}"),
            ),
            // Fetching a branch a shallow clone never fetched brings its history.
            Row {
                shallow: true,
                ..row(
                    "origin/nope",
                    "origin",
                    2,
                    format!("git has no `origin/nope`; if `origin` has `nope`, {fetch_nope}"),
                )
            },
            row(
                "team/fork/nope",
                "origin\nteam\nteam/fork",
                2,
                String::from("git has no `team/fork/nope`; if `team/fork` has `nope`, `git fetch team/fork +refs/heads/nope:refs/remotes/team/fork/nope` fetches it"),
            ),
            row(
                "origin/a$b",
                "origin",
                2,
                String::from("git has no `origin/a$b`; if `origin` has `a$b`, `git fetch origin '+refs/heads/a$b:refs/remotes/origin/a$b'` fetches it"),
            ),
            row(
                "origin/main~1",
                "origin",
                2,
                String::from("git has no `origin/main~1`; if `origin` has `main`, `git fetch origin +refs/heads/main:refs/remotes/origin/main` fetches it"),
            ),
            Row {
                branch_name: false,
                ..row("origin/x.lock", "origin", 1, String::from("git has no `origin/x.lock`"))
            },
            row("origin/HEAD", "origin", 1, String::from("git has no `origin/HEAD`")),
            row(
                sha,
                "origin",
                2,
                format!("git has no commit `{sha}`; if `origin` has it, `git fetch origin {sha}` fetches it"),
            ),
            row(sha, "", 2, format!("git has no commit `{sha}`")),
            row(
                "0123456789abcdef0123456789abcdef01234567~1",
                "origin",
                2,
                format!("git has no commit `{sha}~1`; if `origin` has it, `git fetch origin {sha}` fetches it"),
            ),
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
            // A name only a remote has is a typo, shallow clone or not.
            Row {
                shallow: true,
                tracking: || Reply::said("tipsha"),
                ..row(
                    "release",
                    "origin",
                    1,
                    String::from("git has no `release`; did you mean `origin/release`?"),
                )
            },
            row("upstream/x", "origin", 1, String::from("git has no `upstream/x`")),
        ]
    }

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

    /// What each `--from` names, from its text and the remotes alone.
    #[test]
    fn a_from_is_read_from_its_text_alone() {
        use super::{read, Text};
        for (from, text) in [
            ("HEAD~1..HEAD", Text::NotOneRef),
            ("origin/a..origin/b", Text::NotOneRef),
            ("--all", Text::NotOneRef),
            ("origin/main~oops", Text::BadSuffix),
            ("origin/main", Text::Ref("origin/main")),
            ("origin/main~1", Text::Ref("origin/main")),
            ("origin/main^{commit}", Text::Ref("origin/main")),
            ("release~1", Text::Ref("release")),
            ("origin/main:path", Text::Path),
            (":/a~c", Text::Path),
            ("main:pa~th", Text::Path),
            ("main~1:path", Text::Path),
            ("origin/main^{/new:feature}", Text::Ref("origin/main")),
            ("origin/main^{/a:b}~1", Text::Ref("origin/main")),
            ("origin/main^{/x}:a}", Text::Path),
            ("main^{/x{y}:p", Text::Path),
            ("main^{/a}b}", Text::Ref("main")),
            (
                "main@{2026-12-01 10:00}",
                Text::Ref("main@{2026-12-01 10:00}"),
            ),
        ] {
            assert_eq!(read(from), text, "{from}");
        }
    }

    #[test]
    fn a_ref_is_named_by_the_configured_remotes() {
        use super::{kind, Typed};
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let remotes = [
            String::from("origin"),
            String::from("team"),
            String::from("team/fork"),
        ];
        let remote = |name, remote, branch| Typed::RemoteBranch {
            name,
            remote,
            branch,
        };
        for (name, typed) in [
            ("origin/main", remote("origin/main", "origin", "main")),
            (
                "refs/remotes/origin/main",
                remote("refs/remotes/origin/main", "origin", "main"),
            ),
            ("team/fork/x", remote("team/fork/x", "team/fork", "x")),
            ("origin/HEAD", Typed::Name("origin/HEAD")),
            ("origin/", Typed::Name("origin/")),
            ("upstream/x", Typed::Name("upstream/x")),
            (sha, Typed::ObjectId(sha)),
            ("0123456", Typed::Name("0123456")),
        ] {
            assert_eq!(kind(name, &remotes), typed, "{name}");
        }
    }

    /// A commit git has lacks history a fetch of it cannot bring, unless a
    /// shallow edge cut it off.
    #[test]
    fn a_revision_past_a_commit_git_has_is_history_not_the_commit() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        for (shallow, code, detail) in [
            ("false", 1, format!("git has no `{sha}~5000`")),
            (
                "true",
                2,
                format!("git has no `{sha}~5000` in this shallow clone; `git fetch --unshallow --tags` fetches the history and tags it lacks"),
            ),
        ] {
            let git = Git::answering([
                ("rev-parse --verify", Reply::absent()),
                ("remote", Reply::said("origin")),
                ("rev-parse --verify", Reply::said(sha)),
                ("rev-parse --is-shallow-repository", Reply::said(shallow)),
            ]);
            let err = BaseRef::new(&git, Some(&format!("{sha}~5000")))
                .require()
                .expect_err(shallow);
            assert_eq!(err.exit_code(), code, "{shallow}: {err}");
            assert_eq!(err.to_string(), format!("no base ref to diff from ({detail})"));
        }
    }

    /// A refusal the text alone decides asks git nothing past whether the ref
    /// exists, so a failed later read cannot stand in for it.
    #[test]
    fn a_refusal_from_the_text_reads_nothing_else() {
        for from in ["a..b", "--all", "main~oops"] {
            let git = Git::answering([("rev-parse --verify", Reply::absent())]);
            let err = BaseRef::new(&git, Some(from)).require().expect_err(from);
            assert_eq!(err.exit_code(), 1, "{from}: {err}");
            assert_eq!(
                git.asked(),
                vec![String::from("rev-parse --verify")],
                "{from}"
            );
        }
    }

    /// The suffixes git 2.56 reads as revisions, and the ones it refuses.
    #[test]
    fn a_revision_suffix_is_what_git_reads() {
        for suffix in [
            "",
            "~",
            "~1",
            "^",
            "^^",
            "~2^",
            "^1",
            "^0",
            "^{commit}",
            "^{}",
            "^{/fix 2}",
            "^{commit}~1",
            "^{/a}b}",
            "^{/a}b}~1",
            "^{tree}",
        ] {
            assert!(super::is_revision_suffix(suffix), "{suffix}");
        }
        for suffix in ["~oops", "^x", "^{commit", "~1x", "~-1"] {
            assert!(!super::is_revision_suffix(suffix), "{suffix}");
        }
        // A nested search takes 2^n steps on n of these.
        let braces = "^{}".repeat(64);
        assert!(super::is_revision_suffix(&braces));
        assert!(!super::is_revision_suffix(&format!("{braces}x")));
    }

    /// A revision on a branch already fetched: the branch may be stale, so
    /// fetching it may supply the revision, unless a shallow edge cuts it off.
    #[test]
    fn a_revision_on_a_fetched_branch_names_the_fetch_that_can_supply_it() {
        for (shallow, code, detail) in [
            (
                "false",
                2,
                "git has no `origin/main~9`; if `origin` has `main`, `git fetch origin +refs/heads/main:refs/remotes/origin/main` fetches it",
            ),
            (
                "true",
                2,
                "git has no `origin/main~9` in this shallow clone; `git fetch --unshallow --tags` fetches the history and tags it lacks",
            ),
        ] {
            let git = Git::answering([
                ("rev-parse --verify", Reply::absent()),
                ("remote", Reply::said("origin")),
                ("check-ref-format", Reply::said("")),
                ("rev-parse --verify", Reply::said("tipsha")),
                ("rev-parse --verify", Reply::absent()),
                ("rev-parse --is-shallow-repository", Reply::said(shallow)),
            ]);
            let err = BaseRef::new(&git, Some("origin/main~9"))
                .require()
                .expect_err(shallow);
            assert_eq!(err.exit_code(), code, "{shallow}: {err}");
            assert_eq!(
                err.to_string(),
                format!("no base ref to diff from ({detail})")
            );
        }
    }

    /// `main~1` in a depth-1 clone that has `main` and `origin/main` lacks
    /// history, not a correct name.
    #[test]
    fn a_revision_on_a_name_git_has_is_missing_history_not_a_typo() {
        for (shallow, name, code, detail) in [
            (
                "true",
                Reply::said("tipsha"),
                2,
                "git has no `main~1` in this shallow clone; `git fetch --unshallow --tags` fetches the history and tags it lacks",
            ),
            ("false", Reply::said("tipsha"), 1, "git has no `main~1`"),
            (
                "true",
                Reply::absent(),
                1,
                "git has no `main~1`; did you mean `origin/main~1`?",
            ),
        ] {
            let git = Git::answering([
                ("rev-parse --verify", Reply::absent()),
                ("remote", Reply::said("origin")),
                ("rev-parse --verify", name),
                ("rev-parse --verify", Reply::said("tipsha")),
                ("rev-parse --is-shallow-repository", Reply::said(shallow)),
            ]);
            let err = BaseRef::new(&git, Some("main~1"))
                .require()
                .expect_err(shallow);
            assert_eq!(err.exit_code(), code, "{shallow}: {err}");
            assert_eq!(
                err.to_string(),
                format!("no base ref to diff from ({detail})")
            );
        }
    }

    /// A read that fails while deciding what would supply a missing `--from`
    /// leaves the look unfinished: unverified, never a refusal.
    #[test]
    fn a_failed_read_while_classifying_is_unverified() {
        let failed = || Reply::failed(128, "fatal: injected");
        for (from, script) in [
            (
                "origin/nope",
                vec![
                    ("rev-parse --verify", Reply::absent()),
                    ("remote", Reply::said("origin")),
                    ("check-ref-format", failed()),
                ],
            ),
            (
                "release",
                vec![
                    ("rev-parse --verify", Reply::absent()),
                    ("remote", Reply::said("origin")),
                    ("rev-parse --verify", failed()),
                ],
            ),
            (
                "nope",
                vec![
                    ("rev-parse --verify", Reply::absent()),
                    ("remote", Reply::said("")),
                    ("rev-parse --is-shallow-repository", failed()),
                ],
            ),
        ] {
            let git = Git::answering(script);
            let err = BaseRef::new(&git, Some(from)).require().expect_err(from);
            assert_eq!(err.exit_code(), 2, "{from}: {err}");
            assert!(
                err.to_string().starts_with(&format!(
                    "no base ref to diff from (git has no `{from}`, and reading what would supply it failed: "
                )),
                "{from}: {err}"
            );
        }

        let git = Git::answering([("rev-parse --verify", failed())]);
        let base = BaseRef::new(&git, Some("nope"));
        let err = base.require().expect_err("unread");
        assert_eq!(err.exit_code(), 2, "{err}");
        assert!(
            err.to_string()
                .starts_with("no base ref to diff from (could not read whether git has `nope`: "),
            "{err}"
        );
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

        let present = Git::answering([
            ("rev-parse --verify", Reply::said("tipsha")),
            ("cat-file -t", Reply::said("commit")),
        ]);
        assert_eq!(
            BaseRef::new(&present, Some("v1.0.0")).confirmed(),
            Ok(String::from("v1.0.0"))
        );
    }

    #[test]
    fn a_base_that_names_a_file_or_tree_is_refused() {
        let blob = Git::answering([
            ("rev-parse --verify", Reply::said("blobsha")),
            ("cat-file -t", Reply::said("blob")),
        ]);
        let err = BaseRef::new(&blob, Some("main:package.json"))
            .require()
            .expect_err("a blob");
        assert_eq!(err.exit_code(), 1, "{err}");
        assert_eq!(
            err.to_string(),
            "no base ref to diff from (`main:package.json` names a blob, not a commit)"
        );

        let unread = Git::scripted([
            ("rev-parse --verify", Scripted::Says(Reply::said("blobsha"))),
            ("cat-file -t", Scripted::NoAnswer),
        ]);
        let err = BaseRef::new(&unread, Some("main:package.json"))
            .require()
            .expect_err("unread");
        assert_eq!(err.exit_code(), 2, "{err}");
    }

    #[test]
    fn only_a_submodule_s_commit_this_repository_lacks_is_refused() {
        let lacked = || Reply::failed(128, "fatal: Not a valid object name subsha^{}");
        let gitlink = Git::answering([
            ("rev-parse --verify", Reply::said("subsha")),
            ("cat-file -t", lacked()),
            (
                "ls-tree (entry)",
                Reply::said("160000 commit subsha\tvendor/sub\0"),
            ),
        ]);
        let err = BaseRef::new(&gitlink, Some("HEAD:vendor/sub"))
            .require()
            .expect_err("a gitlink");
        assert_eq!(err.exit_code(), 1, "{err}");
        assert_eq!(
            err.to_string(),
            "no base ref to diff from (`HEAD:vendor/sub` names submodule commit `subsha`, which only the submodule holds)"
        );

        // A partial clone lacks a blob, or a commit, that a fetch supplies.
        let blob = Git::answering([
            ("rev-parse --verify", Reply::said("blobsha")),
            ("cat-file -t", lacked()),
            (
                "ls-tree (entry)",
                Reply::said("100644 blob blobsha\tsrc/main.rs\0"),
            ),
        ]);
        let err = BaseRef::new(&blob, Some("HEAD:src/main.rs"))
            .require()
            .expect_err("a missing blob");
        assert_eq!(err.exit_code(), 2, "{err}");
        let commit = Git::answering([
            ("rev-parse --verify", Reply::said("tipsha")),
            ("cat-file -t", lacked()),
        ]);
        let err = BaseRef::new(&commit, Some("HEAD"))
            .require()
            .expect_err("a missing commit");
        assert_eq!(err.exit_code(), 2, "{err}");
        assert_eq!(commit.asked(), ["rev-parse --verify", "cat-file -t"]);

        let broken = Git::answering([
            ("rev-parse --verify", Reply::said("subsha")),
            (
                "cat-file -t",
                Reply::failed(128, "fatal: unable to read subsha"),
            ),
        ]);
        let err = BaseRef::new(&broken, Some("HEAD:vendor/sub"))
            .require()
            .expect_err("unread");
        assert_eq!(err.exit_code(), 2, "{err}");
    }

    /// `--quiet` turns a reflog entry past the log's end into a silent 128,
    /// the shape of a failed read; git's loud answer tells them apart.
    #[test]
    fn a_reflog_entry_past_the_end_is_refused_by_git_s_own_reason() {
        for (reason, code, detail) in [
            (
                Reply::failed(128, "fatal: log for 'HEAD' only has 2 entries"),
                1,
                "git has no `HEAD@{9}`: log for 'HEAD' only has 2 entries",
            ),
            (
                Reply::failed(128, "fatal: log for refs/heads/main is empty"),
                1,
                "git has no `HEAD@{9}`: log for refs/heads/main is empty",
            ),
            (
                Reply::failed(128, "fatal: bad object HEAD"),
                2,
                "could not read whether git has `HEAD@{9}`",
            ),
        ] {
            let git = Git::answering([
                ("rev-parse --verify", Reply::exactly(Some(128), b"", b"")),
                ("rev-parse --verify (reason)", reason),
            ]);
            let err = BaseRef::new(&git, Some("HEAD@{9}"))
                .require()
                .expect_err(detail);
            assert_eq!(err.exit_code(), code, "{err}");
            assert!(err.to_string().contains(detail), "{err}");
        }

        // Only a reflog selector is asked again.
        let git = Git::answering([("rev-parse --verify", Reply::exactly(Some(128), b"", b""))]);
        let err = BaseRef::new(&git, Some("main"))
            .require()
            .expect_err("unread");
        assert_eq!(err.exit_code(), 2, "{err}");
        assert_eq!(git.asked(), ["rev-parse --verify"]);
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
