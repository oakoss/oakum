//! Every git operation oakum performs, and the axes that describe one.
//!
//! [`Op`] is closed so the set of git operations in the crate is a list one can
//! read, and [`Op::shape`] is one table with a row per operation, so no
//! operation can state its argv and leave its outcome class, name, remote, or
//! operand to a default. The runner in the parent module reads a shape; it
//! never asks an operation a question one axis at a time.

use super::env::TransportUnknown;
use super::{CliError, Commit};

/// A path as a regex literal. `.` is the character that matters here — an
/// unescaped one matches `xbumpy` as readily as `.bumpy`.
fn regex_literal(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len() * 2);
    for ch in path.chars() {
        if !ch.is_alphanumeric() && ch != '_' {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// Where a failed child lands in the three-outcome vocabulary (AGENTS.md).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Outcome {
    /// Informs a verification, so a failure to look is `unverified` — never
    /// silently "nothing to report".
    Verification,
    /// Does work, so a failure is a plain error.
    Action,
}

/// Which way a remote operation talks to its remote. A push and a fetch can go
/// to different places, so an operation judged by the wrong URL gets a note
/// naming a transport it never uses. Whether a remote is contacted at all is
/// the `Option` around this, decided in [`Op::shape`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Direction {
    Fetch,
    Push,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Contact<'a> {
    pub(super) remote: &'a str,
    pub(super) direction: Direction,
}

impl Contact<'_> {
    /// Keyed by both: a remote can fetch over one transport and push over
    /// another, so by name alone the fetch note swallows the push one.
    pub(super) fn key(self) -> (String, Direction) {
        (self.remote.to_owned(), self.direction)
    }
}

/// What a successful child writes to stdout, which is what decides the meaning
/// of one that wrote nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Answer {
    /// Always. Silence from a child that exited 0 means it never answered.
    Always,
    /// Sometimes: no tags, no remotes, nothing changed, a clean worktree. The
    /// emptiness is a real answer, but not one a diagnostic leaves standing.
    Sometimes,
    /// Never — no refusal rule is drawn from silence, so a child that exited 0
    /// having written nothing stands. A successful `git push` writes its whole
    /// report to stderr; a clean `status` listing is simply empty.
    Never,
}

/// What a listing that must be whole is listing, which decides the diagnostic
/// that says git skipped part of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Whole {
    Tree,
    Refs,
}

impl Whole {
    pub(super) fn skipped(self, said: &str) -> bool {
        match self {
            Self::Tree => super::hides_part_of_the_tree(said),
            Self::Refs => super::skips_a_ref(said),
        }
    }

    pub(super) const fn part(self) -> &'static str {
        match self {
            Self::Tree => "part of the tree",
            Self::Refs => "some of the refs",
        }
    }
}

/// What the runner needs about an operation beyond its remote, which
/// [`OpShape::contact`] carries.
pub(super) struct Spec {
    outcome: Outcome,
    /// The silence rule. Private, with the rest: a consumer owns its
    /// `OpShape` by value, so a public field lets one flip a rule in place —
    /// measured turning the partial-listing refusal into an accepted answer.
    answer: Answer,
    /// Whether the listing has to be whole: on a child that exited 0, a
    /// diagnostic naming tree git could not walk disqualifies what it listed,
    /// stdout or no stdout.
    ///
    /// Orthogonal to [`Self::answer`], which keys on emptiness and so answers
    /// "is anything there" and cannot express "is this all of it". `git status`
    /// warns and continues on a directory it cannot open — measured: exit 0,
    /// one record on stdout, `warning: could not open directory
    /// 'beta/hidden/': Permission denied` on stderr, and everything beneath
    /// that directory missing. Judged by emptiness that reads as a complete
    /// tree, and the package whose only change lived there is passed over in
    /// silence.
    whole: Option<Whole>,
    /// Free-form commit text, which git does not promise is UTF-8: a commit
    /// object written verbatim by another tool carries raw bytes that `git log`
    /// passes straight through. Replacing one with U+FFFD beats refusing to read
    /// the message at all.
    lossy: bool,
    /// Run with `GIT_NO_LAZY_FETCH=1`: a partial clone missing an object fails
    /// the read rather than fetch it into `.git`. Older git ignores the
    /// variable and fetches.
    offline: bool,
    /// `rev-parse --verify --quiet` says no with exit 1 and stderr silent,
    /// but for a range it first lists what the range resolves to (measured,
    /// git 2.56), so its stdout cannot tell a no from a failure.
    verify: bool,
}

impl Spec {
    pub(super) fn answer(&self) -> Answer {
        self.answer
    }

    pub(super) fn whole(&self) -> Option<Whole> {
        self.whole
    }

    pub(super) fn lossy(&self) -> bool {
        self.lossy
    }

    pub(super) fn offline(&self) -> bool {
        self.offline
    }

    pub(super) fn verify(&self) -> bool {
        self.verify
    }

    const LOOK: Self = Self {
        outcome: Outcome::Verification,
        answer: Answer::Sometimes,
        whole: None,
        lossy: false,
        offline: false,
        verify: false,
    };
    const OFFLINE_LOOK: Self = Self {
        offline: true,
        ..Self::LOOK
    };
    const ANSWERING_LOOK: Self = Self {
        answer: Answer::Always,
        ..Self::LOOK
    };
    /// [`Op::UncommittedPaths`]'s one diagnostic rule is wholeness, so silence
    /// draws none of its own: a clean tree answered while stderr carried a
    /// warning the wholeness rule passed over is still a clean tree.
    const WHOLE_LOOK: Self = Self {
        answer: Answer::Never,
        whole: Some(Whole::Tree),
        ..Self::LOOK
    };
    /// A check whose answer is what it writes, not what it prints.
    const QUIET_LOOK: Self = Self {
        answer: Answer::Never,
        ..Self::LOOK
    };
    /// A tag listing short by one ref changes which version oakum believes
    /// was last released.
    const REFS_LOOK: Self = Self {
        whole: Some(Whole::Refs),
        ..Self::LOOK
    };
    const ACT: Self = Self {
        outcome: Outcome::Action,
        answer: Answer::Sometimes,
        whole: None,
        lossy: false,
        offline: false,
        verify: false,
    };
    const ANSWERING_ACT: Self = Self {
        answer: Answer::Always,
        ..Self::ACT
    };
    const VERIFY_ACT: Self = Self {
        verify: true,
        ..Self::ANSWERING_ACT
    };
    const LOSSY_ACT: Self = Self {
        lossy: true,
        ..Self::ACT
    };
    /// Work that answers through its exit code alone.
    const PERFORM: Self = Self {
        answer: Answer::Never,
        ..Self::ACT
    };
}

/// Every git operation oakum performs.
#[derive(Clone, Copy, Debug)]
pub(in crate::cli) enum Op<'a> {
    /// Tags reachable from HEAD with their peeled identity (ADR-0014).
    ReachableTags,
    /// Every ref under `refs/tags` with its recorded object: a `--merged`
    /// walk silently drops a ref whose object is missing or unreachable
    /// (measured, git 2.55), so only this listing sees those tags.
    AllTags,
    /// The ref store's own consistency check, git 2.47 and later. An
    /// unreadable `refs/tags` makes a tag listing empty and silent (measured,
    /// git 2.56); this is what says so.
    VerifyRefs,
    /// The ref backend and the common git dir, one per line. A git before
    /// 2.45 echoes `--show-ref-format` back, and cannot open a reftable
    /// repository at all.
    RefStore,
    /// This worktree's own git dir, which holds its own reftable stack when
    /// it is a linked worktree.
    GitDir,
    IsShallow,
    /// Each remote's url, `tagOpt` and fetch refspecs: what decides which
    /// tags a fetch brings.
    RemoteTagConfig,
    /// Each remote's `partialclonefilter`: what a partial clone left out.
    PartialCloneFilters,
    /// Whether any remote may supply objects this repository lacks.
    Promisors,
    RemoteNames,
    AdvertisedTags {
        remote: &'a str,
    },
    /// Paths changed since `from`, NUL-separated.
    ///
    /// Reads commits: `from...HEAD`. A change that is only staged or only
    /// edited is not in this listing, which is what [`Self::UncommittedPaths`]
    /// exists to say out loud. Rename detection would drop a move's old path
    /// and read blobs a partial clone lacks.
    ChangedPaths {
        from: &'a str,
    },
    /// Every path the worktree and the index hold that `HEAD` does not, each
    /// preceded by its two porcelain status letters and NUL-separated,
    /// untracked files included.
    ///
    /// The companion to [`Self::ChangedPaths`]: `check` reads changed packages
    /// from commits and intent from the working tree, so only this listing can
    /// tell a reader which half of their work the run could not see.
    ///
    /// Separate from [`Self::WorktreeStatus`], which asks whether the tree is
    /// dirty at all before `release` acts. This one is read by a verification,
    /// so a failure to run it is `unverified` rather than an error, and it
    /// carries `-z` because it is parsed for paths rather than emptiness.
    UncommittedPaths,
    /// Tracked files whose content mentions `dir`, NUL-separated, skipping
    /// `dir` itself and oakum's own directory.
    ///
    /// Reads the index, not the worktree. Without `--cached` a tracked file
    /// that is not materialized — a sparse checkout's `skip-worktree` entry, or
    /// one `git` cannot stat — is passed over at exit 0 with an incomplete
    /// list, which is the one failure shape no exit code or stderr byte
    /// reports. The cost is that a gate existing only as an unstaged edit is
    /// not seen; for "will this reject oakum's bump files in CI", the indexed
    /// content is the one that answers.
    ///
    /// `dir` is a repository-relative directory path, matched at a token
    /// boundary: the bare name would also match `.bumpyrc` and
    /// `my-app.bumpysomething`, which no reader calls a gate, while the
    /// trailing-slash form misses a gate spelled `grep '^\.bumpy'`. The
    /// trailing-slash form is what the pathspec excludes.
    ///
    /// A `dir` carrying pathspec magic is taken literally by git rather than
    /// rejected, so the exclusion would silently stop excluding — measured, not
    /// inferred. The only caller passes a module constant.
    ///
    /// Exits 1 with nothing written when nothing matches — and also when it
    /// searched nothing at all, which is why the caller asks what there was to
    /// search rather than reading the silence as an answer.
    FilesMentioning {
        dir: &'a str,
    },
    /// Every tracked path, NUL-separated. Exits 0 even when there are none, so
    /// an empty answer is a fact rather than an ambiguous exit code.
    TrackedFiles,
    /// The unmerged entries [`Self::FilesMentioning`] skips in silence
    /// (measured, git 2.56.0), as `mode sha stage<TAB>path` records per stage.
    UnmergedFiles {
        dir: &'a str,
    },
    /// The directory git runs hooks from, root-relative or absolute. Applies
    /// `core.hooksPath` and a linked worktree's common dir (measured, 2.56.0).
    HooksDir,
    GitCommonDir,
    /// [`Self::HooksDir`] under the config of the worktree owning `git_dir`.
    /// `--git-dir`, not `-C`, so a relative `GIT_COMMON_DIR` keeps its base.
    HooksDirOf {
        git_dir: &'a str,
    },
    /// Only the exit status tells set empty (0, a blank line) from unset (1);
    /// a git dir git cannot open is skipped, leaving global and system config
    /// to answer (measured, 2.56.1).
    HooksPathOf {
        git_dir: &'a str,
    },
    Head,
    RemoteUrl {
        remote: &'a str,
    },
    /// Every remote's fetch and push URLs in one child. `remote.<name>.pushurl`
    /// can point somewhere else entirely and can be set more than once —
    /// measured, `remote -v` lists every one, and applies `insteadOf` rewrites
    /// exactly as `get-url` does.
    RemoteUrls,
    MergeBase {
        tip: &'a str,
    },
    /// `hash NUL parents NUL subject NUL body NUL` per commit in `from..HEAD`,
    /// oldest first; every commit `HEAD` reaches when `from` is `None`.
    Commits {
        from: Option<&'a str>,
    },
    /// The paths each listed commit changed, from one child reading the hashes
    /// on stdin: per commit, `\x01<hash>` NUL, a newline, then its paths, each
    /// NUL-terminated. A commit that changed nothing is not listed.
    CommitPaths {
        hashes: &'a [&'a str],
    },
    /// One commit's paths, read when the batch fails so each failure is worded
    /// per commit.
    CommitPath {
        hash: &'a str,
    },
    /// One commit's patch against its first parent with no context lines,
    /// reversed when `reverse` is set, so a revert can be checked against
    /// the commit it names.
    CommitPatch {
        hash: &'a str,
        reverse: bool,
    },
    /// Each commit in `from..HEAD` as `\x01hash parents NUL \n` and its
    /// `status NUL path NUL` pairs, a merge against its first parent. A
    /// verification's read, unlike [`Self::Commits`].
    RangeChanges {
        from: &'a str,
    },
    /// How many commits `from..HEAD` holds, against which [`Self::RangeChanges`]
    /// is checked: output cut on a record boundary parses cleanly.
    RangeCount {
        from: &'a str,
    },
    /// The commit a local tag points at, peeled.
    LocalTagCommit {
        tag: &'a str,
    },
    /// The branch HEAD is on; nothing on a detached HEAD.
    CurrentBranch,
    /// The full ref `origin/HEAD` points at; nothing when absent or not symbolic.
    RemoteHead,
    WorktreeStatus,
    /// The full message of one commit, a NUL, then the values of its
    /// `skip-checks` trailers as git parses them — one child answers both the
    /// bracketed-annotation scan and the trailer question, with git's own
    /// parser as the trailer authority rather than an approximation of it.
    CommitMessage {
        commit: &'a str,
    },
    RefExists {
        reference: &'a str,
    },
    /// `rev-parse --verify --quiet <id>^{commit}` on a blob fails aloud;
    /// this answers `blob` with exit 0 (measured, git 2.56).
    ObjectType {
        object: &'a str,
    },
    /// Under `--quiet` a reflog entry past the log's end exits 128 silently.
    RevisionReason {
        reference: &'a str,
    },
    /// One tree entry under a revision as typed, with its mode.
    PathEntry {
        revision: &'a str,
        path: &'a str,
    },
    /// Read from the commit itself, so a parent the repository lacks is
    /// still listed; a root lists none.
    Parents {
        commit: &'a Commit,
    },
    EmptyTree,
    ValidRefName {
        reference: &'a str,
    },
    /// Every path under `dir` in one commit's tree, NUL-separated. Exits 0
    /// with nothing written when the directory is absent there (measured, git
    /// 2.55): "nothing there at that commit" is a completed look, not a
    /// failure.
    TreePaths {
        commit: &'a Commit,
        dir: &'a str,
    },
    /// [`Self::TreePaths`] with each entry as `<mode> <type> <object>\t<path>`,
    /// so a symlink (mode `120000`) can be told from a file.
    TreeEntries {
        commit: &'a Commit,
        dir: &'a str,
    },
    BlobText {
        commit: &'a Commit,
        path: &'a str,
    },
    /// Each of `paths` at `commit`, from one child: per path, `<oid> <type>
    /// <size>` and a newline, the bytes, and a newline. A path holding a
    /// newline cannot be framed on stdin; [`Self::BlobText`] reads that one.
    Blobs {
        commit: &'a Commit,
        paths: &'a [&'a str],
    },
    /// `package.json` and `Cargo.toml` files in one commit that mention
    /// `name`, each as `<commit>:<path>`, NUL-separated. No match exits 1 in
    /// silence, like [`Self::FilesMentioning`].
    ManifestsNaming {
        commit: &'a Commit,
        name: &'a str,
    },
    /// Each `path` in its `commit`, symlinks followed in that tree, one reply
    /// per stdin query: `<object> blob <size>` and the bytes, or a kind line
    /// (`missing`, `dangling`, `loop`, `notdir`, `symlink` for a link leaving
    /// the repository; measured, git 2.55).
    FollowedBlob {
        queries: &'a [(&'a Commit, &'a str)],
    },
    /// Every entry in `commit`'s tree as `<mode> <type> <object>\t<path>`,
    /// NUL-terminated.
    TreeFiles {
        commit: &'a Commit,
    },
    /// Per object id: `<oid> <type> <size>`, a newline, the bytes and a
    /// newline; or `<oid> missing`.
    Objects {
        objects: &'a [&'a str],
    },
    /// The tree entry for `path` in `commit` as `<mode> <type> <object>\t<path>`:
    /// empty output when absent, a diagnostic and exit 128 when the commit
    /// itself is unknown. The pathspec is literal, so `[` in a path is not a
    /// glob.
    TreeEntry {
        commit: &'a Commit,
        path: &'a str,
    },
    /// The index entry for `path` as `<mode> <object> <stage>\t<path>`,
    /// NUL-terminated; empty output when the path is not tracked. The
    /// pathspec is literal.
    IndexEntry {
        path: &'a str,
    },
    /// The commit that added `path`, as `hash NUL author NUL email NUL
    /// subject`; empty when the file was never committed. `--ignore-missing`
    /// makes an unborn HEAD empty output too rather than exit 128 (measured,
    /// git 2.55). The pathspec is literal.
    FileAddedBy {
        path: &'a str,
    },
    /// Commits along `HEAD`'s first parents that changed any of `paths`,
    /// newest first, one hash per line. A merge counts against its first
    /// parent, so a version a merge brought in names the merge. Pathspecs are
    /// literal.
    FirstParentWriters {
        paths: &'a [&'a str],
    },
    /// The commit slot takes a [`Commit`], not a committish: only an id a git
    /// read produced can name where the one operation that writes a ref points
    /// it, so a tag name cannot compile into the slot.
    AnnotatedTag {
        name: &'a str,
        commit: &'a Commit,
    },
    PushTag {
        remote: &'a str,
        tag: &'a str,
    },
}

/// `Commit` holds a `String`, so no fixture can be `const`; the operation
/// tables are functions for this one slot.
#[cfg(test)]
pub(super) fn fixture_commit() -> &'static Commit {
    static FIXTURE: std::sync::OnceLock<Commit> = std::sync::OnceLock::new();
    FIXTURE.get_or_init(|| Commit(String::from("cafebabe")))
}

/// Every axis of one operation in one row, so a variant cannot state its
/// argv and leave its class, name, contact, or operand to a default.
pub(super) struct OpShape<'a> {
    pub(super) argv: Vec<String>,
    pub(super) spec: Spec,
    /// The subcommand, for diagnostics. Paired with `operand` rather than
    /// rendering the whole argv, which would repeat the flags in every message.
    pub(super) name: &'static str,
    /// The remote this operation contacts and which way. An operation that
    /// contacts a remote but says `None` here spawns a child with no
    /// `BatchMode` and hangs on a prompt.
    pub(super) contact: Option<Contact<'a>>,
    /// What the operation was pointed at, so a failure names which remote or
    /// ref it was. Every value here is oakum's own — a remote name, a ref, a
    /// range — not text git produced.
    pub(super) operand: Option<String>,
    /// What the child reads on stdin; `None` gives it a closed one.
    pub(super) input: Option<String>,
}

impl<'a> Op<'a> {
    /// The whole of one operation. No axis may default silently: a remote
    /// operation that reads as local loses `BatchMode` and hangs, and a read
    /// that reads as an action turns "we could not look" into a plain error.
    // One arm per variant, never a `|` group: an operation appended to a group
    // compiles while stating nothing and inherits whatever its neighbour
    // happened to be.
    #[expect(
        clippy::too_many_lines,
        reason = "a table, one row per operation; it grows with the enum"
    )]
    pub(super) fn shape(&self) -> OpShape<'a> {
        let owned = |parts: &[&str]| parts.iter().map(|part| (*part).to_owned()).collect();
        let named = |value: &str| Some(value.to_owned());
        match *self {
            Self::ReachableTags => OpShape {
                argv: owned(&[
                    "for-each-ref",
                    "--merged=HEAD",
                    "--format=%(refname)%00%(objecttype)%00%(objectname)%00%(*objecttype)%00%(*objectname)",
                    "refs/tags",
                ]),
                spec: Spec::REFS_LOOK,
                name: "for-each-ref --merged HEAD",
                contact: None,
                operand: None,
                input: None,
            },
            // Never `%(refname:short)`: a tag shadowed by a same-named branch
            // shortens to `tags/v1` and stops matching (measured, git 2.55).
            Self::AllTags => OpShape {
                argv: owned(&[
                    "for-each-ref",
                    "--format=%(refname)%00%(objectname)",
                    "refs/tags",
                ]),
                spec: Spec::REFS_LOOK,
                name: "for-each-ref refs/tags",
                contact: None,
                operand: None,
                input: None,
            },
            Self::VerifyRefs => OpShape {
                argv: owned(&["refs", "verify"]),
                spec: Spec::QUIET_LOOK,
                name: "refs verify",
                contact: None,
                operand: None,
                input: None,
            },
            Self::RefStore => OpShape {
                argv: owned(&[
                    "rev-parse",
                    "--show-ref-format",
                    "--path-format=absolute",
                    "--git-common-dir",
                ]),
                spec: Spec::ANSWERING_LOOK,
                name: "rev-parse --show-ref-format",
                contact: None,
                operand: None,
                input: None,
            },
            Self::GitDir => OpShape {
                argv: owned(&["rev-parse", "--path-format=absolute", "--git-dir"]),
                spec: Spec::ANSWERING_LOOK,
                name: "rev-parse --git-dir",
                contact: None,
                operand: None,
                input: None,
            },
            Self::IsShallow => OpShape {
                argv: owned(&["rev-parse", "--is-shallow-repository"]),
                spec: Spec::ANSWERING_LOOK,
                name: "rev-parse --is-shallow-repository",
                contact: None,
                operand: None,
                input: None,
            },
            Self::RemoteTagConfig => OpShape {
                argv: owned(&[
                    "config",
                    "-z",
                    "--get-regexp",
                    r"^remote\..*\.(url|tagopt|fetch)$",
                ]),
                spec: Spec::ANSWERING_LOOK,
                name: "config --get-regexp url|tagopt|fetch",
                contact: None,
                operand: None,
                input: None,
            },
            Self::PartialCloneFilters => OpShape {
                argv: owned(&[
                    "config",
                    "-z",
                    "--get-regexp",
                    r"^remote\..*\.partialclonefilter$",
                ]),
                spec: Spec::ANSWERING_LOOK,
                name: "config --get-regexp partialclonefilter",
                contact: None,
                operand: None,
                input: None,
            },
            Self::Promisors => OpShape {
                argv: owned(&[
                    "config",
                    "-z",
                    "--get-regexp",
                    r"^(remote\..*\.promisor|extensions\.partialclone)$",
                ]),
                spec: Spec::ANSWERING_LOOK,
                name: "config --get-regexp promisor",
                contact: None,
                operand: None,
                input: None,
            },
            Self::RemoteNames => OpShape {
                argv: owned(&["remote"]),
                spec: Spec::LOOK,
                name: "remote",
                contact: None,
                operand: None,
                input: None,
            },
            Self::AdvertisedTags { remote } => OpShape {
                argv: owned(&["ls-remote", "--tags", "--", remote]),
                spec: Spec::LOOK,
                name: "ls-remote --tags",
                contact: Some(Contact {
                    remote,
                    direction: Direction::Fetch,
                }),
                operand: named(remote),
                input: None,
            },
            Self::ChangedPaths { from } => OpShape {
                argv: vec![
                    String::from("diff"),
                    String::from("-z"),
                    String::from("--name-only"),
                    String::from("--no-renames"),
                    String::from("--end-of-options"),
                    format!("{from}...HEAD"),
                ],
                spec: Spec::LOOK,
                name: "diff --name-only",
                contact: None,
                operand: Some(format!("{from}...HEAD")),
                input: None,
            },
            Self::UncommittedPaths => OpShape {
                // `--no-optional-locks`: a plain `status` refreshes stale stat
                // information and rewrites `.git/index`, which `check` must not
                // do (measured: one run moved the index, and the flag holds it
                // still while leaving stdout byte-identical).
                //
                // `--ignore-submodules=dirty`: uncommitted content inside a
                // submodule is not something the parent repository can commit,
                // so naming its package would be a line no one can act on. A
                // moved gitlink is a real change and still arrives (measured
                // both ways).
                argv: owned(&[
                    "--no-optional-locks",
                    "-c",
                    "core.fsmonitor=false",
                    "status",
                    "--porcelain",
                    "-z",
                    "--untracked-files=all",
                    "--ignore-submodules=dirty",
                ]),
                spec: Spec::WHOLE_LOOK,
                name: "status --porcelain -z",
                contact: None,
                operand: None,
                input: None,
            },
            Self::FilesMentioning { dir } => OpShape {
                argv: vec![
                    String::from("grep"),
                    String::from("--cached"),
                    String::from("-z"),
                    String::from("--name-only"),
                    String::from("-E"),
                    String::from("-e"),
                    format!("{}([^A-Za-z0-9_]|$)", regex_literal(dir)),
                    String::from("--"),
                    format!(":(exclude){dir}/"),
                    String::from(":(exclude).changeset"),
                ],
                // A match prints the path; no-match and an empty index both
                // exit 1 in silence (measured, git 2.55.0). Exit 0 with
                // nothing on stdout is therefore a wrapper, not a find.
                spec: Spec::ANSWERING_LOOK,
                name: "grep --name-only",
                contact: None,
                operand: Some(dir.to_owned()),
                input: None,
            },
            Self::TrackedFiles => OpShape {
                argv: owned(&["ls-files", "-z"]),
                spec: Spec::LOOK,
                name: "ls-files",
                contact: None,
                operand: None,
                input: None,
            },
            Self::UnmergedFiles { dir } => OpShape {
                argv: vec![
                    String::from("ls-files"),
                    String::from("--unmerged"),
                    String::from("-z"),
                    String::from("--"),
                    format!(":(exclude){dir}/"),
                    String::from(":(exclude).changeset"),
                ],
                spec: Spec::LOOK,
                name: "ls-files --unmerged",
                contact: None,
                operand: Some(dir.to_owned()),
                input: None,
            },
            Self::HooksDir => OpShape {
                argv: owned(&["rev-parse", "--git-path", "hooks"]),
                spec: Spec::ANSWERING_LOOK,
                name: "rev-parse --git-path hooks",
                contact: None,
                operand: None,
                input: None,
            },
            Self::GitCommonDir => OpShape {
                argv: owned(&["rev-parse", "--path-format=absolute", "--git-common-dir"]),
                spec: Spec::ANSWERING_LOOK,
                name: "rev-parse --git-common-dir",
                contact: None,
                operand: None,
                input: None,
            },
            Self::HooksDirOf { git_dir } => OpShape {
                argv: owned(&["--git-dir", git_dir, "rev-parse", "--git-path", "hooks"]),
                spec: Spec::ANSWERING_LOOK,
                name: "rev-parse --git-path hooks of a git dir",
                contact: None,
                operand: None,
                input: None,
            },
            Self::HooksPathOf { git_dir } => OpShape {
                argv: owned(&["--git-dir", git_dir, "config", "--get", "core.hooksPath"]),
                spec: Spec::LOOK,
                name: "config --get core.hooksPath of a git dir",
                contact: None,
                operand: None,
                input: None,
            },
            Self::Head => OpShape {
                argv: owned(&["rev-parse", "HEAD"]),
                spec: Spec::ANSWERING_ACT,
                name: "rev-parse HEAD",
                contact: None,
                operand: None,
                input: None,
            },
            Self::RemoteUrl { remote } => OpShape {
                argv: owned(&["remote", "get-url", "--", remote]),
                spec: Spec::ANSWERING_ACT,
                name: "remote get-url",
                contact: None,
                operand: named(remote),
                input: None,
            },
            Self::RemoteUrls => OpShape {
                argv: owned(&["remote", "-v"]),
                spec: Spec::ACT,
                name: "remote -v",
                contact: None,
                operand: None,
                input: None,
            },
            Self::MergeBase { tip } => OpShape {
                argv: owned(&["merge-base", "--end-of-options", tip, "HEAD"]),
                spec: Spec::ANSWERING_ACT,
                name: "merge-base",
                contact: None,
                operand: named(tip),
                input: None,
            },
            Self::Commits { from } => {
                let range = from.map_or_else(|| String::from("HEAD"), |from| format!("{from}..HEAD"));
                OpShape {
                    argv: vec![
                        String::from("log"),
                        String::from("--no-show-signature"),
                        String::from("--reverse"),
                        String::from(super::log::COMMITS_FORMAT),
                        String::from("--end-of-options"),
                        range.clone(),
                    ],
                    spec: Spec::LOSSY_ACT,
                    name: "log",
                    contact: None,
                    operand: Some(range),
                    input: None,
                }
            }
            Self::CommitPaths { hashes } => OpShape {
                argv: owned(&[
                    "diff-tree",
                    "--stdin",
                    "--name-only",
                    "-z",
                    "-r",
                    "--root",
                    "--format=%x01%H",
                ]),
                spec: Spec::ACT,
                name: "diff-tree --stdin",
                contact: None,
                operand: None,
                input: Some(hashes.iter().flat_map(|hash| [*hash, "\n"]).collect()),
            },
            Self::CommitPath { hash } => OpShape {
                argv: owned(&[
                    "diff-tree",
                    "--no-commit-id",
                    "--name-only",
                    "-z",
                    "-r",
                    "--root",
                    hash,
                ]),
                spec: Spec::ACT,
                name: "diff-tree",
                contact: None,
                operand: named(hash),
                input: None,
            },
            Self::CommitPatch { hash, reverse } => OpShape {
                argv: [
                    "diff-tree",
                    "--no-commit-id",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-prefix",
                    "-p",
                    "-U0",
                    "-r",
                    "--root",
                ]
                .into_iter()
                .chain(reverse.then_some("-R"))
                .chain([hash])
                .map(String::from)
                .collect(),
                spec: Spec::ACT,
                name: "diff-tree -p",
                contact: None,
                operand: named(hash),
                input: None,
            },
            Self::RangeChanges { from } => OpShape {
                argv: vec![
                    String::from("log"),
                    String::from("--no-show-signature"),
                    String::from(super::log::RANGE_CHANGES_FORMAT),
                    String::from("--name-status"),
                    String::from("--no-renames"),
                    String::from("--diff-merges=first-parent"),
                    String::from("-z"),
                    String::from("--end-of-options"),
                    format!("{from}..HEAD"),
                ],
                spec: Spec::LOOK,
                name: "log --name-status",
                contact: None,
                operand: Some(format!("{from}..HEAD")),
                input: None,
            },
            Self::RangeCount { from } => OpShape {
                argv: vec![
                    String::from("rev-list"),
                    String::from("--count"),
                    String::from("--end-of-options"),
                    format!("{from}..HEAD"),
                ],
                spec: Spec::ANSWERING_LOOK,
                name: "rev-list --count",
                contact: None,
                operand: Some(format!("{from}..HEAD")),
                input: None,
            },
            Self::LocalTagCommit { tag } => OpShape {
                argv: vec![
                    String::from("rev-parse"),
                    String::from("--verify"),
                    String::from("--quiet"),
                    format!("refs/tags/{tag}^{{}}"),
                ],
                spec: Spec::ANSWERING_ACT,
                name: "rev-parse --verify refs/tags",
                contact: None,
                operand: named(tag),
                input: None,
            },
            // `--quiet` makes a detached HEAD exit 1 with nothing written.
            Self::CurrentBranch => OpShape {
                argv: owned(&["symbolic-ref", "--quiet", "--short", "HEAD"]),
                spec: Spec::ANSWERING_ACT,
                name: "symbolic-ref HEAD",
                contact: None,
                operand: None,
                input: None,
            },
            // A dangling `origin/HEAD` still exits 0 (measured, git 2.56).
            Self::RemoteHead => OpShape {
                argv: owned(&["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"]),
                spec: Spec::ANSWERING_ACT,
                name: "symbolic-ref origin/HEAD",
                contact: None,
                operand: None,
                input: None,
            },
            // A `core.fsmonitor` hook that cannot be executed makes git fall
            // back, answer correctly, and write `fatal: cannot exec ...` to
            // stderr while exiting 0 — indistinguishable from a status that
            // never ran. Overriding the setting removes the diagnostic and
            // leaves the answer byte-identical (measured both clean and dirty).
            Self::WorktreeStatus => OpShape {
                argv: owned(&[
                    "-c",
                    "core.fsmonitor=false",
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                ]),
                spec: Spec::ACT,
                name: "status --porcelain",
                contact: None,
                operand: None,
                input: None,
            },
            Self::CommitMessage { commit } => OpShape {
                argv: vec![
                    String::from("log"),
                    String::from("--no-show-signature"),
                    String::from("-1"),
                    String::from(super::log::COMMIT_MESSAGE_FORMAT),
                    String::from(commit),
                ],
                spec: Spec::LOSSY_ACT,
                name: "log -1",
                contact: None,
                operand: named(commit),
                input: None,
            },
            // Without `--quiet`, an absent ref exits 128 with a diagnostic —
            // the same shape as an unreadable repository. A reference that
            // starts with `-` is an operand, not an option.
            Self::RefExists { reference } => OpShape {
                argv: owned(&["rev-parse", "--verify", "--quiet", "--end-of-options", reference]),
                spec: Spec::VERIFY_ACT,
                name: "rev-parse --verify",
                contact: None,
                operand: named(reference),
                input: None,
            },
            Self::ObjectType { object } => OpShape {
                argv: vec![
                    String::from("cat-file"),
                    String::from("-t"),
                    format!("{object}^{{}}"),
                ],
                spec: Spec::ANSWERING_ACT,
                name: "cat-file -t",
                contact: None,
                operand: named(object),
                input: None,
            },
            Self::RevisionReason { reference } => OpShape {
                argv: owned(&["rev-parse", "--verify", "--end-of-options", reference]),
                spec: Spec::ACT,
                name: "rev-parse --verify (reason)",
                contact: None,
                operand: named(reference),
                input: None,
            },
            Self::PathEntry { revision, path } => OpShape {
                argv: vec![
                    String::from("ls-tree"),
                    String::from("-z"),
                    revision.to_owned(),
                    String::from("--"),
                    format!(":(literal){path}"),
                ],
                spec: Spec::LOOK,
                name: "ls-tree (entry)",
                contact: None,
                operand: Some(format!("{revision}:{path}")),
                input: None,
            },
            Self::Parents { commit } => OpShape {
                argv: vec![String::from("rev-parse"), format!("{}^@", commit.as_str())],
                spec: Spec::LOOK,
                name: "rev-parse ^@",
                contact: None,
                operand: Some(commit.as_str().to_owned()),
                input: None,
            },
            Self::EmptyTree => OpShape {
                argv: owned(&["hash-object", "-t", "tree", "--stdin"]),
                spec: Spec::ANSWERING_LOOK,
                name: "hash-object -t tree",
                contact: None,
                operand: None,
                input: Some(String::new()),
            },
            Self::ValidRefName { reference } => OpShape {
                argv: vec![
                    String::from("check-ref-format"),
                    format!("refs/tags/{reference}"),
                ],
                spec: Spec::PERFORM,
                name: "check-ref-format",
                contact: None,
                operand: named(reference),
                input: None,
            },
            Self::TreePaths { commit, dir } => OpShape {
                argv: vec![
                    String::from("ls-tree"),
                    String::from("--name-only"),
                    String::from("-r"),
                    String::from("-z"),
                    commit.as_str().to_owned(),
                    String::from("--"),
                    format!("{dir}/"),
                ],
                spec: Spec::LOOK,
                name: "ls-tree",
                contact: None,
                operand: Some(format!("{}:{dir}", commit.as_str())),
                input: None,
            },
            Self::TreeEntries { commit, dir } => OpShape {
                argv: vec![
                    String::from("ls-tree"),
                    String::from("-r"),
                    String::from("-z"),
                    commit.as_str().to_owned(),
                    String::from("--"),
                    format!("{dir}/"),
                ],
                spec: Spec::LOOK,
                name: "ls-tree (modes)",
                contact: None,
                operand: Some(format!("{}:{dir}", commit.as_str())),
                input: None,
            },
            Self::ManifestsNaming { commit, name } => OpShape {
                argv: vec![
                    String::from("grep"),
                    String::from("-z"),
                    String::from("-l"),
                    String::from("-F"),
                    String::from("-e"),
                    (*name).to_owned(),
                    commit.as_str().to_owned(),
                    String::from("--"),
                    String::from(":(glob)**/package.json"),
                    String::from(":(glob)**/Cargo.toml"),
                ],
                spec: Spec::ANSWERING_LOOK,
                name: "grep -l -F",
                contact: None,
                operand: Some(format!("{} {name}", commit.as_str())),
                input: None,
            },
            Self::BlobText { commit, path } => OpShape {
                argv: vec![
                    String::from("cat-file"),
                    String::from("blob"),
                    format!("{}:{path}", commit.as_str()),
                ],
                spec: Spec::LOOK,
                name: "cat-file blob",
                contact: None,
                operand: Some(format!("{}:{path}", commit.as_str())),
                input: None,
            },
            Self::Blobs { commit, paths } => OpShape {
                argv: owned(&["cat-file", "--batch"]),
                spec: Spec::LOOK,
                name: "cat-file --batch",
                contact: None,
                operand: Some(commit.as_str().to_owned()),
                input: Some(
                    paths
                        .iter()
                        .flat_map(|path| [commit.as_str(), ":", path, "\n"])
                        .collect(),
                ),
            },
            Self::FollowedBlob { queries } => {
                let named: Vec<String> = queries
                    .iter()
                    .map(|(commit, path)| format!("{}:{path}", commit.as_str()))
                    .collect();
                OpShape {
                    argv: owned(&["cat-file", "--batch", "--follow-symlinks"]),
                    spec: Spec::LOOK,
                    name: "cat-file --follow-symlinks",
                    contact: None,
                    operand: Some(named.join(" ")),
                    input: Some(named.iter().flat_map(|query| [query, "\n"]).collect()),
                }
            }
            Self::TreeFiles { commit } => OpShape {
                argv: vec![
                    String::from("ls-tree"),
                    String::from("-r"),
                    String::from("-z"),
                    String::from("--full-tree"),
                    commit.as_str().to_owned(),
                ],
                spec: Spec::OFFLINE_LOOK,
                name: "ls-tree -r",
                contact: None,
                operand: Some(commit.as_str().to_owned()),
                input: None,
            },
            Self::Objects { objects } => OpShape {
                argv: owned(&["cat-file", "--batch"]),
                spec: Spec::OFFLINE_LOOK,
                name: "cat-file --batch (by id)",
                contact: None,
                operand: None,
                input: Some(objects.iter().flat_map(|oid| [*oid, "\n"]).collect()),
            },
            Self::TreeEntry { commit, path } => OpShape {
                argv: vec![
                    String::from("ls-tree"),
                    String::from("-z"),
                    commit.as_str().to_owned(),
                    String::from("--"),
                    format!(":(literal){path}"),
                ],
                spec: Spec::LOOK,
                name: "ls-tree --",
                contact: None,
                operand: Some(format!("{} -- {path}", commit.as_str())),
                input: None,
            },
            Self::IndexEntry { path } => OpShape {
                argv: vec![
                    String::from("ls-files"),
                    String::from("-s"),
                    String::from("-z"),
                    String::from("--"),
                    format!(":(literal){path}"),
                ],
                spec: Spec::LOOK,
                name: "ls-files -s",
                contact: None,
                operand: Some((*path).to_owned()),
                input: None,
            },
            Self::FirstParentWriters { paths } => OpShape {
                argv: [
                    "log",
                    "--no-show-signature",
                    "--first-parent",
                    "--format=%H",
                    "HEAD",
                    "--",
                ]
                .into_iter()
                .map(String::from)
                .chain(paths.iter().map(|path| format!(":(literal){path}")))
                .collect(),
                spec: Spec::LOOK,
                name: "log --first-parent",
                contact: None,
                operand: Some(paths.join(" ")),
                input: None,
            },
            Self::FileAddedBy { path } => OpShape {
                argv: vec![
                    String::from("log"),
                    String::from("--no-show-signature"),
                    String::from("--ignore-missing"),
                    String::from("--diff-filter=A"),
                    String::from("-n"),
                    String::from("1"),
                    String::from(super::log::FILE_ADDED_FORMAT),
                    String::from("HEAD"),
                    String::from("--"),
                    format!(":(literal){path}"),
                ],
                spec: Spec::LOOK,
                name: "log --diff-filter=A",
                contact: None,
                operand: named(path),
                input: None,
            },
            Self::AnnotatedTag { name, commit } => OpShape {
                argv: vec![
                    String::from("tag"),
                    String::from("-m"),
                    name.to_owned(),
                    String::from("--"),
                    name.to_owned(),
                    commit.as_str().to_owned(),
                ],
                spec: Spec::PERFORM,
                name: "tag",
                contact: None,
                operand: named(name),
                input: None,
            },
            Self::PushTag { remote, tag } => OpShape {
                argv: vec![
                    String::from("push"),
                    String::from("--"),
                    remote.to_owned(),
                    format!("refs/tags/{tag}"),
                ],
                spec: Spec::PERFORM,
                name: "push",
                contact: Some(Contact {
                    remote,
                    direction: Direction::Push,
                }),
                operand: Some(format!("{remote} {tag}")),
                input: None,
            },
        }
    }
}

impl OpShape<'_> {
    /// The operation's own failure: its name, what it was pointed at, and
    /// its outcome class.
    pub(super) fn fail(&self, detail: &str) -> CliError {
        let note = self.credentials_note(detail).unwrap_or("");
        self.phrase(|what| format!("git {what} failed: {detail}{note}"))
    }

    /// A child that gave no answer settles nothing, not even whether a tag or
    /// push happened, so it is `unverified` whatever the operation's class.
    pub(super) fn no_answer(&self, detail: &str) -> CliError {
        self.phrase_unanswered(|what| format!("git {what} failed: {detail}"))
    }

    /// oakum empties the askpass chain so a credential prompt cannot hang a
    /// release, which makes a credential-starved remote child a state oakum
    /// caused; the note names the way out.
    fn credentials_note(&self, detail: &str) -> Option<&'static str> {
        self.contact?;
        let starved = detail.contains("terminal prompts disabled")
            || detail.contains("could not read Username")
            || detail.contains("could not read Password")
            || detail.contains("Authentication failed");
        starved.then_some(
            " (oakum disables git's credential prompts so a release cannot \
             hang on one; configure or refresh a git credential helper for \
             this remote — with the GitHub CLI, `gh auth setup-git` sets one \
             up)",
        )
    }

    /// Names the operation and its remote and takes the operation's own
    /// outcome class — a `push` that never ran is a plain failure — except
    /// when the probe never answered, which is `unverified` whatever the op.
    ///
    /// States the cause the probe actually established. An ssh configuration
    /// git would not read is skippable: set both `GIT_SSH_COMMAND` and
    /// `GIT_SSH_VARIANT` (they outrank config and skip that probe), or repair
    /// the configuration; oakum will not guess a transport. A repository git
    /// will not open is neither, so it is reported as itself and offered no
    /// ssh remedy — measured, that remedy moves the failure without fixing it.
    /// A probe that never reached git establishes neither, and gets no remedy
    /// of either kind: offering one would be a diagnosis nobody made.
    pub(super) fn unreadable_transport(&self, unknown: &TransportUnknown) -> CliError {
        let message = |what: &str| match unknown {
            TransportUnknown::Repository(detail) => {
                format!("git {what} could not read this repository: {detail}")
            }
            TransportUnknown::SshVariable(detail) => format!(
                "git {what} stopped: {detail}; repair or unset that variable \
                 — oakum will not guess a transport, because that variable is \
                 what would have decided this one and guessing would replace a \
                 key or proxy the user configured"
            ),
            TransportUnknown::Unasked(detail) | TransportUnknown::Unanswered(detail) => format!(
                "git {what} did not run: oakum could not ask git for this \
                 repository's configuration ({detail}), so the ssh transport \
                 every child carries is unknown"
            ),
            TransportUnknown::SshConfig(detail) => format!(
                "git {what} needs an ssh configuration oakum could not read \
                 ({detail}); to skip an unreadable repository ssh config, set \
                 both GIT_SSH_COMMAND and GIT_SSH_VARIANT — oakum will not \
                 guess a transport, because those variables outrank every other \
                 source and guessing would replace a key or proxy the user \
                 configured"
            ),
        };
        if matches!(unknown, TransportUnknown::Unanswered(_)) {
            self.phrase_unanswered(message)
        } else {
            self.phrase(message)
        }
    }

    /// One place decides `unverified` versus a plain error for an answered
    /// failure, so a new message cannot pick the wrong one.
    pub(super) fn phrase(&self, message: impl FnOnce(&str) -> String) -> CliError {
        let message = message(&self.what());
        match self.spec.outcome {
            Outcome::Verification => CliError::unverified(format!("unverified: {message}")),
            Outcome::Action => CliError::new(message),
        }
    }

    fn phrase_unanswered(&self, message: impl FnOnce(&str) -> String) -> CliError {
        CliError::unanswered(format!("unverified: {}", message(&self.what())))
    }

    fn what(&self) -> String {
        match &self.operand {
            Some(operand) => format!("{} {operand}", self.name),
            None => self.name.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Answer::{Always, Never, Sometimes};
    use super::Outcome::{Action, Verification};
    use super::{fixture_commit, Answer, Contact, Direction, Op, Outcome, Whole};

    /// The remote an operation contacts and which way, which decides which URL
    /// the note is asked about. Only the two operations that reach a remote
    /// have one.
    #[test]
    fn only_the_remote_operations_contact_one() {
        assert_eq!(
            Op::AdvertisedTags { remote: "upstream" }.shape().contact,
            Some(Contact {
                remote: "upstream",
                direction: Direction::Fetch
            })
        );
        assert_eq!(
            Op::PushTag {
                remote: "upstream",
                tag: "v1.0.0"
            }
            .shape()
            .contact,
            Some(Contact {
                remote: "upstream",
                direction: Direction::Push
            })
        );
        // The operations that answer the reach question must contact nothing
        // themselves. Classed otherwise, asking one recurses into asking it
        // again — measured as a stack overflow, exit 134, with the unit suite
        // still green and only the integration suites failing.
        for op in [Op::RemoteUrl { remote: "origin" }, Op::RemoteUrls] {
            assert!(
                op.shape().contact.is_none(),
                "{op:?} answers the reach question and must not ask it"
            );
        }
    }

    /// `log.showSignature` writes each signed commit's verdict to stdout ahead
    /// of the format, where a listing reads a hash, and a parent's `git -c`
    /// outranks any config oakum sets, so the flag rides every `log` argv.
    /// `diff-tree` prints no verdict (measured, git 2.56).
    #[test]
    fn every_log_reads_without_signature_verdicts() {
        let mut logs = 0;
        for op in every() {
            let argv = op.shape().argv;
            if verb(&argv).0 == "log" {
                logs += 1;
                assert!(
                    argv.iter().any(|word| word == "--no-show-signature"),
                    "{op:?}: {argv:?}"
                );
            }
        }
        assert!(logs >= 5, "the verb finder saw {logs} log operations");
    }

    /// The fake keys on these, and it matches them exactly, so the only thing
    /// keying needs from them is that no two collide. `rev-parse --verify` and
    /// `rev-parse --verify refs/tags` are the close pair — one is a character
    /// prefix of the other, which is what made an argv-prefix key need rules
    /// about how much of a command line counts.
    #[test]
    fn every_operation_has_its_own_name() {
        let every = every();
        let mut names: Vec<&str> = every.iter().map(|op| op.shape().name).collect();
        let listed = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names.len(),
            listed,
            "two operations share a name: {names:?}"
        );
    }

    /// The one measured case where a setting removes git's diagnostic without
    /// removing the check with it: a `core.fsmonitor` hook it cannot execute
    /// makes it fall back, print `fatal: cannot exec ...`, and exit 0.
    /// Overriding the setting on the child removes the diagnostic and leaves
    /// the answer byte-identical, which is what lets the rule above stay
    /// fail-closed.
    ///
    /// Both worktree reads, though for different reasons.
    /// [`Op::WorktreeStatus`] refuses a clean tree that warned at all, so the
    /// override is what keeps a broken hook from failing the gate (measured:
    /// exit 0, nothing on stdout, two `fatal: cannot exec` lines; the same
    /// hook on a dirty tree answers and is kept).
    /// [`Op::UncommittedPaths`] returns either reply as `Ok` — `cannot exec` is
    /// none of the forms `hides_part_of_the_tree` matches — so the override is
    /// defense in depth there, keeping a known-benign diagnostic off the one
    /// child whose stderr is read for unread tree.
    #[test]
    fn the_worktree_reads_override_a_broken_fsmonitor_rather_than_tolerating_it() {
        for op in [Op::WorktreeStatus, Op::UncommittedPaths] {
            let argv = op.shape().argv;
            let at = argv
                .iter()
                .position(|arg| arg == "-c")
                .unwrap_or_else(|| panic!("{op:?} passes no `-c` override: {argv:?}"));
            assert_eq!(
                &argv[at..=at + 1],
                ["-c", "core.fsmonitor=false"],
                "{op:?}: {argv:?}"
            );
        }
    }

    /// An operation whose argv contacts a remote while `contact` answers
    /// `None` skips the ssh note — the deadline rides every child regardless.
    /// Exhaustive matching forces an answer, not a right one.
    #[test]
    fn a_network_verb_and_a_contact_agree() {
        for op in every() {
            let shape = op.shape();
            let argv = shape.argv;
            assert_eq!(
                reaches_the_network(&argv),
                shape.contact.is_some(),
                "{op:?} runs `git {}` but disagrees about contacting a remote",
                argv.join(" ")
            );
        }
    }

    /// Past the global options: operations ship `-c <value>`, `--git-dir <path>`
    /// and `--no-optional-locks` ahead of the command.
    fn verb(argv: &[String]) -> (&str, impl Iterator<Item = &str>) {
        let mut rest = argv.iter().map(String::as_str);
        let verb = loop {
            match rest.next() {
                Some("-c" | "-C" | "--git-dir") => {
                    rest.next();
                }
                Some(word) if word.starts_with('-') => {}
                other => break other.unwrap_or_default(),
            }
        };
        (verb, rest)
    }

    /// `remote` needs its subcommand: `remote update` reaches the network
    /// where `remote get-url` does not.
    fn reaches_the_network(argv: &[String]) -> bool {
        let (verb, mut rest) = verb(argv);
        match verb {
            "fetch" | "push" | "ls-remote" | "clone" | "pull" => true,
            "remote" => rest.next() == Some("update"),
            _ => false,
        }
    }

    /// The shapes no shipping operation has yet, so walking the operation
    /// table cannot reach them.
    #[test]
    fn the_network_check_reads_past_config_and_subcommands() {
        let argv = |args: &[&str]| {
            args.iter()
                .copied()
                .map(String::from)
                .collect::<Vec<String>>()
        };
        for reaching in [
            &["fetch", "--tags", "--", "origin"][..],
            &["-c", "protocol.version=2", "fetch", "origin"][..],
            &["-c", "a=b", "-c", "c=d", "push", "origin"][..],
            &["--git-dir", "x", "--no-optional-locks", "fetch"][..],
            &["-C", "dir", "push", "origin"][..],
            &["remote", "update", "origin"][..],
        ] {
            assert!(
                reaches_the_network(&argv(reaching)),
                "`git {}` reaches the network",
                reaching.join(" ")
            );
        }
        for local in [
            &["remote", "get-url", "--", "origin"][..],
            &["remote"][..],
            &["-c", "core.fsmonitor=false", "status", "--porcelain"][..],
            &["--git-dir", "fetch", "rev-parse"][..],
            &["-c", "a=b"][..],
            &[][..],
        ] {
            assert!(
                !reaches_the_network(&argv(local)),
                "`git {}` does not",
                local.join(" ")
            );
        }
    }

    /// `a_network_verb_and_a_contact_agree` and `every_operation_states_every_axis`
    /// both walk the operation table, so an operation missing from it is invisible to
    /// the tests written to catch it — measured: a remote variant listed in
    /// neither table passed the whole suite.
    #[test]
    fn every_variant_is_listed_in_every() {
        let source = include_str!("op.rs");
        // Two pieces, so the needle does not appear in this line at all.
        // Whole, it would match here too, and the search would depend on the
        // declaration staying above this test in the file.
        let opener = concat!("pub(in crate::cli) ", "enum Op<'a> {");
        let body = source
            .split_once(opener)
            .expect("the Op enum")
            .1
            .split_once("\n}\n")
            .expect("the end of the Op enum")
            .0;
        let declared = body
            .lines()
            .filter(|line| {
                let trimmed = line.trim_start();
                line.len() - trimmed.len() == 4
                    && trimmed.starts_with(|c: char| c.is_ascii_uppercase())
            })
            .count();
        assert_eq!(
            declared,
            every().len(),
            "`Op` declares {declared} variants and the operation table lists {}",
            every().len()
        );
    }

    /// How many operations `Op` declares. The table below states one row for
    /// each, so a new variant cannot compile into the table without its axes,
    /// and `every_variant_is_listed_in_every` ties the count back to the enum.
    const OPERATIONS: usize = 56;

    type Row = (
        Op<'static>,
        Outcome,
        Option<Direction>,
        Answer,
        Option<Whole>,
        bool,
    );

    /// Every operation with the axes that describe it, stated rather than
    /// sampled. One table: an operation names its own class instead of
    /// matching a second list by position. Columns after the operation:
    /// outcome, contact direction, silence rule, wholeness, lossy.
    #[expect(
        clippy::too_many_lines,
        reason = "a table, one row per operation; it grows with the enum"
    )]
    fn operations() -> [Row; OPERATIONS] {
        [
            (
                Op::ReachableTags,
                Verification,
                None,
                Sometimes,
                Some(Whole::Refs),
                false,
            ),
            (
                Op::AllTags,
                Verification,
                None,
                Sometimes,
                Some(Whole::Refs),
                false,
            ),
            (Op::VerifyRefs, Verification, None, Never, None, false),
            (Op::RefStore, Verification, None, Always, None, false),
            (Op::GitDir, Verification, None, Always, None, false),
            (Op::IsShallow, Verification, None, Always, None, false),
            (Op::RemoteTagConfig, Verification, None, Always, None, false),
            (
                Op::PartialCloneFilters,
                Verification,
                None,
                Always,
                None,
                false,
            ),
            (Op::Promisors, Verification, None, Always, None, false),
            (Op::RemoteNames, Verification, None, Sometimes, None, false),
            (
                Op::AdvertisedTags { remote: "origin" },
                Verification,
                Some(Direction::Fetch),
                Sometimes,
                None,
                false,
            ),
            (
                Op::ChangedPaths { from: "v1.0.0" },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::UncommittedPaths,
                Verification,
                None,
                Never,
                Some(Whole::Tree),
                false,
            ),
            (
                Op::FilesMentioning { dir: ".bumpy" },
                Verification,
                None,
                Always,
                None,
                false,
            ),
            (Op::TrackedFiles, Verification, None, Sometimes, None, false),
            (
                Op::UnmergedFiles { dir: ".bumpy" },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (Op::HooksDir, Verification, None, Always, None, false),
            (Op::GitCommonDir, Verification, None, Always, None, false),
            (
                Op::HooksDirOf {
                    git_dir: "/repo/.git",
                },
                Verification,
                None,
                Always,
                None,
                false,
            ),
            (
                Op::HooksPathOf {
                    git_dir: "/repo/.git",
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (Op::Head, Action, None, Always, None, false),
            (
                Op::RemoteUrl { remote: "origin" },
                Action,
                None,
                Always,
                None,
                false,
            ),
            (Op::RemoteUrls, Action, None, Sometimes, None, false),
            (
                Op::MergeBase { tip: "main" },
                Action,
                None,
                Always,
                None,
                false,
            ),
            (
                Op::Commits {
                    from: Some("v1.0.0"),
                },
                Action,
                None,
                Sometimes,
                None,
                true,
            ),
            (
                Op::CommitPaths {
                    hashes: &["cafebabe"],
                },
                Action,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::CommitPath { hash: "cafebabe" },
                Action,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::CommitPatch {
                    hash: "cafebabe",
                    reverse: true,
                },
                Action,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::RangeChanges { from: "v1.0.0" },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::RangeCount { from: "v1.0.0" },
                Verification,
                None,
                Always,
                None,
                false,
            ),
            (
                Op::LocalTagCommit { tag: "v1.0.0" },
                Action,
                None,
                Always,
                None,
                false,
            ),
            (Op::CurrentBranch, Action, None, Always, None, false),
            (Op::RemoteHead, Action, None, Always, None, false),
            (Op::WorktreeStatus, Action, None, Sometimes, None, false),
            (
                Op::CommitMessage { commit: "HEAD" },
                Action,
                None,
                Sometimes,
                None,
                true,
            ),
            (
                Op::RefExists {
                    reference: "refs/tags/v1.0.0",
                },
                Action,
                None,
                Always,
                None,
                false,
            ),
            (
                Op::ObjectType { object: "v1.0.0" },
                Action,
                None,
                Always,
                None,
                false,
            ),
            (
                Op::RevisionReason {
                    reference: "HEAD@{9}",
                },
                Action,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::PathEntry {
                    revision: "HEAD",
                    path: "vendor/sub",
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::Parents {
                    commit: fixture_commit(),
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (Op::EmptyTree, Verification, None, Always, None, false),
            (
                Op::ValidRefName {
                    reference: "v1.0.0",
                },
                Action,
                None,
                Never,
                None,
                false,
            ),
            (
                Op::TreePaths {
                    commit: fixture_commit(),
                    dir: ".github/workflows",
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::TreeEntries {
                    commit: fixture_commit(),
                    dir: ".github/workflows",
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::ManifestsNaming {
                    commit: fixture_commit(),
                    name: "prose",
                },
                Verification,
                None,
                Always,
                None,
                false,
            ),
            (
                Op::BlobText {
                    commit: fixture_commit(),
                    path: ".github/workflows/release.yml",
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::Blobs {
                    commit: fixture_commit(),
                    paths: &[".changeset/a.md"],
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::FollowedBlob {
                    queries: Box::leak(Box::new([(fixture_commit(), "CHANGELOG.md")])),
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::TreeFiles {
                    commit: fixture_commit(),
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::Objects {
                    objects: &["cafebabe"],
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::TreeEntry {
                    commit: fixture_commit(),
                    path: "CHANGELOG.md",
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::IndexEntry {
                    path: ".github/workflows/ci.yml",
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::FileAddedBy {
                    path: ".changeset/one.md",
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::FirstParentWriters {
                    paths: &["alpha/Cargo.toml"],
                },
                Verification,
                None,
                Sometimes,
                None,
                false,
            ),
            (
                Op::AnnotatedTag {
                    name: "v1.0.0",
                    commit: fixture_commit(),
                },
                Action,
                None,
                Never,
                None,
                false,
            ),
            (
                Op::PushTag {
                    remote: "origin",
                    tag: "v1.0.0",
                },
                Action,
                Some(Direction::Push),
                Never,
                None,
                false,
            ),
        ]
    }

    /// One of each variant, for the tests that ask something of every
    /// operation without caring about its axes.
    fn every() -> [Op<'static>; OPERATIONS] {
        operations().map(|(op, ..)| op)
    }

    #[test]
    fn every_operation_states_every_axis() {
        for (op, outcome, contacts, answer, whole, lossy) in operations() {
            let shape = op.shape();
            assert_eq!(shape.spec.outcome, outcome, "{op:?} outcome");
            assert_eq!(
                shape.contact.map(|contact| contact.direction),
                contacts,
                "{op:?} contacts"
            );
            assert_eq!(shape.spec.answer(), answer, "{op:?} answer");
            assert_eq!(shape.spec.whole(), whole, "{op:?} whole");
            assert_eq!(shape.spec.lossy(), lossy, "{op:?} lossy");
            let verify = matches!(op, Op::RefExists { .. });
            assert_eq!(shape.spec.verify(), verify, "{op:?} verify");
        }
    }

    /// A tree warning on a tag listing, or the reverse, says nothing.
    #[test]
    fn a_whole_listing_is_judged_by_what_it_lists() {
        let broken = "warning: ignoring broken ref refs/tags/v2.0.0";
        let unopened = "warning: could not open directory 'beta/': Permission denied";
        assert!(Whole::Refs.skipped(broken) && !Whole::Refs.skipped(unopened));
        assert!(Whole::Tree.skipped(unopened) && !Whole::Tree.skipped(broken));
    }

    /// A `--from` reaches these as a revision; one shaped like an option must
    /// not be read as one, so nothing that could be an option follows it.
    #[test]
    fn a_typed_revision_follows_end_of_options() {
        let from = "--output=OUT";
        for op in [
            Op::ChangedPaths { from },
            Op::MergeBase { tip: from },
            Op::Commits { from: Some(from) },
            Op::RangeChanges { from },
            Op::RangeCount { from },
        ] {
            let argv = op.shape().argv;
            let at = argv
                .iter()
                .position(|arg| arg.starts_with(from))
                .unwrap_or_else(|| panic!("{argv:?}"));
            assert_eq!(argv[at - 1], "--end-of-options", "{argv:?}");
            assert!(argv[at + 1..].iter().all(|arg| arg == "HEAD"), "{argv:?}");
        }
    }

    /// A failure has to say which remote or ref it was about; the subcommand
    /// alone cannot distinguish two configured remotes.
    #[test]
    fn a_failure_names_what_it_was_pointed_at() {
        assert_eq!(
            Op::AdvertisedTags { remote: "upstream" }
                .shape()
                .operand
                .as_deref(),
            Some("upstream")
        );
        assert_eq!(
            Op::ChangedPaths { from: "v1.0.0" }
                .shape()
                .operand
                .as_deref(),
            Some("v1.0.0...HEAD")
        );
        // `ls-tree` has two call sites, so the subcommand alone cannot say
        // which read failed; the directory is what tells them apart.
        for dir in [".changeset", ".github/workflows"] {
            let shape = Op::TreePaths {
                commit: fixture_commit(),
                dir,
            }
            .shape();
            assert_eq!(
                shape.operand,
                Some(format!("{}:{dir}", fixture_commit().as_str())),
                "{dir}"
            );
        }
        assert_eq!(Op::ReachableTags.shape().operand, None);
    }
}
