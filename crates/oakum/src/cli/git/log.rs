//! The listings oakum parses out of `git log` and `git remote`, each format
//! beside its parser. [`super::Op`] builds its argv from these formats, so a
//! format and the code that reads it change together.
//!
//! A listing ends in a fragment its last separator leaves; anything else out
//! of place is a listing cut short, and `unverified`.

#[cfg(test)]
use std::fmt::Write as _;

use super::super::CliError;

/// One commit per record: hash, parents, subject and body, each closed by a
/// NUL.
pub(super) const COMMITS_FORMAT: &str = "--format=%H%x00%P%x00%s%x00%b%x00";

/// A `\x01`-led header (hash, then parents) before each commit's
/// `--name-status -z` pairs.
pub(super) const RANGE_CHANGES_FORMAT: &str = "--format=%x01%H %P";

/// The commit that added a file: hash, author name, author email, subject.
pub(super) const FILE_ADDED_FORMAT: &str = "--format=%H%x00%an%x00%ae%x00%s";

macro_rules! skip_checks_atom {
    () => {
        "%(trailers:key=skip-checks,valueonly,unfold)"
    };
}

/// A git too old to parse it echoes this verbatim at exit 0 (measured on 2.55
/// with an unknown option), which `commit_text` refuses.
pub(super) const SKIP_CHECKS_ATOM: &str = skip_checks_atom!();

pub(super) const COMMIT_MESSAGE_FORMAT: &str = concat!("--format=%B%x00", skip_checks_atom!());

fn is_hash(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct LogCommit {
    pub(in crate::cli) hash: String,
    /// More than one parent: a merge, which carries no paths of its own.
    pub(in crate::cli) merge: bool,
    pub(in crate::cli) subject: String,
    pub(in crate::cli) body: String,
}

impl LogCommit {
    pub(in crate::cli) fn message(&self) -> String {
        if self.body.is_empty() {
            self.subject.clone()
        } else {
            format!("{}\n\n{}", self.subject, self.body)
        }
    }
}

/// Parses [`COMMITS_FORMAT`] output.
pub(super) fn parse_commits(raw: &str) -> Result<Vec<LogCommit>, CliError> {
    let fields: Vec<&str> = raw.split('\0').collect();
    let (records, rest) = fields.as_chunks::<4>();
    if rest.iter().any(|fragment| !fragment.trim().is_empty()) {
        return Err(cut_short("log"));
    }
    records
        .iter()
        .map(|record| {
            let hash = record[0].trim();
            if !is_hash(hash) {
                return Err(cut_short("log"));
            }
            Ok(LogCommit {
                hash: hash.to_owned(),
                merge: record[1].split_whitespace().count() > 1,
                subject: record[2].trim().to_owned(),
                body: record[3].trim().to_owned(),
            })
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::cli) struct RangeCommit {
    pub(in crate::cli) hash: String,
    pub(in crate::cli) merge: bool,
    /// `(status letters, path)` pairs.
    pub(in crate::cli) changes: Vec<(String, String)>,
}

/// Parses [`RANGE_CHANGES_FORMAT`] output field by field: a path is read only
/// as the second half of a pair, so a path holding `\x01` cannot pose as a
/// header.
pub(super) fn parse_range_changes(raw: &str) -> Result<Vec<RangeCommit>, CliError> {
    let mut fields = raw.split('\0');
    let mut commits: Vec<RangeCommit> = Vec::new();
    while let Some(field) = fields.next() {
        let field = field.strip_prefix('\n').unwrap_or(field);
        if field.is_empty() {
            continue;
        }
        if let Some(header) = field.strip_prefix('\u{1}') {
            // A root commit has no parents, so its header ends in a space.
            let ids: Vec<&str> = header.split_ascii_whitespace().collect();
            if ids.is_empty() || !ids.iter().all(|id| is_hash(id)) {
                return Err(cut_short("log --name-status"));
            }
            commits.push(RangeCommit {
                hash: ids[0].to_owned(),
                merge: ids.len() > 2,
                changes: Vec::new(),
            });
            continue;
        }
        let status_letters = field.bytes().all(|b| b.is_ascii_uppercase());
        let path = fields.next().filter(|path| !path.is_empty());
        let (Some(commit), Some(path), true) = (commits.last_mut(), path, status_letters) else {
            return Err(cut_short("log --name-status"));
        };
        commit.changes.push((field.to_owned(), path.to_owned()));
    }
    Ok(commits)
}

pub(super) fn cut_short(listing: &str) -> CliError {
    let lost = if listing == "log" {
        "the commits it lists cannot be read"
    } else {
        "version commits could not be told from the rest"
    };
    CliError::unverified(format!(
        "unverified: `git {listing}` ended mid-record, so {lost}"
    ))
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::cli) struct FileAdded {
    pub(in crate::cli) commit: String,
    pub(in crate::cli) author: String,
    pub(in crate::cli) email: String,
    pub(in crate::cli) subject: String,
}

/// Parses [`FILE_ADDED_FORMAT`] output for `path`.
pub(super) fn parse_file_added(line: &str, path: &str) -> Result<FileAdded, CliError> {
    let mut fields = line.splitn(4, '\0');
    let (Some(commit), Some(author), Some(email), Some(subject)) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(CliError::unverified(format!(
            "unverified: git log for `{path}` did not print four fields"
        )));
    };
    Ok(FileAdded {
        commit: commit.to_owned(),
        author: author.to_owned(),
        email: email.to_owned(),
        subject: subject.to_owned(),
    })
}

/// `git remote` output: one name per line, kept byte for byte, since git
/// accepts a name ending in a non-breaking space (measured).
pub(super) fn parse_remote_names(raw: &str) -> Vec<String> {
    raw.lines()
        .filter(|name| !name.is_empty())
        .map(String::from)
        .collect()
}

/// A 40-digit hash spelling `label`, for fixtures that name commits.
#[cfg(test)]
pub(in crate::cli) fn hash_of(label: &str) -> String {
    let mut hex = String::new();
    for byte in label.bytes() {
        let _ = write!(hex, "{byte:02x}");
    }
    format!("{hex:0>40}")
}

#[cfg(test)]
fn parents(merge: bool) -> String {
    let one = hash_of("parent");
    if merge {
        format!("{one} {}", hash_of("other"))
    } else {
        one
    }
}

/// The text [`parse_commits`] reads, as git writes it.
#[cfg(test)]
pub(in crate::cli) fn encode_commits(commits: &[LogCommit]) -> String {
    let mut out = String::new();
    for commit in commits {
        let _ = writeln!(
            out,
            "{}\0{}\0{}\0{}\0",
            commit.hash,
            parents(commit.merge),
            commit.subject,
            commit.body
        );
    }
    out
}

/// The text [`parse_range_changes`] reads, as git writes it.
#[cfg(test)]
pub(in crate::cli) fn encode_range_changes(commits: &[RangeCommit]) -> String {
    let mut out = String::new();
    for commit in commits {
        let _ = write!(out, "\u{1}{} {}\0", commit.hash, parents(commit.merge));
        if !commit.changes.is_empty() {
            out.push('\n');
        }
        for (status, path) in &commit.changes {
            let _ = write!(out, "{status}\0{path}\0");
        }
    }
    out
}

/// The line [`parse_file_added`] reads, as git writes it.
#[cfg(test)]
pub(in crate::cli) fn encode_file_added(added: &FileAdded) -> String {
    format!(
        "{}\0{}\0{}\0{}",
        added.commit, added.author, added.email, added.subject
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(label: &str, subject: &str, body: &str, merge: bool) -> LogCommit {
        LogCommit {
            hash: hash_of(label),
            merge,
            subject: subject.to_owned(),
            body: body.to_owned(),
        }
    }

    #[test]
    fn commits_read_back_what_git_writes() {
        let commits = vec![
            commit("a", "fix: one", "", false),
            commit("b", "Merge branch x", "body\n\nmore", true),
        ];
        assert_eq!(
            parse_commits(&encode_commits(&commits)).expect("parse"),
            commits
        );
        assert_eq!(parse_commits("").expect("empty"), []);
    }

    #[test]
    fn a_commit_listing_out_of_shape_is_cut_short() {
        let whole = encode_commits(&[commit("a", "fix: one", "", false)]);
        for broken in [
            format!("{whole}{}\0p1\0", hash_of("b")),
            format!("{whole}\0p1\0subject\0\0\n"),
            whole.replace(&hash_of("a"), "Good signature\nabc"),
            whole.replace(&hash_of("a"), &hash_of("a")[1..]),
            whole.replace(&hash_of("a"), &format!("{}0", hash_of("a"))),
        ] {
            let err = parse_commits(&broken).expect_err(&broken);
            assert!(err.is_unverified(), "{err:?}");
        }
    }

    #[test]
    fn range_changes_read_back_what_git_writes() {
        let change = |status: &str, path: &str| (status.to_owned(), path.to_owned());
        let commits = vec![
            RangeCommit {
                hash: hash_of("c"),
                merge: false,
                changes: vec![change("M", "a/x\u{1}y"), change("A", "b")],
            },
            RangeCommit {
                hash: hash_of("m"),
                merge: true,
                changes: vec![change("D", "c")],
            },
            RangeCommit {
                hash: hash_of("e"),
                merge: false,
                changes: Vec::new(),
            },
        ];
        assert_eq!(
            parse_range_changes(&encode_range_changes(&commits)).expect("parse"),
            commits
        );
    }

    #[test]
    fn a_range_listing_out_of_shape_is_cut_short() {
        for broken in [
            format!("\u{1}{} \0M\0", hash_of("c")),
            String::from("M\0a\0"),
            String::from("\u{1}nothex \0"),
            format!("\u{1}{} \0", &hash_of("c")[1..]),
            format!("\u{1}{}0 \0", hash_of("c")),
        ] {
            let err = parse_range_changes(&broken).expect_err(&broken);
            assert!(err.is_unverified(), "{err:?}");
        }
    }

    #[test]
    fn remote_names_skip_blank_lines() {
        assert_eq!(
            parse_remote_names("origin\n\nextra\u{a0}\n"),
            ["origin", "extra\u{a0}"]
        );
        assert_eq!(parse_remote_names(""), Vec::<String>::new());
    }

    #[test]
    fn a_file_added_line_needs_four_fields() {
        let added = FileAdded {
            commit: hash_of("f"),
            author: String::from("Ada"),
            email: String::from("ada@example.invalid"),
            subject: String::from("fix: x (#2)"),
        };
        assert_eq!(
            parse_file_added(&encode_file_added(&added), "f").expect("parse"),
            added
        );
        assert!(parse_file_added("sha\0Ada\0", "f")
            .expect_err("three fields")
            .is_unverified());
    }

    /// The encoders are only as good as their likeness to git: each format,
    /// run by real git, parses to what its encoder round-trips.
    #[test]
    fn real_git_listings_parse_as_their_encoders_write() {
        use super::super::base_tree_reads::git;
        use super::super::Git;

        let root = crate::test_fixture::Fixture::new("git-log", "real-listings");
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("a"), "1").expect("a");
        git(&repo, &["add", "a"]);
        git(&repo, &["commit", "-qm", "feat: first"]);
        std::fs::write(repo.join("a"), "2").expect("a");
        git(
            &repo,
            &["commit", "-qam", "fix: second", "-m", "why\n\nmore"],
        );
        let first = git(&repo, &["rev-parse", "HEAD^"]);
        let second = git(&repo, &["rev-parse", "HEAD"]);

        let read = Git::at(&repo);
        let commits = read.commits(None).expect("commits");
        assert_eq!(
            commits
                .iter()
                .map(|c| (c.hash.as_str(), c.subject.as_str(), c.body.as_str()))
                .collect::<Vec<_>>(),
            [
                (first.as_str(), "feat: first", ""),
                (second.as_str(), "fix: second", "why\n\nmore"),
            ]
        );
        assert_eq!(
            parse_commits(&encode_commits(&commits)).expect("encoded"),
            commits
        );

        let ranged = read.range_changes(&first).expect("range changes");
        assert_eq!(
            ranged,
            [RangeCommit {
                hash: second.clone(),
                merge: false,
                changes: vec![(String::from("M"), String::from("a"))],
            }]
        );
        assert_eq!(
            parse_range_changes(&encode_range_changes(&ranged)).expect("encoded"),
            ranged
        );

        let added = read.file_added_by("a").expect("added").expect("a commit");
        assert_eq!(
            added,
            FileAdded {
                commit: first.clone(),
                author: String::from("t"),
                email: String::from("t@t"),
                subject: String::from("feat: first"),
            }
        );
        assert_eq!(
            parse_file_added(&encode_file_added(&added), "a").expect("encoded"),
            added
        );
    }

    /// A folded trailer, and a merge, as real git writes them.
    #[test]
    fn real_git_trailers_and_merges_read_as_written() {
        use super::super::base_tree_reads::git;
        use super::super::Git;

        let root = crate::test_fixture::Fixture::new("git-log", "real-merges");
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q"]);
        git(
            &repo,
            &["commit", "-q", "--allow-empty", "-m", "feat: base"],
        );
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(
            &repo,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "chore: trailer",
                "-m",
                "skip-checks: a\n b",
            ],
        );
        let trailer = git(&repo, &["rev-parse", "HEAD"]);
        let main = git(&repo, &["branch", "--show-current"]);
        git(&repo, &["switch", "-qc", "side"]);
        std::fs::write(repo.join("b"), "1").expect("b");
        git(&repo, &["add", "b"]);
        git(&repo, &["commit", "-qm", "feat: side"]);
        git(&repo, &["switch", "-q", &main]);
        git(
            &repo,
            &["merge", "-q", "--no-ff", "-m", "Merge side", "side"],
        );
        let merge = git(&repo, &["rev-parse", "HEAD"]);

        let read = Git::at(&repo);
        assert_eq!(
            read.commit_text(&trailer).expect("text").skip_checks.trim(),
            "a b"
        );
        let merges: Vec<(String, bool)> = read
            .commits(Some(&base))
            .expect("commits")
            .into_iter()
            .map(|commit| (commit.hash, commit.merge))
            .collect();
        assert!(merges.contains(&(merge.clone(), true)), "{merges:?}");
        let ranged = read.range_changes(&trailer).expect("range changes");
        let merge_commit = ranged
            .iter()
            .find(|commit| commit.hash == merge)
            .expect("the merge");
        assert!(merge_commit.merge, "{ranged:?}");
        assert_eq!(
            merge_commit.changes,
            [(String::from("A"), String::from("b"))],
            "first-parent changes"
        );
    }
}
