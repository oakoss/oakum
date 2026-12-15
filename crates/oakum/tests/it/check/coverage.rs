use super::*;

use support::fixture::{
    dev_alias_workspace, helper_swap_workspace, patched_helper_workspace, root_package_workspace,
    tm_workspace, tool_workspace, two_registries_workspace, PATCHED_HELPER_LOCK,
    PATCHED_HELPER_LOG_0_4_35, PATCHED_HELPER_MEMCHR_2_8_3, ROOT_PACKAGE_LOCK,
    ROOT_PACKAGE_MANIFEST, TM_LOCK, TM_ROOT_MANIFEST,
};

/// `app` depends on `store` under `[<section>]`; `store` carries `store_extra`.
/// Tagged, then `store` changed in its own commit.
fn shipped_store(label: &str, section: &str, store_extra: &str, config: &str) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, config);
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
        ("store", store_extra.to_owned()),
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
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    fs::write(root.join("store/src/lib.rs"), "// changed\n").expect("edit");
    commit(&root, "fix(store): a bug");
    root
}

/// ADR-0039: a change to a crate the config does not manage reaches the
/// managed package that ships it, and the refusal names the path.
#[test]
fn a_change_to_an_internal_crate_asks_the_shipping_package_for_coverage() {
    for (label, section, store_extra, config) in [
        ("internal-normal", "dependencies", "publish = false\n", ""),
        (
            "internal-build",
            "build-dependencies",
            "publish = false\n",
            "",
        ),
        (
            "internal-excluded",
            "dependencies",
            "",
            "exclude = [\"store\"]\n",
        ),
    ] {
        let root = shipped_store(label, section, store_extra, config);
        let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert_eq!(code, Some(1), "{label}: {stderr}");
        assert!(
            stderr.contains("app (cargo): changed (via store) with no covering intent"),
            "{label}: {stderr}"
        );
    }
}

#[test]
fn a_two_hop_path_is_named_nearest_the_shipping_package_first() {
    let root = temp_git_repo("internal-two-hop");
    write_pinned_config(&root, BINARY_VERSION, "");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"app\", \"core\", \"store\"]\n",
    )
    .expect("workspace");
    for (name, extra) in [
        ("app", "\n[dependencies]\ncore = { path = \"../core\" }\n"),
        (
            "core",
            "publish = false\n\n[dependencies]\nstore = { path = \"../store\" }\n",
        ),
        ("store", "publish = false\n"),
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
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    fs::write(root.join("store/src/lib.rs"), "// changed\n").expect("edit");
    commit(&root, "fix(store): a bug");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("app (cargo): changed (via core, store) with no covering intent"),
        "{stderr}"
    );
}

/// `alpha` and `beta` changed under one bump file (`alpha: patch`, `beta:
/// none`) and a commit that releases; `delta` changed by two commits that
/// release nothing. Returns the base to diff from.
fn every_reason(label: &str) -> (Fixture, String) {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, "");
    cargo_members(
        &root,
        &[("alpha", "0.1.0"), ("beta", "0.1.0"), ("delta", "0.1.0")],
    );
    commit(&root, "init");
    for name in ["alpha", "beta", "delta"] {
        git(&root, &["tag", &format!("{name}/v0.1.0")]);
    }
    let base = head_sha(&root);
    fs::write(root.join("alpha/src/lib.rs"), "// a\n").expect("alpha");
    fs::write(root.join("beta/src/lib.rs"), "// b\n").expect("beta");
    fs::write(
        root.join(".changeset/a.md"),
        "---\nalpha: patch\nbeta: none\n---\n\nalpha thing\n",
    )
    .expect("bump file");
    commit(&root, "update alpha and beta");
    fs::write(root.join("delta/src/lib.rs"), "// d\n").expect("delta");
    commit(&root, "refactor: tidy delta");
    fs::write(root.join("delta/src/lib.rs"), "// d2\n").expect("delta");
    commit(&root, "test: cover delta");
    (root, base)
}

fn coverage_lines(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter(|line| line.starts_with("coverage: "))
        .collect()
}

/// The coverage look's `changed` list from `check --json`.
fn changed_row(root: &Path, args: &[&str]) -> serde_json::Value {
    let (_, document, stderr) = oakum_exit(root, args);
    let parsed = crate::support::output_schema::check_report_beside(&document, &stderr);
    parsed["looks"]
        .as_array()
        .expect("looks")
        .iter()
        .find(|row| row["look"] == "coverage")
        .expect("a coverage row")["changed"]
        .clone()
}

#[test]
fn check_says_how_each_changed_package_is_covered() {
    let (root, base) = every_reason("reasons-prose");
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &base]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(
        coverage_lines(&stdout),
        [
            "coverage: 3 changed package(s), 3 covered, 0 uncovered",
            "coverage: covered by `.changeset/a.md` (patch): alpha (cargo)",
            "coverage: covered by `none` in `.changeset/a.md`: beta (cargo)",
            "coverage: covered by commits that release nothing (refactor, test): delta (cargo)",
        ],
        "{stdout}"
    );
}

#[test]
fn check_json_carries_each_reason_as_data() {
    let (root, base) = every_reason("reasons-json");
    let changed = changed_row(&root, &["check", "--json", "--from", &base]);
    let by_name = |name: &str| {
        changed
            .as_array()
            .expect("changed")
            .iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("{name} in {changed}"))
            .clone()
    };
    assert_eq!(
        by_name("alpha")["covered_by"],
        serde_json::json!([{"kind": "bump-file", "file": ".changeset/a.md", "bump": "patch"}])
    );
    assert_eq!(
        by_name("beta")["covered_by"],
        serde_json::json!([{"kind": "none-entry", "file": ".changeset/a.md"}])
    );
    let delta = by_name("delta");
    let kinds: Vec<(&str, &str)> = delta["covered_by"]
        .as_array()
        .expect("covered_by")
        .iter()
        .map(|source| {
            (
                source["kind"].as_str().expect("kind"),
                source["type"].as_str().expect("type"),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("releaseless-commit", "refactor"),
            ("releaseless-commit", "test")
        ]
    );
    assert_eq!(delta["via"], serde_json::json!([]));
    assert_eq!(delta["released_by"], serde_json::json!([]));
    assert_eq!(delta["fix"], serde_json::Value::Null);
}

#[test]
fn check_json_says_why_a_package_is_uncovered_and_how_to_cover_it() {
    let root = shipped_store("reasons-uncovered", "dependencies", "publish = false\n", "");
    let changed = changed_row(&root, &["check", "--json", "--from", "HEAD~1"]);
    let app = &changed.as_array().expect("changed")[0];
    assert_eq!(app["name"], "app", "{changed}");
    assert_eq!(app["covered_by"], serde_json::json!([]));
    assert_eq!(
        app["via"],
        serde_json::json!([{"name": "store", "ecosystem": "cargo"}])
    );
    assert_eq!(app["released_by"][0]["type"], "fix", "{app}");
    assert_eq!(app["released_by"][0]["bump"], "patch", "{app}");
    assert_eq!(app["fix"], "oakum add --packages app:patch");
    let (_, stdout, _) = oakum_exit(&root, &["check", "--from", "HEAD~1"]);
    assert_eq!(
        coverage_lines(&stdout),
        ["coverage: 1 changed package(s), 0 covered, 1 uncovered"],
        "{stdout}"
    );
}

/// A file moved from one package to another changes both.
#[test]
fn a_file_moved_between_packages_changes_both() {
    let root = temp_git_repo("moved-between");
    write_pinned_config(&root, BINARY_VERSION, "");
    cargo_members(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    fs::write(root.join("alpha/notes.txt"), "line\n".repeat(50)).expect("notes");
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    git(&root, &["mv", "alpha/notes.txt", "beta/notes.txt"]);
    commit(&root, "move notes");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("error: 2 package(s) changed with no covering intent"),
        "{stderr}"
    );
}

#[test]
fn strict_counts_every_uncovered_package() {
    let root = temp_git_repo("reasons-count");
    write_pinned_config(&root, BINARY_VERSION, "");
    cargo_members(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    fs::write(root.join("alpha/src/lib.rs"), "// a\n").expect("alpha");
    fs::write(root.join("beta/src/lib.rs"), "// b\n").expect("beta");
    commit(&root, "update both");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("error: 2 package(s) changed with no covering intent"),
        "{stderr}"
    );
}

#[test]
fn a_change_outside_head_names_the_path_it_takes() {
    let root = shipped_store(
        "reasons-unseen-via",
        "dependencies",
        "publish = false\n",
        "",
    );
    fs::write(root.join("store/src/lib.rs"), "// again\n").expect("edit");
    let (_, _, stderr) = oakum_exit(&root, &["check", "--from", "HEAD"]);
    assert!(
        stderr.contains("app (cargo): changed (via store) outside `HEAD`"),
        "{stderr}"
    );
}

/// Under intent from commits alone a bump file covers nothing, so the hint
/// names a commit rather than `oakum add`.
#[test]
fn an_uncovered_package_under_commits_alone_is_asked_for_a_commit() {
    let root = temp_git_repo("reasons-commits-uncovered");
    write_pinned_config(&root, BINARY_VERSION, "change-files = false\n");
    cargo_members(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    fs::write(root.join("alpha/src/lib.rs"), "// a\n").expect("alpha");
    commit(&root, "fix(beta): scoped elsewhere");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "alpha (cargo): changed with no covering intent; name the package in a conventional commit"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("oakum add"), "{stderr}");
}

#[test]
fn an_empty_bump_file_is_named_as_covering_every_changed_package() {
    let root = repo_with_followup_change("reasons-empty");
    fs::write(root.join(".changeset/e.md"), "---\n---\n\nnote\n").expect("empty");
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(
        coverage_lines(&stdout),
        [
            "coverage: 1 changed package(s), 1 covered, 0 uncovered",
            "coverage: the empty bump file `.changeset/e.md` covers every changed package",
        ],
        "{stdout}"
    );
    let changed = changed_row(&root, &["check", "--json", "--from", "HEAD~1"]);
    assert_eq!(
        changed[0]["covered_by"],
        serde_json::json!([{"kind": "empty-file", "file": ".changeset/e.md"}])
    );
}

#[test]
fn a_commit_is_named_as_covering_under_intent_from_commits() {
    let root = temp_git_repo("reasons-commits");
    write_pinned_config(&root, BINARY_VERSION, "change-files = false\n");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    fs::write(root.join("src/lib.rs"), "// changed\n").expect("edit");
    commit(&root, "feat: a thing");
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stderr}");
    let lines = coverage_lines(&stdout);
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("coverage: covered by commit `")
                && line.ends_with("` (feat, minor): demo (cargo)")),
        "{stdout}"
    );
    let changed = changed_row(&root, &["check", "--json", "--from", "HEAD~1"]);
    let source = &changed[0]["covered_by"][0];
    assert_eq!(source["kind"], "commit", "{changed}");
    assert_eq!(source["type"], "feat", "{changed}");
    assert_eq!(source["bump"], "minor", "{changed}");
}

#[test]
fn status_json_carries_how_each_changed_package_is_covered() {
    let (root, base) = every_reason("reasons-status");
    let (ok, document, stderr) = oakum_output(&root, &["status", "--json", "--from", &base]);
    assert!(ok, "{stderr}");
    let parsed = crate::support::output_schema::release_state(&document);
    let kinds: Vec<(&str, &str)> = parsed["changed"]
        .as_array()
        .expect("changed")
        .iter()
        .map(|row| {
            (
                row["name"].as_str().expect("name"),
                row["covered_by"][0]["kind"].as_str().expect("kind"),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("alpha", "bump-file"),
            ("beta", "none-entry"),
            ("delta", "releaseless-commit")
        ],
        "{document}"
    );
}

/// Two tagged packages `a` and `b`; returns the base to diff from.
fn two_packages(label: &str, config: &str) -> (Fixture, String) {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, config);
    write_members(&root, &[("a", "0.1.0"), ("b", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "a/v0.1.0"]);
    git(&root, &["tag", "b/v0.1.0"]);
    let base = head_sha(&root);
    (root, base)
}

/// `HEAD`'s bump files are read with one git child, however many there are.
#[cfg(unix)]
#[test]
fn heads_bump_files_are_read_in_one_child() {
    use crate::support::tools::{ambient_tool, path_prefixed_by, path_shim};

    let (root, base) = two_packages("bump-files-one-child", "");
    for index in 0..5 {
        fs::write(
            root.join(format!(".changeset/note-{index}.md")),
            format!("---\na: patch\n---\n\nnote {index}\n"),
        )
        .expect("bump file");
    }
    touch(&root, "a", "change a");
    let log = sibling(&root, "bump-files-one-child.log");
    let shim_dir = path_shim(
        &root,
        "git",
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {log}\nexec {real} \"$@\"\n",
            log = log.display(),
            real = ambient_tool("git").display()
        ),
    );

    let out = oakum(&root)
        .args(["check", "--strict", "--from", &base])
        .env("PATH", path_prefixed_by(&shim_dir))
        .output()
        .expect("check");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("coverage: covered by `.changeset/note-0.md`"),
        "{stdout}"
    );
    let argv = fs::read_to_string(&log).expect("the shim logged no git child");
    let count = |exact: &str| argv.lines().filter(|line| *line == exact).count();
    assert_eq!(
        argv.lines()
            .filter(|line| line.starts_with("cat-file blob"))
            .count(),
        0,
        "{argv}"
    );
    assert_eq!(count("cat-file --batch"), 1, "{argv}");
}

/// A bump file `HEAD` cannot read is reported as the per-file read words it,
/// whether or not the read was batched: the wording reaches `--json`.
#[test]
fn an_unreadable_bump_file_at_head_is_reported_as_one_read() {
    let (root, base) = two_packages("bump-file-not-utf8", "");
    fs::write(
        root.join(".changeset/good.md"),
        "---\na: patch\n---\n\ngood\n",
    )
    .expect("bump file");
    fs::write(
        root.join(".changeset/bad.md"),
        b"---\na: patch\n---\n\n\xff\n",
    )
    .expect("bump file");
    touch(&root, "a", "change a");
    fs::write(
        root.join(".changeset/bad.md"),
        "---\na: patch\n---\n\nfixed\n",
    )
    .expect("repair");

    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--json", "--from", &base]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("git cat-file blob") && stdout.contains("blob is not valid UTF-8"),
        "{stdout}"
    );
}

fn touch(root: &Path, package: &str, message: &str) {
    let file = root.join(package).join("src/lib.rs");
    let text = fs::read_to_string(&file).expect("lib.rs");
    fs::write(&file, format!("{text}// {message}\n")).expect("edit");
    commit(root, message);
}

/// ADR-0039: with conventional commits on, commits that release nothing
/// cover the packages they reach, each package on its own.
#[test]
fn commits_that_release_nothing_cover_their_packages() {
    let (root, base) = two_packages("releaseless", "");
    touch(&root, "a", "refactor(a): tidy");
    touch(&root, "b", "test(b): more cases");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &base]);
    assert_eq!(code, Some(0), "{stderr}");

    touch(&root, "a", "fix(a): a bug");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &base]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("a (cargo): changed with no covering intent"),
        "{stderr}"
    );
    assert!(!stderr.contains("b (cargo)"), "{stderr}");
}

#[test]
fn releaseless_commits_cover_nothing_with_conventional_commits_off() {
    let (root, base) = two_packages("releaseless-off", "conventional-commits = false\n");
    touch(&root, "a", "refactor(a): tidy");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &base]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("a (cargo): changed with no covering intent"),
        "{stderr}"
    );
}

/// A releasing commit reaches the packages its paths touch, whatever its
/// scope names.
#[test]
fn a_fix_scoped_elsewhere_that_touches_a_package_keeps_it_uncovered() {
    let (root, base) = two_packages("releaseless-cross-scope", "");
    fs::write(root.join("a/src/lib.rs"), "// fixed from b\n").expect("edit");
    commit(&root, "fix(b): a bug");
    touch(&root, "a", "refactor(a): tidy");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &base]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("a (cargo): changed with no covering intent"),
        "{stderr}"
    );
}

/// A merge carries no paths of its own, so its message covers nothing.
#[test]
fn a_merge_with_a_releaseless_message_covers_nothing() {
    let (root, base) = two_packages("releaseless-evil-merge", "");
    git(&root, &["checkout", "-q", "-b", "side"]);
    touch(&root, "b", "fix(b): on the side");
    git(&root, &["checkout", "-q", "-"]);
    git(&root, &["merge", "-q", "--no-ff", "--no-commit", "side"]);
    fs::write(root.join("a/src/lib.rs"), "// edited in the merge\n").expect("edit");
    commit(&root, "chore(a): merge side");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &base]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("a (cargo): changed with no covering intent"),
        "{stderr}"
    );
}

#[test]
fn status_reads_releaseless_commits_as_coverage() {
    let (root, base) = two_packages("releaseless-status", "");
    touch(&root, "a", "refactor(a): tidy");
    let (code, stdout, stderr) = oakum_exit(&root, &["status", "--from", &base]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!stdout.contains("Uncovered"), "{stdout}");

    touch(&root, "a", "fix(a): a bug");
    let (_, stdout, stderr) = oakum_exit(&root, &["status", "--from", &base]);
    assert!(stdout.contains("Uncovered"), "{stdout}{stderr}");
}

/// Commits are in `HEAD`, so coverage they give does not read as resting on a
/// bump file only the working tree holds.
#[test]
fn releaseless_coverage_beside_an_uncommitted_bump_file_rests_on_nothing() {
    let (root, base) = two_packages("releaseless-uncommitted", "");
    touch(&root, "a", "refactor(a): tidy");
    fs::write(
        root.join(".changeset/b.md"),
        "---\nb: patch\n---\n\nPending.\n",
    )
    .expect("bump file");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &base]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!stderr.contains("a (cargo)"), "{stderr}");
}

#[test]
fn a_merge_from_the_base_does_not_uncover_a_releaseless_branch() {
    let (root, _) = two_packages("releaseless-merge", "");
    git(&root, &["checkout", "-q", "-b", "side"]);
    touch(&root, "a", "refactor(a): tidy");
    git(&root, &["checkout", "-q", "-"]);
    touch(&root, "b", "fix(b): on the base");
    let main_tip = head_sha(&root);
    git(&root, &["checkout", "-q", "side"]);
    git(&root, &["merge", "-q", "--no-ff", "--no-edit", &main_tip]);
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &main_tip]);
    assert_eq!(code, Some(0), "{stderr}");
}

/// A revert of a branch commit cancels both; one of a base commit undoes a
/// release and releases.
#[test]
fn a_revert_cancels_its_target_only_inside_the_branch() {
    let (root, base) = two_packages("releaseless-revert", "");
    touch(&root, "a", "refactor(a): tidy");
    touch(&root, "a", "fix(a): a bug");
    git(&root, &["revert", "--no-edit", "HEAD"]);
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &base]);
    assert_eq!(code, Some(0), "{stderr}");

    let (root, _) = two_packages("releaseless-revert-base", "");
    touch(&root, "a", "fix(a): a bug");
    let base = head_sha(&root);
    git(&root, &["revert", "--no-edit", "HEAD"]);
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &base]);
    assert_eq!(code, Some(1), "{stderr}");
}

/// A commit worded as a revert that undoes only part of its target cancels
/// nothing: the fix still stands, so the package still needs coverage.
#[test]
fn a_partial_revert_does_not_cancel_its_target() {
    let (root, base) = two_packages("releaseless-partial-revert", "");
    let file = root.join("a/src/lib.rs");
    fs::write(&file, "// one\n// two\n").expect("edit");
    commit(&root, "fix(a): a bug");
    let fixed = head_sha(&root);
    fs::write(&file, "// one\n").expect("partial undo");
    git(&root, &["add", "-A"]);
    git(
        &root,
        &[
            "commit",
            "--no-verify",
            "-m",
            "Revert \"fix(a): a bug\"",
            "-m",
            &format!("This reverts commit {fixed}."),
        ],
    );
    touch(&root, "a", "refactor(a): tidy");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &base]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("a (cargo): changed with no covering intent"),
        "{stderr}"
    );
}

/// A binary file's patch cannot show what a revert restored, so a pair
/// touching one cancels nothing.
#[test]
fn a_revert_touching_a_binary_file_does_not_cancel_its_target() {
    let (root, _) = two_packages("releaseless-binary-revert", "");
    let file = root.join("a/data.bin");
    fs::write(&file, [0_u8, 1, 2, 3]).expect("binary");
    commit(&root, "chore(a): add data");
    let base_with_data = head_sha(&root);
    fs::write(&file, [0_u8, 9, 9, 3]).expect("fix");
    commit(&root, "fix(a): correct the data");
    let fixed = head_sha(&root);
    fs::write(&file, [0_u8, 9, 2, 3]).expect("partial undo");
    git(&root, &["add", "-A"]);
    git(
        &root,
        &[
            "commit",
            "--no-verify",
            "-m",
            "Revert \"fix(a): correct the data\"",
            "-m",
            &format!("This reverts commit {fixed}."),
        ],
    );
    touch(&root, "a", "refactor(a): tidy");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", &base_with_data]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("a (cargo): changed with no covering intent"),
        "{stderr}"
    );
}

#[test]
fn a_refactor_of_an_internal_crate_covers_the_package_that_ships_it() {
    let root = shipped_store("internal-refactor", "dependencies", "publish = false\n", "");
    fs::write(root.join("store/src/lib.rs"), "// tidied\n").expect("edit");
    commit(&root, "refactor(store): tidy");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stderr}");
}

#[test]
fn a_dev_dependency_does_not_ask_for_coverage() {
    let root = shipped_store("internal-dev", "dev-dependencies", "publish = false\n", "");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!stderr.contains("app (cargo)"), "{stderr}");
}

#[test]
fn a_none_entry_covers_the_shipping_package() {
    let root = shipped_store("internal-none", "dependencies", "publish = false\n", "");
    fs::write(
        root.join(".changeset/tidy.md"),
        "---\napp: none\n---\n\nTidy the store.\n",
    )
    .expect("bump file");
    commit(&root, "chore: cover app");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~2"]);
    assert_eq!(code, Some(0), "{stderr}");
}

/// The half of the coverage question that reads commits, against the half that
/// reads the working tree. `check` lists changed packages from `from...HEAD`
/// and loads intent off disk, so a change that is staged or merely edited sits
/// in neither and the look passed over it in silence — measured on 0.3.1 in a
/// single-package repository: staged exited 0, the same content committed
/// against the same base exited 1 with `1 package(s) changed with no covering
/// intent`.
///
/// One test for four states because the defect is the difference between them.
/// Each state alone passes against a fixture that never moves: the edited run
/// and the committed run have to be the same bytes and the same base for the
/// silence to be the finding.
#[test]
fn a_change_outside_head_is_named_rather_than_passed_over() {
    let root = temp_git_repo("outside-head");
    write_pinned_config(&root, BINARY_VERSION, "");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    let unseen = "demo (cargo): changed outside `HEAD`";

    let (code, _, clean) = oakum_exit(&root, &["check", "--strict", "--from", "v0.1.0"]);
    assert_eq!(code, Some(0), "{clean}");
    assert!(
        !clean.contains(unseen),
        "a clean tree hides nothing: {clean}"
    );

    fs::write(root.join("src/lib.rs"), "// changed\n").expect("edit");
    let (code, _, edited) = oakum_exit(&root, &["check", "--strict", "--from", "v0.1.0"]);
    assert_eq!(code, Some(0), "an edit is not a finding: {edited}");
    // The whole sentence, not its opening: the remedy is the half that varies
    // with the intent mechanism, so matching the prefix alone leaves the only
    // interpolated part of the line unasserted.
    assert!(
        edited.contains(
            "demo (cargo): changed outside `HEAD`, which the coverage look does not read; \
             commit it and add a bump file"
        ),
        "{edited}"
    );

    git(&root, &["add", "-A"]);
    let (code, _, staged) = oakum_exit(&root, &["check", "--strict", "--from", "v0.1.0"]);
    assert_eq!(code, Some(0), "{staged}");
    assert!(
        staged.contains(unseen),
        "the index is no more visible than the worktree: {staged}"
    );

    commit(&root, "fix: touch demo");
    let (code, _, committed) = oakum_exit(&root, &["check", "--strict", "--from", "v0.1.0"]);
    assert_eq!(code, Some(1), "the same bytes, committed: {committed}");
    assert!(
        committed.contains("1 package(s) changed with no covering intent"),
        "{committed}"
    );
    assert!(
        !committed.contains(unseen),
        "a change in `HEAD` is seen, so it is reported as a finding and not twice: {committed}"
    );
}

/// Content a submodule holds is not something the parent repository can
/// commit, so naming its package would be advice no one can follow: `git add
/// -A` leaves the tree identical and there is nothing to bump. A moved gitlink
/// is a real change and still arrives — the two directions are what separate
/// `--ignore-submodules=dirty` from `=all`.
#[test]
fn a_submodule_is_named_when_its_commit_moves_and_not_when_it_is_merely_dirty() {
    let root = temp_git_repo("outside-head-submodule");
    let vendor = sibling(&root, "vendor-src");
    fs::create_dir_all(&vendor).expect("vendor dir");
    git(&vendor, &["init"]);
    fs::write(vendor.join("a.txt"), "one\n").expect("vendor file");
    commit(&vendor, "one");

    write_pinned_config(&root, BINARY_VERSION, "");
    cargo_package(&root, "demo", "0.1.0");
    // `file://` transport is refused by default since CVE-2022-39253; the
    // fixture's git config is this suite's own, so the opt-in rides the call.
    git(
        &root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &vendor.display().to_string(),
            "vendor",
        ],
    );
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);

    fs::write(root.join("vendor/untracked.txt"), "scratch\n").expect("dirty submodule");
    let (code, _, dirty) = oakum_exit(&root, &["check", "--strict", "--from", "v0.1.0"]);
    assert_eq!(code, Some(0), "{dirty}");
    assert!(
        !dirty.contains("changed outside `HEAD`"),
        "nothing here is committable from the parent, so there is nothing to say: {dirty}"
    );

    fs::remove_file(root.join("vendor/untracked.txt")).expect("clean the submodule");
    fs::write(vendor.join("b.txt"), "two\n").expect("second vendor file");
    commit(&vendor, "two");
    git(&root, &["-C", "vendor", "fetch", "origin"]);
    git(
        &root,
        &["-C", "vendor", "checkout", "--detach", "origin/main"],
    );

    let (code, _, moved) = oakum_exit(&root, &["check", "--strict", "--from", "v0.1.0"]);
    assert_eq!(code, Some(0), "{moved}");
    assert!(
        moved.contains("demo (cargo): changed outside `HEAD`"),
        "a moved gitlink is a real change the parent would commit: {moved}"
    );
}

/// `text` with `from` replaced, which must be there.
fn replaced(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "{from:?} is not in:\n{text}");
    text.replacen(from, to, 1)
}

/// [`tm_workspace`] committed and tagged, then one commit writing `manifest`
/// and `lock` as the root files.
fn tm_branch(label: &str, config: &str, manifest: &str, lock: &str, message: &str) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, config);
    tm_workspace(&root);
    commit(&root, "init");
    git(&root, &["tag", "tm-cli/v0.1.0"]);
    fs::write(root.join("Cargo.toml"), manifest).expect("root Cargo.toml");
    fs::write(root.join("Cargo.lock"), lock).expect("Cargo.lock");
    commit(&root, message);
    root
}

fn rusqlite_bumped_lock() -> String {
    replaced(
        &replaced(
            TM_LOCK,
            "name = \"rusqlite\"\nversion = \"0.31.0\"",
            "name = \"rusqlite\"\nversion = \"0.32.0\"",
        ),
        "3333333333333333333333333333333333333333333333333333333333333333",
        "5555555555555555555555555555555555555555555555555555555555555555",
    )
}

/// oakoss/tm on 0.9.3: a branch changing only the root `Cargo.toml` and
/// `Cargo.lock` reported "no version-managed package changed" and passed.
#[test]
fn a_workspace_dependency_bump_reaches_the_package_that_ships_it() {
    let manifest = replaced(TM_ROOT_MANIFEST, "version = \"0.31\"", "version = \"0.32\"");
    let root = tm_branch(
        "root-deps-bump",
        "",
        &manifest,
        &rusqlite_bumped_lock(),
        "fix(deps): bump rusqlite",
    );
    covered_by_update(
        &root,
        "HEAD~1",
        "tm-cli (cargo) (via tm-core, tm-store; Cargo.lock: rusqlite; \
         Cargo.toml: [workspace.dependencies] rusqlite)",
    );
}

/// `check --strict` from `from` passes, and `line` names a package covered by
/// a dependency update with what reached it (ADR-0040).
fn covered_by_update(root: &Path, from: &str, line: &str) {
    let (code, stdout, stderr) = oakum_exit(root, &["check", "--strict", "--from", from]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let want = format!("coverage: covered by a dependency update: {line}");
    assert!(
        stdout.lines().any(|got| got == want),
        "{want}\n{stdout}{stderr}"
    );
}

/// Renovate's `chore(deps):` releases nothing, which covers the change without
/// a bump file, as it does for a dependency bump in a member's own manifest.
#[test]
fn a_releaseless_dependency_commit_covers_a_root_change() {
    let manifest = replaced(TM_ROOT_MANIFEST, "version = \"0.31\"", "version = \"0.32\"");
    let root = tm_branch(
        "root-deps-chore",
        "",
        &manifest,
        &rusqlite_bumped_lock(),
        "chore(deps): update rust crate rusqlite to 0.32",
    );
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("coverage: 1 changed package(s), 1 covered"),
        "{stdout}{stderr}"
    );
}

/// git stores a symlinked manifest as its target's path, which is not TOML;
/// the base is read through the link, as cargo reads it.
#[cfg(unix)]
#[test]
fn a_symlinked_member_manifest_is_read_through_its_link_at_the_base() {
    let root = temp_git_repo("root-symlinked-manifest");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    let store = root.join("tm-store");
    fs::rename(store.join("Cargo.toml"), store.join("package.toml")).expect("move manifest");
    std::os::unix::fs::symlink("package.toml", store.join("Cargo.toml")).expect("symlink");
    commit(&root, "init");
    git(&root, &["tag", "tm-cli/v0.1.0"]);
    let manifest = replaced(TM_ROOT_MANIFEST, "version = \"0.31\"", "version = \"0.32\"");
    fs::write(root.join("Cargo.toml"), manifest).expect("root Cargo.toml");
    fs::write(root.join("Cargo.lock"), rusqlite_bumped_lock()).expect("Cargo.lock");
    commit(&root, "chore(deps): update rust crate rusqlite to 0.32");

    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);

    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("coverage: 1 changed package(s), 1 covered"),
        "{stdout}{stderr}"
    );
}

/// The root `Cargo.lock` is a link to `locks/Cargo.lock`, which cargo writes
/// through; a lock update changes only the target, which is the root file.
#[cfg(unix)]
#[test]
fn a_symlinked_root_lock_is_compared_through_its_link() {
    let root = temp_git_repo("root-symlinked-lock");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::create_dir_all(root.join("locks")).expect("locks");
    fs::rename(root.join("Cargo.lock"), root.join("locks/Cargo.lock")).expect("move lock");
    std::os::unix::fs::symlink("locks/Cargo.lock", root.join("Cargo.lock")).expect("symlink");
    commit(&root, "init");
    git(&root, &["tag", "tm-cli/v0.1.0"]);
    fs::write(root.join("locks/Cargo.lock"), rusqlite_bumped_lock()).expect("lock");
    commit(&root, "fix(deps): refresh the lock");

    covered_by_update(
        &root,
        "HEAD~1",
        "tm-cli (cargo) (via tm-core, tm-store; locks/Cargo.lock: rusqlite)",
    );
}

/// Pointing `Cargo.lock` at another existing lock changes only the link, yet
/// cargo now builds from the other lock's rows.
#[cfg(unix)]
#[test]
fn retargeting_the_root_lock_link_is_a_lock_change() {
    let root = temp_git_repo("root-lock-retargeted");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::create_dir_all(root.join("locks")).expect("locks");
    fs::rename(root.join("Cargo.lock"), root.join("locks/old.lock")).expect("move lock");
    fs::write(root.join("locks/new.lock"), rusqlite_bumped_lock()).expect("new lock");
    std::os::unix::fs::symlink("locks/old.lock", root.join("Cargo.lock")).expect("symlink");
    commit(&root, "init");
    git(&root, &["tag", "tm-cli/v0.1.0"]);
    fs::remove_file(root.join("Cargo.lock")).expect("unlink");
    std::os::unix::fs::symlink("locks/new.lock", root.join("Cargo.lock")).expect("relink");
    commit(&root, "fix: use the new lock");

    covered_by_update(
        &root,
        "HEAD~1",
        "tm-cli (cargo) (via tm-core, tm-store; locks/new.lock: rusqlite)",
    );
}

/// An earlier commit is read through its own link: an edit to a lock that
/// link did not lead to then is no root-file change, whatever the link
/// leads to now.
#[cfg(unix)]
#[test]
fn an_earlier_commit_reads_the_root_lock_through_its_own_link() {
    let root = temp_git_repo("root-lock-history");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::create_dir_all(root.join("locks")).expect("locks");
    fs::rename(root.join("Cargo.lock"), root.join("locks/old.lock")).expect("move lock");
    fs::copy(root.join("locks/old.lock"), root.join("locks/new.lock")).expect("copy lock");
    std::os::unix::fs::symlink("locks/old.lock", root.join("Cargo.lock")).expect("symlink");
    commit(&root, "init");
    fs::write(root.join("locks/new.lock"), rusqlite_bumped_lock()).expect("edit unused");
    commit(&root, "fix: update the unused lock");
    fs::remove_file(root.join("Cargo.lock")).expect("unlink");
    std::os::unix::fs::symlink("locks/new.lock", root.join("Cargo.lock")).expect("relink");
    commit(&root, "chore: point the lock at the new one");

    // Read through today's link, the `fix:` would release `tm-cli` and a file
    // would be written.
    let (code, stdout, stderr) = oakum_exit(
        &root,
        &["generate", "--from", "HEAD~2", "--name", "history"],
    );
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(stderr.contains("no package bumps detected"), "{stderr}");
    assert!(!root.join(".changeset/history.md").exists());
}

/// A lock edited through the link of its day is a lock change, whatever lock
/// the link leads to now.
#[cfg(unix)]
#[test]
fn an_earlier_lock_edit_is_read_through_the_link_of_its_day() {
    let root = temp_git_repo("root-lock-earlier-target");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::create_dir_all(root.join("locks")).expect("locks");
    fs::rename(root.join("Cargo.lock"), root.join("locks/old.lock")).expect("move lock");
    std::os::unix::fs::symlink("locks/old.lock", root.join("Cargo.lock")).expect("symlink");
    commit(&root, "init");
    fs::write(root.join("locks/old.lock"), rusqlite_bumped_lock()).expect("lock");
    commit(&root, "fix(deps): refresh the lock");
    fs::write(root.join("locks/new.lock"), rusqlite_bumped_lock()).expect("new lock");
    fs::remove_file(root.join("Cargo.lock")).expect("unlink");
    std::os::unix::fs::symlink("locks/new.lock", root.join("Cargo.lock")).expect("relink");
    commit(&root, "chore: point the lock at the new one");

    // Read through today's link, the earlier commit would reach nothing and
    // `generate` would find no commit to account for.
    let (code, stdout, stderr) = oakum_exit(
        &root,
        &["generate", "--from", "HEAD~2", "--name", "history"],
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("1 commit(s) moved only dependencies"),
        "{stdout}{stderr}"
    );
    assert!(!root.join(".changeset/history.md").exists());
}

/// Retargeting a link along the lock's chain changes what cargo reads, though
/// neither the root link nor the lock it leads to changed.
#[cfg(unix)]
#[test]
fn retargeting_a_link_along_the_root_lock_chain_is_a_lock_change() {
    let root = temp_git_repo("root-lock-chain");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::create_dir_all(root.join("locks")).expect("locks");
    fs::rename(root.join("Cargo.lock"), root.join("locks/old.lock")).expect("move lock");
    fs::write(root.join("locks/new.lock"), rusqlite_bumped_lock()).expect("new lock");
    std::os::unix::fs::symlink("old.lock", root.join("locks/current.lock")).expect("inner link");
    std::os::unix::fs::symlink("locks/current.lock", root.join("Cargo.lock")).expect("symlink");
    commit(&root, "init");
    git(&root, &["tag", "tm-cli/v0.1.0"]);
    fs::remove_file(root.join("locks/current.lock")).expect("unlink");
    std::os::unix::fs::symlink("new.lock", root.join("locks/current.lock")).expect("relink");
    commit(&root, "fix: use the new lock");

    covered_by_update(
        &root,
        "HEAD~1",
        "tm-cli (cargo) (via tm-core, tm-store; locks/new.lock: rusqlite)",
    );
}

#[cfg(unix)]
#[test]
fn an_uncommitted_retarget_along_the_root_lock_chain_is_a_lock_change() {
    let root = temp_git_repo("root-lock-chain-worktree");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::create_dir_all(root.join("locks")).expect("locks");
    fs::rename(root.join("Cargo.lock"), root.join("locks/old.lock")).expect("move lock");
    fs::write(root.join("locks/new.lock"), rusqlite_bumped_lock()).expect("new lock");
    std::os::unix::fs::symlink("old.lock", root.join("locks/current.lock")).expect("inner link");
    std::os::unix::fs::symlink("locks/current.lock", root.join("Cargo.lock")).expect("symlink");
    commit(&root, "init");
    fs::remove_file(root.join("locks/current.lock")).expect("unlink");
    std::os::unix::fs::symlink("new.lock", root.join("locks/current.lock")).expect("relink");
    // A source edit keeps `tm-cli` uncovered, so the line lists what reached it.
    fs::write(root.join("tm-store/src/lib.rs"), "// edited\n").expect("edit");

    let (_, _, stderr) = oakum_exit(&root, &["check", "--from", "HEAD"]);
    assert!(
        stderr.contains(
            "tm-cli (cargo): changed (via tm-core, tm-store; locks/new.lock: rusqlite) outside `HEAD`"
        ),
        "{stderr}"
    );
}

/// A lock link git cannot follow on either side, which the diff does not name,
/// refuses nothing: the lock is gitignored, or the link is absolute.
#[cfg(unix)]
#[test]
fn an_unfollowable_root_lock_link_the_diff_does_not_name_refuses_nothing() {
    for absolute in [false, true] {
        let root = temp_git_repo(&format!("root-lock-unfollowable-{absolute}"));
        write_pinned_config(&root, BINARY_VERSION, "");
        tm_workspace(&root);
        fs::create_dir_all(root.join("locks")).expect("locks");
        fs::rename(root.join("Cargo.lock"), root.join("locks/real.lock")).expect("move lock");
        let target = if absolute {
            fs::canonicalize(root.join("locks/real.lock")).expect("absolute")
        } else {
            fs::write(root.join(".gitignore"), "locks/real.lock\n").expect("ignore");
            "locks/real.lock".into()
        };
        std::os::unix::fs::symlink(target, root.join("Cargo.lock")).expect("symlink");
        commit(&root, "init");
        fs::write(root.join("README.md"), "readme\n").expect("readme");
        commit(&root, "docs: readme");

        let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert_eq!(code, Some(0), "absolute={absolute}: {stdout}{stderr}");
        assert!(
            !stderr.contains("the working tree could not be checked"),
            "absolute={absolute}: {stderr}"
        );
    }
}

/// A merge carries no paths of its own, so a lock change the merged branch
/// made through the link is not the merge's.
#[cfg(unix)]
#[test]
fn a_merge_is_not_credited_with_the_merged_branch_lock_change() {
    let root = temp_git_repo("root-lock-merge");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::create_dir_all(root.join("locks")).expect("locks");
    fs::rename(root.join("Cargo.lock"), root.join("locks/Cargo.lock")).expect("move lock");
    std::os::unix::fs::symlink("locks/Cargo.lock", root.join("Cargo.lock")).expect("symlink");
    commit(&root, "init");
    git(&root, &["switch", "-q", "-c", "feat"]);
    fs::write(root.join("README.md"), "readme\n").expect("readme");
    commit(&root, "docs: readme");
    git(&root, &["switch", "-q", "-"]);
    fs::write(root.join("locks/Cargo.lock"), rusqlite_bumped_lock()).expect("lock");
    commit(&root, "chore(deps): refresh the lock");
    git(&root, &["switch", "-q", "feat"]);
    git(
        &root,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "fix: sync with main",
            "@{-1}",
        ],
    );

    // Credited with the merged lock change, the `fix:` merge would release
    // `tm-cli` and a file would be written.
    let (code, stdout, stderr) = oakum_exit(
        &root,
        &["generate", "--from", "HEAD^1~1", "--name", "merged"],
    );
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(stderr.contains("no package bumps detected"), "{stderr}");
    assert!(!root.join(".changeset/merged.md").exists());
}

/// A commit made while the lock link dangled on both sides reaches nothing
/// through it, so `generate` writes the history around it.
#[cfg(unix)]
#[test]
fn a_commit_while_the_root_lock_link_dangled_reaches_nothing_through_it() {
    let root = temp_git_repo("root-lock-dangled-history");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    commit(&root, "init");
    fs::create_dir_all(root.join("locks")).expect("locks");
    fs::rename(root.join("Cargo.lock"), root.join("locks/real.lock")).expect("move lock");
    std::os::unix::fs::symlink("locks/real.lock", root.join("Cargo.lock")).expect("symlink");
    git(&root, &["add", "-A", "Cargo.lock"]);
    git(&root, &["commit", "-q", "-m", "chore: link the lock"]);
    fs::write(root.join("README.md"), "readme\n").expect("readme");
    git(&root, &["add", "README.md"]);
    git(&root, &["commit", "-q", "-m", "fix: tweak the readme"]);
    commit(&root, "fix(tm-cli): add the lock");

    let (code, stdout, stderr) = oakum_exit(
        &root,
        &["generate", "--from", "HEAD~2", "--name", "history"],
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let body = fs::read_to_string(root.join(".changeset/history.md")).unwrap_or_default();
    assert!(body.contains("tm-cli: patch"), "{body}{stdout}{stderr}");
}

/// A lock link that dangles leaves the manifest's own link resolved.
#[cfg(unix)]
#[test]
fn a_dangling_lock_link_leaves_the_manifest_link_resolved() {
    let root = temp_git_repo("root-manifest-linked-lock-dangling");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::rename(root.join("Cargo.toml"), root.join("workspace.toml")).expect("move manifest");
    std::os::unix::fs::symlink("workspace.toml", root.join("Cargo.toml")).expect("symlink");
    fs::remove_file(root.join("Cargo.lock")).expect("drop lock");
    std::os::unix::fs::symlink("locks/missing.lock", root.join("Cargo.lock")).expect("dangling");
    commit(&root, "init");
    git(&root, &["tag", "tm-cli/v0.1.0"]);
    let manifest = replaced(TM_ROOT_MANIFEST, "version = \"0.31\"", "version = \"0.32\"");
    fs::write(root.join("workspace.toml"), manifest).expect("manifest");
    commit(&root, "fix(deps): update rusqlite");

    covered_by_update(
        &root,
        "HEAD~1",
        "tm-cli (cargo) (via tm-core, tm-store; workspace.toml: [workspace.dependencies] rusqlite)",
    );
}

/// The base reads its own link, so replacing the link with the lock itself
/// compares the two locks.
#[cfg(unix)]
#[test]
fn removing_the_root_lock_link_compares_through_the_base_link() {
    let root = temp_git_repo("root-lock-unlinked");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::create_dir_all(root.join("locks")).expect("locks");
    fs::rename(root.join("Cargo.lock"), root.join("locks/Cargo.lock")).expect("move lock");
    std::os::unix::fs::symlink("locks/Cargo.lock", root.join("Cargo.lock")).expect("symlink");
    commit(&root, "init");
    git(&root, &["tag", "tm-cli/v0.1.0"]);
    fs::remove_file(root.join("Cargo.lock")).expect("unlink");
    fs::remove_file(root.join("locks/Cargo.lock")).expect("old lock");
    fs::write(root.join("Cargo.lock"), rusqlite_bumped_lock()).expect("lock in place");
    commit(&root, "fix: keep the lock in place");

    covered_by_update(
        &root,
        "HEAD~1",
        "tm-cli (cargo) (via tm-core, tm-store; Cargo.lock: rusqlite)",
    );
}

/// Moving the lock behind a new link keeps its bytes; the base is read where
/// the lock sat then, so nothing changed.
#[cfg(unix)]
#[test]
fn moving_the_root_lock_behind_a_link_changes_nothing() {
    let root = temp_git_repo("root-lock-moved-behind-link");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    commit(&root, "init");
    git(&root, &["tag", "tm-cli/v0.1.0"]);
    fs::create_dir_all(root.join("locks")).expect("locks");
    fs::rename(root.join("Cargo.lock"), root.join("locks/Cargo.lock")).expect("move lock");
    std::os::unix::fs::symlink("locks/Cargo.lock", root.join("Cargo.lock")).expect("symlink");
    commit(&root, "fix: move the lock");

    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("coverage: no version-managed package changed"),
        "{stdout}{stderr}"
    );
}

/// `tm-core` also ships a git `tm-store` under another key. The walk ends at the
/// member `tm-store`, whose row that git declaration must not be read as.
#[test]
fn a_member_row_is_never_the_dependency_a_lock_change_reaches_by() {
    const GIT: &str = "git+https://example.invalid/tm-store.git?branch=main";
    let with_git_store = |lock: &str| {
        let lock = replaced(
            lock,
            "name = \"tm-core\"\nversion = \"0.1.0\"\ndependencies = [\n \"tm-store\",\n]",
            &format!(
                "name = \"tm-core\"\nversion = \"0.1.0\"\ndependencies = [\n \"tm-store 0.1.0\",\n \
                 \"tm-store 0.2.0 ({GIT}#cccccccccccccccccccccccccccccccccccccccc)\",\n]"
            ),
        );
        format!(
            "{lock}\n[[package]]\nname = \"tm-store\"\nversion = \"0.2.0\"\n\
             source = \"{GIT}#cccccccccccccccccccccccccccccccccccccccc\"\n"
        )
    };
    let root = temp_git_repo("root-member-row");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    let core_manifest = root.join("tm-core/Cargo.toml");
    let own = fs::read_to_string(&core_manifest).expect("tm-core");
    fs::write(
        &core_manifest,
        format!(
            "{own}tm-store-git = {{ package = \"tm-store\", git = \"https://example.invalid/tm-store.git\", branch = \"main\" }}\n"
        ),
    )
    .expect("tm-core");
    fs::write(root.join("Cargo.lock"), with_git_store(TM_LOCK)).expect("Cargo.lock");
    commit(&root, "init");
    fs::write(
        root.join("Cargo.lock"),
        with_git_store(&replaced(
            TM_LOCK,
            "name = \"libsqlite3-sys\"\nversion = \"0.28.0\"",
            "name = \"libsqlite3-sys\"\nversion = \"0.28.1\"",
        )),
    )
    .expect("Cargo.lock");
    commit(&root, "fix(deps): refresh the lock");
    covered_by_update(
        &root,
        "HEAD~1",
        "tm-cli (cargo) (via tm-core, tm-store; Cargo.lock: rusqlite)",
    );
}

/// A transitive row moving is named by the dependency `tm-store` declares.
#[test]
fn a_lock_only_change_reaches_the_package_that_ships_it() {
    let lock = replaced(
        TM_LOCK,
        "name = \"libsqlite3-sys\"\nversion = \"0.28.0\"",
        "name = \"libsqlite3-sys\"\nversion = \"0.28.1\"",
    );
    let root = tm_branch(
        "root-lock-only",
        "",
        TM_ROOT_MANIFEST,
        &lock,
        "fix(deps): refresh the lock",
    );
    covered_by_update(
        &root,
        "HEAD~1",
        "tm-cli (cargo) (via tm-core, tm-store; Cargo.lock: rusqlite)",
    );
}

#[test]
fn a_features_change_in_a_workspace_dependency_is_a_dependency_update() {
    let manifest = replaced(
        TM_ROOT_MANIFEST,
        "features = [\"bundled\"]",
        "features = [\"bundled\", \"functions\"]",
    );
    let root = tm_branch(
        "root-deps-features",
        "",
        &manifest,
        TM_LOCK,
        "fix(deps): enable rusqlite functions",
    );
    covered_by_update(
        &root,
        "HEAD~1",
        "tm-cli (cargo) (via tm-core, tm-store; Cargo.toml: [workspace.dependencies] rusqlite)",
    );
}

#[test]
fn a_profile_change_asks_every_managed_cargo_package() {
    let manifest = format!("{TM_ROOT_MANIFEST}\n[profile.release]\nlto = true\n");
    let root = tm_branch(
        "root-profile",
        "",
        &manifest,
        TM_LOCK,
        "fix: link-time optimization",
    );
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "tm-cli (cargo): changed (via Cargo.toml: [profile]) with no covering intent"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("tm-store"), "{stderr}");
}

#[test]
fn check_json_names_the_root_file_a_change_came_through() {
    let lock = replaced(
        TM_LOCK,
        "name = \"libsqlite3-sys\"\nversion = \"0.28.0\"",
        "name = \"libsqlite3-sys\"\nversion = \"0.28.1\"",
    );
    let root = tm_branch(
        "root-json",
        "",
        TM_ROOT_MANIFEST,
        &lock,
        "fix(deps): refresh the lock",
    );
    let changed = changed_row(&root, &["check", "--json", "--from", "HEAD~1"]);
    let row = changed
        .as_array()
        .expect("changed")
        .iter()
        .find(|row| row["name"] == "tm-cli")
        .unwrap_or_else(|| panic!("no tm-cli row: {changed}"));
    assert_eq!(
        row["via"],
        serde_json::json!([
            { "name": "tm-core", "ecosystem": "cargo" },
            { "name": "tm-store", "ecosystem": "cargo" },
        ]),
        "{row}"
    );
    assert_eq!(
        row["through"],
        serde_json::json!([{ "file": "Cargo.lock", "name": "rusqlite" }]),
        "{row}"
    );
}

/// A lock that cannot be read is a look that did not happen (ADR-0034), not
/// a lock with nothing in it.
#[test]
fn an_unparsable_base_lock_is_unverified() {
    let root = temp_git_repo("root-garbled-lock");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::write(root.join("Cargo.lock"), "[[package]\nname = ").expect("garbled lock");
    commit(&root, "init");
    fs::write(root.join("Cargo.lock"), TM_LOCK).expect("Cargo.lock");
    commit(&root, "fix(deps): regenerate the lock");
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("Cargo.lock"), "{stderr}");
}

/// `Cargo.lock` pins a git source with `#<commit>`, which the declared source
/// does not carry.
#[test]
fn a_git_dependency_moving_in_the_lock_is_a_dependency_update() {
    let lock = replaced(
        TM_LOCK,
        "#aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "#bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    );
    let root = tm_branch(
        "root-git-dep",
        "",
        TM_ROOT_MANIFEST,
        &lock,
        "fix(deps): update gitdep",
    );
    covered_by_update(
        &root,
        "HEAD~1",
        "tm-cli (cargo) (via tm-core, tm-store; Cargo.lock: gitdep)",
    );
}

/// `tempfile` is a dev-dependency of `tm-store`, which no release ships.
#[test]
fn a_dev_dependency_bump_asks_nothing() {
    let manifest = replaced(
        TM_ROOT_MANIFEST,
        "tempfile = \"3.10\"",
        "tempfile = \"3.11\"",
    );
    let lock = replaced(
        &replaced(
            TM_LOCK,
            "name = \"tempfile\"\nversion = \"3.10.0\"",
            "name = \"tempfile\"\nversion = \"3.11.0\"",
        ),
        "name = \"fastrand\"\nversion = \"2.0.0\"",
        "name = \"fastrand\"\nversion = \"2.1.0\"",
    );
    let root = tm_branch(
        "root-dev-dep",
        "",
        &manifest,
        &lock,
        "fix(deps): bump tempfile",
    );
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!stderr.contains("tm-cli"), "{stderr}");
    assert!(
        stdout.contains("coverage: no version-managed package changed"),
        "{stdout}"
    );
}

#[test]
fn workspace_metadata_asks_nothing() {
    let manifest = replaced(TM_ROOT_MANIFEST, "note = \"one\"", "note = \"two\"");
    let root = tm_branch(
        "root-metadata",
        "",
        &manifest,
        TM_LOCK,
        "fix: reword the tm note",
    );
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("coverage: no version-managed package changed"),
        "{stdout}"
    );
}

/// git reports the base's lock as missing, which is a side with no rows.
#[test]
fn a_lock_added_on_the_branch_counts_every_row() {
    let root = temp_git_repo("root-lock-added");
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::remove_file(root.join("Cargo.lock")).expect("no lock at the base");
    commit(&root, "init");
    fs::write(root.join("Cargo.lock"), TM_LOCK).expect("Cargo.lock");
    commit(&root, "fix(deps): commit the lock");
    covered_by_update(
        &root,
        "HEAD~1",
        "tm-cli (cargo) (via tm-core, tm-store; Cargo.lock: gitdep, rusqlite)",
    );
}

/// `tm-cli` inherits a `[workspace.dependencies]` path entry for `tm-core`,
/// written `{ path = "tm-core", <base> }` and then `<head>`.
fn path_entry_branch(label: &str, base: &str, head: &str, message: &str) -> Fixture {
    let entry = |rest: &str| {
        replaced(
            TM_ROOT_MANIFEST,
            "[workspace.dependencies]\n",
            &format!("[workspace.dependencies]\ntm-core = {{ path = \"tm-core\", {rest} }}\n"),
        )
    };
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, "");
    tm_workspace(&root);
    fs::write(root.join("Cargo.toml"), entry(base)).expect("root");
    let cli = root.join("tm-cli/Cargo.toml");
    let own = fs::read_to_string(&cli).expect("tm-cli");
    fs::write(
        &cli,
        replaced(
            &own,
            "tm-core = { path = \"../tm-core\" }",
            "tm-core.workspace = true",
        ),
    )
    .expect("tm-cli");
    commit(&root, "init");
    fs::write(root.join("Cargo.toml"), entry(head)).expect("root");
    commit(&root, message);
    root
}

/// An internal crate's entry is a path, which ships through the workspace
/// graph; its `version` key, which `version` rewrites, moves nothing.
#[test]
fn an_inherited_path_entry_asks_nothing() {
    let root = path_entry_branch(
        "root-path-pin",
        "version = \"0.1.0\"",
        "version = \"0.1\"",
        "fix: loosen the tm-core pin",
    );
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("coverage: no version-managed package changed"),
        "{stdout}"
    );
}

/// Features change what `tm-cli` compiles without touching the lock.
#[test]
fn a_path_entry_changed_beyond_its_version_asks_its_inheritors() {
    let root = path_entry_branch(
        "root-path-features",
        "version = \"0.1.0\"",
        "version = \"0.1.0\", default-features = false",
        "fix: drop tm-core's default features",
    );
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "tm-cli (cargo): changed (via Cargo.toml: [workspace.dependencies] tm-core) \
             with no covering intent"
        ),
        "{stderr}"
    );
}

/// What `version` writes at the root: `tm-cli`'s `Cargo.lock` row, and with
/// `version.workspace = true` the `[workspace.package]` version. A release pull
/// request carrying them asks nothing of the package it releases.
#[test]
fn a_version_commit_at_the_root_asks_nothing() {
    for (label, inherits) in [
        ("root-version-own", false),
        ("root-version-inherited", true),
    ] {
        let root = temp_git_repo(label);
        write_pinned_config(&root, BINARY_VERSION, "conventional-commits = false\n");
        tm_workspace(&root);
        let cli = root.join("tm-cli/Cargo.toml");
        let manifest_at = |version: &str| {
            if inherits {
                replaced(
                    TM_ROOT_MANIFEST,
                    "edition = \"2021\"",
                    &format!("edition = \"2021\"\nversion = \"{version}\""),
                )
            } else {
                TM_ROOT_MANIFEST.to_owned()
            }
        };
        let cli_at = |version: &str| {
            let own = fs::read_to_string(&cli).expect("tm-cli manifest");
            let line = if inherits {
                String::from("version.workspace = true")
            } else {
                format!("version = \"{version}\"")
            };
            replaced(&own, "version = \"0.1.0\"", &line)
        };
        fs::write(root.join("Cargo.toml"), manifest_at("0.1.0")).expect("root");
        let first = cli_at("0.1.0");
        fs::write(&cli, &first).expect("tm-cli");
        fs::write(
            root.join(".changeset/cli.md"),
            "---\ntm-cli: minor\n---\n\nA thing.\n",
        )
        .expect("bump file");
        commit(&root, "init");
        fs::remove_file(root.join(".changeset/cli.md")).expect("consume");
        fs::write(root.join("Cargo.toml"), manifest_at("0.2.0")).expect("root");
        if !inherits {
            fs::write(&cli, replaced(&first, "0.1.0", "0.2.0")).expect("tm-cli");
        }
        fs::write(
            root.join("tm-cli/CHANGELOG.md"),
            "# Changelog\n\n## 0.2.0\n",
        )
        .expect("changelog");
        fs::write(
            root.join("Cargo.lock"),
            replaced(
                TM_LOCK,
                "name = \"tm-cli\"\nversion = \"0.1.0\"",
                "name = \"tm-cli\"\nversion = \"0.2.0\"",
            ),
        )
        .expect("Cargo.lock");
        commit(&root, "chore(release): version packages");
        git(&root, &["tag", "tm-cli/v0.2.0"]);
        let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert_eq!(code, Some(0), "{label}: {stderr}");
        assert!(
            stdout.contains("coverage: no version-managed package changed"),
            "{label}: {stdout}"
        );
    }
}

fn root_package_repo(label: &str, config: &str) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, config);
    root_package_workspace(&root);
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    git(&root, &["tag", "util/v0.1.0"]);
    root
}

/// [`root_package_repo`] after `oakum version` consumed a bump file for both
/// packages, its writes and `extra` (appended to the root manifest) committed
/// as one commit and tagged.
fn root_package_versioned(label: &str, config: &str, extra: &str) -> Fixture {
    let root = root_package_repo(label, config);
    fs::write(
        root.join(".changeset/one.md"),
        "---\napp: minor\nutil: patch\n---\n\nA thing.\n",
    )
    .expect("bump file");
    commit(&root, "feat: a thing");
    let (code, _, stderr) = oakum_exit(&root, &["version"]);
    assert_eq!(code, Some(0), "{stderr}");
    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("root manifest");
    assert!(manifest.contains("version = \"0.2.0\""), "{manifest}");
    fs::write(root.join("Cargo.toml"), format!("{manifest}{extra}")).expect("root manifest");
    commit(&root, "chore(release): version packages");
    git(&root, &["tag", "app/v0.2.0"]);
    git(&root, &["tag", "util/v0.1.1"]);
    root
}

/// `version` writes the root package's `[package]` version and its
/// `[dependencies]` entry for `util`, and both packages' lock rows.
#[test]
fn a_version_commit_at_a_root_package_asks_nothing() {
    for config in ["", "conventional-commits = false\n"] {
        let root = root_package_versioned("root-package-version", config, "");
        let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
        assert_eq!(code, Some(0), "{config}: {stderr}");
        assert!(
            stdout.contains("coverage: no version-managed package changed"),
            "{config}: {stdout}"
        );
    }
}

/// The version commit's own writes at the root are excused, which must not
/// excuse a workspace setting riding along in the same file.
#[test]
fn a_workspace_setting_in_a_version_commit_asks_for_coverage() {
    let root = root_package_versioned(
        "root-package-version-profile",
        "conventional-commits = false\n",
        "\n[profile.release]\nlto = true\n",
    );
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(1), "{stderr}");
    for package in ["app", "util"] {
        assert!(
            stderr.contains(&format!(
                "{package} (cargo): changed (via Cargo.toml: [profile]) with no covering intent"
            )),
            "{stderr}"
        );
    }
}

/// `version` never writes `.yarnrc.yml`, so one riding along in a version
/// commit is a change like any other.
#[test]
fn a_yarnrc_in_a_version_commit_asks_for_coverage() {
    let root = root_package_repo(
        "root-package-version-yarnrc",
        "conventional-commits = false\n",
    );
    fs::write(
        root.join(".changeset/one.md"),
        "---\napp: minor\nutil: patch\n---\n\nA thing.\n",
    )
    .expect("bump file");
    commit(&root, "feat: a thing");
    let (code, _, stderr) = oakum_exit(&root, &["version"]);
    assert_eq!(code, Some(0), "{stderr}");
    fs::write(root.join(".yarnrc.yml"), "nodeLinker: node-modules\n").expect(".yarnrc.yml");
    commit(&root, "chore(release): version packages");
    git(&root, &["tag", "app/v0.2.0"]);
    git(&root, &["tag", "util/v0.1.1"]);
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("app (cargo): changed") && stderr.contains("with no covering intent"),
        "{stderr}"
    );
}

/// A member `helper 0.1.0` using `log 0.3`, and `cli` using a path crate
/// outside the workspace, `vendor/helper 0.2.0`, which uses `log 0.4`.
fn helper_twice_lock(cli: &str, outer_log: &str) -> String {
    format!(
        "version = 4\n\n\
         [[package]]\nname = \"cli\"\nversion = \"{cli}\"\ndependencies = [\n \"helper 0.2.0\",\n]\n\n\
         [[package]]\nname = \"helper\"\nversion = \"0.1.0\"\ndependencies = [\n \"log 0.3.9\",\n]\n\n\
         [[package]]\nname = \"helper\"\nversion = \"0.2.0\"\ndependencies = [\n \"log {outer_log}\",\n]\n\n\
         [[package]]\nname = \"log\"\nversion = \"0.3.9\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
         checksum = \"1111111111111111111111111111111111111111111111111111111111111111\"\n\n\
         [[package]]\nname = \"log\"\nversion = \"{outer_log}\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
         checksum = \"2222222222222222222222222222222222222222222222222222222222222222\"\n"
    )
}

fn helper_twice_repo(label: &str, config: &str) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, config);
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"cli\", \"helper\"]\nexclude = [\"vendor\"]\n",
    )
    .expect("root manifest");
    fs::write(
        root.join("Cargo.lock"),
        helper_twice_lock("0.1.0", "0.4.20"),
    )
    .expect("lock");
    for (dir, name, version, dependency) in [
        (
            "cli",
            "cli",
            "0.1.0",
            "helper = { path = \"../vendor/helper\" }",
        ),
        ("helper", "helper", "0.1.0", "log = \"0.3\""),
        ("vendor/helper", "helper", "0.2.0", "log = \"0.4\""),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).expect("src");
        fs::write(
            root.join(dir).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n\n\
                 [dependencies]\n{dependency}\n"
            ),
        )
        .expect("manifest");
        fs::write(root.join(dir).join("src/lib.rs"), "").expect("lib.rs");
    }
    commit(&root, "init");
    git(&root, &["tag", "cli/v0.1.0"]);
    git(&root, &["tag", "helper/v0.1.0"]);
    root
}

/// The walk passes through the path crate named like the member to `cli`.
#[test]
fn a_lock_change_under_a_path_crate_named_like_a_member_reaches_its_user() {
    let root = helper_twice_repo("helper-twice-walk", "");
    fs::write(
        root.join("Cargo.lock"),
        helper_twice_lock("0.1.0", "0.4.21"),
    )
    .expect("lock");
    commit(&root, "fix(deps): refresh the lock");
    covered_by_update(&root, "HEAD~1", "cli (cargo) (via Cargo.lock: helper)");
    let (_, stdout, _) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert!(!stdout.contains("helper (cargo)"), "{stdout}");
}

/// `version` moves `cli`'s row; the two `helper` rows, whose dependencies
/// differ, stay as they were.
#[test]
fn a_version_commit_beside_a_path_crate_named_like_a_member_asks_nothing() {
    let root = helper_twice_repo("helper-twice-version", "conventional-commits = false\n");
    fs::write(
        root.join(".changeset/one.md"),
        "---\ncli: minor\n---\n\nA thing.\n",
    )
    .expect("bump file");
    commit(&root, "add a bump file");
    let (code, _, stderr) = oakum_exit(&root, &["version"]);
    assert_eq!(code, Some(0), "{stderr}");
    commit(&root, "chore(release): version packages");
    git(&root, &["tag", "cli/v0.2.0"]);
    let lock = fs::read_to_string(root.join("Cargo.lock")).expect("lock");
    assert_eq!(lock, helper_twice_lock("0.2.0", "0.4.20"));
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("coverage: no version-managed package changed"),
        "{stdout}"
    );
}

fn dev_alias_repo(label: &str, root_package: bool) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, "");
    dev_alias_workspace(&root, root_package, "0.13", "0.13.0");
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    if root_package {
        git(&root, &["tag", "shell/v0.1.0"]);
    }
    root
}

/// [`dev_alias_workspace`] moved to `itertools 0.14` and committed, with
/// `shell` covered when the root `Cargo.toml` edit changes it by directory.
fn move_the_dev_alias(root: &Path, root_package: bool) {
    dev_alias_workspace(root, root_package, "0.14", "0.14.0");
    if root_package {
        fs::write(root.join(".changeset/shell.md"), "---\nshell: none\n---\n").expect("bump file");
    }
    commit(root, "fix(deps): move the dev alias to itertools 0.14");
}

/// The removed `itertools 0.13.0` row is the dev alias's at the base, though
/// no declaration today asks for 0.13.
#[test]
fn a_dev_alias_moving_a_major_beside_a_runtime_declaration_asks_nothing() {
    for root_package in [false, true] {
        let root = dev_alias_repo("dev-alias-major", root_package);
        move_the_dev_alias(&root, root_package);
        let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
        assert_eq!(code, Some(0), "root package {root_package}: {stderr}");
        assert!(
            !stdout.contains("app (cargo)") && !stderr.contains("app (cargo)"),
            "root package {root_package}: {stdout}{stderr}"
        );
    }
}

/// Which rows were `app`'s at the base is cargo's answer there, so a base
/// cargo cannot read is unverified, quoting cargo.
#[test]
fn a_base_member_manifest_that_does_not_parse_is_unverified() {
    for root_package in [false, true] {
        let root = dev_alias_repo("dev-alias-garbled", root_package);
        fs::write(root.join("app/Cargo.toml"), "[package\n").expect("garble");
        commit(&root, "chore: break app");
        fs::write(root.join(".changeset/app.md"), "---\napp: none\n---\n").expect("bump file");
        move_the_dev_alias(&root, root_package);
        let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
        assert_eq!(code, Some(2), "root package {root_package}: {stderr}");
        assert!(
            stderr.contains("unverified: cargo could not read the workspace at")
                && (stderr.contains("--> app/Cargo.toml:1:9")
                    || stderr.contains("--> app\\Cargo.toml:1:9"))
                && !stderr.contains("oakum-base-"),
            "root package {root_package}: {stderr}"
        );
    }
}

/// The member `helper` and the path crate `vendor/helper` both move version
/// and swap their picks of `itertools`, both of which stay locked; `cli`
/// ships the path crate's. The lock reaches `cli` directly, a shorter path
/// than through the path crate whose own `Cargo.toml` also changed.
#[test]
fn a_member_and_a_same_named_path_crate_swapping_picks_asks_the_path_crates_user() {
    let root = temp_git_repo("helper-swap");
    write_pinned_config(&root, BINARY_VERSION, "");
    helper_swap_workspace(&root, ("0.1.0", "0.13.0"), ("0.5.0", "0.14.0"));
    commit(&root, "init");
    git(&root, &["tag", "cli/v0.1.0"]);
    git(&root, &["tag", "helper/v0.1.0"]);
    helper_swap_workspace(&root, ("0.2.0", "0.14.0"), ("0.6.0", "0.13.0"));
    fs::write(
        root.join(".changeset/helper.md"),
        "---\nhelper: none\n---\n",
    )
    .expect("bump file");
    commit(&root, "fix(deps): swap the itertools picks");
    git(&root, &["tag", "helper/v0.2.0"]);
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "cli (cargo): changed (via helper; Cargo.lock: helper) with no covering intent"
        ),
        "{stderr}"
    );
}

/// At the base `tools/xt` is its own workspace, whose `[workspace.package]`
/// the root cannot answer; it was no member there, so it declares nothing.
#[test]
fn a_tool_that_was_its_own_workspace_at_the_base_joins_without_unverified() {
    let root = temp_git_repo("tool-joins");
    write_pinned_config(&root, BINARY_VERSION, "");
    tool_workspace(&root, false);
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    tool_workspace(&root, true);
    fs::write(root.join(".changeset/xt.md"), "---\nxt: none\n---\n").expect("bump file");
    commit(&root, "chore: bring xt into the workspace");
    git(&root, &["tag", "xt/v0.3.0"]);
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(!stderr.contains("unverified"), "{stderr}");
}

/// `corp` and `other` resolve from `.cargo/config.toml` at the base, so the
/// moved `shared` row is `other`'s, which `app` only tests with.
#[test]
fn a_dev_registry_bump_beside_a_runtime_registry_of_one_name_asks_nothing() {
    let root = temp_git_repo("two-registries");
    write_pinned_config(&root, BINARY_VERSION, "");
    two_registries_workspace(&root, "1.1.0");
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    two_registries_workspace(&root, "1.2.0");
    commit(&root, "fix(deps): move the dev registry's shared");
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        !stdout.contains("app (cargo)") && !stderr.contains("app (cargo)"),
        "{stdout}{stderr}"
    );
}

/// `app`'s registry declaration of `helper`, `[patch]`ed onto the member, is a
/// graph edge, so a change under `helper` reaches `app` through it, named by
/// `helper`'s own dependency: `log`, or `aho-corasick` above `memchr`.
#[test]
fn a_lock_change_under_a_member_patched_in_for_a_registry_dependency_reaches_its_user() {
    for root_package in [false, true] {
        for ((from, to), named) in [
            (PATCHED_HELPER_LOG_0_4_35, "log"),
            (PATCHED_HELPER_MEMCHR_2_8_3, "aho-corasick"),
        ] {
            let root = temp_git_repo("patched-helper");
            write_pinned_config(&root, BINARY_VERSION, "");
            patched_helper_workspace(&root, root_package);
            commit(&root, "init");
            git(&root, &["tag", "app/v0.1.0"]);
            fs::write(
                root.join("Cargo.lock"),
                replaced(PATCHED_HELPER_LOCK, from, to),
            )
            .expect("lock");
            commit(&root, "fix(deps): refresh the lock");
            // A root package holding the lock is reached by its rows, as any
            // other package is (ADR-0040).
            covered_by_update(
                &root,
                "HEAD^",
                &format!("app (cargo) (via helper; Cargo.lock: {named})"),
            );
        }
    }
}

/// Cargo.lock goes unread to tell whether the `[patch]` won, so a lock added
/// with a registry `helper` under `app` names it, as for an unpatched
/// declaration.
#[test]
fn a_lock_adding_a_registry_row_for_a_patched_declaration_names_it() {
    let root = temp_git_repo("patched-helper-registry-row");
    write_pinned_config(&root, BINARY_VERSION, "");
    patched_helper_workspace(&root, false);
    fs::remove_file(root.join("Cargo.lock")).expect("no lock");
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    let registry_helper = "[[package]]\nname = \"helper\"\nversion = \"0.1.9\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
         checksum = \"9999999999999999999999999999999999999999999999999999999999999999\"\n\n\
         [[package]]\nname = \"log\"";
    let lock = replaced(
        &replaced(
            PATCHED_HELPER_LOCK,
            "name = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"helper\",",
            "name = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"helper 0.1.9\",",
        ),
        "[[package]]\nname = \"log\"",
        registry_helper,
    );
    fs::write(root.join("Cargo.lock"), lock).expect("lock");
    commit(&root, "fix(deps): refresh the lock");

    covered_by_update(
        &root,
        "HEAD^",
        "app (cargo) (via Cargo.lock: aho-corasick, helper, log)",
    );
}

#[test]
fn an_edit_to_a_member_patched_in_for_a_registry_dependency_asks_its_user() {
    let root = temp_git_repo("patched-helper-edit");
    write_pinned_config(&root, BINARY_VERSION, "");
    patched_helper_workspace(&root, false);
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    fs::write(root.join("helper/src/lib.rs"), "pub fn helps() {}\n").expect("edit");
    commit(&root, "fix: help more");

    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("app (cargo): changed (via helper) with no covering intent"),
        "{stderr}"
    );
}

/// The declaration `app` inherits from `[workspace.dependencies]` is still
/// the root's, though the `[patch]` makes it an edge.
#[test]
fn an_inherited_declaration_patched_onto_a_member_still_reaches_its_user() {
    let root = temp_git_repo("patched-helper-inherited");
    write_pinned_config(&root, BINARY_VERSION, "");
    patched_helper_workspace(&root, false);
    let workspace = |helper: &str| {
        format!(
            "[workspace]\nresolver = \"2\"\nmembers = [\"app\", \"helper\"]\n\n\
             [workspace.dependencies]\nhelper = {helper}\n\n\
             [patch.crates-io]\nhelper = {{ path = \"helper\" }}\n"
        )
    };
    fs::write(root.join("Cargo.toml"), workspace("\"0.1\"")).expect("root");
    let app = fs::read_to_string(root.join("app/Cargo.toml")).expect("app");
    fs::write(
        root.join("app/Cargo.toml"),
        app.replace("helper = \"0.1\"", "helper.workspace = true"),
    )
    .expect("app");
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    fs::write(
        root.join("Cargo.toml"),
        workspace("{ version = \"0.1\", features = [] }"),
    )
    .expect("root");
    commit(&root, "fix: name helper's features");

    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("app (cargo): changed (via Cargo.toml: [workspace.dependencies] helper)"),
        "{stderr}"
    );
}

/// A hand edit moving an inherited requirement onto the patched member, which
/// switches the crate cargo builds, is no `version` retarget, so it reaches
/// `app`; with no lock committed, nothing else does.
#[test]
fn a_hand_edit_moving_a_patched_requirement_onto_the_member_reaches_its_user() {
    // The last two spell what `version` writes, from a range the member missed.
    for (member, from, to) in [
        ("0.2.0", "\"0.1\"", "\"0.2\""),
        ("0.1.0", "\"1\"", "\"0.1\""),
        ("0.2.0", "\"0.1\"", "\"^0.2.0\""),
        ("0.1.0", "\"1\"", "\"^0.1.0\""),
        // What `version` writes, though the member's version did not move.
        ("0.2.0", "\">=0.1\"", "\">=0.2.0\""),
    ] {
        let root = temp_git_repo("patched-helper-hand-edit");
        write_pinned_config(&root, BINARY_VERSION, "");
        patched_helper_workspace(&root, false);
        fs::remove_file(root.join("Cargo.lock")).expect("no lock");
        fs::write(root.join(".gitignore"), "Cargo.lock\n").expect("ignore");
        let workspace = |helper: &str| {
            format!(
                "[workspace]\nresolver = \"2\"\nmembers = [\"app\", \"helper\"]\n\n\
                 [workspace.dependencies]\nhelper = {helper}\n\n\
                 [patch.crates-io]\nhelper = {{ path = \"helper\" }}\n"
            )
        };
        fs::write(root.join("Cargo.toml"), workspace(from)).expect("root");
        let app = fs::read_to_string(root.join("app/Cargo.toml")).expect("app");
        fs::write(
            root.join("app/Cargo.toml"),
            app.replace("helper = \"0.1\"", "helper.workspace = true"),
        )
        .expect("app");
        let helper = fs::read_to_string(root.join("helper/Cargo.toml")).expect("helper");
        fs::write(
            root.join("helper/Cargo.toml"),
            helper.replace("version = \"0.1.0\"", &format!("version = \"{member}\"")),
        )
        .expect("helper");
        commit(&root, "init");
        git(&root, &["tag", "app/v0.1.0"]);
        fs::write(root.join("Cargo.toml"), workspace(to)).expect("root");
        commit(&root, "fix: build the member");

        let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
        let case = format!("{from} -> {to}");
        assert_eq!(code, Some(1), "{case}: {stderr}");
        assert!(
            stderr
                .contains("app (cargo): changed (via Cargo.toml: [workspace.dependencies] helper)"),
            "{case}: {stderr}"
        );
    }
}

/// `helper`'s own manifest changed, so whether it moved only dependencies is
/// read from both sides; one that does not parse leaves that unknown.
#[test]
fn a_member_manifest_unparseable_at_the_base_leaves_coverage_unverified() {
    let root = temp_git_repo("patched-helper-garbled-base");
    write_pinned_config(&root, BINARY_VERSION, "");
    patched_helper_workspace(&root, false);
    let helper = fs::read_to_string(root.join("helper/Cargo.toml")).expect("helper");
    fs::write(root.join("helper/Cargo.toml"), "this is [not toml").expect("garble");
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    fs::write(root.join("helper/Cargo.toml"), helper).expect("repair");
    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("root");
    fs::write(
        root.join("Cargo.toml"),
        format!("{manifest}\n[workspace.metadata.notes]\nowner = \"me\"\n"),
    )
    .expect("root");
    commit(&root, "fix: repair helper");

    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(2), "{stdout}{stderr}");
    assert!(
        stderr
            .contains("unverified: `helper/Cargo.toml` cannot be compared (base side is not TOML"),
        "{stderr}"
    );
}

/// `version` retargets the inherited requirement in the root; that write is
/// its own, so the version commit asks nothing more of `app`.
#[test]
fn a_version_commit_retargeting_an_inherited_patched_requirement_asks_nothing() {
    // With no lock committed, only the root `Cargo.toml` changes.
    for locked in [true, false] {
        let root = temp_git_repo(&format!("patched-helper-inherited-version-{locked}"));
        write_pinned_config(&root, BINARY_VERSION, "conventional-commits = false\n");
        patched_helper_workspace(&root, false);
        if !locked {
            fs::remove_file(root.join("Cargo.lock")).expect("no lock");
            fs::write(root.join(".gitignore"), "Cargo.lock\n").expect("ignore");
        }
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"app\", \"helper\"]\n\n\
             [workspace.dependencies]\nhelper = \"0.1\"\n\n\
             [patch.crates-io]\nhelper = { path = \"helper\" }\n",
        )
        .expect("root");
        let app = fs::read_to_string(root.join("app/Cargo.toml")).expect("app");
        fs::write(
            root.join("app/Cargo.toml"),
            app.replace("helper = \"0.1\"", "helper.workspace = true"),
        )
        .expect("app");
        let helper = fs::read_to_string(root.join("helper/Cargo.toml")).expect("helper");
        fs::write(
            root.join("helper/Cargo.toml"),
            helper.replace("publish = false\n", ""),
        )
        .expect("helper");
        commit(&root, "init");
        git(&root, &["tag", "app/v0.1.0"]);
        git(&root, &["tag", "helper/v0.1.0"]);
        support::repo_files::write_changeset(&root, "helper", "minor");
        commit(&root, "feat(helper): help more");
        let (code, _, stderr) = oakum_exit(&root, &["version"]);
        assert_eq!(code, Some(0), "locked={locked}: {stderr}");
        let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("root");
        assert!(manifest.contains("helper = \"^0.2.0\""), "{manifest}");
        commit(&root, "chore(release): version packages");

        // The version pull request's range is the version commit alone. Tags
        // come with the release; only coverage is this test's question.
        let (_, stdout, stderr) =
            oakum_exit(&root, &["check", "--strict", "--from", "HEAD^", "--json"]);
        let report = crate::support::output_schema::check_report(&stdout);
        let coverage = report["looks"]
            .as_array()
            .and_then(|looks| looks.iter().find(|look| look["look"] == "coverage"))
            .expect("coverage look");
        assert_eq!(
            coverage["outcome"], "ok",
            "locked={locked}: {coverage}{stderr}"
        );
    }
}

/// Renovate bumping a registry dependency of the root package itself.
#[test]
fn a_releaseless_dependency_commit_covers_a_root_package_change() {
    let root = root_package_repo("root-package-chore", "");
    fs::write(
        root.join("Cargo.toml"),
        replaced(
            ROOT_PACKAGE_MANIFEST,
            "log = \"0.4.20\"",
            "log = \"0.4.21\"",
        ),
    )
    .expect("manifest");
    fs::write(
        root.join("Cargo.lock"),
        replaced(
            &replaced(
                ROOT_PACKAGE_LOCK,
                "version = \"0.4.20\"",
                "version = \"0.4.21\"",
            ),
            "1111111111111111111111111111111111111111111111111111111111111111",
            "2222222222222222222222222222222222222222222222222222222222222222",
        ),
    )
    .expect("lock");
    commit(&root, "chore(deps): update rust crate log to 0.4.21");
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains(
            "coverage: covered by a dependency update: app (cargo) (via Cargo.lock: log)"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("coverage: 1 changed package(s), 1 covered"),
        "{stdout}"
    );
}

/// A private root and three tagged members: `app` takes `left-pad` from the
/// default catalog at runtime, `tool` only as a devDependency, and `lib`
/// takes `is-odd` from a named one. `catalog` is `pnpm-workspace.yaml`'s
/// catalog section.
fn catalog_workspace(label: &str, catalog: &str) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, "");
    fs::write(
        root.join("package.json"),
        "{\"name\":\"root\",\"private\":true}\n",
    )
    .expect("root");
    fs::write(
        root.join("pnpm-workspace.yaml"),
        format!("packages:\n  - 'packages/*'\n{catalog}"),
    )
    .expect("workspace");
    for (name, section, dependency, spec) in [
        ("app", "dependencies", "left-pad", "catalog:"),
        ("tool", "devDependencies", "left-pad", "catalog:"),
        ("lib", "dependencies", "is-odd", "catalog:old"),
    ] {
        fs::create_dir_all(root.join("packages").join(name)).expect("member");
        fs::write(
            root.join("packages").join(name).join("package.json"),
            format!(
                "{{\"name\":\"{name}\",\"version\":\"1.0.0\",\"{section}\":{{\"{dependency}\":\"{spec}\"}}}}\n"
            ),
        )
        .expect("manifest");
    }
    commit(&root, "init");
    for name in ["app", "tool", "lib"] {
        git(&root, &["tag", &format!("{name}/v1.0.0")]);
    }
    root
}

const CATALOG: &str = "catalog:\n  left-pad: ^1.0.0\ncatalogs:\n  old:\n    is-odd: ^3.0.0\n";

/// A base catalog the blob-filtered clone lacks is unread, not an empty one
/// whose every entry the branch added.
#[test]
fn a_base_catalog_a_blob_filtered_clone_lacks_is_unread() {
    let root = catalog_workspace("catalog-partial", CATALOG);
    git(&root, &["checkout", "-q", "-b", "feat"]);
    fs::write(
        root.join("pnpm-workspace.yaml"),
        "packages:\n  - 'packages/*'\ncatalog:\n  left-pad: ^1.3.0\ncatalogs:\n  old:\n    is-odd: ^3.0.0\n",
    )
    .expect("bump");
    commit(&root, "fix: bump left-pad");
    git(&root, &["config", "uploadpack.allowFilter", "true"]);
    let clone = root.join("partial");
    git(
        &root,
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            "--no-checkout",
            &format!("file://{}", root.display()),
            clone.to_str().expect("utf-8 path"),
        ],
    );
    git(&clone, &["checkout", "-q", "feat"]);
    let packs = || {
        fs::read_dir(clone.join(".git/objects/pack"))
            .expect("packs")
            .count()
    };
    let before = packs();
    let (code, _, stderr) = oakum_exit(&clone, &["check", "--strict", "--from", "origin/main"]);
    assert_eq!(packs(), before, "check fetched objects: {stderr}");
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("`pnpm-workspace.yaml` at ") && !stderr.contains("is-odd"),
        "{stderr}"
    );
}

/// ADR-0039: a moved catalog entry reaches the members that take it at
/// runtime, and only those.
#[test]
fn a_catalog_entry_reaches_the_members_that_ship_it() {
    let root = catalog_workspace("catalog-reach", CATALOG);
    fs::write(
        root.join("pnpm-workspace.yaml"),
        "packages:\n  - 'packages/*'\ncatalog:\n  left-pad: ^1.3.0\ncatalogs:\n  old:\n    is-odd: ^3.0.0\n",
    )
    .expect("bump");
    commit(&root, "fix: bump left-pad");

    covered_by_update(
        &root,
        "HEAD~1",
        "app (npm) (via pnpm-workspace.yaml: left-pad)",
    );
    let (_, stdout, _) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert!(!stdout.contains("tool (npm)"), "{stdout}");
    assert!(!stdout.contains("lib (npm)"), "{stdout}");
    let changed = changed_row(&root, &["check", "--json", "--from", "HEAD~1"]);
    assert_eq!(
        changed[0]["through"],
        serde_json::json!([{ "file": "pnpm-workspace.yaml", "name": "left-pad" }]),
        "{changed}"
    );
}

#[test]
fn an_uncommitted_catalog_entry_reaches_the_members_that_ship_it() {
    let root = catalog_workspace("catalog-worktree", CATALOG);
    fs::write(
        root.join("pnpm-workspace.yaml"),
        "packages:\n  - 'packages/*'\ncatalog:\n  left-pad: ^1.0.0\ncatalogs:\n  old:\n    is-odd: ^3.1.0\n",
    )
    .expect("bump");
    // A source edit keeps `lib` uncovered, so the line lists what reached it.
    fs::write(root.join("packages/lib/index.js"), "// edited\n").expect("edit");

    let (_, _, stderr) = oakum_exit(&root, &["check", "--from", "HEAD"]);
    assert!(
        stderr.contains("lib (npm): changed (via pnpm-workspace.yaml: is-odd) outside `HEAD`"),
        "{stderr}"
    );
    assert!(!stderr.contains("app (npm)"), "{stderr}");
}

/// The pin `version` retargets, by key or `npm:` alias and in any operator it
/// keeps, asks nothing of its takers in the version commit.
#[test]
fn a_version_commit_moving_a_catalog_pin_asks_nothing() {
    for (label, key, before, after) in [
        ("alias", "pad", "npm:lib@^1.0.0", "npm:lib@^1.1.0"),
        ("key", "lib", "^1.0.0", "^1.1.0"),
        ("alias-above", "pad", "npm:lib@>0.9.0", "npm:lib@>=1.1.0"),
        ("key-below", "lib", "<2.0.0", "<2.0.0"),
    ] {
        let root = catalog_workspace(
            &format!("catalog-version-{label}"),
            &format!("{CATALOG}    {key}: {before}\n"),
        );
        fs::write(
            root.join("packages/app/package.json"),
            format!("{{\"name\":\"app\",\"version\":\"1.0.0\",\"dependencies\":{{\"left-pad\":\"catalog:\",\"{key}\":\"catalog:old\"}}}}\n"),
        )
        .expect("app takes the pin");
        commit(&root, "chore: take the pin from the catalog");
        fs::write(
            root.join(".changeset/lib.md"),
            "---\nlib: minor\n---\n\nnew\n",
        )
        .expect("bump");
        commit(&root, "feat(lib): new");
        let (code, _, stderr) = oakum_exit(&root, &["version"]);
        assert_eq!(code, Some(0), "{label}: {stderr}");
        let catalog = fs::read_to_string(root.join("pnpm-workspace.yaml")).expect("catalog");
        assert!(
            catalog.contains(&format!("{key}: {after}")),
            "{label}: {catalog}"
        );
        commit(&root, "Version Packages");

        let (_, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert!(
            !stderr.contains("via pnpm-workspace.yaml"),
            "{label}: {stderr}"
        );
    }
}

/// An alias moved onto or off a member, or onto a range the member's version
/// does not meet, installs another package, which `version` never writes.
#[test]
fn a_catalog_alias_repointed_by_hand_reaches_its_takers() {
    for (label, before, after) in [
        ("off-member", "npm:lib@^1.0.0", "npm:left-pad@^1.0.0"),
        ("onto-member", "npm:left-pad@^1.0.0", "npm:lib@^1.0.0"),
        ("out-of-range", "npm:lib@^9.0.0", "npm:lib@^10.0.0"),
    ] {
        let root = catalog_workspace(
            &format!("catalog-repoint-{label}"),
            &format!("{CATALOG}    pad: {before}\n"),
        );
        fs::write(
            root.join("packages/app/package.json"),
            "{\"name\":\"app\",\"version\":\"1.0.0\",\"dependencies\":{\"left-pad\":\"catalog:\",\"pad\":\"catalog:old\"}}\n",
        )
        .expect("app takes pad");
        commit(&root, "chore: take pad from the catalog");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            format!("packages:\n  - 'packages/*'\n{CATALOG}    pad: {after}\n"),
        )
        .expect("repoint");
        commit(&root, "fix: repoint pad");

        let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert_eq!(code, Some(1), "{label}: {stderr}");
        assert!(
            stderr.contains("app (npm): changed (via pnpm-workspace.yaml: pad)"),
            "{label}: {stderr}"
        );
    }
}

/// A member's pin moved by hand, even within the member's version, changes
/// the range its takers publish; only the retarget `version` writes asks
/// nothing.
#[test]
fn a_member_pin_edited_by_hand_reaches_its_takers() {
    let root = catalog_workspace("catalog-member-pin", &format!("{CATALOG}    lib: ^1.0.0\n"));
    fs::write(
        root.join("packages/app/package.json"),
        "{\"name\":\"app\",\"version\":\"1.0.0\",\"dependencies\":{\"left-pad\":\"catalog:\",\"lib\":\"catalog:old\"}}\n",
    )
    .expect("app takes lib");
    commit(&root, "chore: take lib from the catalog");
    fs::write(
        root.join("pnpm-workspace.yaml"),
        format!("packages:\n  - 'packages/*'\n{CATALOG}    lib: ~1.0.0\n"),
    )
    .expect("repin");
    commit(&root, "fix: pin lib");

    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("app (npm): changed (via pnpm-workspace.yaml: lib)"),
        "{stderr}"
    );
}

/// A catalog the earlier side cannot read is `unverified`, never "nothing
/// changed".
#[test]
fn a_catalog_that_does_not_parse_at_the_base_is_unverified() {
    let root = catalog_workspace(
        "catalog-garbled",
        "catalog:\n  left-pad: ^1.0.0\ncatalogs:\n  default:\n    left-pad: ^1.0.0\n  old:\n    is-odd: ^3.0.0\n",
    );
    fs::write(
        root.join("pnpm-workspace.yaml"),
        format!("packages:\n  - 'packages/*'\n{CATALOG}"),
    )
    .expect("repair");
    commit(&root, "fix: one default");

    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("`pnpm-workspace.yaml` does not parse at the base of the comparison"),
        "{stderr}"
    );
}

const LOCKED: &str = "lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

importers:

  .: {}

  packages/cli:
    dependencies:
      lib:
        specifier: workspace:^
        version: link:../lib

  packages/lib:
    dependencies:
      is-odd:
        specifier: ^3.0.0
        version: 3.0.1

  packages/web:
    dependencies:
      is-even:
        specifier: 1.0.0
        version: 1.0.0
    devDependencies:
      is-odd:
        specifier: ^3.0.0
        version: 3.0.1

packages:

  is-even@1.0.0:
    resolution: {integrity: sha512-even}

  is-number@6.0.0:
    resolution: {integrity: sha512-six}

  is-odd@3.0.1:
    resolution: {integrity: sha512-odd}

snapshots:

  is-even@1.0.0: {}

  is-number@6.0.0: {}

  is-odd@3.0.1:
    dependencies:
      is-number: 6.0.0
";

/// `cli` has a `bin` and ships `lib`, which takes `is-odd` at runtime; `web`
/// is a library taking `is-even` at runtime and `is-odd` only in development.
/// Tagged with `base` as its lockfile, which alone changes to `lock` in one
/// commit.
fn locked_workspace(label: &str, config: &str, base: &str, lock: &str) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, config);
    fs::write(
        root.join("package.json"),
        "{\"name\":\"root\",\"private\":true}\n",
    )
    .expect("root");
    fs::write(
        root.join("pnpm-workspace.yaml"),
        "packages:\n  - 'packages/*'\n",
    )
    .expect("workspace");
    for (name, manifest) in [
        (
            "cli",
            r#"{"name":"cli","version":"1.0.0","bin":{"cli":"index.js"},"dependencies":{"lib":"workspace:^"}}"#,
        ),
        (
            "lib",
            r#"{"name":"lib","version":"1.0.0","dependencies":{"is-odd":"^3.0.0"}}"#,
        ),
        (
            "web",
            r#"{"name":"web","version":"1.0.0","dependencies":{"is-even":"1.0.0"},"devDependencies":{"is-odd":"^3.0.0"}}"#,
        ),
    ] {
        fs::create_dir_all(root.join("packages").join(name)).expect("member");
        fs::write(
            root.join("packages").join(name).join("package.json"),
            format!("{manifest}\n"),
        )
        .expect("manifest");
    }
    fs::write(root.join("pnpm-lock.yaml"), base).expect("lock");
    commit(&root, "init");
    for name in ["cli", "lib", "web"] {
        git(&root, &["tag", &format!("{name}/v1.0.0")]);
    }
    if lock != base {
        fs::write(root.join("pnpm-lock.yaml"), lock).expect("lock change");
        commit(&root, "fix(deps): refresh the lock");
    }
    root
}

/// ADR-0039: a lockfile entry reaches only the packages that build it in. A
/// library publishes no lockfile, so `lib` and `web` are not asked; `cli`'s
/// `bin` is.
#[test]
fn a_lock_entry_reaches_only_the_packages_that_build_it_in() {
    let root = locked_workspace(
        "lock-reach",
        "",
        LOCKED,
        &LOCKED.replace("sha512-six", "sha512-six-again"),
    );
    covered_by_update(&root, "HEAD~1", "cli (npm) (via pnpm-lock.yaml: is-odd)");
    let (_, stdout, _) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert!(!stdout.contains("lib (npm)"), "{stdout}");
    assert!(!stdout.contains("web (npm)"), "{stdout}");
}

/// `locked_workspace` with the workspace and its lockfile in `js/` and every
/// member outside it, under `packages/`: pnpm keys those importers
/// `../packages/<name>`. Returns the repository; oakum runs in `js/`.
fn outside_locked_workspace(label: &str, config: &str, change: (&str, &str)) -> Fixture {
    let root = temp_git_repo(label);
    let js = root.join("js");
    fs::create_dir_all(&js).expect("js");
    write_pinned_config(&root, BINARY_VERSION, config);
    fs::write(
        js.join("package.json"),
        "{\"name\":\"root\",\"private\":true}\n",
    )
    .expect("root");
    fs::write(
        js.join("pnpm-workspace.yaml"),
        "packages:\n  - '../packages/*'\n",
    )
    .expect("workspace");
    for (name, manifest) in [
        (
            "cli",
            r#"{"name":"cli","version":"1.0.0","bin":{"cli":"index.js"},"dependencies":{"lib":"workspace:^"}}"#,
        ),
        (
            "lib",
            r#"{"name":"lib","version":"1.0.0","dependencies":{"is-odd":"^3.0.0"}}"#,
        ),
    ] {
        fs::create_dir_all(root.join("packages").join(name)).expect("member");
        fs::write(
            root.join("packages").join(name).join("package.json"),
            format!("{manifest}\n"),
        )
        .expect("manifest");
    }
    let base = LOCKED
        .replace("\n  packages/", "\n  ../packages/")
        .replace(
            "\n  ../packages/web:\n    dependencies:\n      is-even:\n        specifier: 1.0.0\n        version: 1.0.0\n    devDependencies:\n      is-odd:\n        specifier: ^3.0.0\n        version: 3.0.1\n",
            "",
        );
    assert!(base.contains("\n  ../packages/lib:\n"), "{base}");
    assert!(!base.contains("packages/web"), "{base}");
    fs::write(js.join("pnpm-lock.yaml"), &base).expect("lock");
    commit(&root, "init");
    for name in ["cli", "lib"] {
        git(&root, &["tag", &format!("{name}/v1.0.0")]);
    }
    fs::write(js.join("pnpm-lock.yaml"), base.replace(change.0, change.1)).expect("lock change");
    commit(&root, "fix(deps): refresh the lock");
    root
}

/// A member outside the lockfile's directory is reached through its
/// `../` importer key, under either `dependency-updates`.
#[test]
fn a_lock_entry_reaches_a_member_outside_the_lockfiles_directory() {
    for (label, config) in [
        ("lock-reach-outside", ""),
        (
            "lock-reach-outside-release",
            "dependency-updates = \"release\"\n",
        ),
    ] {
        let root = outside_locked_workspace(label, config, ("sha512-six", "sha512-six-again"));
        covered_by_update(
            &root.join("js"),
            "HEAD~1",
            "cli (npm) (via js/pnpm-lock.yaml: is-odd)",
        );
    }
}

/// A `link:` from a member outside the lockfile's directory back into it
/// resolves from that directory, so a change below the project it reaches
/// still reaches the member.
#[test]
fn a_link_back_into_the_lockfiles_directory_carries_a_lock_change_up() {
    let root = temp_git_repo("lock-link-into-dir");
    let js = root.join("js");
    fs::create_dir_all(js.join("lib")).expect("lib");
    fs::create_dir_all(root.join("packages/cli")).expect("cli");
    write_pinned_config(&root, BINARY_VERSION, "dependency-updates = \"release\"\n");
    fs::write(
        js.join("package.json"),
        "{\"name\":\"root\",\"private\":true}\n",
    )
    .expect("root");
    fs::write(
        js.join("pnpm-workspace.yaml"),
        "packages:\n  - '../packages/*'\n  - 'lib'\n",
    )
    .expect("workspace");
    fs::write(
        root.join("packages/cli/package.json"),
        "{\"name\":\"cli\",\"version\":\"1.0.0\",\"bin\":{\"cli\":\"index.js\"},\"dependencies\":{\"lib\":\"workspace:*\"}}\n",
    )
    .expect("cli");
    fs::write(
        js.join("lib/package.json"),
        "{\"name\":\"lib\",\"private\":true,\"dependencies\":{\"is-odd\":\"^3.0.0\"}}\n",
    )
    .expect("lib");
    let lock = "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .: {}\n\n  ../packages/cli:\n    dependencies:\n      lib:\n        specifier: workspace:*\n        version: link:../../js/lib\n\n  lib:\n    dependencies:\n      is-odd:\n        specifier: ^3.0.0\n        version: 3.0.1\n\npackages:\n\n  is-odd@3.0.1:\n    resolution: {integrity: sha512-odd}\n\nsnapshots:\n\n  is-odd@3.0.1: {}\n";
    fs::write(js.join("pnpm-lock.yaml"), lock).expect("lock");
    commit(&root, "init");
    git(&root, &["tag", "cli/v1.0.0"]);
    fs::write(js.join("pnpm-lock.yaml"), lock.replace("3.0.1", "3.0.2")).expect("lock");
    commit(&root, "fix(deps): refresh the lock");
    covered_by_update(
        &js,
        "HEAD~1",
        "cli (npm) (via js/pnpm-lock.yaml: lib > is-odd)",
    );
}

/// Under `"release"`, `version` releases the reached member and names what
/// moved under its `../` importer.
#[test]
fn a_lock_entry_releases_a_member_outside_the_lockfiles_directory() {
    let root = outside_locked_workspace(
        "lock-release-outside",
        "dependency-updates = \"release\"\nexclude = [\"lib\"]\n",
        (
            "        specifier: ^3.0.0\n        version: 3.0.1",
            "        specifier: ^3.0.0\n        version: 3.0.2",
        ),
    );
    let js = root.join("js");
    let (code, stdout, stderr) = oakum_exit(&js, &["status", "--json"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let report = crate::support::output_schema::release_state(&stdout);
    let planned: Vec<&str> = report["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .map(|package| package["name"].as_str().expect("name"))
        .collect();
    assert_eq!(planned, ["cli"], "{stdout}");
    let (code, stdout, stderr) = oakum_exit(&js, &["version"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let changelog = fs::read_to_string(root.join("packages/cli/CHANGELOG.md")).expect("changelog");
    assert!(changelog.contains("is-odd 3.0.1 → 3.0.2"), "{changelog}");
}

/// `cli` (a `bin`, version 1.0.0) takes `lib` under `section` through
/// `hops`, unversioned workspace projects that link each to the next, the
/// last to `lib`; `lib` is unversioned too and takes `is-odd` 3.0.1. `sides`
/// makes, from that lockfile, the tagged side and the side a later commit
/// writes.
fn unversioned_locked_workspace(
    label: &str,
    section: &str,
    hops: &[&str],
    sides: impl Fn(&str) -> Sides,
) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, "dependency-updates = \"release\"\n");
    fs::write(
        root.join("package.json"),
        "{\"name\":\"root\",\"private\":true}\n",
    )
    .expect("root");
    fs::write(
        root.join("pnpm-workspace.yaml"),
        "packages:\n  - 'packages/*'\n",
    )
    .expect("workspace");
    let chain: Vec<&str> = std::iter::once("cli")
        .chain(hops.iter().copied())
        .chain(["lib"])
        .collect();
    let importers: Vec<String> = chain
        .windows(2)
        .map(|pair| {
            let (name, next) = (pair[0], pair[1]);
            let (version, key) = if name == "cli" {
                (r#""version":"1.0.0","bin":{"cli":"index.js"},"#, section)
            } else {
                (r#""private":true,"#, "dependencies")
            };
            fs::create_dir_all(root.join("packages").join(name)).expect("member");
            fs::write(
                root.join("packages").join(name).join("package.json"),
                format!("{{\"name\":\"{name}\",{version}\"{key}\":{{\"{next}\":\"workspace:*\"}}}}\n"),
            )
            .expect("manifest");
            format!(
                "\n  packages/{name}:\n    {key}:\n      {next}:\n        specifier: workspace:*\n        version: link:../{next}\n"
            )
        })
        .collect();
    fs::create_dir_all(root.join("packages/lib")).expect("lib");
    let importers = importers.concat();
    let [base, head] = sides(&format!(
        "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .: {{}}\n{importers}\n  packages/lib:\n    dependencies:\n      is-odd:\n        specifier: ^3.0.0\n        version: 3.0.1\n\npackages:\n\n  is-odd@3.0.1:\n    resolution: {{integrity: sha512-odd}}\n\nsnapshots:\n\n  is-odd@3.0.1: {{}}\n"
    ));
    let write = |(lock, dependencies): &(String, String)| {
        fs::write(root.join("pnpm-lock.yaml"), lock).expect("lock");
        fs::write(
            root.join("packages/lib/package.json"),
            format!("{{\"name\":\"lib\",\"private\":true,\"dependencies\":{{{dependencies}}}}}\n"),
        )
        .expect("lib manifest");
    };
    write(&base);
    commit(&root, "init");
    git(&root, &["tag", "cli/v1.0.0"]);
    write(&head);
    commit(&root, "fix(deps): refresh the lock");
    root
}

const LIB_DEPENDENCIES: &str = r#""is-odd":"^3.0.0""#;

/// Each side's lockfile beside `lib`'s `dependencies`.
type Sides = [(String, String); 2];

fn is_odd_moves(lock: &str) -> Sides {
    [
        (lock.to_owned(), LIB_DEPENDENCIES.to_owned()),
        (lock.replace("3.0.1", "3.0.2"), LIB_DEPENDENCIES.to_owned()),
    ]
}

/// A range a project with no version moves is covered as an update, and the
/// note names the range, as for a project `exclude` leaves out.
#[test]
fn a_range_moved_under_a_project_with_no_version_is_named_as_declared() {
    let moves = |lock: &str| -> Sides {
        [
            (lock.to_owned(), LIB_DEPENDENCIES.to_owned()),
            (
                lock.replace("specifier: ^3.0.0", "specifier: ^3.0.2")
                    .replace("3.0.1", "3.0.2"),
                r#""is-odd":"^3.0.2""#.to_owned(),
            ),
        ]
    };
    let root = unversioned_locked_workspace("unversioned-range", "dependencies", &[], moves);
    covered_by_update(
        &root,
        "HEAD~1",
        "cli (npm) (via pnpm-lock.yaml: lib > is-odd)",
    );

    // A link between two such projects is the workspace's, not a dependency
    // update: an edit to it asks for intent.
    let hops = unversioned_locked_workspace("unversioned-link", "dependencies", &["glue"], moves);
    git(&hops, &["reset", "--hard", "HEAD~1"]);
    let respecify = |path: &str, from: &str, to: &str| {
        let text = fs::read_to_string(hops.join(path)).expect("read");
        fs::write(hops.join(path), text.replace(from, to)).expect("write");
    };
    respecify(
        "packages/glue/package.json",
        r#""lib":"workspace:*""#,
        r#""lib":"workspace:^""#,
    );
    respecify(
        "pnpm-lock.yaml",
        "      lib:\n        specifier: workspace:*",
        "      lib:\n        specifier: workspace:^",
    );
    commit(&hops, "fix(glue): link lib by range");
    let (code, stdout, stderr) = oakum_exit(&hops, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stderr.contains("cli (npm): changed (via glue) with no covering intent"),
        "{stdout}{stderr}"
    );

    let (code, stdout, stderr) = oakum_exit(&root, &["version"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let changelog = fs::read_to_string(root.join("packages/cli/CHANGELOG.md")).expect("changelog");
    assert!(
        changelog.contains("- is-odd ^3.0.0 → ^3.0.2"),
        "{changelog}"
    );
    assert!(!changelog.contains("3.0.1 →"), "{changelog}");

    // Taken by an alias, the lock row and the declaration are still one note.
    let aliased = unversioned_locked_workspace("unversioned-alias", "dependencies", &[], moves);
    git(&aliased, &["reset", "--hard", "HEAD~1"]);
    let alias = |text: String| {
        text.replace(r#""lib":"workspace:*""#, r#""l":"workspace:lib@*""#)
            .replace(
                "      lib:\n        specifier: workspace:*",
                "      l:\n        specifier: workspace:lib@*",
            )
    };
    for file in ["packages/cli/package.json", "pnpm-lock.yaml"] {
        let text = fs::read_to_string(aliased.join(file)).expect("read");
        fs::write(aliased.join(file), alias(text)).expect("write");
    }
    commit(&aliased, "chore: take lib by an alias");
    git(&aliased, &["tag", "-f", "cli/v1.0.0"]);
    let lock = fs::read_to_string(aliased.join("pnpm-lock.yaml")).expect("lock");
    let [_, (head_lock, head_dependencies)] = moves(&lock);
    fs::write(aliased.join("pnpm-lock.yaml"), head_lock).expect("lock");
    fs::write(
        aliased.join("packages/lib/package.json"),
        format!("{{\"name\":\"lib\",\"private\":true,\"dependencies\":{{{head_dependencies}}}}}\n"),
    )
    .expect("lib manifest");
    commit(&aliased, "fix(deps): refresh the lock");
    let (code, stdout, stderr) = oakum_exit(&aliased, &["version"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let changelog =
        fs::read_to_string(aliased.join("packages/cli/CHANGELOG.md")).expect("changelog");
    let notes: Vec<&str> = changelog.lines().filter(|l| l.starts_with("- ")).collect();
    assert_eq!(notes, ["- is-odd ^3.0.0 → ^3.0.2"], "{changelog}");
}

#[test]
fn a_lock_entry_reaches_through_unversioned_projects() {
    for (label, hops, through) in [
        ("lock-unversioned", &[][..], "lib > is-odd"),
        (
            "lock-unversioned-hops",
            &["glue"][..],
            "glue > lib > is-odd",
        ),
    ] {
        let root = unversioned_locked_workspace(label, "dependencies", hops, is_odd_moves);
        covered_by_update(
            &root,
            "HEAD~1",
            &format!("cli (npm) (via pnpm-lock.yaml: {through})"),
        );
        let (code, stdout, stderr) = oakum_exit(&root, &["version"]);
        assert_eq!(code, Some(0), "{stdout}{stderr}");
        let changelog =
            fs::read_to_string(root.join("packages/cli/CHANGELOG.md")).expect("changelog");
        assert!(changelog.contains("is-odd 3.0.1 → 3.0.2"), "{changelog}");
    }
}

/// The lockfile's links, not the declared graph, carry a lock change up from
/// a project with no version: the graph keeps `workspace:` edges only, and
/// names a project by its own name rather than the key that took it.
#[test]
fn a_lock_entry_reaches_through_a_link_or_an_alias_to_a_project_with_no_version() {
    for (label, key, spec, through) in [
        ("lock-alias", "l", "workspace:lib@*", "l > is-odd"),
        ("lock-link", "lib", "link:../lib", "lib > is-odd"),
    ] {
        let root = temp_git_repo(label);
        write_pinned_config(&root, BINARY_VERSION, "dependency-updates = \"release\"\n");
        fs::write(
            root.join("package.json"),
            "{\"name\":\"root\",\"private\":true}\n",
        )
        .expect("root");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - 'packages/*'\n",
        )
        .expect("workspace");
        for (name, manifest) in [
            (
                "cli",
                format!(
                    r#"{{"name":"cli","version":"1.0.0","bin":{{"cli":"index.js"}},"dependencies":{{"{key}":"{spec}"}}}}"#
                ),
            ),
            (
                "lib",
                r#"{"name":"lib","private":true,"dependencies":{"is-odd":"^3.0.0"}}"#.to_owned(),
            ),
        ] {
            fs::create_dir_all(root.join("packages").join(name)).expect("project");
            fs::write(
                root.join("packages").join(name).join("package.json"),
                format!("{manifest}\n"),
            )
            .expect("manifest");
        }
        let lock = format!(
            "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .: {{}}\n\n  packages/cli:\n    dependencies:\n      {key}:\n        specifier: '{spec}'\n        version: link:../lib\n\n  packages/lib:\n    dependencies:\n      is-odd:\n        specifier: ^3.0.0\n        version: 3.0.1\n\npackages:\n\n  is-odd@3.0.1:\n    resolution: {{integrity: sha512-odd}}\n\nsnapshots:\n\n  is-odd@3.0.1: {{}}\n"
        );
        fs::write(root.join("pnpm-lock.yaml"), &lock).expect("lock");
        commit(&root, "init");
        git(&root, &["tag", "cli/v1.0.0"]);
        fs::write(root.join("pnpm-lock.yaml"), lock.replace("3.0.1", "3.0.2")).expect("lock");
        commit(&root, "fix(deps): refresh the lock");
        covered_by_update(
            &root,
            "HEAD~1",
            &format!("cli (npm) (via pnpm-lock.yaml: {through})"),
        );
    }
}

/// `cli` (a bin) > `glue` (unversioned, `glue_manifest` as file and text) >
/// `mid` (tagged) > `lib` (unversioned) > `is-odd`, which HEAD moves in the lock.
fn lock_past_unversioned(label: &str, glue_manifest: (&str, &str)) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, "dependency-updates = \"release\"\n");
    fs::write(
        root.join("package.json"),
        "{\"name\":\"root\",\"private\":true}\n",
    )
    .expect("root");
    fs::write(
        root.join("pnpm-workspace.yaml"),
        "packages:\n  - 'packages/*'\n",
    )
    .expect("workspace");
    for (name, manifest) in [
        (
            "cli",
            (
                "package.json",
                r#"{"name":"cli","version":"1.0.0","bin":{"cli":"index.js"},"dependencies":{"glue":"workspace:*"}}"#,
            ),
        ),
        ("glue", glue_manifest),
        (
            "mid",
            (
                "package.json",
                r#"{"name":"mid","version":"1.0.0","dependencies":{"lib":"workspace:*"}}"#,
            ),
        ),
        (
            "lib",
            (
                "package.json",
                r#"{"name":"lib","private":true,"dependencies":{"is-odd":"^3.0.0"}}"#,
            ),
        ),
    ] {
        let (file, text) = manifest;
        fs::create_dir_all(root.join("packages").join(name)).expect("project");
        fs::write(
            root.join("packages").join(name).join(file),
            format!("{text}\n"),
        )
        .expect("manifest");
    }
    let link = |name: &str, on: &str| {
        format!("\n  packages/{name}:\n    dependencies:\n      {on}:\n        specifier: workspace:*\n        version: link:../{on}\n")
    };
    let lock = format!(
        "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .: {{}}\n{}{}\n  packages/lib:\n    dependencies:\n      is-odd:\n        specifier: ^3.0.0\n        version: 3.0.1\n{}\npackages:\n\n  is-odd@3.0.1:\n    resolution: {{integrity: sha512-odd}}\n\nsnapshots:\n\n  is-odd@3.0.1: {{}}\n",
        link("cli", "glue"),
        link("glue", "mid"),
        link("mid", "lib"),
    );
    fs::write(root.join("pnpm-lock.yaml"), &lock).expect("lock");
    commit(&root, "init");
    git(&root, &["tag", "cli/v1.0.0"]);
    git(&root, &["tag", "mid/v1.0.0"]);
    fs::write(root.join("pnpm-lock.yaml"), lock.replace("3.0.1", "3.0.2")).expect("lock");
    commit(&root, "fix(deps): refresh the lock");
    root
}

#[test]
fn a_lock_change_reaches_the_bin_past_a_project_with_no_version() {
    let root = lock_past_unversioned(
        "lock-past-unversioned",
        (
            "package.json",
            r#"{"name":"glue","private":true,"dependencies":{"mid":"workspace:*"}}"#,
        ),
    );
    covered_by_update(
        &root,
        "HEAD~1",
        "cli (npm) (via pnpm-lock.yaml: lib > is-odd)",
    );
    let (code, stdout, stderr) = oakum_exit(&root, &["version"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("cli (npm) 1.0.0 -> 1.0.1"),
        "{stdout}{stderr}"
    );
}

/// The bin builds `mid` in through `glue`, which oakum does not version, with
/// or without a version of its own, so `mid`'s release is the bin's too.
#[test]
fn a_release_cascades_past_an_unversioned_project_to_the_bin_above() {
    for (label, glue) in [
        ("cascade-past-unversioned", UNVERSIONED_GLUE.to_owned()),
        (
            "cascade-past-private",
            UNVERSIONED_GLUE.replace(r#""private""#, r#""version":"0.1.0","private""#),
        ),
    ] {
        let root = unversioned_glue(label);
        fs::write(root.join("packages/glue/package.json"), format!("{glue}\n")).expect("glue");
        support::repo_files::write_patch_changeset(&root, "mid");
        commit(&root, "fix(mid): a fix");
        let (code, stdout, stderr) = oakum_exit(&root, &["version"]);
        assert_eq!(code, Some(0), "{label}: {stdout}{stderr}");
        assert!(
            stdout.contains("mid (npm) 1.0.0 -> 1.0.1")
                && stdout.contains("cli (npm) 1.0.0 -> 1.0.1 (cascaded from mid (npm))"),
            "{label}: {stdout}{stderr}"
        );
    }

    // The same `glue` in a `package.yaml`: oakum cannot see what it takes,
    // so the release cannot say which bins take `mid` through it.
    let root = lock_past_unversioned(
        "cascade-past-unread",
        ("package.yaml", "name: glue\nprivate: true"),
    );
    git(&root, &["reset", "--hard", "HEAD~1"]);
    support::repo_files::write_patch_changeset(&root, "mid");
    commit(&root, "fix(mid): a fix");
    for args in [&["status"][..], &["check", "--strict"], &["version"]] {
        let (code, stdout, stderr) = oakum_exit(&root, args);
        assert_eq!(code, Some(2), "{args:?}: {stdout}{stderr}");
        assert!(
            stderr.contains("oakum does not read `packages/glue/package.yaml`"),
            "{args:?}: {stdout}{stderr}"
        );
    }
}

const UNVERSIONED_GLUE: &str =
    r#"{"name":"glue","private":true,"dependencies":{"mid":"workspace:*"}}"#;

/// [`lock_past_unversioned`] with `glue` unversioned, before its lock commit.
fn unversioned_glue(label: &str) -> Fixture {
    let root = lock_past_unversioned(label, ("package.json", UNVERSIONED_GLUE));
    git(&root, &["reset", "--hard", "HEAD~1"]);
    root
}

/// `glue`'s manifest with `from` replaced by `to`.
fn edit_glue(root: &Path, from: &str, to: &str) {
    fs::write(
        root.join("packages/glue/package.json"),
        format!("{}\n", UNVERSIONED_GLUE.replace(from, to)),
    )
    .expect("manifest");
}

const DEV_LINK: (&str, &str) = (
    r#""dependencies""#,
    r#""devDependencies":{"lib":"workspace:*"},"dependencies""#,
);

/// A project with no version owns its files as a versioned, excluded one
/// would: a change to them reaches the bin above.
#[test]
fn a_change_to_a_project_with_no_version_reaches_the_bin_above_it() {
    let fresh = unversioned_glue;
    let root = fresh("unversioned-own-files");
    fs::write(root.join("packages/glue/index.js"), "x\n").expect("source");
    commit(&root, "fix(glue): a change of its own");
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stderr.contains("cli (npm): changed (via glue) with no covering intent"),
        "{stdout}{stderr}"
    );
    let (code, stdout, stderr) = oakum_exit(&root, &["generate", "--from", "HEAD~1", "--dry-run"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("cli: patch"), "{stdout}{stderr}");
    assert!(!stderr.contains("names no workspace package"), "{stderr}");

    let root = lock_past_unversioned(
        "unversioned-beside-yaml",
        ("package.yaml", "name: glue\nprivate: true"),
    );
    git(&root, &["reset", "--hard", "HEAD~1"]);
    fs::write(root.join("packages/lib/index.js"), "x\n").expect("source");
    commit(&root, "fix(lib): a change of its own");
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(2), "{stdout}{stderr}");
    assert!(
        stderr.contains("oakum does not read `packages/glue/package.yaml`"),
        "{stdout}{stderr}"
    );

    let root = fresh("unversioned-root-path");
    fs::write(root.join("README.md"), "x\n").expect("readme");
    commit(&root, "fix: a root file");
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("coverage: no version-managed package changed"),
        "{stdout}{stderr}"
    );
}

/// Its manifest is read for what moved, as a package's is: a devDependency
/// edit asks nothing, with or without its lock row, and an edit outside its
/// dependencies asks for intent.
#[test]
fn an_edit_to_the_manifest_of_a_project_with_no_version_is_read_for_what_moved() {
    let root = unversioned_glue("unversioned-dev-edit");
    edit_glue(&root, DEV_LINK.0, DEV_LINK.1);
    let lock = fs::read_to_string(root.join("pnpm-lock.yaml")).expect("lock");
    fs::write(
        root.join("pnpm-lock.yaml"),
        lock.replace(
            "  packages/glue:\n    dependencies:\n",
            "  packages/glue:\n    devDependencies:\n      lib:\n        specifier: workspace:*\n        version: link:../lib\n    dependencies:\n",
        ),
    )
    .expect("lock");
    commit(&root, "chore(deps): a dev edit");
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("coverage: no version-managed package changed"),
        "{stdout}{stderr}"
    );

    // The manifest alone, its lock row left behind: the lockfiles look fails
    // that, but coverage still reads the edit as development-only.
    let root = unversioned_glue("unversioned-dev-edit-alone");
    edit_glue(&root, DEV_LINK.0, DEV_LINK.1);
    let (_, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD"]);
    assert!(
        !stderr.contains("changed (via glue) outside"),
        "uncommitted\n{stdout}{stderr}"
    );
    commit(&root, "fix(glue): a dev edit");
    let (_, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert!(
        stdout.contains("coverage: no version-managed package changed"),
        "{stdout}{stderr}"
    );
    let (_, stdout, stderr) = oakum_exit(&root, &["generate", "--from", "HEAD~1", "--dry-run"]);
    assert!(
        stdout.contains("no bump file written") || stderr.contains("no bump file written"),
        "{stdout}{stderr}"
    );
    assert!(!stdout.contains("cli: patch"), "{stdout}{stderr}");

    let root = unversioned_glue("unversioned-entry-point");
    edit_glue(&root, r#""private""#, r#""main":"glue.js","private""#);
    commit(&root, "chore(glue): a new entry point");
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("covered by commits that release nothing (chore): cli (npm) (via glue)"),
        "{stdout}{stderr}"
    );
}

/// A catalog entry a project with no version takes reaches the bin above as a
/// package's does, with or without a lockfile, and `version` names the range
/// once.
#[test]
fn a_catalog_entry_a_project_with_no_version_takes_reaches_the_bin_above() {
    for locked in [false, true] {
        let root = lock_past_unversioned(
            &format!("unversioned-catalog-{locked}"),
            (
                "package.json",
                r#"{"name":"glue","private":true,"dependencies":{"mid":"workspace:*","is-even":"catalog:"}}"#,
            ),
        );
        git(&root, &["reset", "--hard", "HEAD~1"]);
        let original = fs::read_to_string(root.join("pnpm-lock.yaml")).expect("lock");
        let catalog = |range: &str| {
            fs::write(
                root.join("pnpm-workspace.yaml"),
                format!("packages:\n  - 'packages/*'\ncatalog:\n  is-even: ^{range}\n"),
            )
            .expect("workspace");
            if locked {
                fs::write(root.join("pnpm-lock.yaml"), even_locked(&original, range))
                    .expect("lock");
            } else {
                let _ = fs::remove_file(root.join("pnpm-lock.yaml"));
            }
        };
        catalog("1.0.0");
        commit(&root, "chore: take is-even from the catalog");
        git(&root, &["tag", "-f", "cli/v1.0.0"]);
        git(&root, &["tag", "-f", "mid/v1.0.0"]);
        catalog("1.0.1");
        commit(&root, "fix(deps): bump is-even");
        let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert_eq!(code, Some(0), "{locked}: {stdout}{stderr}");
        assert!(
            stdout.contains("covered by a dependency update: cli (npm) (via ")
                && stdout.contains("pnpm-workspace.yaml: is-even)"),
            "{locked}: {stdout}{stderr}"
        );
        let (code, stdout, stderr) = oakum_exit(&root, &["version"]);
        assert_eq!(code, Some(0), "{locked}: {stdout}{stderr}");
        let changelog =
            fs::read_to_string(root.join("packages/cli/CHANGELOG.md")).expect("changelog");
        let notes: Vec<&str> = changelog.lines().filter(|l| l.starts_with("- ")).collect();
        assert_eq!(
            notes,
            ["- is-even ^1.0.0 → ^1.0.1"],
            "{locked}: {changelog}"
        );
    }
}

/// [`lock_past_unversioned`]'s lockfile with `glue` taking `is-even` at
/// `version` from the default catalog.
fn even_locked(lock: &str, version: &str) -> String {
    let lock = lock
        .replace(
            "importers:\n",
            &format!(
                "catalogs:\n  default:\n    is-even:\n      specifier: ^{version}\n      version: {version}\n\nimporters:\n"
            ),
        )
        .replace(
            "  packages/glue:\n    dependencies:\n",
            &format!(
                "  packages/glue:\n    dependencies:\n      is-even:\n        specifier: 'catalog:'\n        version: {version}\n"
            ),
        )
        .replace(
            "\nsnapshots:\n",
            &format!("  is-even@{version}:\n    resolution: {{integrity: sha512-even}}\n\nsnapshots:\n"),
        );
    lock + &format!("\n  is-even@{version}: {{}}\n")
}

/// A manifest the lockfiles look cannot compare is said by `status` as it is
/// by `check`, where a plan read as complete would hide what it missed.
#[test]
fn status_names_a_lockfile_entry_it_could_not_compare() {
    let said = "unverified: 1 `pnpm-lock.yaml` entry could not be compared";
    let listed = "Not compared with `pnpm-lock.yaml`";
    for (label, glue, unread) in [
        (
            "lock-unread-glue",
            r#"{"name":"glue","private":true,"dependencies":{"mid":"workspace:*"},"peerDependencies":["x"]}"#,
            1,
        ),
        (
            "lock-read-glue",
            r#"{"name":"glue","private":true,"dependencies":{"mid":"workspace:*"}}"#,
            0,
        ),
    ] {
        let root = lock_past_unversioned(label, ("package.json", glue));
        let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert_eq!(
            code,
            Some(if unread == 1 { 2 } else { 0 }),
            "{label}: {stdout}{stderr}"
        );
        let (code, stdout, stderr) = oakum_exit(&root, &["status"]);
        assert_eq!(code, Some(0), "{label}: {stdout}{stderr}");
        assert_eq!(stderr.contains(said), unread == 1, "{label}: {stderr}");
        assert_eq!(stdout.contains(listed), unread == 1, "{label}: {stdout}");
        let (_, json, _) = oakum_exit(&root, &["status", "--json"]);
        let state: serde_json::Value = serde_json::from_str(&json).expect("json");
        assert_eq!(state["lockfile_look"], "ran", "{label}: {json}");
        assert_eq!(
            state["lockfile_unread"].as_array().map(Vec::len),
            Some(unread),
            "{label}: {json}"
        );
        pr_status_comment_names_the_lockfile(&root, unread == 1);
    }
}

/// `ci pr-status` builds the comment and the job summary from the same state.
fn pr_status_comment_names_the_lockfile(root: &Path, named: bool) {
    pr_status_comment_says(root, "Not compared with `pnpm-lock.yaml`", named);
}

/// Whether the comment `ci pr-status` posts, and its job summary, carry
/// `listed_line`.
fn pr_status_comment_says(root: &Path, listed_line: &str, named: bool) {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/issues/4/comments");
        then.status(200).json_body(serde_json::json!([]));
    });
    let naming = server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/issues/4/comments")
            .body_includes(listed_line);
        then.status(201).json_body(serde_json::json!({ "id": 1 }));
    });
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/issues/4/comments");
        then.status(201).json_body(serde_json::json!({ "id": 2 }));
    });
    let event = root.join("event.json");
    fs::write(&event, r#"{"pull_request":{"number":4}}"#).expect("event");
    let summary = root.join("summary.md");
    let output = oakum(root)
        .args(["ci", "pr-status", "--from", "HEAD~1"])
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env("GITHUB_EVENT_PATH", &event)
        .env("GITHUB_STEP_SUMMARY", &summary)
        .env_remove("GITHUB_HEAD_REF")
        .env_remove("GITHUB_REF")
        .env_remove("GH_TOKEN")
        .output()
        .expect("oakum ci pr-status");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(naming.calls() + posted.calls(), 1, "one comment: {stderr}");
    assert_eq!(naming.calls(), usize::from(named), "{stderr}");
    let summary = fs::read_to_string(&summary).unwrap_or_default();
    assert_eq!(summary.contains(listed_line), named, "{summary}\n{stderr}");
}

/// pnpm lists a `package.json5` or `package.yaml` project with no name or
/// version, so its edges are unknown: a walk that must cross it cannot finish,
/// and a change to a managed package's own files never asks.
#[test]
fn a_walk_past_a_manifest_oakum_does_not_read_is_unverified() {
    for (file, text) in [
        (
            "package.yaml",
            "name: glue\nprivate: true\ndependencies:\n  mid: workspace:*",
        ),
        (
            "package.json5",
            "{name: 'glue', private: true, dependencies: {mid: 'workspace:*'}}",
        ),
    ] {
        let root = lock_past_unversioned(&format!("lock-past-{file}"), (file, text));
        let named = format!("oakum does not read `packages/glue/{file}`");
        for args in [
            &["check", "--strict", "--from", "HEAD~1"][..],
            &["status"],
            &["version"],
        ] {
            let (code, stdout, stderr) = oakum_exit(&root, args);
            assert_eq!(code, Some(2), "{args:?}\n{stdout}{stderr}");
            assert!(
                stderr.contains(&named) || stdout.contains(&named),
                "{args:?}\n{stdout}{stderr}"
            );
        }
        let moved = fs::read_to_string(root.join("pnpm-lock.yaml")).expect("lock");
        git(&root, &["reset", "--hard", "HEAD~1"]);
        // The scope names a managed package; the lock change still walks.
        fs::write(root.join("pnpm-lock.yaml"), &moved).expect("lock");
        commit(&root, "fix(cli): refresh the lock");
        let (code, stdout, stderr) =
            oakum_exit(&root, &["generate", "--from", "HEAD~1", "--dry-run"]);
        assert_eq!(code, Some(2), "{file} generate\n{stdout}{stderr}");
        assert!(stderr.contains(&named), "{file} generate\n{stderr}");
        git(&root, &["reset", "--hard", "HEAD~1"]);

        // Releasing nothing: an npm release here would be unverified, since the
        // project may carry it (ADR-0046).
        fs::write(root.join("packages/cli/index.js"), "x\n").expect("source");
        support::repo_files::write_changeset(&root, "cli", "none");
        commit(&root, "chore(cli): a change of its own");
        let lock = fs::read_to_string(root.join("pnpm-lock.yaml")).expect("lock");
        fs::write(root.join("pnpm-lock.yaml"), &moved).expect("lock");
        let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert_eq!(code, Some(0), "{file} uncommitted\n{stdout}{stderr}");
        assert!(
            stderr.contains("the working tree could not be checked") && stderr.contains(&named),
            "{file} uncommitted\n{stderr}"
        );
        fs::write(root.join("pnpm-lock.yaml"), lock).expect("lock");
        let uncompared = format!("not compared for `packages/glue/{file}`");
        for args in [
            &["check", "--strict", "--from", "HEAD~1"][..],
            &["status"],
            &["version"],
        ] {
            let (code, stdout, stderr) = oakum_exit(&root, args);
            assert_eq!(code, Some(0), "{file} {args:?}\n{stdout}{stderr}");
            if args[0] == "check" {
                assert!(
                    stdout.contains(&uncompared) || stderr.contains(&uncompared),
                    "{file} check\n{stdout}{stderr}"
                );
            }
        }
        let (_, json, _) = oakum_exit(&root, &["status", "--json"]);
        let state: serde_json::Value = serde_json::from_str(&json).expect("json");
        assert_eq!(
            state["lockfile_unread"][0]
                .as_str()
                .map(|entry| entry.starts_with(&format!("`packages/glue/{file}`"))),
            Some(true),
            "{file}: {json}"
        );
    }
}

/// Nothing releases an unversioned project's declarations, so a dependency it
/// adds or drops is named as an update of the project the member links to;
/// a member's own added dependency belongs to its declaration.
#[test]
fn a_one_sided_lock_entry_is_an_update_only_under_an_unversioned_project() {
    let with = |lock: &str| {
        (
            lock.replace(
                "        version: 3.0.1\n\npackages:",
                "        version: 3.0.1\n      left-pad:\n        specifier: ^1.3.0\n        version: 1.3.0\n\npackages:",
            )
            .replace(
                "\nsnapshots:\n",
                "  left-pad@1.3.0:\n    resolution: {integrity: sha512-pad}\n\nsnapshots:\n",
            ) + "\n  left-pad@1.3.0: {}\n",
            format!(r#"{LIB_DEPENDENCIES},"left-pad":"^1.3.0""#),
        )
    };
    let without = |lock: &str| (lock.to_owned(), LIB_DEPENDENCIES.to_owned());
    let added = |lock: &str| [without(lock), with(lock)];
    let dropped = |lock: &str| [with(lock), without(lock)];
    let sides: [&dyn Fn(&str) -> Sides; 2] = [&added, &dropped];
    for (label, hops, sides, through, named, unnamed) in [
        (
            "lock-unversioned-added",
            &[][..],
            sides[0],
            "lib > left-pad",
            "lib",
            None,
        ),
        (
            "lock-unversioned-dropped",
            &[][..],
            sides[1],
            "lib > left-pad",
            "lib",
            None,
        ),
        (
            "lock-unversioned-added-hops",
            &["glue"][..],
            sides[0],
            "glue > lib > left-pad",
            "glue",
            Some("lib"),
        ),
    ] {
        let root = unversioned_locked_workspace(label, "dependencies", hops, sides);
        covered_by_update(
            &root,
            "HEAD~1",
            &format!("cli (npm) (via pnpm-lock.yaml: {through})"),
        );
        let (code, stdout, stderr) = oakum_exit(&root, &["version"]);
        assert_eq!(code, Some(0), "{stdout}{stderr}");
        let changelog =
            fs::read_to_string(root.join("packages/cli/CHANGELOG.md")).expect("changelog");
        assert!(
            changelog.contains(&format!("- {named} (its dependencies updated)")),
            "{changelog}"
        );
        if let Some(unnamed) = unnamed {
            assert!(
                !changelog.contains(&format!("- {unnamed} (")),
                "{changelog}"
            );
        }
    }

    let root = locked_workspace(
        "lock-own-added",
        "dependency-updates = \"release\"\n",
        LOCKED,
        LOCKED,
    );
    fs::write(
        root.join("packages/cli/package.json"),
        r#"{"name":"cli","version":"1.0.0","bin":{"cli":"index.js"},"dependencies":{"lib":"workspace:^","left-pad":"^1.3.0"}}"#,
    )
    .expect("cli manifest");
    fs::write(
        root.join("pnpm-lock.yaml"),
        LOCKED
            .replace(
                "        version: link:../lib\n",
                "        version: link:../lib\n      left-pad:\n        specifier: ^1.3.0\n        version: 1.3.0\n",
            )
            .replace(
                "\nsnapshots:\n",
                "  left-pad@1.3.0:\n    resolution: {integrity: sha512-pad}\n\nsnapshots:\n",
            )
            + "\n  left-pad@1.3.0: {}\n",
    )
    .expect("lock");
    commit(&root, "feat: left-pad");
    let (code, stdout, stderr) = oakum_exit(&root, &["version"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("versioned nothing"), "{stdout}");
    assert!(!root.join("packages/cli/CHANGELOG.md").exists(), "{stdout}");
}

#[test]
fn a_link_cycle_among_unversioned_projects_ends() {
    let cycle = |lock: &str| {
        let lock = lock.replace(
            "  packages/lib:\n    dependencies:\n",
            "  packages/lib:\n    dependencies:\n      glue:\n        specifier: workspace:*\n        version: link:../glue\n",
        );
        is_odd_moves(&lock)
            .map(|(lock, dependencies)| (lock, format!(r#""glue":"workspace:*",{dependencies}"#)))
    };
    let root =
        unversioned_locked_workspace("lock-unversioned-cycle", "dependencies", &["glue"], cycle);
    covered_by_update(
        &root,
        "HEAD~1",
        "cli (npm) (via pnpm-lock.yaml: glue > lib > is-odd)",
    );
}

/// A development link builds nothing in.
#[test]
fn a_dev_link_to_an_unversioned_project_reaches_nothing() {
    let root =
        unversioned_locked_workspace("lock-unversioned-dev", "devDependencies", &[], is_odd_moves);
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("coverage: no version-managed package changed"),
        "{stdout}"
    );
}

#[test]
fn generate_writes_nothing_for_a_lock_fix() {
    let root = locked_workspace(
        "lock-generate",
        "",
        LOCKED,
        &LOCKED.replace("sha512-six", "sha512-six-again"),
    );
    let (code, stdout, stderr) =
        oakum_exit(&root, &["generate", "--from", "HEAD~1", "--name", "deps"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("no bump file written: 1 commit(s) moved only dependencies"),
        "{stdout}"
    );
    assert!(!root.join(".changeset/deps.md").exists());
}

/// A library that bundles its dependencies says so in config, and then ships
/// what its lockfile entries resolve to.
#[test]
fn a_declared_bundler_is_reached_by_its_lock_entries() {
    let root = locked_workspace(
        "lock-bundler",
        "[packages.web]\nresolves-dependencies-at = \"build\"\n",
        LOCKED,
        &LOCKED.replace("sha512-even", "sha512-even-again"),
    );
    covered_by_update(&root, "HEAD~1", "web (npm) (via pnpm-lock.yaml: is-even)");
}

#[test]
fn a_lock_entry_only_a_library_or_a_dev_dependency_takes_asks_nothing() {
    for (label, from, to) in [
        ("lock-library", "sha512-even", "sha512-even-again"),
        ("lock-dev", "    devDependencies:\n      is-odd:\n        specifier: ^3.0.0\n        version: 3.0.1\n", ""),
    ] {
        let lock = LOCKED.replace(from, to);
        assert_ne!(lock, LOCKED, "{label}");
        let root = locked_workspace(label, "", LOCKED, &lock);
        let (_, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert!(
            stdout.contains("coverage: no version-managed package changed"),
            "{label}: {stdout}{stderr}"
        );
    }
}

/// A lockfile the earlier side cannot read is `unverified`, never "nothing
/// changed"; pnpm itself refuses one at `HEAD` before coverage looks.
#[test]
fn a_lock_that_does_not_parse_at_the_base_is_unverified() {
    let root = locked_workspace("lock-garbled", "", "lockfileVersion: '6.0'\n", LOCKED);
    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("`pnpm-lock.yaml` does not parse at the base of the comparison"),
        "{stderr}"
    );
}

/// The lockfile's `.` importer is the root package, a library here, so the
/// `bin` that builds it in is asked.
#[test]
fn a_lock_entry_the_root_package_takes_reaches_what_builds_it_in() {
    let root = temp_git_repo("lock-root");
    write_pinned_config(&root, BINARY_VERSION, "");
    fs::write(
        root.join("package.json"),
        r#"{"name":"core","version":"1.0.0","dependencies":{"is-odd":"^3.0.0"}}"#,
    )
    .expect("root");
    fs::write(
        root.join("pnpm-workspace.yaml"),
        "packages:\n  - 'packages/*'\n",
    )
    .expect("workspace");
    fs::create_dir_all(root.join("packages/cli")).expect("cli");
    fs::write(
        root.join("packages/cli/package.json"),
        r#"{"name":"cli","version":"1.0.0","bin":{"cli":"index.js"},"dependencies":{"core":"workspace:^"}}"#,
    )
    .expect("cli");
    let lock = |integrity: &str| {
        format!(
            "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .:\n    dependencies:\n      is-odd:\n        specifier: ^3.0.0\n        version: 3.0.1\n\n  packages/cli:\n    dependencies:\n      core:\n        specifier: workspace:^\n        version: link:../..\n\npackages:\n\n  is-odd@3.0.1:\n    resolution: {{integrity: {integrity}}}\n\nsnapshots:\n\n  is-odd@3.0.1: {{}}\n"
        )
    };
    fs::write(root.join("pnpm-lock.yaml"), lock("sha512-odd")).expect("lock");
    commit(&root, "init");
    for name in ["core", "cli"] {
        git(&root, &["tag", &format!("{name}/v1.0.0")]);
    }
    fs::write(root.join("pnpm-lock.yaml"), lock("sha512-odd-again")).expect("lock change");
    commit(&root, "fix(deps): refresh the lock");

    covered_by_update(&root, "HEAD~1", "cli (npm) (via pnpm-lock.yaml: is-odd)");
}

/// The catalog sits in the root package's directory but is read by its
/// entries, so a pin nothing takes asks nothing of that package.
#[test]
fn a_catalog_pin_nothing_takes_asks_nothing_of_the_root_package() {
    let root = temp_git_repo("catalog-root");
    write_pinned_config(&root, BINARY_VERSION, "");
    fs::write(
        root.join("package.json"),
        r#"{"name":"core","version":"1.0.0"}"#,
    )
    .expect("root");
    let workspace = |pin: &str| format!("packages:\n  - 'packages/*'\ncatalog:\n  is-odd: {pin}\n");
    fs::write(root.join("pnpm-workspace.yaml"), workspace("^3.0.0")).expect("workspace");
    commit(&root, "init");
    git(&root, &["tag", "v1.0.0"]);
    fs::write(root.join("pnpm-workspace.yaml"), workspace("^3.0.1")).expect("catalog change");
    commit(&root, "chore: raise an unused catalog pin");

    let out = oakum(&root)
        .args(["check", "--strict", "--from", "HEAD~1"])
        .output()
        .expect("check");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("coverage: no version-managed package changed"),
        "{stdout}{stderr}"
    );
}

/// `version` retargets the catalog pin on `lib` and the lockfile's record of
/// it; the version commit asks nothing of `cli`, which builds `lib` in.
#[test]
fn a_version_commit_writing_the_lockfile_asks_nothing() {
    let lock = LOCKED
        .replace(
            "importers:",
            "catalogs:\n  default:\n    lib:\n      specifier: ^1.0.0\n      version: ^1.0.0\n\nimporters:",
        )
        .replace("specifier: workspace:^", "specifier: 'catalog:'");
    let root = locked_workspace("lock-version", "", &lock, &lock);
    fs::write(
        root.join("pnpm-workspace.yaml"),
        "packages:\n  - 'packages/*'\ncatalog:\n  lib: ^1.0.0\n",
    )
    .expect("catalog");
    fs::write(
        root.join("packages/cli/package.json"),
        r#"{"name":"cli","version":"1.0.0","bin":{"cli":"index.js"},"dependencies":{"lib":"catalog:"}}"#,
    )
    .expect("cli takes lib from the catalog");
    commit(&root, "chore: take lib from the catalog");
    fs::write(
        root.join(".changeset/lib.md"),
        "---\nlib: minor\n---\n\nnew\n",
    )
    .expect("bump");
    commit(&root, "feat(lib): new");
    let (code, _, stderr) = oakum_exit(&root, &["version"]);
    assert_eq!(code, Some(0), "{stderr}");
    let written = fs::read_to_string(root.join("pnpm-lock.yaml")).expect("lock");
    assert!(written.contains("specifier: ^1.1.0"), "{written}");
    commit(&root, "Version Packages");

    let (_, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert!(!stderr.contains("via pnpm-lock.yaml"), "{stderr}");
    assert!(!stderr.contains("via pnpm-workspace.yaml"), "{stderr}");
}

/// `app` ships the internal crates `a` and `b`; `a` takes the excluded path
/// crate `helper`. With `helper` and `b` both changed, `app` is two hops from
/// `helper` and one from `b`, so the report names the shorter path.
#[test]
fn a_direct_path_shorter_than_a_path_crates_wins() {
    let root = temp_git_repo("path-crate-shortest");
    write_pinned_config(&root, BINARY_VERSION, "");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"app\", \"a\", \"b\"]\nexclude = [\"helper\"]\n",
    )
    .expect("workspace");
    for (dir, extra) in [
        (
            "app",
            "\n[dependencies]\na = { path = \"../a\" }\nb = { path = \"../b\" }\n",
        ),
        (
            "a",
            "publish = false\n\n[dependencies]\nhelper = { path = \"../helper\" }\n",
        ),
        ("b", "publish = false\n"),
        ("helper", ""),
    ] {
        let name = if dir == "helper" { "helper" } else { dir };
        fs::create_dir_all(root.join(dir).join("src")).expect("crate");
        fs::write(
            root.join(dir).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{extra}"
            ),
        )
        .expect("manifest");
        fs::write(root.join(dir).join("src/lib.rs"), "").expect("lib.rs");
    }
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    for dir in ["helper", "b"] {
        fs::write(root.join(dir).join("src/lib.rs"), "// changed\n").expect("edit");
    }
    commit(&root, "fix: helper and b");

    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("app (cargo): changed (via b) with no covering intent"),
        "{stderr}"
    );
}

/// `cli` takes `helper`, a path crate the workspace excludes, under
/// `[<section>]`. Tagged, then `helper/src/lib.rs` alone changes.
fn excluded_helper(label: &str, section: &str) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, "");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"cli\"]\nexclude = [\"helper\"]\n",
    )
    .expect("workspace");
    for (dir, manifest) in [
        (
            "cli",
            format!(
                "[package]\nname = \"cli\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[{section}]\nhelper = {{ path = \"../helper\" }}\n"
            ),
        ),
        (
            "helper",
            String::from(
                "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
        ),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).expect("crate");
        fs::write(root.join(dir).join("Cargo.toml"), manifest).expect("manifest");
        fs::write(root.join(dir).join("src/lib.rs"), "").expect("lib.rs");
    }
    commit(&root, "init");
    git(&root, &["tag", "cli/v0.1.0"]);
    fs::write(root.join("helper/src/lib.rs"), "// changed\n").expect("edit");
    commit(&root, "fix(helper): a bug");
    root
}

/// ADR-0039: a path crate outside the workspace is in no member's directory,
/// so a change inside it reaches the members that take it at runtime.
#[test]
fn a_change_in_a_path_crate_outside_the_workspace_reaches_its_users() {
    for section in ["dependencies", "build-dependencies"] {
        let root = excluded_helper(&format!("excluded-helper-{section}"), section);
        let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert_eq!(code, Some(1), "{section}: {stderr}");
        assert!(
            stderr.contains("cli (cargo): changed (via helper) with no covering intent"),
            "{section}: {stderr}"
        );
    }
}

/// `helper` sits inside the npm package `web`, whose tarball ships it, so a
/// change there is still `web`'s; the path crate only adds `cli`. With the
/// crate beside `package.json` in `web/` itself, as a native npm package
/// keeps it, the same holds.
#[test]
fn a_path_crate_inside_a_package_leaves_that_package_asked() {
    for (crate_dir, section, cli_asked) in [
        ("web/native", "dev-dependencies", false),
        ("web/native", "dependencies", true),
        ("web", "dependencies", true),
    ] {
        let root = temp_git_repo(&format!(
            "nested-helper-{}-{section}",
            crate_dir.replace('/', "-")
        ));
        write_pinned_config(&root, BINARY_VERSION, "");
        fs::write(
            root.join("Cargo.toml"),
            format!(
                "[workspace]\nresolver = \"2\"\nmembers = [\"cli\"]\nexclude = [\"{crate_dir}\"]\n"
            ),
        )
        .expect("workspace");
        fs::write(
            root.join("package.json"),
            "{\"name\":\"root\",\"private\":true}\n",
        )
        .expect("root");
        fs::write(root.join("pnpm-workspace.yaml"), "packages:\n  - 'web'\n")
            .expect("pnpm workspace");
        fs::create_dir_all(root.join("web")).expect("web");
        fs::write(
            root.join("web/package.json"),
            "{\"name\":\"web\",\"version\":\"1.0.0\"}\n",
        )
        .expect("web manifest");
        for (dir, manifest) in [
            (
                "cli",
                format!(
                    "[package]\nname = \"cli\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[{section}]\nhelper = {{ path = \"../{crate_dir}\" }}\n"
                ),
            ),
            (
                crate_dir,
                String::from(
                    "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
                ),
            ),
        ] {
            fs::create_dir_all(root.join(dir).join("src")).expect("crate");
            fs::write(root.join(dir).join("Cargo.toml"), manifest).expect("manifest");
            fs::write(root.join(dir).join("src/lib.rs"), "").expect("lib.rs");
        }
        commit(&root, "init");
        git(&root, &["tag", "cli/v0.1.0"]);
        git(&root, &["tag", "web/v1.0.0"]);
        fs::write(root.join(crate_dir).join("src/lib.rs"), "// changed\n").expect("edit");
        commit(&root, "fix(native): a bug");

        let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert_eq!(code, Some(1), "{crate_dir} {section}: {stderr}");
        assert!(
            stderr.contains("web (npm): changed with no covering intent"),
            "{crate_dir} {section}: {stderr}"
        );
        assert_eq!(
            stderr.contains("cli (cargo): changed (via helper)"),
            cli_asked,
            "{crate_dir} {section}: {stderr}"
        );
    }
}

/// `cli` takes `helper` at runtime; `tool` takes `helper/inner`, nested in
/// it, only in development. A change in `helper/inner` is under both, and the
/// dev-only crate must not hide `cli`'s reach.
#[test]
fn a_nested_dev_only_path_crate_leaves_the_outer_ones_reach() {
    let root = temp_git_repo("nested-path-crates");
    write_pinned_config(&root, BINARY_VERSION, "");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"cli\", \"tool\"]\nexclude = [\"helper\", \"helper/inner\"]\n",
    )
    .expect("workspace");
    for (dir, name, extra) in [
        (
            "cli",
            "cli",
            "\n[dependencies]\nhelper = { path = \"../helper\" }\n",
        ),
        (
            "tool",
            "tool",
            "\n[dev-dependencies]\ninner = { path = \"../helper/inner\" }\n",
        ),
        ("helper", "helper", ""),
        ("helper/inner", "inner", ""),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).expect("crate");
        fs::write(
            root.join(dir).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{extra}"
            ),
        )
        .expect("manifest");
        fs::write(root.join(dir).join("src/lib.rs"), "").expect("lib.rs");
    }
    commit(&root, "init");
    git(&root, &["tag", "cli/v0.1.0"]);
    git(&root, &["tag", "tool/v0.1.0"]);
    fs::write(root.join("helper/inner/src/lib.rs"), "// changed\n").expect("edit");
    commit(&root, "fix(inner): a bug");

    let (code, _, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("cli (cargo): changed (via helper)"),
        "{stderr}"
    );
    assert!(!stderr.contains("tool (cargo)"), "{stderr}");
}

#[test]
fn generate_releases_the_user_of_a_changed_path_crate() {
    let root = excluded_helper("excluded-helper-generate", "dependencies");
    let (code, _, stderr) =
        oakum_exit(&root, &["generate", "--from", "HEAD~1", "--name", "helper"]);
    assert_eq!(code, Some(0), "{stderr}");
    let body = fs::read_to_string(root.join(".changeset/helper.md")).expect("bump file");
    assert!(body.contains("cli: patch"), "{body}");
}

#[test]
fn a_change_in_a_path_crate_only_a_dev_dependency_takes_asks_nothing() {
    let root = excluded_helper("excluded-helper-dev", "dev-dependencies");
    let (_, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
    assert!(
        stdout.contains("coverage: no version-managed package changed"),
        "{stdout}{stderr}"
    );
}

/// The lock row of a member `cli` that uses `app` at runtime.
const CLI_USES_APP: &str =
    "\n[[package]]\nname = \"cli\"\nversion = \"0.1.0\"\ndependencies = [\n \"app\",\n]\n";

/// `cli/Cargo.toml` and `cli/src/lib.rs` under `dir`, `cli` using `app` at
/// `app_path` at runtime.
fn cli_using_app(dir: &Path, app_path: &str) {
    fs::create_dir_all(dir.join("cli/src")).expect("cli src");
    fs::write(
        dir.join("cli/Cargo.toml"),
        format!(
            "[package]\nname = \"cli\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [dependencies]\napp = {{ path = \"{app_path}\" }}\n"
        ),
    )
    .expect("cli Cargo.toml");
    fs::write(dir.join("cli/src/lib.rs"), "").expect("cli lib.rs");
}

/// `app` ships `itertools 0.10` and inherits a dev-only alias of it from the
/// workspace at `ws/`, which names `app` outside itself; `ws/cli` uses `app`.
fn outside_member_workspace(root: &Path, alias_req: &str, alias_lock: &str) {
    fs::create_dir_all(root.join("ws")).expect("ws");
    fs::write(
        root.join("ws/Cargo.toml"),
        format!(
            "[workspace]\nresolver = \"2\"\nmembers = [\"cli\", \"../app\"]\n\n\
             [workspace.dependencies]\nitertools13 = {{ package = \"itertools\", version = \"{alias_req}\" }}\n"
        ),
    )
    .expect("ws Cargo.toml");
    fs::write(
        root.join("ws/Cargo.lock"),
        support::fixture::dev_alias_lock(alias_lock, false) + CLI_USES_APP,
    )
    .expect("Cargo.lock");
    cli_using_app(&root.join("ws"), "../../app");
    fs::create_dir_all(root.join("app/src")).expect("app src");
    fs::write(
        root.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\nworkspace = \"../ws\"\n\n\
         [dependencies]\nitertools = \"0.10\"\n\n\
         [dev-dependencies]\nitertools13.workspace = true\n",
    )
    .expect("app Cargo.toml");
    fs::write(root.join("app/src/lib.rs"), "").expect("app lib.rs");
}

/// A member outside the workspace root is cargo's member at the base too, so
/// its dev alias moving asks nothing of `cli`, which uses it.
#[test]
fn a_dev_alias_moving_in_a_member_outside_the_workspace_root_asks_nothing() {
    let root = temp_git_repo("outside-member");
    write_pinned_config(&root, BINARY_VERSION, "");
    outside_member_workspace(&root, "0.13", "0.13.0");
    commit(&root, "init");
    git(&root, &["tag", "app/v0.1.0"]);
    git(&root, &["tag", "cli/v0.1.0"]);
    outside_member_workspace(&root, "0.14", "0.14.0");
    commit(&root, "fix(deps): move the dev alias to itertools 0.14");
    let (code, stdout, stderr) =
        oakum_exit(&root.join("ws"), &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        !stderr.contains("app (cargo)") && !stderr.contains("cli (cargo)"),
        "{stdout}{stderr}"
    );
}

/// The registries live in `app/.cargo/config.toml`, read when cargo runs from
/// `app`. `status`, since `check`'s install-pin look runs cargo from the root.
#[test]
fn a_registry_a_member_directory_config_names_is_read_at_the_base() {
    let root = temp_git_repo("member-config");
    write_config(&root, "");
    for dev in ["1.1.0", "1.2.0"] {
        two_registries_workspace(&root, dev);
        fs::create_dir_all(root.join("app/.cargo")).expect("app .cargo");
        fs::rename(
            root.join(".cargo/config.toml"),
            root.join("app/.cargo/config.toml"),
        )
        .expect("move config");
        if dev == "1.1.0" {
            commit(&root, "init");
            git(&root, &["tag", "app/v0.1.0"]);
        } else {
            commit(&root, "fix(deps): move the dev registry's shared");
        }
    }
    let (code, stdout, stderr) =
        oakum_exit(&root.join("app"), &["status", "--json", "--from", "HEAD^"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let state = crate::support::output_schema::release_state(&stdout);
    assert_eq!(state["coverage"], "ran", "{stdout}{stderr}");
    assert_eq!(
        state["uncovered"],
        serde_json::json!([]),
        "{stdout}{stderr}"
    );
}

/// `app` is a link to `real/app`; cargo follows it at the base as in a
/// checkout, so the dev alias moving asks nothing.
#[cfg(unix)]
#[test]
fn a_member_directory_that_is_a_link_is_read_at_the_base() {
    let root = temp_git_repo("linked-member");
    write_pinned_config(&root, BINARY_VERSION, "");
    for (alias_req, alias_lock) in [("0.13", "0.13.0"), ("0.14", "0.14.0")] {
        let _ = fs::remove_file(root.join("app"));
        dev_alias_workspace(&root, false, alias_req, alias_lock);
        if alias_req == "0.13" {
            fs::create_dir_all(root.join("real")).expect("real");
            fs::rename(root.join("app"), root.join("real/app")).expect("move app");
        } else {
            fs::remove_dir_all(root.join("real/app")).expect("old app");
            fs::rename(root.join("app"), root.join("real/app")).expect("move app");
        }
        std::os::unix::fs::symlink("real/app", root.join("app")).expect("link");
        if alias_req == "0.13" {
            commit(&root, "init");
            git(&root, &["tag", "app/v0.1.0"]);
        } else {
            commit(&root, "fix(deps): move the dev alias to itertools 0.14");
        }
    }
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
}

/// `.cargo` links to `configuration`, whose legacy `config` names the
/// registries; cargo reads it through the link at the base too.
#[cfg(unix)]
#[test]
fn a_legacy_config_behind_a_directory_link_is_read_at_the_base() {
    let root = temp_git_repo("linked-legacy-config");
    write_pinned_config(&root, BINARY_VERSION, "");
    for dev in ["1.1.0", "1.2.0"] {
        let _ = fs::remove_file(root.join(".cargo"));
        two_registries_workspace(&root, dev);
        fs::create_dir_all(root.join("configuration")).expect("configuration");
        fs::rename(
            root.join(".cargo/config.toml"),
            root.join("configuration/config"),
        )
        .expect("move config");
        fs::remove_dir(root.join(".cargo")).expect("empty .cargo");
        std::os::unix::fs::symlink("configuration", root.join(".cargo")).expect("link");
        if dev == "1.1.0" {
            commit(&root, "init");
            git(&root, &["tag", "app/v0.1.0"]);
        } else {
            commit(&root, "fix(deps): move the dev registry's shared");
        }
    }
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(!stderr.contains("app (cargo)"), "{stdout}{stderr}");
}

/// The registries live in a file `.cargo/config.toml` includes, which cargo
/// reads at the base too.
#[test]
fn a_registry_an_included_config_names_is_read_at_the_base() {
    let root = temp_git_repo("included-config");
    write_pinned_config(&root, BINARY_VERSION, "");
    for dev in ["1.1.0", "1.2.0"] {
        two_registries_workspace(&root, dev);
        fs::rename(
            root.join(".cargo/config.toml"),
            root.join(".cargo/registries.toml"),
        )
        .expect("move config");
        fs::write(
            root.join(".cargo/config.toml"),
            "include = [\"registries.toml\"]\n",
        )
        .expect("include");
        if dev == "1.1.0" {
            commit(&root, "init");
            git(&root, &["tag", "app/v0.1.0"]);
        } else {
            commit(&root, "fix(deps): move the dev registry's shared");
        }
    }
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(!stderr.contains("app (cargo)"), "{stdout}{stderr}");
}

/// A base with no Cargo workspace has no members to read rows against: every
/// member is new, which is not a base cargo could not read.
#[test]
fn a_cargo_workspace_new_on_the_branch_reads_no_base() {
    let root = temp_git_repo("cargo-new");
    write_pinned_config(&root, BINARY_VERSION, "");
    commit(&root, "init");
    dev_alias_workspace(&root, false, "0.13", "0.13.0");
    fs::write(
        root.join(".changeset/app.md"),
        "---\napp: minor\n---\n\nadd app\n",
    )
    .expect("bump file");
    commit(&root, "feat: add app");
    let (code, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD^"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(!stderr.contains("unverified"), "{stdout}{stderr}");
}

/// A lockfile `check` refuses as drifted is said by `status` too, exit 0, so
/// its plan does not read as one `check` passes.
#[test]
fn status_names_a_lockfile_that_drifted_from_the_manifests() {
    let said = "`pnpm-lock.yaml` has drifted from 1 manifest or catalog entry; run `pnpm install` to update it";
    let entry = "`importers/packages/lib/dependencies/is-odd` records `^3.0.0`, where `packages/lib/package.json` declares `^4.0.0`";
    let listed = "`pnpm-lock.yaml` has drifted from the manifests";
    for drifted in [true, false] {
        let root = lock_past_unversioned(
            &format!("lock-drifted-{drifted}"),
            (
                "package.json",
                r#"{"name":"glue","private":true,"dependencies":{"mid":"workspace:*"}}"#,
            ),
        );
        let range = if drifted { "^4.0.0" } else { "^3.0.0" };
        fs::write(
            root.join("packages/lib/package.json"),
            format!("{{\"name\":\"lib\",\"private\":true,\"dependencies\":{{\"is-odd\":\"{range}\"}}}}\n"),
        )
        .expect("lib");
        fs::write(root.join("packages/mid/index.js"), "x\n").expect("source");
        commit(&root, "fix(mid): a change");
        let (_, stdout, stderr) = oakum_exit(&root, &["check", "--strict", "--from", "HEAD~1"]);
        assert_eq!(
            stderr.contains(said),
            drifted,
            "{drifted}: {stdout}{stderr}"
        );
        let (code, stdout, stderr) = oakum_exit(&root, &["status"]);
        assert_eq!(code, Some(0), "{drifted}: {stdout}{stderr}");
        assert_eq!(stderr.contains(said), drifted, "{drifted}: {stderr}");
        assert_eq!(stderr.contains(entry), drifted, "{drifted}: {stderr}");
        assert_eq!(stdout.contains(listed), drifted, "{drifted}: {stdout}");
        let (_, json, _) = oakum_exit(&root, &["status", "--json"]);
        let state: serde_json::Value = serde_json::from_str(&json).expect("json");
        assert_eq!(state["lockfile_look"], "ran", "{json}");
        assert_eq!(state["lockfile"], "pnpm-lock.yaml", "{json}");
        assert_eq!(
            state["lockfile_drifted"],
            if drifted {
                serde_json::json!([entry])
            } else {
                serde_json::json!([])
            },
            "{json}"
        );
        pr_status_comment_says(&root, listed, drifted);
        if !drifted {
            fs::remove_file(root.join("pnpm-lock.yaml")).expect("lock");
            commit(&root, "chore: drop the lock");
            let (_, json, _) = oakum_exit(&root, &["status", "--json"]);
            let state: serde_json::Value = serde_json::from_str(&json).expect("json");
            assert_eq!(
                state["lockfile"],
                serde_json::Value::Null,
                "no lockfile: {json}"
            );
        }
    }
}
