//! `oakum status --json` and the built-in summary render (okm-1q3).

use crate::support;

use std::fs;
use std::process::{Command, Stdio};

use support::fixture::{cargo_package, oakum, Fixture};
use support::repo_files::TOOL_VERSION_WARNING;

use serde_json::Value;

fn temp_repo(label: &str) -> Fixture {
    let root = support::fixture::git_repo("status", label);
    // A base commit, not `git init` alone: without one no base ref resolves and
    // the coverage look fails, which leaves a test passing on the failure path
    // while reading as though it covered the success one.
    support::fixture::git(&root, &["commit", "--allow-empty", "-m", "base"]);
    root
}

/// A `.git` that is a directory rather than a repository, so every git command
/// inside fails. Only the tests that are *about* an unreadable tree want this:
/// as the default it puts most of this file on the coverage look's failure
/// path while appearing to cover its success (`okm-404.29`).
fn unreadable_repo(label: &str) -> Fixture {
    support::fixture::fake_git_dir_repo("status", label)
}

fn write_patch_changeset(root: &std::path::Path) {
    support::repo_files::write_patch_changeset(root, "demo");
}

/// `release_state` validates the selection before any look, for every
/// renderer: a name the workspace does not have is a refusal, not an empty
/// selection someone wrote down. Measured before this test: skipping the
/// check turned `include = ["ghost"]` into `selection_empty: true`, exit 0.
#[test]
fn an_unknown_include_name_refuses_rather_than_emptying_the_selection() {
    let root = temp_repo("unknown-include");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(
        root.join(".changeset/_config.toml"),
        "include = [\"ghost\"]\n",
    )
    .expect("config");
    write_patch_changeset(&root);
    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unknown package name in include/exclude: ghost"),
        "{stderr}"
    );
}

#[test]
fn check_release_and_pr_status_refuse_an_unknown_include_name() {
    let root = temp_repo("unknown-include-everywhere");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(
        root.join(".changeset/_config.toml"),
        "include = [\"ghost\"]\n",
    )
    .expect("config");
    write_patch_changeset(&root);
    for args in [
        vec!["check"],
        vec!["tag-drift"],
        vec!["release"],
        vec!["ci", "pr-status"],
    ] {
        let output = oakum(&root)
            .args(&args)
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_EVENT_PATH")
            .env_remove("GITHUB_REF")
            .env_remove("GITHUB_HEAD_REF")
            .env_remove("GITHUB_STEP_SUMMARY")
            .output()
            .expect("run");
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("unknown package name in include/exclude: ghost"),
            "{args:?}: {stderr}"
        );
    }
}

/// The plan `status` renders is the plan `version` writes: an excluded
/// dependent does not appear in `packages` even when the cascade reaches it.
#[test]
fn an_excluded_dependent_is_dropped_from_the_status_plan() {
    let root = temp_repo("exclude-cascade");
    fs::create_dir_all(root.join("crates/core/src")).expect("core");
    fs::create_dir_all(root.join("crates/app/src")).expect("app");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/core\", \"crates/app\"]\n",
    )
    .expect("workspace");
    fs::write(
        root.join("crates/core/Cargo.toml"),
        "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("core manifest");
    fs::write(root.join("crates/core/src/lib.rs"), "").expect("core lib");
    fs::write(
        root.join("crates/app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncore = { path = \"../core\", version = \"=0.1.0\" }\n",
    )
    .expect("app manifest");
    fs::write(root.join("crates/app/src/lib.rs"), "").expect("app lib");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(
        root.join(".changeset/_config.toml"),
        "exclude = [\"app\"]\n",
    )
    .expect("config");
    fs::write(
        root.join(".changeset/one.md"),
        "---\ncore: patch\n---\n\npatch core\n",
    )
    .expect("changeset");
    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    let names: Vec<&str> = json["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .filter_map(|package| package["name"].as_str())
        .collect();
    assert_eq!(names, ["core"], "{json}");
}

/// `resolves-dependencies-at` is a package override, and the overrides are
/// applied on the one discovery path `status`, `ci pr-status` and `version`
/// share. Nothing drove them through that path: deleting the call left the
/// whole workspace suite green while `app` silently vanished from every plan,
/// which is graph-derived dependent bumping — the thing this tool is for —
/// switched off by one line (`okm-lsqm`).
#[test]
fn a_build_time_dependent_cascades_because_the_overrides_are_applied() {
    let root = temp_repo("overrides-cascade");
    fs::create_dir_all(root.join("crates/core/src")).expect("core");
    fs::create_dir_all(root.join("crates/app/src")).expect("app");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/core\", \"crates/app\"]\n",
    )
    .expect("workspace");
    fs::write(
        root.join("crates/core/Cargo.toml"),
        "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("core manifest");
    fs::write(root.join("crates/core/src/lib.rs"), "").expect("core lib");
    fs::write(
        root.join("crates/app/Cargo.toml"),
        // A caret range a patch bump satisfies. At install-time resolution —
        // the discovered default — that means no bump for `app`, so the
        // override is what decides the outcome rather than riding along.
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncore = { path = \"../core\", version = \"^0.1.0\" }\n",
    )
    .expect("app manifest");
    fs::write(root.join("crates/app/src/lib.rs"), "").expect("app lib");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(
        root.join(".changeset/_config.toml"),
        "[packages.app]\nresolves-dependencies-at = \"build\"\n",
    )
    .expect("config");
    fs::write(
        root.join(".changeset/one.md"),
        "---\ncore: patch\n---\n\npatch core\n",
    )
    .expect("changeset");

    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    let names: Vec<&str> = json["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .filter_map(|package| package["name"].as_str())
        .collect();
    assert_eq!(
        names,
        ["app", "core"],
        "the override makes app a build-time dependent, so the cascade reaches it: {json}"
    );
}

/// The JSON document is the command's result; a caller parsing an empty
/// stdout must be told by the exit code, not left to notice.
#[test]
fn a_document_nobody_can_receive_is_not_success() {
    let root = temp_repo("dead-stdout");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);
    let writer = support::dead_stdout();
    let output = oakum(&root)
        .args(["status", "--json"])
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("report could not be delivered to stdout"),
        "{stderr}"
    );
}

#[test]
fn the_summary_ends_with_one_newline() {
    let root = temp_repo("one-newline");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);
    let output = oakum(&root).arg("status").output().expect("run");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.ends_with('\n') && !stdout.ends_with("\n\n"),
        "written as-is, no newline added or lost: {stdout:?}"
    );
}

/// The summary and `--json` share one `deliver_block`; pinning both keeps a
/// later split from turning either into a report that swallows the refusal.
#[test]
fn a_summary_nobody_can_receive_is_not_success() {
    let root = temp_repo("dead-stdout-summary");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);
    let writer = support::dead_stdout();
    let output = oakum(&root)
        .arg("status")
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("report could not be delivered to stdout"),
        "{stderr}"
    );
}

#[test]
fn json_emits_schema_version_one_and_planned_package() {
    let root = temp_repo("json");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);

    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value = support::output_schema::release_state(&stdout);
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["target"], "status");
    assert_eq!(value["packages"][0]["name"], "demo");
    assert_eq!(value["packages"][0]["ecosystem"], "cargo");
    assert_eq!(value["packages"][0]["from"], "0.1.0");
    assert_eq!(value["packages"][0]["to"], "0.1.1");
    assert_eq!(value["packages"][0]["bump"], "patch");
    assert_eq!(value["packages"][0]["source"]["kind"], "intent");
    assert_eq!(value["uncovered"], serde_json::json!([]));
    // An empty `uncovered` alone passes whether the look ran and found nothing
    // or never answered, so the outcome is named too.
    assert_eq!(value["coverage"], "ran");
}

/// `--help` now states which render a bare `status` produces. The claim is
/// only worth making if it stays true, and the reporter ran both commands to
/// find out (`okm-404.16`).
#[test]
fn a_bare_status_renders_the_summary_help_names_as_the_default() {
    let root = temp_repo("default-render");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);

    let bare = oakum(&root).args(["status"]).output().expect("run");
    let named = oakum(&root)
        .args(["status", "--template", "summary"])
        .output()
        .expect("run");
    assert!(
        bare.status.success(),
        "{}",
        String::from_utf8_lossy(&bare.stderr)
    );
    assert_eq!(bare.stdout, named.stdout);

    let help = oakum(&root)
        .args(["status", "--help"])
        .output()
        .expect("run");
    let help = String::from_utf8_lossy(&help.stdout);
    // The sentence, not two words that the pre-change help already satisfied:
    // `summary` matched "Only `summary` is built in" and `default` matched the
    // untouched `--from` line, so both assertions passed on the old wording.
    assert!(
        help.contains("built in, and it is the default"),
        "the help must say which render a bare `status` produces: {help}"
    );
}

#[test]
fn summary_template_lists_the_planned_bump() {
    let root = temp_repo("summary");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);

    let output = oakum(&root)
        .args(["status", "--template", "summary"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("## Release plan"), "{stdout}");
    assert!(stdout.contains("demo"), "{stdout}");
    assert!(stdout.contains("0.1.0"), "{stdout}");
    assert!(stdout.contains("0.1.1"), "{stdout}");
    assert!(stdout.contains("patch"), "{stdout}");
    assert!(stdout.contains("intent"), "{stdout}");
    assert!(
        !stdout.contains("No uncovered packages."),
        "empty uncovered is not a completed coverage check, got: {stdout}"
    );
}

#[test]
fn default_render_matches_summary_template() {
    let root = temp_repo("default");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);

    let default = oakum(&root).arg("status").output().expect("run");
    let named = oakum(&root)
        .args(["status", "--template", "summary"])
        .output()
        .expect("run");
    assert!(default.status.success());
    assert!(named.status.success());
    assert_eq!(default.stdout, named.stdout);
}

#[test]
fn unknown_template_fails() {
    let root = temp_repo("unknown");
    cargo_package(&root, "demo", "0.1.0");

    let output = oakum(&root)
        .args(["status", "--template", "slack"])
        .output()
        .expect("run");
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("unknown template"), "{err}");
    assert!(err.contains("summary"), "{err}");
}

#[test]
fn json_and_template_conflict() {
    let output = Command::new(env!("CARGO_BIN_EXE_oakum"))
        .args(["status", "--json", "--template", "summary"])
        .output()
        .expect("run");
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("cannot be used with") || err.contains("conflict"),
        "stderr should report a flag conflict, got: {err}"
    );
}

#[test]
fn empty_plan_is_still_schema_version_one() {
    let root = temp_repo("empty");
    cargo_package(&root, "demo", "0.1.0");

    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["target"], "status");
    assert_eq!(value["packages"], serde_json::json!([]));
    assert_eq!(value["uncovered"], serde_json::json!([]));
    // An empty `uncovered` alone passes whether the look ran and found nothing
    // or never answered, so the outcome is named too.
    assert_eq!(value["coverage"], "ran");
}

/// One cargo package under `config`, committed, then `src/lib.rs` changed in a
/// second commit with no bump file.
fn next_step_repo(label: &str, config: &str) -> Fixture {
    let root = temp_repo(label);
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/_config.toml"), config).expect("config");
    support::fixture::commit(&root, "init");
    fs::write(root.join("src/lib.rs"), "// changed\n").expect("change");
    support::fixture::commit(&root, "fix: touch demo");
    root
}

fn summary(root: &Fixture, args: &[&str]) -> String {
    let output = oakum(root).arg("status").args(args).output().expect("run");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_from_naming_no_ref_is_refused_in_every_config() {
    for (label, config) in [
        ("from-change-files", "conventional-commits = false\n"),
        (
            "from-commits-only",
            "change-files = false\nconventional-commits = true\n",
        ),
        (
            "from-dependency-updates",
            "dependency-updates = \"release\"\n",
        ),
    ] {
        let root = next_step_repo(label, config);
        for json in [false, true] {
            let mut command = oakum(&root);
            command.args(["status", "--from", "no-such-ref"]);
            if json {
                command.arg("--json");
            }
            let output = command.output().expect("run");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{label}: {stderr}");
            assert!(
                stderr.contains("no base ref to diff from (git has no `no-such-ref`)"),
                "{label}: {stderr}"
            );
            assert!(output.stdout.is_empty(), "{label}: no report on a refusal");
            // Refused before planning, so no look ran on the missing ref.
            assert!(!stderr.contains("unverified"), "{label}: {stderr}");
        }
        // A ref git has still plans.
        summary(&root, &["--from", "HEAD~1"]);
    }
}

/// An option or a range names no single commit to diff from, so it is
/// refused as a ref git has not got rather than with git's own output.
#[test]
fn a_from_that_is_an_option_or_a_range_is_no_ref() {
    let root = next_step_repo("from-not-a-ref", "conventional-commits = false\n");
    for from in ["--all", "HEAD~1..HEAD", "HEAD~1...HEAD"] {
        let output = oakum(&root)
            .args(["status", &format!("--from={from}")])
            .output()
            .expect("run");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{from}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "no base ref to diff from (`{from}` is a range or an option, not one ref)"
            )),
            "{from}: {stderr}"
        );
        assert!(!stderr.contains("rev-parse"), "{from}: {stderr}");
        assert!(output.stdout.is_empty(), "{from}: {stderr}");
    }
}

const ADD_HINT: &str = "No bump file is pending in `.changeset`. `oakum add` writes one";
const GENERATE_HINT: &str = "and `oakum generate` writes one from conventional commits";

/// What an empty plan suggests follows the config: `generate` only where it
/// may run, nothing when a pending bump file releases nothing, and no bump
/// file advice where intent comes from commits.
#[test]
fn an_empty_status_names_the_command_its_config_allows() {
    let add_only = next_step_repo("hint-add-only", "conventional-commits = false\n");
    let text = summary(&add_only, &[]);
    assert!(text.contains(&format!("{ADD_HINT}.\n")), "{text}");
    assert!(!text.contains("oakum generate"), "{text}");

    let both = next_step_repo(
        "hint-both",
        "change-files = true\nconventional-commits = true\n",
    );
    let text = summary(&both, &[]);
    assert!(
        text.contains(&format!("{ADD_HINT}, {GENERATE_HINT}.")),
        "{text}"
    );

    fs::write(
        add_only.join(".changeset/tests-only.md"),
        "---\ndemo: none\n---\n\nTests only.\n",
    )
    .expect("none bump file");
    let text = summary(&add_only, &[]);
    assert!(text.contains("No packages planned."), "{text}");
    assert!(!text.contains(ADD_HINT), "{text}");

    let commits = next_step_repo(
        "hint-commits",
        "change-files = false\nconventional-commits = true\n",
    );
    // An empty range: with no tag, the default reads every commit.
    let text = summary(&commits, &["--from", "HEAD"]);
    assert!(text.contains("No packages planned."), "{text}");
    assert!(!text.contains("oakum add"), "{text}");
}

/// `status` names what covers an uncovered package, as `check` does, and
/// offers `generate` only when the config allows it.
#[test]
fn an_uncovered_package_in_status_names_its_fix() {
    let add_only = next_step_repo("uncovered-add-only", "conventional-commits = false\n");
    let text = summary(&add_only, &["--from", "HEAD~1"]);
    assert!(
        text.contains(
            "Uncovered:\n\n- demo (`cargo`)\n\nCover each with `oakum add --packages <package>:<level>`"
        ),
        "{text}"
    );
    assert!(!text.contains("oakum generate"), "{text}");

    let both = next_step_repo(
        "uncovered-both",
        "change-files = true\nconventional-commits = true\n",
    );
    let text = summary(&both, &["--from", "HEAD~1"]);
    assert!(text.contains("`oakum generate --from "), "{text}");
}

/// `generate` writes intent for every commit in the range, so with a bump file
/// of its own the branch is not offered it, as in `check`.
#[test]
fn a_branch_with_its_own_bump_file_is_not_offered_generate() {
    let root = temp_repo("uncovered-own-bump-file");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"alpha\", \"beta\"]\n",
    )
    .expect("workspace");
    for name in ["alpha", "beta"] {
        fs::create_dir_all(root.join(name).join("src")).expect("src");
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .expect("member");
        fs::write(root.join(name).join("src/lib.rs"), "").expect("lib.rs");
    }
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(
        root.join(".changeset/_config.toml"),
        "change-files = true\nconventional-commits = true\n",
    )
    .expect("config");
    support::fixture::commit(&root, "init");
    for name in ["alpha", "beta"] {
        fs::write(root.join(name).join("src/lib.rs"), "// changed\n").expect("change");
    }
    fs::write(
        root.join(".changeset/alpha-fix.md"),
        "---\nalpha: patch\n---\n\nFix alpha.\n",
    )
    .expect("bump file");
    support::fixture::commit(&root, "fix: both");

    let text = summary(&root, &["--from", "HEAD~1"]);
    assert!(
        text.contains("Uncovered:\n\n- beta (`cargo`): commit `"),
        "{text}"
    );
    assert!(
        text.contains(
            "\"fix: both\" (fix) asks for a release: `oakum add --packages beta:patch`\n\nCover each"
        ),
        "{text}"
    );
    assert!(!text.contains("oakum generate"), "{text}");
}

#[test]
fn empty_plan_summary_has_no_table() {
    let root = temp_repo("empty-summary");
    cargo_package(&root, "demo", "0.1.0");

    let output = oakum(&root)
        .args(["status", "--template", "summary"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("## Release plan"), "{stdout}");
    assert!(stdout.contains("No packages planned."), "{stdout}");
    assert!(
        !stdout.contains("| Package |"),
        "empty plan must not print the table header, got: {stdout}"
    );
}

#[test]
fn semver_policy_takes_pre_1_major_to_1_0_0() {
    let root = temp_repo("semver");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(
        root.join(".changeset/_config.toml"),
        "versioning = \"semver\"\n",
    )
    .expect("config");
    fs::write(
        root.join(".changeset/one.md"),
        "---\ndemo: major\n---\n\nbreaking\n",
    )
    .expect("changeset");

    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(value["packages"][0]["from"], "0.1.0");
    assert_eq!(value["packages"][0]["to"], "1.0.0");
    assert_eq!(value["packages"][0]["bump"], "major");
}

#[test]
fn mismatched_tool_version_still_emits_status() {
    let root = temp_repo("toolver");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);
    fs::write(
        root.join(".changeset/_config.toml"),
        "tool-version = \"9.9.9\"\n",
    )
    .expect("config");

    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(err.trim_end(), TOOL_VERSION_WARNING);
    let value = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(value["packages"][0]["name"], "demo");
    assert_eq!(value["packages"][0]["to"], "0.1.1");
}

#[test]
fn no_config_says_defaults_are_in_effect_and_still_reports() {
    let root = temp_repo("no-config");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);

    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "`.changeset/_config.toml` not found; defaults in effect (run `oakum init` or `oakum migrate`)"
        ),
        "{stderr}"
    );
    let value = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(value["packages"][0]["name"], "demo");
}

#[test]
fn a_malformed_bump_file_fails_status_by_name() {
    let root = temp_repo("malformed");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);
    fs::write(root.join(".changeset/bad.md"), "not a bump file\n").expect("bad");

    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(
        !output.status.success(),
        "a malformed bump file must not report an empty plan; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("`bad.md` is not a bump file"), "{stderr}");
    assert!(output.stdout.is_empty(), "no JSON beside a refusal");
}

/// A bump file's name arrives from a pull request, and this refusal quotes it
/// without escaping it itself: `say_err` does, for every message.
#[cfg(unix)]
#[test]
fn a_refusal_naming_a_bump_file_reaches_the_terminal_escaped() {
    let root = temp_repo("escaped-name");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(
        root.join(".changeset/g\u{1b}[2J\u{202e}dm.x\u{200b}\u{feff}.md"),
        "---\nnosuchpkg: patch\n---\n\nnote\n",
    )
    .expect("bump file");

    let output = oakum(&root).args(["status"]).output().expect("run");

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("bump file `g\\u{1b}[2J\\u{202e}dm.x\\u{200b}\\u{feff}.md` names package"),
        "{stderr}"
    );
    for raw in ['\u{1b}', '\u{202e}', '\u{200b}', '\u{feff}'] {
        assert!(!stderr.contains(raw), "{stderr:?}");
    }
}

/// A Bun workspace keeps its catalog in `package.json`, which bun 1.4.5
/// resolves and oakum does not read: the refusal names Bun, not only the
/// `pnpm-workspace.yaml` such a repository never has.
#[test]
fn a_bun_workspace_catalog_is_named_as_unsupported() {
    let root = temp_repo("bun-catalog");
    fs::create_dir_all(root.join("packages/core")).expect("core");
    fs::write(
        root.join("package.json"),
        "{\"name\":\"root\",\"private\":true,\"workspaces\":{\"packages\":[\"packages/*\"],\"catalog\":{\"zod\":\"^3.23.0\"}}}\n",
    )
    .expect("root");
    fs::write(
        root.join("packages/core/package.json"),
        "{\"name\":\"@x/core\",\"version\":\"1.0.0\",\"dependencies\":{\"zod\":\"catalog:\"}}\n",
    )
    .expect("core");
    fs::write(root.join("bun.lock"), "{}\n").expect("bun.lock");
    support::fixture::commit(&root, "init");
    for inside in [root.to_path_buf(), root.join("packages/core")] {
        let output = oakum(&inside).arg("status").output().expect("oakum");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("unresolved catalog protocol"), "{stderr}");
        assert!(
            stderr.contains("this is a Bun workspace (`bun.lock`): oakum reads catalogs only from `pnpm-workspace.yaml`"),
            "from {}: {stderr}",
            inside.display()
        );
    }
}

/// What pnpm 12.26.0 wrote for [`unlinked_repo`]: both from the registry.
const UNLINKED_LOCK: &str = "lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

catalogs:
  default:
    a:
      specifier: ^1.0.0
      version: 1.0.2

importers:

  .: {}

  pkgs/a: {}

  pkgs/app:
    dependencies:
      a:
        specifier: 'catalog:'
        version: 1.0.2
    devDependencies:
      old-a:
        specifier: npm:a@1.0.0
        version: a@1.0.0
";

/// Member `a` at 2.0.0, and `app` naming it with ranges 2.0.0 does not meet.
fn unlinked_repo(label: &str, config: &str) -> Fixture {
    unlinked_repo_locked(label, config, "", Some(UNLINKED_LOCK))
}

fn unlinked_repo_locked(
    label: &str,
    config: &str,
    workspace_extra: &str,
    lock: Option<&str>,
) -> Fixture {
    let root = temp_repo(label);
    fs::create_dir_all(root.join("pkgs/a")).expect("a");
    fs::create_dir_all(root.join("pkgs/app")).expect("app");
    fs::write(
        root.join("package.json"),
        "{\"name\":\"root\",\"private\":true}\n",
    )
    .expect("root");
    fs::write(
        root.join("pnpm-workspace.yaml"),
        format!("packages:\n  - 'pkgs/*'\ncatalog:\n  a: '^1.0.0'\n{workspace_extra}"),
    )
    .expect("workspace");
    if let Some(lock) = lock {
        fs::write(root.join("pnpm-lock.yaml"), lock).expect("lock");
    }
    fs::write(
        root.join("pkgs/a/package.json"),
        "{\"name\":\"a\",\"version\":\"2.0.0\"}\n",
    )
    .expect("a");
    fs::write(
        root.join("pkgs/app/package.json"),
        "{\"name\":\"app\",\"version\":\"1.0.0\",\"dependencies\":{\"a\":\"catalog:\"},\"devDependencies\":{\"old-a\":\"npm:a@1.0.0\"}}\n",
    )
    .expect("app");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/_config.toml"), config).expect("config");
    support::fixture::commit(&root, "init");
    root
}

/// pnpm installs both from the registry, which only `status` says.
#[test]
fn status_names_a_member_named_dependency_pnpm_does_not_link() {
    let root = unlinked_repo("unlinked", "");
    let text = summary(&root, &[]);
    assert!(
        text.contains(
            "Named like a member, installed from the registry:\n\n\
             - app (`npm`) dependencies `a` from catalog `default`: `^1.0.0` does not match the member's 2.0.0\n\
             - app (`npm`) devDependencies `a` as `old-a`: `1.0.0` does not match the member's 2.0.0\n"
        ),
        "{text}"
    );
    let json = support::output_schema::release_state(&summary(&root, &["--json"]));
    assert_eq!(
        json["unlinked"][1],
        serde_json::json!({
            "name": "app",
            "ecosystem": "npm",
            "table": "devDependencies",
            "declared_as": "old-a",
            "on": "a",
            "range": "1.0.0",
            "catalog": null,
            "member_version": "2.0.0",
        }),
        "{json}"
    );

    assert_eq!(json["unlinked_look"], "ran", "{json}");

    let excluded = unlinked_repo("unlinked-excluded", "exclude = [\"app\"]\n");
    let text = summary(&excluded, &[]);
    assert!(!text.contains("installed from the registry"), "{text}");
}

/// pnpm applies an override with a parent selector and records the link in
/// the lockfile.
#[test]
fn status_reads_what_pnpm_linked_from_the_lockfile() {
    let lock = UNLINKED_LOCK
        .replace(
            "catalogs:\n  default:\n    a:\n      specifier: ^1.0.0\n      version: 1.0.2\n",
            "overrides:\n  app>a: workspace:*\n",
        )
        .replace(
            "      a:\n        specifier: 'catalog:'\n        version: 1.0.2\n",
            "      a:\n        specifier: workspace:*\n        version: link:../a\n",
        );
    let root = unlinked_repo_locked(
        "unlinked-override",
        "",
        "overrides:\n  'app>a': 'workspace:*'\n",
        Some(&lock),
    );
    let json = support::output_schema::release_state(&summary(&root, &["--json"]));
    assert_eq!(json["unlinked_look"], "ran", "{json}");
    let listed: Vec<&str> = json["unlinked"]
        .as_array()
        .expect("unlinked")
        .iter()
        .map(|entry| entry["declared_as"].as_str().expect("declared_as"))
        .collect();
    assert_eq!(listed, ["old-a"], "{json}");
}

#[test]
fn status_needs_no_lockfile_when_nothing_is_named_like_a_member() {
    let root = temp_repo("unlinked-none");
    cargo_package(&root, "demo", "0.1.0");
    let text = summary(&root, &[]);
    assert!(!text.contains("Not checked for dependencies"), "{text}");
    let json = support::output_schema::release_state(&summary(&root, &["--json"]));
    assert_eq!(json["unlinked_look"], "ran", "{json}");
    assert_eq!(json["unlinked_failure"], Value::Null, "{json}");
}

/// Without a lockfile that agrees with the manifests, `status` says it did not
/// look, rather than an empty list that reads as none.
#[test]
fn status_says_when_it_could_not_read_the_lockfile() {
    let stale = UNLINKED_LOCK.replace(
        "    devDependencies:\n      old-a:\n        specifier: npm:a@1.0.0\n        version: a@1.0.0\n",
        "",
    );
    for (label, lock, why) in [
        (
            "unlinked-no-lock",
            None,
            "there is no `pnpm-lock.yaml`; run `pnpm install` to write one",
        ),
        (
            "unlinked-stale-lock",
            Some(stale.as_str()),
            "`pnpm-lock.yaml` does not agree with the manifests; run `pnpm install` to update it",
        ),
    ] {
        let root = unlinked_repo_locked(label, "", "", lock);
        let output = oakum(&root).arg("status").output().expect("oakum");
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{label}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            text.contains(&format!(
                "Not checked for dependencies named like a member and installed from the registry: {why}\n"
            )),
            "{label}: {text}"
        );
        let json = support::output_schema::release_state(&summary(&root, &["--json"]));
        assert_eq!(json["unlinked_look"], "failed", "{label}: {json}");
        assert_eq!(json["unlinked_failure"], why, "{label}: {json}");
        assert_eq!(json["unlinked"], serde_json::json!([]), "{label}: {json}");
    }
}

/// The summary is a report a person reads, and pnpm takes any package name.
#[cfg(unix)]
#[test]
fn the_summary_escapes_a_package_name() {
    let root = temp_repo("escaped-package");
    fs::create_dir_all(root.join("pkgs/a")).expect("pkg");
    fs::write(
        root.join("package.json"),
        "{\"name\":\"root\",\"private\":true}\n",
    )
    .expect("root");
    fs::write(
        root.join("pnpm-workspace.yaml"),
        "packages:\n  - 'pkgs/*'\n",
    )
    .expect("workspace");
    fs::write(
        root.join("pkgs/a/package.json"),
        "{\"name\":\"ev\\u001b[2Jil\\u202ex\",\"version\":\"1.0.0\"}\n",
    )
    .expect("package");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(
        root.join(".changeset/one.md"),
        "---\nev\u{1b}[2Jil\u{202e}x: patch\n---\n\nnote\n",
    )
    .expect("bump file");

    let output = oakum(&root).args(["status"]).output().expect("run");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("ev\\u{1b}[2Jil\\u{202e}x"), "{stdout}");
    assert!(
        !stdout.contains('\u{1b}') && !stdout.contains('\u{202e}'),
        "{stdout:?}"
    );
}

/// A tool's colour and CRLF are its formatting, not text to escape: cargo
/// under `CARGO_TERM_COLOR=always` would otherwise print `\u{1b}[1m` noise.
#[cfg(unix)]
#[test]
fn a_tool_error_quoted_in_a_refusal_drops_its_colour() {
    let root = temp_repo("tool-colour");
    cargo_package(&root, "demo", "0.1.0");
    let shim = support::tools::path_shim(
        &root,
        "cargo",
        "#!/bin/sh\nprintf '\\033[1m\\033[91merror\\033[0m: unclosed table\\r\\n' >&2\nexit 101\n",
    );

    let output = oakum(&root)
        .args(["status"])
        .env("PATH", support::tools::path_prefixed_by(&shim))
        .output()
        .expect("run");

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("error: unclosed table"), "{stderr}");
    assert!(
        !stderr.contains("\\u{1b}") && !stderr.contains("\\r"),
        "{stderr}"
    );
}

/// pnpm colours its errors even into a pipe, on whichever stream it picks;
/// every other pnpm call goes to the real one.
#[cfg(unix)]
#[test]
fn a_pnpm_error_quoted_in_a_refusal_drops_its_colour() {
    for (failing, stream, call) in [("list", ">&2", "pnpm list"), ("root", "", "pnpm root -w")] {
        let root = temp_repo(&format!("pnpm-colour-{failing}"));
        fs::create_dir_all(root.join("pkgs/a")).expect("pkg");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - 'pkgs/*'\n",
        )
        .expect("workspace");
        fs::write(
            root.join("pkgs/a/package.json"),
            "{\"name\":\"a\",\"version\":\"0.1.0\"}\n",
        )
        .expect("package");
        let shim = support::tools::path_shim(
            &root,
            "pnpm",
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = {failing} ]; then\n    printf '\\033[31mERR_PNPM_X\\033[39m broke\\r\\n' {stream}\n    exit 1\n  fi\ndone\nexec {} \"$@\"\n",
                support::tools::ambient_tool("pnpm").display()
            ),
        );

        let output = oakum(&root)
            .args(["status"])
            .env("PATH", support::tools::path_prefixed_by(&shim))
            .output()
            .expect("run");

        assert_eq!(output.status.code(), Some(1), "pnpm {failing}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("{call} exited 1: ERR_PNPM_X broke")),
            "pnpm {failing}: {stderr}"
        );
        assert!(
            !stderr.contains("\\u{1b}") && !stderr.contains("\\r"),
            "pnpm {failing}: {stderr}"
        );
    }
}

#[test]
fn a_present_config_gets_no_defaults_note() {
    let root = temp_repo("config-present");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);
    fs::write(root.join(".changeset/_config.toml"), "").expect("config");

    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("defaults in effect"),
        "a present config is not reported as absent: {stderr}"
    );
}

/// A real repository, unlike [`temp_repo`]'s fake `.git`: the coverage look and
/// `--from` both need git to answer.
fn temp_git_repo(label: &str) -> Fixture {
    support::fixture::git_repo("status", label)
}

/// `check` refuses on this config; `status` prints `No packages planned.` and
/// exits 0, the same sentence it prints while waiting for a bump file
/// (`okm-404.23`). `status` reports rather than gates, so the exit code stays 0
/// and the summary carries the difference.
#[test]
fn a_config_that_manages_nothing_says_so_rather_than_planning_nothing() {
    let root = temp_git_repo("manages-nothing-summary");
    fs::write(
        root.join("package.json"),
        "{\n  \"name\": \"demo\",\n  \"version\": \"0.1.0\",\n  \"private\": true\n}\n",
    )
    .expect("package.json");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/_config.toml"), "").expect("config");
    support::fixture::commit(&root, "init");

    let output = oakum(&root).args(["status"]).output().expect("run");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "status reports, it does not gate: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("No packages planned."), "{stdout}");
    assert!(
        stdout.contains("manages no package on either axis"),
        "and says the plan can never be non-empty: {stdout}"
    );
}

/// The JSON half of the same fact: a dashboard reading `packages: []` cannot
/// otherwise tell a quiet repository from one that can never release.
#[test]
fn a_config_that_manages_nothing_carries_the_fact_in_json() {
    let root = temp_git_repo("manages-nothing-json");
    fs::write(
        root.join("package.json"),
        "{\n  \"name\": \"demo\",\n  \"version\": \"0.1.0\",\n  \"private\": true\n}\n",
    )
    .expect("package.json");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/_config.toml"), "").expect("config");
    support::fixture::commit(&root, "init");

    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(output.status.success());
    let json = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(json["manages_nothing"], Value::Bool(true));
    assert_eq!(json["packages"], Value::Array(vec![]));
    assert_eq!(json["schema_version"], 1, "additive, not a new shape");
}

/// An empty `uncovered` means the look ran and found nothing, which holds only
/// while `status` runs the coverage look itself rather than deferring it to
/// `check`.
#[test]
fn a_changed_package_with_no_bump_file_is_reported_as_uncovered() {
    let root = temp_git_repo("uncovered-real");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/_config.toml"), "").expect("config");
    support::fixture::commit(&root, "init");
    fs::write(root.join("src/lib.rs"), "// changed\n").expect("change");
    support::fixture::commit(&root, "touch demo");

    let output = oakum(&root)
        .args(["status", "--json", "--from", "HEAD~1"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(json["coverage"], Value::String(String::from("ran")));
    assert_eq!(
        json["uncovered"][0]["name"],
        Value::String(String::from("demo"))
    );
}

/// A tree git cannot diff is not a tree with nothing uncovered. `status`
/// reports the plan either way — it is not a gate — but it does not claim a
/// look it could not make.
#[test]
fn a_tree_git_cannot_diff_says_the_coverage_look_did_not_run() {
    let root = unreadable_repo("coverage-unchecked");
    cargo_package(&root, "demo", "0.1.0");
    write_patch_changeset(&root);
    fs::write(root.join(".changeset/_config.toml"), "").expect("config");

    let output = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "a failed look does not fail the report: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("coverage not checked"), "{stderr}");
    let json = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(json["coverage"], Value::String(String::from("failed")));
    assert_eq!(json["uncovered"], Value::Array(vec![]));
}

/// `alpha` publishable, `beta` not, and `beta`'s source changed in HEAD. The
/// shape okm-404.26 records, built once because two tests turn on what the
/// config says about `beta`.
fn mixed_workspace_with_beta_changed(label: &str, config_extra: &str) -> Fixture {
    let root = temp_git_repo(label);
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"alpha\", \"beta\"]\n",
    )
    .expect("workspace");
    for (name, extra) in [("alpha", ""), ("beta", "publish = false\n")] {
        let path = root.join(name);
        fs::create_dir_all(path.join("src")).expect("src");
        fs::write(
            path.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{extra}"
            ),
        )
        .expect("member");
        fs::write(path.join("src/lib.rs"), "").expect("lib.rs");
    }
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/_config.toml"), config_extra).expect("config");
    support::fixture::commit(&root, "init");
    fs::write(root.join("beta/src/lib.rs"), "// changed\n").expect("change");
    support::fixture::commit(&root, "touch beta");
    root
}

/// The report `check` deliberately does not make. A private member changed and
/// no bump file could ever cover it, which is worth seeing in the command whose
/// job is showing you things — and worth not failing a gate over (`okm-404.26`).
#[test]
fn a_changed_package_the_config_cannot_version_is_reported() {
    let root = mixed_workspace_with_beta_changed("unmanaged-reported", "");

    let output = oakum(&root)
        .args(["status", "--json", "--from", "HEAD~1"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "status reports, it does not gate: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(
        json["unmanaged"][0]["name"],
        Value::String(String::from("beta"))
    );
    assert_eq!(
        json["uncovered"],
        Value::Array(vec![]),
        "beta is not uncovered — it can never be covered"
    );

    let rendered = oakum(&root)
        .args(["status", "--from", "HEAD~1"])
        .output()
        .expect("run");
    let stdout = String::from_utf8_lossy(&rendered.stdout);
    assert!(
        stdout.contains("Changed but not version-managed: beta (`cargo`)"),
        "and the render says so too, since stderr does not travel: {stdout}"
    );
}

/// A shallow clone resolves the default base to HEAD itself, so the diff comes
/// back empty and every changed package looks covered. `actions/checkout`
/// clones that way by default, which makes it the common CI shape.
#[test]
fn a_shallow_clone_does_not_report_a_clean_coverage_look() {
    let src = temp_git_repo("shallow-src");
    cargo_package(&src, "demo", "0.1.0");
    fs::create_dir_all(src.join(".changeset")).expect("changeset");
    fs::write(src.join(".changeset/_config.toml"), "").expect("config");
    support::fixture::commit(&src, "one");
    fs::write(src.join("src/lib.rs"), "// changed\n").expect("change");
    support::fixture::commit(&src, "two");

    let dest = support::fixture::sibling(&src, "shallow");
    support::fixture::git(
        &src,
        &[
            "-c",
            "protocol.file.allow=always",
            "clone",
            "--depth=1",
            "--no-local",
            src.to_str().expect("utf-8"),
            dest.to_str().expect("utf-8"),
        ],
    );

    let output = oakum(&dest)
        .args(["status", "--json"])
        .output()
        .expect("run");
    assert!(output.status.success());
    let json = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(
        json["coverage"],
        Value::String(String::from("failed")),
        "a truncated history is not a clean look: {json}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("shallow clone"), "{stderr}");
}

/// An exclusion is a decision someone wrote down, so the report must not accuse
/// them of an omission. Nothing else pins this on the reporting path:
/// substituting `Unmanaged` for `Excluded` left the whole suite green.
#[test]
fn a_changed_package_removed_by_exclude_is_not_reported_as_unmanaged() {
    let root = mixed_workspace_with_beta_changed("unmanaged-excluded", "exclude = [\"beta\"]\n");

    let output = oakum(&root)
        .args(["status", "--json", "--from", "HEAD~1"])
        .output()
        .expect("run");
    assert!(output.status.success());
    let json = support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(
        json["unmanaged"],
        Value::Array(vec![]),
        "an exclusion is not an omission: {json}"
    );
    assert_eq!(
        json["coverage"],
        Value::String(String::from("ran")),
        "and the look still ran: {json}"
    );

    let rendered = oakum(&root)
        .args(["status", "--from", "HEAD~1"])
        .output()
        .expect("run");
    let stdout = String::from_utf8_lossy(&rendered.stdout);
    assert!(
        !stdout.contains("Changed but not version-managed"),
        "{stdout}"
    );
}

/// Commits-only intent, `beta` private, and a `fix(beta)` commit that changes
/// `touched` alone.
fn commit_naming_private_beta(label: &str, config_extra: &str, touched: &str) -> Fixture {
    let root = mixed_workspace_with_beta_changed(
        label,
        &format!("change-files = false\nconventional-commits = true\n{config_extra}"),
    );
    fs::write(root.join(touched), "// named\n").expect("change");
    support::fixture::commit(&root, "fix(beta): a private bug");
    root
}

fn status_json(root: &Fixture) -> Value {
    let output = oakum(root)
        .args(["status", "--json", "--from", "HEAD~1"])
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "status reports, it does not gate: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    support::output_schema::release_state(&String::from_utf8_lossy(&output.stdout))
}

/// A commit scoped to a package the config keeps but cannot version releases
/// nothing, and `status` says so.
#[test]
fn a_commit_naming_an_unversioned_package_is_reported() {
    let root = commit_naming_private_beta("named-unmanaged", "", "README.md");

    let json = status_json(&root);
    assert_eq!(
        json["named_unmanaged"][0]["name"],
        Value::String(String::from("beta")),
        "{json}"
    );
    assert_eq!(json["unmanaged"], Value::Array(vec![]), "{json}");

    let rendered = oakum(&root)
        .args(["status", "--from", "HEAD~1"])
        .output()
        .expect("run");
    let stdout = String::from_utf8_lossy(&rendered.stdout);
    assert!(
        stdout.contains("Named by a commit but not version-managed: beta (`cargo`)"),
        "{stdout}"
    );
}

/// An exclusion is a decision, so a commit naming the excluded package is not
/// reported as an omission.
#[test]
fn a_commit_naming_an_excluded_package_is_not_reported() {
    let root = commit_naming_private_beta("named-excluded", "exclude = [\"beta\"]\n", "README.md");

    let json = status_json(&root);
    assert_eq!(json["named_unmanaged"], Value::Array(vec![]), "{json}");
}

/// A package both named and changed is already under `unmanaged`; listing it
/// twice would ask for the same fix twice.
#[test]
fn a_named_package_that_also_changed_is_listed_once() {
    let root = commit_naming_private_beta("named-and-changed", "", "beta/src/lib.rs");

    let json = status_json(&root);
    assert_eq!(
        json["unmanaged"][0]["name"],
        Value::String(String::from("beta")),
        "{json}"
    );
    assert_eq!(json["named_unmanaged"], Value::Array(vec![]), "{json}");
}
