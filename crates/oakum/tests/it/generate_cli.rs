//! `oakum generate` binary: commit scan, intent gate, and bump-file write.

use crate::support;

use std::fs;
use std::process::Command;

use support::fixture::{
    cargo_package, git, git_env, git_repo, git_stdout, head_sha, oakum, tm_workspace, Fixture,
    TM_LOCK,
};
use support::repo_files::{pin_oakum, write_install_pin};

fn temp_git_repo(label: &str) -> Fixture {
    let root = git_repo("generate", label);
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/_config.toml"), "").expect("config");
    pin_oakum(&root);
    root
}

#[test]
fn generate_writes_from_conventional_scope() {
    let root = temp_git_repo("cc");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("src/lib.rs"), "// change\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat(demo): add thing"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--name", "from-commits"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = fs::read_to_string(root.join(".changeset/from-commits.md")).expect("read");
    assert!(
        body.contains("demo: minor"),
        "body should declare minor for demo, got:\n{body}"
    );
    assert!(
        body.contains("demo: add thing"),
        "body should include the commit summary, got:\n{body}"
    );
}

/// Under `log.showSignature`, git writes each signed commit's verdict to
/// stdout ahead of its hash; the listing still reads as commits.
#[cfg(unix)]
#[test]
fn signed_commits_read_under_log_show_signature() {
    let root = temp_git_repo("show-signature");
    let key = root.join("..").join("signing-key");
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "fixture", "-f"])
        .arg(&key)
        .output()
        .expect("ssh-keygen");
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let public = fs::read_to_string(key.with_extension("pub")).expect("public key");
    let email = git_stdout(&root, &["config", "user.email"]);
    let allowed = root.join("..").join("allowed-signers");
    fs::write(&allowed, format!("{email} {public}")).expect("allowed signers");
    for (name, value) in [
        ("gpg.format", "ssh".to_owned()),
        ("user.signingKey", key.display().to_string()),
        ("gpg.ssh.allowedSignersFile", allowed.display().to_string()),
        ("commit.gpgSign", "true".to_owned()),
    ] {
        git(&root, &["config", name, &value]);
    }
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// change\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat: add thing"]);
    let shown = git_stdout(
        &root,
        &["-c", "log.showSignature=true", "log", "-1", "--format=%H"],
    );
    assert!(shown.contains("signature"), "fixture must sign: {shown}");

    // The config as a user sets it, and as a parent `git -c` passes it down.
    let settings: [&[(&str, &str)]; 2] = [
        &[
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "log.showSignature"),
            ("GIT_CONFIG_VALUE_0", "true"),
        ],
        &[("GIT_CONFIG_PARAMETERS", "'log.showsignature'='true'")],
    ];
    for setting in settings {
        let run = |args: &[&str]| {
            let output = oakum(&root)
                .args(args)
                .envs(setting.iter().copied())
                .output()
                .expect("run");
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            assert!(
                output.status.success(),
                "{setting:?} {args:?}\n{stdout}{stderr}"
            );
            assert!(
                !stderr.contains("signature"),
                "{setting:?} {args:?}\n{stderr}"
            );
            stdout
        };
        let note = run(&["generate", "--from", &base, "--dry-run"]);
        assert!(note.contains("demo: add thing"), "{setting:?}\n{note}");
        run(&["check", "--from", &base]);
    }
}

/// `--reverse` lists the range oldest-first and the note keeps that order —
/// a changelog reads history forward (measured mutant: dropping the flag
/// flips the note).
#[test]
fn the_note_reads_oldest_first() {
    let root = temp_git_repo("note-order");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("src/lib.rs"), "// one\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat(demo): first thing"]);
    fs::write(root.join("src/lib.rs"), "// two\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(demo): second thing"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--name", "ordered"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = fs::read_to_string(root.join(".changeset/ordered.md")).expect("read");
    let first = body.find("demo: first thing").expect("first summary");
    let second = body.find("demo: second thing").expect("second summary");
    assert!(
        first < second,
        "the note must read oldest-first, got:\n{body}"
    );
}

/// `--from <base>..HEAD` is the branch's own commits: a base that advanced
/// after the branch point must not leak its commits into the note, which the
/// symmetric three-dot range would (measured mutant).
#[test]
fn commits_on_the_advanced_base_stay_out_of_the_note() {
    let root = temp_git_repo("range-two-dot");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);

    git(&root, &["switch", "-c", "feature"]);
    fs::write(root.join("src/lib.rs"), "// branch\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat(demo): branch thing"]);

    git(&root, &["switch", "main"]);
    fs::write(root.join("src/base.rs"), "// base\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat(demo): main-only thing"]);
    git(&root, &["switch", "feature"]);

    let output = oakum(&root)
        .args(["generate", "--from", "main", "--name", "ranged"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = fs::read_to_string(root.join(".changeset/ranged.md")).expect("read");
    assert!(body.contains("demo: branch thing"), "{body}");
    assert!(
        !body.contains("main-only thing"),
        "the advanced base's commit must stay out: {body}"
    );
}

/// A root commit's root files compare against a base holding none, not one
/// git cannot name.
#[test]
fn a_root_commit_adding_the_cargo_files_reads_them_as_new() {
    let root = temp_git_repo("root-commit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    git(&root, &["checkout", "-q", "--orphan", "feat"]);
    cargo_package(&root, "demo", "0.1.0");
    fs::write(
        root.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .expect("Cargo.lock");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat: demo"]);

    let output = oakum(&root)
        .args(["generate", "--from", "main", "--dry-run"])
        .output()
        .expect("run");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("demo: minor"), "{stdout}");
}

/// No default base is a look a fetch could let run, so it reads as `check`
/// reads it: unverified.
#[test]
fn no_default_base_is_unverified() {
    let root = temp_git_repo("no-default-base");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    git(&root, &["branch", "-m", "trunk"]);

    let output = oakum(&root)
        .args(["generate", "--dry-run"])
        .output()
        .expect("run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("unverified: could not find a default base ref; pass `--from <ref>`"),
        "{stderr}"
    );
}

/// A `--from` git has not got, or that is an option or a range, is refused as
/// no base ref rather than pasted into a range git then rejects.
#[test]
fn a_from_that_names_no_commit_is_no_base_ref() {
    let root = temp_git_repo("from-no-ref");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    git(&root, &["commit", "--allow-empty", "-m", "fix(demo): bug"]);

    for (from, detail) in [
        ("no-such-ref", String::from("git has no `no-such-ref`")),
        (
            "--all",
            String::from("`--all` is a range or an option, not one ref"),
        ),
        (
            "HEAD~1..HEAD",
            String::from("`HEAD~1..HEAD` is a range or an option, not one ref"),
        ),
    ] {
        let output = oakum(&root)
            .args(["generate", &format!("--from={from}"), "--dry-run"])
            .output()
            .expect("run");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{from}: {stderr}");
        assert!(
            stderr.contains(&format!("no base ref to diff from ({detail})")),
            "{from}: {stderr}"
        );
        assert!(!stderr.contains("git log"), "{from}: {stderr}");
    }
}

#[test]
fn dry_run_writes_nothing() {
    let root = temp_git_repo("dry");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("src/lib.rs"), "// x\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(demo): bug"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--dry-run"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let written: Vec<_> = root
        .join(".changeset")
        .read_dir()
        .expect("changeset")
        .map(|entry| entry.expect("entry").file_name())
        .filter(|name| name != "_config.toml")
        .collect();
    assert!(
        written.is_empty(),
        "dry-run must write nothing: {written:?}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("demo: patch"), "dry-run stdout:\n{stdout}");
    assert!(stdout.contains("---\n\n"), "dry-run stdout:\n{stdout}");
    assert!(stdout.ends_with('\n'), "dry-run stdout:\n{stdout}");
}

/// The body is `--dry-run`'s only product. With nobody to receive it the run
/// wrote nothing and delivered nothing, so it must not read as ok.
#[test]
fn a_dry_run_body_nobody_can_receive_is_not_success() {
    let root = temp_git_repo("dead-stdout");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// x\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(demo): bug"]);
    let writer = support::dead_stdout();
    let output = oakum(&root)
        .args(["generate", "--from", &base, "--dry-run"])
        .stdout(writer)
        .output()
        .expect("run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("bump file composed, but it could not be delivered to stdout"),
        "{stderr}"
    );
    let written: Vec<_> = root
        .join(".changeset")
        .read_dir()
        .expect("changeset")
        .map(|entry| entry.expect("entry").file_name())
        .filter(|name| name != "_config.toml")
        .collect();
    assert!(
        written.is_empty(),
        "a refused dry run still writes nothing: {written:?}"
    );
}

/// The preview and the file come from the same `bump_file_body` path, so the
/// dry-run output is the write, byte for byte.
#[test]
fn dry_run_stdout_matches_the_written_file() {
    let root = temp_git_repo("dry-matches-write");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("src/lib.rs"), "// x\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(demo): bug"]);
    fs::write(root.join("src/lib.rs"), "// y\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat(demo): add thing"]);

    let preview = oakum(&root)
        .args(["generate", "--from", &base, "--dry-run"])
        .output()
        .expect("run");
    assert!(
        preview.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&preview.stderr)
    );

    let written = oakum(&root)
        .args(["generate", "--from", &base, "--name", "previewed"])
        .output()
        .expect("run");
    assert!(
        written.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&written.stderr)
    );
    let file = fs::read(root.join(".changeset/previewed.md")).expect("read");
    assert!(
        !file.is_empty(),
        "generate should have written a body, got nothing"
    );
    assert_eq!(
        preview.stdout,
        file,
        "dry-run stdout:\n{}\nwritten file:\n{}",
        String::from_utf8_lossy(&preview.stdout),
        String::from_utf8_lossy(&file)
    );
}

#[test]
fn refuses_when_conventional_commits_disabled() {
    let root = temp_git_repo("gate");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/_config.toml"),
        "change-files = true\nconventional-commits = false\n",
    )
    .expect("config");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);

    let output = oakum(&root)
        .args(["generate", "--from", "HEAD"])
        .output()
        .expect("run");
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("change-files") && err.contains("conventional-commits"),
        "stderr: {err}"
    );
}

#[test]
fn refuses_when_change_files_disabled() {
    let root = temp_git_repo("gate-files");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/_config.toml"),
        "change-files = false\nconventional-commits = true\n",
    )
    .expect("config");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);

    let output = oakum(&root)
        .args(["generate", "--from", "HEAD"])
        .output()
        .expect("run");
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("change-files") && err.contains("conventional-commits"),
        "stderr: {err}"
    );
}

#[test]
fn path_fallback_for_plain_message() {
    let root = temp_git_repo("paths");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("src/lib.rs"), "// y\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "tweak implementation"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--name", "paths"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = fs::read_to_string(root.join(".changeset/paths.md")).expect("read");
    assert!(body.contains("demo: patch"), "body:\n{body}");
}

/// `deps` names no package, so the commit's paths decide: a root `Cargo.lock`
/// update moves only dependencies, which need no intent (ADR-0040).
#[test]
fn a_root_lock_fix_writes_no_bump_file() {
    let root = temp_git_repo("root-lock");
    tm_workspace(&root);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(
        root.join("Cargo.lock"),
        TM_LOCK.replacen(
            "name = \"libsqlite3-sys\"\nversion = \"0.28.0\"",
            "name = \"libsqlite3-sys\"\nversion = \"0.28.1\"",
            1,
        ),
    )
    .expect("lock");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(deps): bump libsqlite3-sys"]);

    no_bump_file_for_dependency_updates(&root, &base);
}

fn no_bump_file_for_dependency_updates(root: &std::path::Path, base: &str) {
    let output = oakum(root)
        .args(["generate", "--from", base, "--name", "deps"])
        .output()
        .expect("run");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("no bump file written: 1 commit(s) moved only dependencies"),
        "{stdout}"
    );
    assert!(!root.join(".changeset/deps.md").exists());
}

/// A catalog entry the members take moves only dependencies, so `generate`
/// writes nothing for it.
#[test]
fn a_catalog_fix_writes_no_bump_file() {
    let root = temp_git_repo("catalog");
    fs::write(
        root.join("package.json"),
        "{\"name\":\"root\",\"private\":true}\n",
    )
    .expect("root");
    for (name, section) in [("app", "dependencies"), ("tool", "devDependencies")] {
        fs::create_dir_all(root.join("packages").join(name)).expect("member");
        fs::write(
            root.join("packages").join(name).join("package.json"),
            format!(
                "{{\"name\":\"{name}\",\"version\":\"1.0.0\",\"{section}\":{{\"left-pad\":\"catalog:\"}}}}\n"
            ),
        )
        .expect("manifest");
    }
    let catalog =
        |range: &str| format!("packages:\n  - 'packages/*'\ncatalog:\n  left-pad: {range}\n");
    fs::write(root.join("pnpm-workspace.yaml"), catalog("^1.0.0")).expect("workspace");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("pnpm-workspace.yaml"), catalog("^1.3.0")).expect("bump");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(deps): bump left-pad"]);

    no_bump_file_for_dependency_updates(&root, &base);
}

#[test]
fn path_fallback_preserves_unscoped_feat_level() {
    let root = temp_git_repo("unscoped-feat");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("src/lib.rs"), "// feat\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat: add thing"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--name", "unscoped"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = fs::read_to_string(root.join(".changeset/unscoped.md")).expect("read");
    assert!(
        body.contains("demo: minor"),
        "unscoped feat must keep minor via path fallback, got:\n{body}"
    );
}

fn cargo_workspace_member(root: &std::path::Path, member: &str, name: &str) {
    fs::write(
        root.join("Cargo.toml"),
        format!("[workspace]\nmembers = [\"{member}\"]\n"),
    )
    .expect("root Cargo.toml");
    let dir = root.join(member);
    fs::create_dir_all(dir.join("src")).expect("member src");
    fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    )
    .expect("member Cargo.toml");
    fs::write(dir.join("src/lib.rs"), "").expect("lib.rs");
}

// Non-ASCII triggers git's default core.quotePath quoting; the quoted form
// starts with a double quote and stops prefix-matching the package
// directory. Only `-z` output carries the path byte-for-byte.
#[test]
fn path_fallback_attributes_quoted_unicode_paths() {
    let root = temp_git_repo("quoted");
    cargo_workspace_member(&root, "crates/demo", "demo");
    // Pin the default so the regression guard discriminates even on a
    // machine whose global config disables quoting.
    git(&root, &["config", "core.quotePath", "true"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(
        root.join("crates/demo/src/na\u{ef}ve module.rs"),
        "// \u{e9}\n",
    )
    .expect("unicode file");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "tweak unicode handling"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--name", "quoted"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = fs::read_to_string(root.join(".changeset/quoted.md")).expect("read");
    assert!(
        body.contains("demo: patch"),
        "a quoted unicode path must still attribute to demo, got:\n{body}"
    );
}

#[cfg(unix)]
#[test]
fn path_fallback_attributes_newline_and_whitespace_paths() {
    let root = temp_git_repo("weird-paths");
    cargo_workspace_member(&root, "crates/demo", "demo");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("crates/demo/src/we\nird.txt"), "x").expect("newline file");
    fs::write(root.join("crates/demo/src/trail .txt"), "x").expect("trailing-space file");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "tweak odd filenames"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--name", "weird"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = fs::read_to_string(root.join(".changeset/weird.md")).expect("read");
    assert!(
        body.contains("demo: patch"),
        "newline and whitespace paths must attribute to demo, got:\n{body}"
    );
}

// diff-tree without -m already emits nothing for merges, which is exactly
// why this pin exists: the parent-count guard looks redundant until someone
// adds -m to "fix" merge handling, at which point base-branch-only files
// would be credited to packages.
#[test]
fn merge_commits_are_excluded_from_path_attribution() {
    let root = temp_git_repo("merge-excluded");
    cargo_workspace_member(&root, "crates/demo", "demo");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);

    git(&root, &["checkout", "-b", "feature"]);
    fs::write(root.join("README.md"), "readme\n").expect("readme");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "describe the project"]);

    git(&root, &["checkout", "main"]);
    fs::write(root.join("crates/demo/src/lib.rs"), "// main\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore(demo): housekeeping"]);

    git(&root, &["checkout", "feature"]);
    git(&root, &["merge", "--no-ff", "--no-edit", "main"]);

    // `main..HEAD` holds only the feature commit and the merge itself —
    // main's demo commit is excluded as reachable from main, so the only way
    // demo could be attributed is the merge commit's own diff.
    let output = oakum(&root)
        .args(["generate", "--from", "main", "--name", "merged"])
        .output()
        .expect("run");
    assert!(
        !output.status.success(),
        "the merge must not path-attribute demo's files: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("no package bumps"), "stderr: {err}");
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_path_fails_loudly_end_to_end() {
    use std::os::unix::ffi::OsStrExt;

    let root = temp_git_repo("non-utf8");
    cargo_workspace_member(&root, "crates/demo", "demo");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    let name = std::ffi::OsStr::from_bytes(b"\xff.bin");
    fs::write(root.join("crates/demo/src").join(name), "x").expect("non-utf8 file");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "tweak binary asset"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--name", "nonutf8"])
        .output()
        .expect("run");
    assert!(!output.status.success(), "non-UTF-8 path must fail loudly");
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("not valid UTF-8"), "stderr: {err}");
}

#[test]
fn multi_commit_highest_wins_in_cli() {
    let root = temp_git_repo("multi");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("src/lib.rs"), "// a\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(demo): a"]);

    fs::write(root.join("src/lib.rs"), "// b\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat(demo): b"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--name", "multi"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = fs::read_to_string(root.join(".changeset/multi.md")).expect("read");
    assert!(body.contains("demo: minor"), "body:\n{body}");
    assert!(body.contains("demo: a"), "body:\n{body}");
    assert!(body.contains("demo: b"), "body:\n{body}");
}

#[test]
fn a_later_fix_does_not_lower_an_earlier_feat() {
    let root = temp_git_repo("feat-then-fix");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("src/lib.rs"), "// a\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat(demo): a"]);

    fs::write(root.join("src/lib.rs"), "// b\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(demo): b"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--dry-run"])
        .output()
        .expect("run");
    let body = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(body.contains("demo: minor"), "body:\n{body}");
}

/// A bump file names packages, not package IDs.
#[test]
fn packages_sharing_a_name_take_one_line() {
    let root = temp_git_repo("polyglot-same-name");
    cargo_package(&root, "foo", "0.1.0");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"foo\", \"version\": \"0.1.0\"}\n",
    )
    .expect("package.json");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("src/lib.rs"), "// change\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix: shared change"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--dry-run"])
        .output()
        .expect("run");
    let body = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(body.matches("foo: patch").count(), 1, "body:\n{body}");
    assert_eq!(
        body.matches("- foo: shared change").count(),
        1,
        "body:\n{body}"
    );
}

/// A commit that releases nothing still covers what it touched, so a branch of
/// them gets a releaseless file rather than a patch or nothing.
#[test]
fn a_range_of_only_non_releasing_commits_writes_a_none_file() {
    let root = temp_git_repo("chore-only");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("src/lib.rs"), "// tidy\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore(demo): tidy"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--name", "tidy"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = fs::read_to_string(root.join(".changeset/tidy.md")).expect("read");
    assert!(body.contains("demo: none"), "body:\n{body}");
    assert!(body.contains("- demo: tidy"), "body:\n{body}");
}

/// A releasing commit's note reaches the changelog; a routine commit beside it
/// stays out of that note.
#[test]
fn a_non_releasing_commit_stays_out_of_a_releasing_note() {
    let root = temp_git_repo("feat-and-chore");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("src/lib.rs"), "// a\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat(demo): add"]);
    fs::write(root.join("src/lib.rs"), "// b\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore(demo): tidy"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--dry-run"])
        .output()
        .expect("run");
    let body = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(body.contains("demo: minor"), "body:\n{body}");
    assert!(body.contains("- demo: add"), "body:\n{body}");
    assert!(!body.contains("tidy"), "body:\n{body}");
}

#[test]
fn empty_intent_errors() {
    let root = temp_git_repo("empty");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/demo\"]\n",
    )
    .expect("workspace");
    fs::create_dir_all(root.join("crates/demo/src")).expect("pkg");
    fs::write(
        root.join("crates/demo/Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("pkg toml");
    fs::write(root.join("crates/demo/src/lib.rs"), "").expect("lib");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("README.md"), "hi\n").expect("readme");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "docs: outside packages"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base])
        .output()
        .expect("run");
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("no package bumps"), "stderr: {err}");
}

/// The file it writes leaves the commit out, so the run says so.
#[test]
fn a_release_whose_scope_names_no_package_is_named() {
    let root = temp_git_repo("unresolved-scope");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/demo\"]\n",
    )
    .expect("workspace");
    fs::create_dir_all(root.join("crates/demo/src")).expect("pkg");
    fs::write(
        root.join("crates/demo/Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("pkg toml");
    fs::write(root.join("crates/demo/src/lib.rs"), "").expect("lib");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);

    fs::write(root.join("crates/demo/src/lib.rs"), "// a\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat(demo): add"]);
    fs::write(root.join("README.md"), "hi\n").expect("readme");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(gamma): outside packages"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--dry-run"])
        .output()
        .expect("run");
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr: {err}");
    assert!(
        err.contains("scope `gamma`, which names no workspace package"),
        "stderr: {err}"
    );
}

#[test]
fn a_mismatched_pin_refuses() {
    let root = temp_git_repo("toolver");
    cargo_package(&root, "demo", "0.1.0");
    write_install_pin(&root, "9.9.9");

    let output = oakum(&root)
        .args(["generate", "--name", "tv-gen"])
        .output()
        .expect("run");
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {err}");
    assert!(err.contains("install oakum `9.9.9`"), "stderr: {err}");
}

/// Git does not promise a commit message is UTF-8. Its own `commit` transcodes
/// from the locale, so the raw bytes only arrive from a commit written verbatim
/// — an import, another tool, or a non-UTF-8 locale — and `git log` passes them
/// straight through. Reading the log must not fail on one stray byte.
#[test]
fn a_commit_message_that_is_not_utf8_is_still_read() {
    let root = temp_git_repo("non-utf8-message");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "--no-verify", "-m", "init"]);
    git(&root, &["tag", "v0.1.0"]);

    let tree = git_stdout(&root, &["write-tree"]);
    let parent = head_sha(&root);
    // `commit-tree` still transcodes; only a verbatim object keeps the byte.
    let mut object = format!(
        "tree {tree}\nparent {parent}\nauthor T <t@e.com> 1700000000 +0000\n\
         committer T <t@e.com> 1700000000 +0000\n\nfeat(demo): raw "
    )
    .into_bytes();
    object.push(0xff);
    object.extend_from_slice(b" byte\n");

    let mut hash_object = Command::new("git");
    git_env(&mut hash_object, &root);
    let mut child = hash_object
        .args([
            "hash-object",
            "-t",
            "commit",
            "-w",
            "--literally",
            "--stdin",
        ])
        .current_dir(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("hash-object");
    std::io::Write::write_all(child.stdin.as_mut().expect("stdin"), &object).expect("write object");
    let written = child.wait_with_output().expect("hash-object");
    assert!(written.status.success(), "hash-object failed");
    let sha = String::from_utf8(written.stdout).expect("utf-8");
    git(&root, &["update-ref", "refs/heads/main", sha.trim()]);

    let out = oakum(&root)
        .args(["generate", "--from", "v0.1.0"])
        .output()
        .expect("generate");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "one stray byte must not stop the log being read: {stderr}"
    );
    let written = fs::read_dir(root.join(".changeset"))
        .expect("changeset dir")
        .filter_map(|entry| fs::read_to_string(entry.ok()?.path()).ok())
        .collect::<String>();
    assert!(
        written.contains("raw \u{fffd} byte"),
        "the undecodable byte should be replaced, not dropped: {written}"
    );
}

#[test]
fn no_config_refuses_generate_and_writes_nothing() {
    let root = temp_git_repo("no-config");
    fs::remove_file(root.join(".changeset/_config.toml")).expect("drop config");
    cargo_package(&root, "demo", "0.1.0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// x\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(demo): bug"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base])
        .output()
        .expect("run");
    assert!(
        !output.status.success(),
        "defaults must not write a bump file"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "unverified: `.changeset/_config.toml` not found; run `oakum init` or `oakum migrate`"
        ),
        "{stderr}"
    );
    let written: Vec<_> = root
        .join(".changeset")
        .read_dir()
        .expect("changeset")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert!(written.is_empty(), "{written:?}");
}

/// The bump files beside the config, by name.
fn bump_files(root: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = root
        .join(".changeset")
        .read_dir()
        .expect("changeset")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name != "_config.toml")
        .collect();
    names.sort();
    names
}

/// A Cargo workspace of `alpha` and `beta`, committed, with `config` as the
/// rest of `_config.toml`; returns the commit to generate from.
fn two_member_repo(label: &str, config: &str) -> (Fixture, String) {
    let root = temp_git_repo(label);
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"alpha\", \"beta\"]\n",
    )
    .expect("workspace");
    for name in ["alpha", "beta"] {
        fs::create_dir_all(root.join(name).join("src")).expect("member");
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .expect("manifest");
        fs::write(root.join(name).join("src/lib.rs"), "").expect("lib.rs");
    }
    fs::write(root.join(".changeset/_config.toml"), config).expect("config");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);
    (root, base)
}

/// Every later step refuses a selection naming no package, so `generate` must
/// not write a bump file under one.
#[test]
fn an_include_naming_no_package_is_refused_before_writing() {
    let (root, base) = two_member_repo("unknown-include", "include = [\"nope\"]\n");
    fs::write(root.join("alpha/src/lib.rs"), "// change\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(alpha): bug"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base])
        .output()
        .expect("run");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("nope"), "{stderr}");
    assert!(stderr.contains(".changeset/_config.toml"), "{stderr}");
    assert!(stderr.contains("alpha, beta"), "{stderr}");
    assert!(bump_files(&root).is_empty(), "{:?}", bump_files(&root));
}

/// okm-0jwq: a package the selection leaves out is not versioned, so a commit
/// touching it contributes nothing; with nothing else touched there is no
/// bump to write.
#[test]
fn a_commit_to_an_unselected_package_writes_no_bump_file() {
    let (root, base) = two_member_repo("unselected-only", "include = [\"alpha\"]\n");
    fs::write(root.join("beta/src/lib.rs"), "// change\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix: beta bug"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base])
        .output()
        .expect("run");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("the commits touched only packages the config does not version: beta"),
        "{stderr}"
    );
    assert!(bump_files(&root).is_empty(), "{:?}", bump_files(&root));
}

/// The okm-0jwq shape: a root package that is also a member claims every
/// path, so a commit to root files lands on it even when it is not selected.
#[test]
fn a_root_member_left_unselected_takes_no_bump() {
    let root = temp_git_repo("unselected-root-member");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"root\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\nmembers = [\".\", \"ui\"]\n",
    )
    .expect("root manifest");
    fs::create_dir_all(root.join("src")).expect("root src");
    fs::write(root.join("src/lib.rs"), "").expect("root lib");
    fs::create_dir_all(root.join("ui/src")).expect("ui");
    fs::write(
        root.join("ui/Cargo.toml"),
        "[package]\nname = \"ui\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("ui manifest");
    fs::write(root.join("ui/src/lib.rs"), "").expect("ui lib");
    fs::write(root.join(".changeset/_config.toml"), "include = [\"ui\"]\n").expect("config");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);
    fs::write(root.join("README.md"), "docs\n").expect("readme");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix: root docs"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base])
        .output()
        .expect("run");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("does not version: root"), "{stderr}");
    assert!(bump_files(&root).is_empty(), "{:?}", bump_files(&root));
}

/// A private package the config does not opt in is left out the same way,
/// with the opt-in named.
#[test]
fn a_commit_to_a_private_package_names_the_opt_in() {
    let (root, _) = two_member_repo("unselected-private", "");
    let manifest = root.join("beta/Cargo.toml");
    let text = fs::read_to_string(&manifest).expect("manifest");
    fs::write(&manifest, format!("{text}publish = false\n")).expect("private");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: private beta"]);
    let base = head_sha(&root);
    fs::write(root.join("beta/src/lib.rs"), "// change\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(beta): private bug"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--dry-run"])
        .output()
        .expect("run");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("does not version: beta"), "{stderr}");
    assert!(
        stderr.contains("private-packages.version = true"),
        "{stderr}"
    );
}

/// ADR-0039: a revert of a commit in the range cancels both, so the pair
/// releases nothing.
#[test]
fn a_revert_inside_the_range_releases_nothing() {
    let (root, base) = two_member_repo("revert-pair", "");
    fs::write(root.join("alpha/src/lib.rs"), "// bug\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(alpha): a bug"]);
    git(&root, &["revert", "--no-edit", "HEAD"]);
    fs::write(root.join("beta/src/lib.rs"), "// bug\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix(beta): a bug"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--dry-run"])
        .output()
        .expect("run");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stdout.contains("beta: patch"), "{stdout}");
    assert!(!stdout.contains("alpha"), "{stdout}");
}

/// A re-apply cancels the revert it undoes, so the original commit stands.
#[test]
fn a_reapplied_commit_keeps_its_level() {
    let (root, base) = two_member_repo("revert-reapply", "");
    fs::write(root.join("alpha/src/lib.rs"), "// feature\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat(alpha): a feature"]);
    git(&root, &["revert", "--no-edit", "HEAD"]);
    git(&root, &["revert", "--no-edit", "HEAD"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--dry-run"])
        .output()
        .expect("run");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stdout.contains("alpha: minor"), "{stdout}");
}

/// `app` depends on the unpublished `store` under `[<section>]`.
fn shipping_repo(label: &str, section: &str) -> (Fixture, String) {
    let root = temp_git_repo(label);
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"app\", \"store\"]\n",
    )
    .expect("workspace");
    for (name, extra) in [
        (
            "app",
            format!("\n[{section}]\nstore = {{ path = \"../store\" }}\n"),
        ),
        ("store", String::from("publish = false\n")),
    ] {
        fs::create_dir_all(root.join(name).join("src")).expect("member");
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{extra}"
            ),
        )
        .expect("manifest");
        fs::write(root.join(name).join("src/lib.rs"), "").expect("lib.rs");
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "chore: initial"]);
    let base = head_sha(&root);
    fs::write(root.join("store/src/lib.rs"), "// change\n").expect("edit");
    git(&root, &["add", "."]);
    (root, base)
}

/// ADR-0039: a fix in an internal crate releases the package that ships it.
#[test]
fn a_fix_in_an_internal_crate_releases_the_package_that_ships_it() {
    for (message, section) in [
        ("fix(store): a bug", "dependencies"),
        ("fix: a bug in the store", "dependencies"),
        ("fix(store): a bug", "build-dependencies"),
    ] {
        let (root, base) = shipping_repo("internal-fix", section);
        git(&root, &["commit", "-m", message]);
        let output = oakum(&root)
            .args(["generate", "--from", &base, "--dry-run"])
            .output()
            .expect("run");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{message} {section}: {stderr}"
        );
        assert!(
            stdout.contains("app: patch"),
            "{message} {section}: {stdout}"
        );
    }
}

#[test]
fn a_dev_dependency_does_not_ship_an_internal_crate() {
    let (root, base) = shipping_repo("internal-dev", "dev-dependencies");
    git(&root, &["commit", "-m", "fix(store): a bug"]);
    let output = oakum(&root)
        .args(["generate", "--from", &base, "--dry-run"])
        .output()
        .expect("run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("does not version: store"), "{stderr}");
}

/// The selected package keeps its bump and its note; the unselected one is
/// left out of both.
#[test]
fn a_bump_file_names_only_selected_packages() {
    let (root, base) = two_member_repo("unselected-mixed", "include = [\"alpha\"]\n");
    fs::write(root.join("alpha/src/lib.rs"), "// change\n").expect("edit");
    fs::write(root.join("beta/src/lib.rs"), "// change\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "fix: both"]);
    fs::write(root.join("beta/src/lib.rs"), "// again\n").expect("edit");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "feat(beta): beta only"]);

    let output = oakum(&root)
        .args(["generate", "--from", &base, "--name", "mixed"])
        .output()
        .expect("run");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = fs::read_to_string(root.join(".changeset/mixed.md")).expect("bump file");
    assert!(body.contains("alpha: patch"), "{body}");
    assert!(!body.contains("beta"), "{body}");
}
