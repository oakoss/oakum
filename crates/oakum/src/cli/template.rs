//! Load a [`oakum::template::TemplateSource`] through the repository Dir.
//!
//! File paths go through [`super::fs::resolve_capability_path`] and nowhere
//! else, so a `{ file = ... }` value cannot escape the checkout (ADR-0006).

use std::io::{self, Read};
use std::path::Path;

use cap_std::fs::Dir;
use oakum::template::TemplateSource;

use super::fs::{open_read_only, refuse_dangling, resolve_capability_path};
use super::CliError;

pub(super) fn load_template_body(
    dir: &Dir,
    repo_path: &Path,
    source: &TemplateSource,
) -> Result<String, CliError> {
    match source {
        TemplateSource::Inline(body) => Ok(body.clone()),
        TemplateSource::File(relative) => load_contained_file(dir, repo_path, relative, "template"),
    }
}

/// `noun` is the user-facing name in errors (`template`, `--notes-file`).
pub(super) fn load_contained_file(
    dir: &Dir,
    repo_path: &Path,
    relative: &str,
    noun: &str,
) -> Result<String, CliError> {
    let failed = |unverified: bool, detail: String| unread(dir, relative, noun, unverified, detail);
    let io_failed = |err: &io::Error, verb: &str| {
        let missing = matches!(
            err.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        );
        failed(
            !missing,
            format!("failed to {verb} {noun} `{relative}`: {err}"),
        )
    };
    let resolved = resolve_capability_path(dir, repo_path, Path::new(relative)).map_err(|err| {
        failed(
            err.is_unverified(),
            format!("failed to resolve {noun} `{relative}`: {err}"),
        )
    })?;
    let mut file = open_read_only(dir, &resolved).map_err(|err| io_failed(&err, "open"))?;
    let metadata = file.metadata().map_err(|err| io_failed(&err, "inspect"))?;
    if !metadata.is_file() {
        return Err(CliError::new(format!(
            "{noun} `{relative}` is not a regular file"
        )));
    }
    let mut body = String::new();
    file.read_to_string(&mut body)
        .map_err(|err| io_failed(&err, "read"))?;
    Ok(body)
}

/// A missing file is the caller's to fix (exit 1, a link to nothing named);
/// one oakum could not reach or read is unverified.
fn unread(dir: &Dir, relative: &str, noun: &str, unverified: bool, detail: String) -> CliError {
    if unverified {
        return CliError::unverified(detail);
    }
    refuse_dangling(dir, Path::new(relative), &format!("reads the {noun}"))
        .err()
        .unwrap_or_else(|| CliError::new(detail))
}

#[cfg(test)]
mod tests {
    use super::{load_contained_file, load_template_body};

    use crate::test_fixture::Fixture;
    use cap_std::ambient_authority;
    use cap_std::fs::Dir;
    use oakum::template::TemplateSource;
    use std::fs;

    #[test]
    fn parent_escape_is_refused() {
        let root = Fixture::new("tpl", "escape");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err = load_template_body(
            &dir,
            &root,
            &TemplateSource::File(String::from("../secret.md")),
        )
        .expect_err("escape");
        assert!(err.to_string().contains("outside the repository"), "{err}");
        assert!(!err.to_string().contains("No such file"), "{err}");
        assert!(!err.is_unverified(), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_repo_is_refused() {
        let root = Fixture::new("tpl", "link-out");
        std::os::unix::fs::symlink("../outside.md", root.join("notes.md")).expect("link");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err =
            load_contained_file(&dir, &root, "notes.md", "--notes-file").expect_err("outside");
        assert!(
            err.to_string().contains(
                "`notes.md` is a symlink to `../outside.md`, which leaves the repository"
            ),
            "{err}"
        );
        assert!(!err.is_unverified(), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_loop_is_refused() {
        let root = Fixture::new("tpl", "loop");
        std::os::unix::fs::symlink("b.md", root.join("a.md")).expect("a");
        std::os::unix::fs::symlink("a.md", root.join("b.md")).expect("b");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err = load_contained_file(&dir, &root, "a.md", "--notes-file").expect_err("loop");
        assert!(err.to_string().contains("is a symlink loop"), "{err}");
        assert!(!err.is_unverified(), "{err}");
    }

    /// The written text stays inside; only the link to an ancestor carries the
    /// walk above the root.
    #[cfg(unix)]
    #[test]
    fn a_dot_dot_after_a_link_to_an_ancestor_is_refused() {
        let root = Fixture::new("tpl", "ancestor-link");
        fs::create_dir_all(root.join("a/b")).expect("a/b");
        std::os::unix::fs::symlink("../..", root.join("a/b/up")).expect("link");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err = load_contained_file(&dir, &root, "a/b/up/../x.md", "--notes-file")
            .expect_err("outside");
        assert!(
            err.to_string().contains(
                "`a/b/up/../x.md` leaves the repository through `a/b/up`, a symlink to `../..`"
            ),
            "{err}"
        );
        assert!(!err.is_unverified(), "{err}");
    }

    /// The `..` that climbs out came from `bad`'s target, so `bad` is named,
    /// not the working `deep` the walk expanded after it.
    #[cfg(unix)]
    #[test]
    fn the_link_whose_target_climbs_out_is_named() {
        let root = Fixture::new("tpl", "nested-escape");
        fs::create_dir_all(root.join("a/b")).expect("a/b");
        std::os::unix::fs::symlink("a/b", root.join("deep")).expect("deep");
        std::os::unix::fs::symlink("deep/../../../outside.md", root.join("bad")).expect("bad");
        std::os::unix::fs::symlink("bad", root.join("notes.md")).expect("notes");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err = load_contained_file(&dir, &root, "notes.md", "--notes-file").expect_err("out");
        assert!(
            err.to_string().contains(
                "`bad` is a symlink to `deep/../../../outside.md`, which leaves the repository"
            ),
            "{err}"
        );
        assert!(!err.is_unverified(), "{err}");
    }

    /// A written `..` that climbs out names the link that lowered the walk,
    /// not a working link expanded after it.
    #[cfg(unix)]
    #[test]
    fn the_link_that_lowered_the_walk_is_named() {
        let root = Fixture::new("tpl", "lowered-by");
        fs::create_dir_all(root.join("a/b")).expect("a/b");
        fs::create_dir(root.join("real")).expect("real");
        std::os::unix::fs::symlink("../..", root.join("a/b/up")).expect("up");
        std::os::unix::fs::symlink("real", root.join("alias")).expect("alias");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err = load_contained_file(&dir, &root, "a/b/up/alias/../../x.md", "--notes-file")
            .expect_err("out");
        assert!(err.to_string().contains("through `a/b/up`"), "{err}");
    }

    /// A loop is named by a link inside it, not by the link that led there.
    #[cfg(unix)]
    #[test]
    fn a_loop_is_named_by_a_link_inside_it() {
        let root = Fixture::new("tpl", "loop-entry");
        std::os::unix::fs::symlink("b", root.join("a")).expect("a");
        std::os::unix::fs::symlink("a", root.join("b")).expect("b");
        std::os::unix::fs::symlink("a", root.join("notes.md")).expect("entry");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err = load_contained_file(&dir, &root, "notes.md", "--notes-file").expect_err("loop");
        let said = err.to_string();
        assert!(
            said.contains("`a` is a symlink loop") || said.contains("`b` is a symlink loop"),
            "{said}"
        );
        assert!(!said.contains("`notes.md` is a symlink loop"), "{said}");
    }

    #[test]
    fn a_written_absolute_path_is_refused() {
        let root = Fixture::new("tpl", "absolute-written");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let absolute = root.join("x.md");
        let err = load_contained_file(
            &dir,
            &root,
            absolute.to_str().expect("utf-8"),
            "--notes-file",
        )
        .expect_err("absolute");
        assert!(err.to_string().contains("outside the repository"), "{err}");
        assert!(!err.is_unverified(), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_written_escape_after_a_link_is_refused() {
        let root = Fixture::new("tpl", "written-escape");
        fs::create_dir(root.join("dir")).expect("dir");
        std::os::unix::fs::symlink("dir", root.join("link")).expect("link");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err = load_contained_file(&dir, &root, "link/../../secret.md", "--notes-file")
            .expect_err("escape");
        assert!(err.to_string().contains("outside the repository"), "{err}");
        assert!(!err.is_unverified(), "{err}");
    }

    #[test]
    fn missing_file_is_not_an_escape() {
        let root = Fixture::new("tpl", "missing");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err = load_template_body(
            &dir,
            &root,
            &TemplateSource::File(String::from("missing.md")),
        )
        .expect_err("missing");
        assert!(
            err.to_string().contains("failed to resolve template"),
            "{err}"
        );
        assert!(!err.to_string().contains("outside the repository"), "{err}");
    }

    #[test]
    fn contained_file_keeps_template_in_the_path() {
        let root = Fixture::new("tpl", "path");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err = load_contained_file(&dir, &root, "my template notes.md", "--notes-file")
            .expect_err("missing");
        assert!(err.to_string().contains("my template notes.md"), "{err}");
        assert!(
            !err.to_string().contains("my --notes-file notes.md"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_notes_file_stepping_back_out_of_a_file_is_refused() {
        let root = Fixture::new("tpl", "back-through-file");
        fs::write(root.join("README.md"), "readme\n").expect("readme");
        fs::write(root.join("notes.md"), "decoy\n").expect("notes");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err = load_contained_file(&dir, &root, "README.md/../notes.md", "--notes-file")
            .expect_err("refused");
        assert!(
            err.to_string()
                .contains("failed to resolve --notes-file `README.md/../notes.md`"),
            "{err}"
        );
        assert!(!err.to_string().contains("decoy"), "{err}");
    }

    #[test]
    fn a_missing_notes_file_is_refused_not_unverified() {
        let root = Fixture::new("tpl", "missing");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err =
            load_contained_file(&dir, &root, "absent.md", "--notes-file").expect_err("missing");
        assert!(!err.is_unverified(), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_notes_file_oakum_cannot_read_is_unverified() {
        use std::os::unix::fs::PermissionsExt;

        let root = Fixture::new("tpl", "unreadable");
        fs::create_dir(root.join("locked")).expect("locked");
        fs::write(root.join("locked/notes.md"), "x\n").expect("notes");
        fs::write(root.join("closed.md"), "x\n").expect("closed");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let lock = |path: &str, mode| {
            fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode)).expect("chmod");
        };
        lock("locked", 0o000);
        lock("closed.md", 0o000);
        let errs = ["locked/notes.md", "closed.md"]
            .map(|relative| load_contained_file(&dir, &root, relative, "--notes-file"));
        lock("locked", 0o755);
        lock("closed.md", 0o644);
        for err in errs {
            let err = err.expect_err("unreadable");
            assert!(err.is_unverified(), "{err}");
        }
    }

    /// Text that leaves is refused even when a directory on the way out
    /// cannot be searched; the same lock on a path that stays inside is not.
    #[cfg(unix)]
    #[test]
    fn a_written_escape_past_a_locked_directory_is_refused() {
        use std::os::unix::fs::PermissionsExt;

        let root = Fixture::new("tpl", "locked-escape");
        fs::create_dir(root.join("locked")).expect("locked");
        fs::write(root.join("x.md"), "x\n").expect("x");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let locked = root.join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");
        let errs = [
            "locked/../../x.md",
            "locked/sub/../../../x.md",
            "locked/../x.md",
        ]
        .map(|relative| load_contained_file(&dir, &root, relative, "--notes-file"));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("restore");
        let [leaves, leaves_past_a_name, inside] = errs;
        for leaves in [leaves, leaves_past_a_name] {
            let leaves = leaves.expect_err("leaves");
            assert!(
                leaves
                    .to_string()
                    .contains("resolves outside the repository"),
                "{leaves}"
            );
            assert!(!leaves.is_unverified(), "{leaves}");
        }
        assert!(inside.expect_err("locked").is_unverified());
    }

    /// A trailing `/.` names a directory, as a trailing `/` does.
    #[cfg(unix)]
    #[test]
    fn a_trailing_dot_requires_a_directory() {
        use super::resolve_capability_path;
        use std::path::Path;

        let root = Fixture::new("tpl", "trailing-dot");
        fs::write(root.join("README.md"), "readme\n").expect("readme");
        fs::create_dir(root.join("docs")).expect("docs");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let resolved = |path: &str| resolve_capability_path(&dir, &root, Path::new(path));
        let err = resolved("README.md/.").expect_err("a file is no directory");
        assert!(!err.is_unverified(), "{err}");
        assert_eq!(resolved("docs/.").expect("a directory"), Path::new("docs"));
    }

    #[cfg(unix)]
    #[test]
    fn a_notes_file_link_to_nothing_is_named() {
        let root = Fixture::new("tpl", "dangling");
        std::os::unix::fs::symlink("gone.md", root.join("notes.md")).expect("link");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let err =
            load_contained_file(&dir, &root, "notes.md", "--notes-file").expect_err("dangling");
        assert!(!err.is_unverified(), "{err}");
        assert!(
            err.to_string()
                .contains("`notes.md` is a symlink to `gone.md`, which does not exist"),
            "{err}"
        );
    }

    #[test]
    fn file_inside_the_repo_is_read() {
        let root = Fixture::new("tpl", "read");
        fs::write(root.join("notes.md"), "hello {{ n }}\n").expect("notes");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let body = load_template_body(&dir, &root, &TemplateSource::File(String::from("notes.md")))
            .expect("read");
        assert_eq!(body, "hello {{ n }}\n");
    }

    #[test]
    fn inline_body_is_returned() {
        let root = Fixture::new("tpl", "inline");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("dir");
        let body = load_template_body(
            &dir,
            &root,
            &TemplateSource::Inline(String::from("hello {{ n }}")),
        )
        .expect("inline");
        assert_eq!(body, "hello {{ n }}");
    }
}
