//! `oakum release` tags and creates GitHub releases (`okm-mog`).

use crate::support;

use std::fs;
use std::path::Path;
#[cfg(unix)]
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use httpmock::prelude::*;
use serde_json::json;
#[cfg(unix)]
use support::fixture::deadline_turn;
use support::fixture::{
    add_bare_origin, cargo_package, commit, git, git_repo, git_stdout, head_sha, oakum,
    private_workspace, sibling, tag_members_at_version, Fixture,
};
use support::repo_files::pinned_config;
#[cfg(unix)]
use support::tools::{ambient_tool, install_executable, path_prefixed_by, path_shim};

fn temp_git_repo(label: &str) -> Fixture {
    let root = git_repo("release", label);
    pinned_config(&root);
    root
}

fn oakum_release(root: &Path) -> std::process::Command {
    let mut cmd = oakum(root);
    cmd.env_remove("GITHUB_ACTIONS");
    cmd.env("OAKUM_HANDOFF_FAST", "1");
    cmd
}

/// The exit code beside the streams; `run_release`'s bool collapses `1` and `2`.
fn run_release_exit(root: &Path) -> (Option<i32>, String, String) {
    let out = oakum_release(root)
        .arg("release")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .output()
        .expect("oakum release");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run_release(root: &Path) -> (bool, String, String) {
    let out = oakum_release(root)
        .arg("release")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .output()
        .expect("oakum release");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn local_tags(root: &Path) -> String {
    git_stdout(root, &["tag", "--list"])
}

fn commit_at(root: &Path, reference: &str) -> String {
    git_stdout(root, &["rev-parse", &format!("{reference}^{{commit}}")])
}

fn assert_annotated(root: &Path, name: &str) {
    assert_eq!(git_stdout(root, &["cat-file", "-t", name]), "tag", "{name}");
}

fn pending_demo(label: &str) -> Fixture {
    let root = temp_git_repo(label);
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "version");
    root
}

/// Adds the working tree to [`pending_demo`]'s version commit, as `version`
/// writes a release's files in one commit: the tag goes on that commit, so a
/// later commit is outside the release.
fn fold_into_version(root: &Fixture) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--amend", "--no-edit"]);
}

fn write_workflow(root: &Path, name: &str, body: &str) {
    let dir = root.join(".github/workflows");
    fs::create_dir_all(&dir).expect("workflows");
    fs::write(dir.join(name), body).expect("workflow");
}

/// Push- and create-event runs carry the ref's short name as `head_branch`,
/// and oakum only accepts a run whose `head_branch` names the tag being
/// confirmed — so every scripted push or create run states which ref it came from.
#[derive(Clone)]
enum RunHit {
    Empty,
    Run {
        id: u64,
        path: String,
        branch: &'static str,
    },
    Runs {
        ids: Vec<u64>,
        path: String,
        branch: &'static str,
    },
    RunWithoutPath {
        id: u64,
    },
    RunWithoutEvent {
        id: u64,
        path: String,
    },
    Event {
        id: u64,
        path: String,
        event: &'static str,
        branch: Option<&'static str>,
    },
    Page(Vec<(u64, String, &'static str, Option<&'static str>)>),
    Incomplete(Vec<PartialRun>),
    Fail(u16),
}

/// `(id, path, event, head_branch)`, any of which GitHub may omit.
type PartialRun = (
    u64,
    Option<String>,
    Option<&'static str>,
    Option<&'static str>,
);

fn run_json(
    sha: &str,
    id: u64,
    path: Option<&str>,
    event: Option<&str>,
    branch: Option<&str>,
) -> serde_json::Value {
    let mut run = json!({
        "id": id,
        "head_sha": sha,
        "status": "queued",
        "conclusion": null,
        "html_url": format!("https://github.com/oakoss/oakum/actions/runs/{id}")
    });
    if let Some(path) = path {
        run["path"] = json!(path);
    }
    if let Some(event) = event {
        run["event"] = json!(event);
    }
    if let Some(branch) = branch {
        run["head_branch"] = json!(branch);
    }
    run
}

fn run_hit_response(sha: &str, hit: &RunHit) -> (u16, serde_json::Value) {
    match hit {
        RunHit::Empty => (200, json!({ "total_count": 0, "workflow_runs": [] })),
        RunHit::Run { id, path, branch } => (
            200,
            json!({
                "total_count": 1,
                "workflow_runs": [run_json(sha, *id, Some(path), Some("push"), Some(branch))]
            }),
        ),
        RunHit::Runs { ids, path, branch } => (
            200,
            json!({
                "total_count": ids.len(),
                "workflow_runs": ids.iter().map(|id| run_json(sha, *id, Some(path), Some("push"), Some(branch))).collect::<Vec<_>>()
            }),
        ),
        RunHit::RunWithoutPath { id } => (
            200,
            json!({
                "total_count": 1,
                "workflow_runs": [run_json(sha, *id, None, Some("push"), None)]
            }),
        ),
        RunHit::RunWithoutEvent { id, path } => (
            200,
            json!({
                "total_count": 1,
                "workflow_runs": [run_json(sha, *id, Some(path), None, None)]
            }),
        ),
        RunHit::Event {
            id,
            path,
            event,
            branch,
        } => (
            200,
            json!({
                "total_count": 1,
                "workflow_runs": [run_json(sha, *id, Some(path), Some(event), *branch)]
            }),
        ),
        RunHit::Page(runs) => (
            200,
            json!({
                "total_count": runs.len(),
                "workflow_runs": runs
                    .iter()
                    .map(|(id, path, event, branch)| run_json(sha, *id, Some(path), Some(event), *branch))
                    .collect::<Vec<_>>()
            }),
        ),
        RunHit::Incomplete(runs) => (
            200,
            json!({
                "total_count": runs.len(),
                "workflow_runs": runs
                    .iter()
                    .map(|(id, path, event, branch)| run_json(sha, *id, path.as_deref(), *event, *branch))
                    .collect::<Vec<_>>()
            }),
        ),
        RunHit::Fail(status) => (*status, json!({ "message": "error" })),
    }
}

fn mock_workflow_runs<'a>(
    server: &'a MockServer,
    sha: &str,
    path: &str,
    empty: bool,
) -> httpmock::Mock<'a> {
    let (status, runs) = if empty {
        run_hit_response(sha, &RunHit::Empty)
    } else {
        run_hit_response(
            sha,
            &RunHit::Run {
                id: 9,
                path: path.to_owned(),
                branch: "v0.1.1",
            },
        )
    };
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/actions/runs")
            .query_param("head_sha", sha)
            .query_param("per_page", "100");
        then.status(status).json_body(runs);
    })
}

fn mock_workflow_hits<'a>(
    server: &'a MockServer,
    sha: &str,
    hits: &[RunHit],
) -> Vec<httpmock::Mock<'a>> {
    let n = Arc::new(AtomicUsize::new(0));
    hits.iter()
        .enumerate()
        .map(|(i, hit)| {
            let n = n.clone();
            let (status, body) = run_hit_response(sha, hit);
            server.mock(move |when, then| {
                when.method(GET)
                    .path("/repos/oakoss/oakum/actions/runs")
                    .query_param("head_sha", sha)
                    .query_param("per_page", "100")
                    .is_true(move |_| {
                        if n.load(Ordering::SeqCst) == i {
                            n.fetch_add(1, Ordering::SeqCst);
                            true
                        } else {
                            false
                        }
                    });
                then.status(status).json_body(body);
            })
        })
        .collect()
}

/// A tag at HEAD with a matching manifest plans nothing locally, but whether
/// that tag ever became a release is only visible through GitHub. Without a
/// token oakum cannot look, and saying `nothing to release` there is the
/// reassuring-and-wrong answer this tool exists to refuse.
#[test]
fn no_token_cannot_confirm_a_tag_was_released() {
    let root = temp_git_repo("clean");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    add_bare_origin(&root);
    let (code, stdout, stderr) = run_release_exit(&root);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert_eq!(
        code,
        Some(2),
        "unverified is exit 2, not merely non-zero: {stdout}{stderr}"
    );
    assert!(
        stderr.contains("GITHUB_TOKEN and GH_TOKEN are both unset"),
        "the refusal must name what was missing: {stderr}"
    );
    assert!(
        !stdout.contains("nothing to release"),
        "a look that never happened must not print a verdict: {stdout}"
    );
}

/// No tag at all means `resume_tags` asks GitHub nothing, so the answer is
/// fully local and a verdict is honest. Measured: gating the refusal on
/// `planned.is_empty()` alone refuses here and in
/// `remote_but_no_token_with_nothing_to_look_at_answers_locally`.
#[test]
fn no_tag_at_head_answers_locally_without_a_token() {
    let root = temp_git_repo("locally-answerable");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    let (ok, stdout, stderr) = run_release(&root);
    assert!(ok, "a local answer must not refuse: {stdout}{stderr}");
    assert!(stdout.contains("nothing to release"), "{stdout}");
}

/// The ordinary state right after a release: the tag is one commit back and
/// HEAD has moved on. Its release can still be missing, so `resume_tags` asks
/// about it and a missing token hides the answer.
#[test]
fn a_tag_behind_head_cannot_be_confirmed_without_a_token() {
    let root = temp_git_repo("tag-behind-head");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    fs::write(root.join("after.txt"), "later").expect("after");
    commit(&root, "later");
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "a look that never happened must not pass: {stdout}");
    assert!(
        stderr.contains("unverified: a tagged version has no local plan"),
        "{stderr}"
    );
    assert!(
        !stdout.contains("nothing to release"),
        "a look that never happened must not print a verdict: {stdout}"
    );
}

/// Measured: before this test, replacing the both-absent arm with
/// `unreachable!()` left all 27 test binaries green.
#[test]
fn neither_remote_nor_token_names_both() {
    let root = temp_git_repo("neither-prerequisite");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    let (ok, _stdout, stderr) = run_release(&root);
    assert!(!ok, "{stderr}");
    assert!(stderr.contains("this repository has no remote"), "{stderr}");
    assert!(
        stderr.contains("GITHUB_TOKEN and GH_TOKEN are both unset"),
        "the message must name both, not one: {stderr}"
    );
}

/// The other half of the same refusal: no remote is equally a look that could
/// not happen, and the message must say which one it was.
#[test]
fn no_remote_cannot_confirm_a_tag_was_released() {
    let root = temp_git_repo("unreleased-no-remote");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "test-token")
        .output()
        .expect("oakum release");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(
        stderr.contains("this repository has no remote"),
        "the refusal must name what was missing: {stderr}"
    );
    // The "no remotes to push tags to" error also contains
    // "no remote", so assert a phrase only this refusal produces.
    assert!(
        stderr.contains("missing its release"),
        "this must be the could-not-look refusal, not the push-target one: {stderr}"
    );
}

#[test]
fn leftover_tag_is_unverified_and_creates_no_tag() {
    let root = temp_git_repo("leftover");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "other-v1.0.0"]);
    let check = oakum_release(&root).arg("check").output().expect("check");
    let release = oakum_release(&root)
        .arg("release")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .output()
        .expect("release");
    assert!(!check.status.success());
    assert!(!release.status.success());
    let check_err = String::from_utf8_lossy(&check.stderr);
    let release_err = String::from_utf8_lossy(&release.stderr);
    assert!(check_err.contains("unverified"), "{check_err}");
    assert!(release_err.contains("unverified"), "{release_err}");
    assert!(release_err.contains("other-v1.0.0"), "{release_err}");
    assert_eq!(local_tags(&root).trim(), "other-v1.0.0");
}

#[test]
fn tag_drift_fails_check_and_release_needs_a_token() {
    let root = pending_demo("drift-token");
    add_bare_origin(&root);
    let check = oakum_release(&root).arg("check").output().expect("check");
    assert!(!check.status.success());
    let check_err = String::from_utf8_lossy(&check.stderr);
    assert!(check_err.contains("above tagged"), "{check_err}");
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(
        stderr.contains("GITHUB_TOKEN") && stderr.contains("GH_TOKEN"),
        "{stderr}"
    );
    assert!(!stderr.contains("bumped without a tag"), "{stderr}");
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

#[test]
fn skip_ci_head_creates_no_tag() {
    let root = temp_git_repo("skip");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "version [skip ci]");
    add_bare_origin(&root);
    let server = MockServer::start();
    let lookup = mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stderr_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("skip-ci"), "{stderr}");
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
    // One read-only lookup precedes the refusal: the gate keys on the push
    // set preflight settles, so preflight's release question is asked first.
    lookup.assert_calls(1);
    create.assert_calls(0);
}

/// The gate covers the resume path: a tag cut at a skip-ci HEAD whose
/// release is missing is refused before anything is created or pushed.
#[test]
fn skip_ci_head_stops_a_resume_before_it_releases() {
    let root = temp_git_repo("skip-resume");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "version [skip ci]");
    git(&root, &["tag", "v0.1.0"]);
    add_bare_origin(&root);
    let server = MockServer::start();
    let lookup = mock_lookup_empty(&server, "v0.1.0");
    let create = mock_create(&server, "v0.1.0", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stderr_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("skip-ci"), "{stderr}");
    lookup.assert_calls(1);
    create.assert_calls(0);
}

/// A resumed tag is pushed at its own commit, so the gate reads that commit,
/// not HEAD: a tag cut at a skip-ci commit stays refused after HEAD moves on.
#[test]
fn skip_ci_tagged_commit_stops_a_resume_even_after_head_moves() {
    let root = temp_git_repo("skip-resume-behind");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "version [skip ci]");
    git(&root, &["tag", "v0.1.0"]);
    fs::write(root.join("README.md"), "docs\n").expect("readme");
    commit(&root, "docs: clean follow-up");
    add_bare_origin(&root);
    let server = MockServer::start();
    let lookup = mock_lookup_empty(&server, "v0.1.0");
    let create = mock_create(&server, "v0.1.0", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stderr_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("skip-ci"), "{stderr}");
    assert!(stderr.contains("v0.1.0"), "{stderr}");
    lookup.assert_calls(1);
    create.assert_calls(0);
}

/// The steady state: tag cut at a skip-ci commit, release already on GitHub.
/// Nothing will be pushed, so nothing is gated — every later `oakum release`
/// stays a no-op instead of a permanent refusal.
#[test]
fn skip_ci_tagged_commit_with_existing_release_is_nothing_to_release() {
    let root = temp_git_repo("skip-released");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "chore(release): v0.1.0 [skip ci]");
    git(&root, &["tag", "v0.1.0"]);
    add_bare_origin(&root);
    git(&root, &["push", "origin", "refs/tags/v0.1.0"]);
    let server = MockServer::start();
    let lookup = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.0");
        then.status(200).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.0",
            "tag_name": "v0.1.0"
        }));
    });
    let create = mock_create(&server, "v0.1.0", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        stdout_of(&out).contains("nothing to release"),
        "{}",
        stdout_of(&out)
    );
    lookup.assert_calls(1);
    create.assert_calls(0);
}

/// With nothing to tag there is no release for GitHub to suppress, so a
/// skip-ci HEAD is not gated and the answer stays local.
#[test]
fn skip_ci_head_with_nothing_to_release_answers_locally() {
    let root = temp_git_repo("skip-noop");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "docs: fix [skip ci]");
    add_bare_origin(&root);
    let (ok, stdout, stderr) = run_release(&root);
    assert!(ok, "{stdout}{stderr}");
    assert!(stdout.contains("nothing to release"), "{stdout}");
}

/// A remote that is not a github.com URL leaves the release lookup unmade, so
/// the outcome class is `unverified`, not a plain error.
#[test]
fn a_non_github_remote_reports_unverified() {
    let root = temp_git_repo("gitlab-remote");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://gitlab.invalid/oakoss/demo.git",
        ],
    );
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env_remove("GITHUB_REPOSITORY")
        .output()
        .expect("release");
    assert!(!out.status.success(), "a slugless remote must not pass");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(
        stderr.contains("not a github.com owner/repo URL"),
        "{stderr}"
    );
}

#[test]
fn no_config_is_unverified_and_creates_no_tag() {
    let root = git_repo("release", "no-config");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "version");
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(
        stderr.contains(
            "unverified: `.changeset/_config.toml` not found; run `oakum init` or `oakum migrate`"
        ),
        "{stderr}"
    );
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

#[test]
fn a_mismatched_pin_creates_no_tag() {
    let root = pending_demo("toolver");
    fs::write(
        root.join(".mise.toml"),
        "[tools]\n\"cargo:oakum\" = \"9.9.9\"\n",
    )
    .expect("mise pin");
    commit(&root, "pin");
    let (code, _, stderr) = run_release_exit(&root);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("but the install pin is `9.9.9` (.mise.toml); install oakum `9.9.9`"),
        "{stderr}"
    );
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

#[test]
fn creates_github_release_when_remote_tag_already_at_head() {
    let root = pending_demo("remote-at-head");
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    git(&root, &["tag", "-d", "v0.1.1"]);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        stdout_of(&out).contains("https://github.com/oakoss/oakum/releases/tag/v0.1.1"),
        "{}",
        stdout_of(&out)
    );
    create.assert();
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

#[test]
fn remote_tag_at_other_commit_creates_no_github_release() {
    let root = temp_git_repo("remote-other");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    git(&root, &["tag", "v0.1.1"]);
    add_bare_origin(&root);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    git(&root, &["tag", "-d", "v0.1.1"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "version");
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("already has tag"), "{stderr}");
    create.assert_calls(0);
    assert!(
        !local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

/// `pushurl` can be set more than once, and measured, `git push` contacts every
/// one of them while `git remote get-url --push` reports only the first. A
/// later URL over ssh has to count.
#[cfg(unix)]
#[test]
fn a_second_push_url_over_ssh_still_gets_the_note() {
    let root = pending_demo("pushurl-many");
    add_bare_origin(&root);
    let bare = sibling(&root, "pushurl-many.git");
    // The local one first, so the fetch URL and the leading push URL are both
    // ordinary paths and only the second reaches ssh.
    git(
        &root,
        &[
            "config",
            "--add",
            "remote.origin.pushurl",
            bare.to_str().expect("utf-8"),
        ],
    );
    git(
        &root,
        &[
            "config",
            "--add",
            "remote.origin.pushurl",
            "git+ssh://git@example.invalid/demo.git",
        ],
    );
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(404).body("Not Found");
    });
    server.mock(|when, then| {
        when.method(POST).path("/repos/oakoss/oakum/releases");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });

    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env_remove("GIT_SSH_COMMAND")
        .env("GIT_SSH", "/usr/local/bin/my-ssh")
        .output()
        .expect("release");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot refuse ssh prompts"),
        "a later push URL over ssh must still be warned about: {stderr}"
    );
}

/// Both directions are unestablished here and owe the same words, and the
/// byte-identical note says itself once — a repeated line reads as a stutter,
/// while directions whose notes differ each keep their own (unit-pinned).
#[cfg(unix)]
#[test]
fn an_identical_note_owed_by_both_directions_is_said_once() {
    let root = pending_demo("note-per-direction");
    add_bare_origin(&root);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(404).body("Not Found");
    });
    server.mock(|when, then| {
        when.method(POST).path("/repos/oakoss/oakum/releases");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });
    let scratch = sibling(&root, "note-direction");
    let shim_dir = scratch.join("shim");
    fs::create_dir_all(&shim_dir).expect("shim dir");
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("which git")
            .stdout,
    )
    .expect("utf-8");
    let shim = shim_dir.join("git");
    // Only oakum's own URL listing fails; git resolves the remote from config
    // as usual, so the fetch and the push both still reach the local bare
    // remote.
    install_executable(
        &shim,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n\
             'remote -v') echo 'fatal: unable to read config file' >&2; exit 128 ;;\n\
             esac\nexec {real} \"$@\"\n",
            real = real.trim()
        ),
    );

    let out = oakum_release(&root)
        .arg("release")
        .env("PATH", path_prefixed_by(&shim_dir))
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env_remove("GIT_SSH_COMMAND")
        .env("GIT_SSH", "/usr/local/bin/my-ssh")
        .output()
        .expect("release");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "stdout={} stderr={stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
    let notes = stderr
        .lines()
        .filter(|line| line.contains("could not establish what transport"))
        .count();
    assert_eq!(
        notes, 1,
        "the identical note must be said exactly once, got {notes}: {stderr}"
    );
}

/// A push can go somewhere else entirely. Measured: a remote with an `https`
/// `url` and a `git+ssh` `pushurl` fetches over https and pushes over ssh, so
/// asking about the fetch URL leaves the push — the operation that actually
/// needs the note — unwarned.
#[cfg(unix)]
#[test]
fn a_push_url_that_uses_ssh_gets_the_note_when_the_fetch_url_does_not() {
    let root = pending_demo("pushurl-ssh");
    add_bare_origin(&root);
    // The fetch URL stays the local bare remote so the release still completes;
    // the push URL is what the note has to be decided from.
    git(
        &root,
        &[
            "config",
            "remote.origin.pushurl",
            "git+ssh://git@example.invalid/demo.git",
        ],
    );
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(404).body("Not Found");
    });
    server.mock(|when, then| {
        when.method(POST).path("/repos/oakoss/oakum/releases");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });

    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env_remove("GIT_SSH_COMMAND")
        .env("GIT_SSH", "/usr/local/bin/my-ssh")
        .output()
        .expect("release");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot refuse ssh prompts"),
        "a push over ssh must be warned even when the fetch URL is not: {stderr}"
    );
}

/// The ssh transport resolves from the process environment and the repository
/// config, neither of which changes mid-run, so it is read once per command
/// rather than once per remote child. A release makes 1 + 2N remote children
/// for N tags — here three — and each would otherwise re-run
/// `git config --get-regexp` to ask the same question.
#[cfg(unix)]
#[test]
fn the_ssh_transport_is_read_once_however_many_remote_children_run() {
    let root = pending_demo("probe-once");
    add_bare_origin(&root);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(404).body("Not Found");
    });
    server.mock(|when, then| {
        when.method(POST).path("/repos/oakoss/oakum/releases");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });

    // Outside the repository: a shim or a log inside it is an untracked file,
    // and `oakum release` refuses a dirty worktree.
    let scratch = sibling(&root, "probe-once-scratch");
    let log = scratch.join("git-argv.log");
    let shim_dir = scratch.join("shim");
    fs::create_dir_all(&shim_dir).expect("shim dir");
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("which git")
            .stdout,
    )
    .expect("utf-8");
    let shim = shim_dir.join("git");
    install_executable(
        &shim,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {log}\nexec {real} \"$@\"\n",
            log = log.to_str().expect("utf-8 log"),
            real = real.trim()
        ),
    );

    let out = oakum_release(&root)
        .arg("release")
        .env("PATH", path_prefixed_by(&shim_dir))
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        // An opaque transport, so the ssh note is pending and the remote's URL
        // has to be consulted to decide whether it applies — the second thing
        // that would otherwise be re-read per remote child. The remote here is
        // a local path, so no ssh is invoked either way.
        .env_remove("GIT_SSH_COMMAND")
        .env("GIT_SSH", "/usr/local/bin/my-ssh")
        .output()
        .expect("release");
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let argv = fs::read_to_string(&log).unwrap_or_default();
    let probes = argv
        .lines()
        .filter(|line| line.contains("sshcommand"))
        .count();
    let remote_children = argv
        .lines()
        .filter(|line| line.starts_with("ls-remote") || line.starts_with("push"))
        .count();
    assert!(
        remote_children >= 2,
        "the release should make more than one remote child, got {remote_children}:\n{argv}"
    );
    assert_eq!(
        probes, 1,
        "the transport should be read once, not once per remote child \
         ({remote_children} of those):\n{argv}"
    );
    // One `remote -v` listing carries every remote's fetch and push URLs —
    // `ls-remote` is judged by the fetch URL and `push` by the push URL, which
    // `remote.<name>.pushurl` can point somewhere else entirely — so the reach
    // is read once for the whole run, never once per remote child.
    let listings = argv.lines().filter(|line| *line == "remote -v").count();
    let url_probes = argv
        .lines()
        .filter(|line| line.starts_with("remote get-url"))
        .count();
    assert_eq!(
        (listings, url_probes),
        (1, 0),
        "one listing for the whole run, no per-remote URL children \
         ({remote_children} remote children):\n{argv}"
    );
}

/// An exported `GIT_ICASE_PATHSPECS` makes git reject the `:(literal)`
/// pathspec release reads the changelog through.
#[test]
fn an_inherited_icase_pathspec_setting_does_not_refuse_the_release() {
    let root = pending_demo("icase-pathspecs");
    add_bare_origin(&root);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(404).body("Not Found");
    });
    server.mock(|when, then| {
        when.method(POST).path("/repos/oakoss/oakum/releases");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env("GIT_ICASE_PATHSPECS", "1")
        .output()
        .expect("release");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

/// One release reads the workspace, the install pin and the reachable tags
/// once, however many helpers need them. Shims log each child's argv outside
/// the repository, since `release` refuses a dirty worktree.
#[cfg(unix)]
#[test]
fn a_release_reads_each_input_once() {
    let root = pending_demo("discovers-once");
    add_bare_origin(&root);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(404).body("Not Found");
    });
    server.mock(|when, then| {
        when.method(POST).path("/repos/oakoss/oakum/releases");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });
    let logged = ChildLog::new(&root, "discovers-once");
    let out = logged.release(&root, &server);
    assert!(out.status.success(), "stderr={}", stderr_of(&out));
    // One for the workspace, one for the install pin's Cargo member.
    logged.assert_calls("cargo", "metadata", 2);
    logged.assert_calls("git", "--merged=HEAD", 1);
    logged.assert_calls("git", "--is-shallow-repository", 1);
    logged.assert_calls("git", "check-ref-format", 0);
}

/// A settled tag's commit comes from the reachable listing the run already
/// holds, not a `rev-parse` per tag.
#[cfg(unix)]
#[test]
fn a_settled_tag_is_read_from_the_listing() {
    let root = temp_git_repo("settled-from-listing");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "-a", "v0.1.0", "-m", "v0.1.0"]);
    add_bare_origin(&root);
    git(&root, &["push", "origin", "refs/tags/v0.1.0"]);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.0");
        then.status(200).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.0",
            "tag_name": "v0.1.0"
        }));
    });
    let logged = ChildLog::new(&root, "settled-from-listing");
    let out = logged.release(&root, &server);
    assert!(
        stdout_of(&out).contains("nothing to release"),
        "stdout={} stderr={}",
        stdout_of(&out),
        stderr_of(&out)
    );
    logged.assert_calls("git", "refs/tags/v0.1.0^{}", 0);
}

/// PATH shims that log each `git` and `cargo` child's argv, kept outside the
/// repository since `release` refuses a dirty worktree.
#[cfg(unix)]
struct ChildLog {
    scratch: std::path::PathBuf,
}

#[cfg(unix)]
impl ChildLog {
    fn new(root: &Fixture, label: &str) -> Self {
        let scratch = sibling(root, &format!("{label}-scratch"));
        let shim_dir = scratch.join("shim");
        fs::create_dir_all(&shim_dir).expect("shim dir");
        for tool in ["git", "cargo"] {
            let real = String::from_utf8(
                Command::new("sh")
                    .args(["-c", &format!("command -v {tool}")])
                    .output()
                    .expect("which")
                    .stdout,
            )
            .expect("utf-8");
            install_executable(
                &shim_dir.join(tool),
                format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {log}\nexec {real} \"$@\"\n",
                    log = scratch.join(format!("{tool}.log")).display(),
                    real = real.trim()
                ),
            );
        }
        Self { scratch }
    }

    fn release(&self, root: &Path, server: &MockServer) -> std::process::Output {
        oakum_release(root)
            .arg("release")
            .env("PATH", path_prefixed_by(&self.scratch.join("shim")))
            .env("GITHUB_TOKEN", "token")
            .env("GITHUB_API_URL", server.base_url())
            .env("GITHUB_REPOSITORY", "oakoss/oakum")
            .output()
            .expect("release")
    }

    fn assert_calls(&self, tool: &str, needle: &str, expected: usize) {
        let log = fs::read_to_string(self.scratch.join(format!("{tool}.log"))).unwrap_or_default();
        assert!(!log.is_empty(), "no {tool} child was logged");
        let matching: Vec<&str> = log.lines().filter(|line| line.contains(needle)).collect();
        assert_eq!(
            matching.len(),
            expected,
            "{tool} `{needle}`:\n{}",
            matching.join("\n")
        );
    }
}

#[test]
fn tags_and_creates_a_github_release() {
    let root = pending_demo("happy");
    add_bare_origin(&root);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(404).body("Not Found");
    });
    let create = server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/releases")
            .body_includes("\"tag_name\":\"v0.1.1\"");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .output()
        .expect("release");
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/releases/tag/v0.1.1"),
        "{stdout}"
    );
    create.assert();
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
    assert_annotated(&root, "v0.1.1");
    let listed = git_stdout(&root, &["ls-remote", "--tags", "origin"]);
    assert!(listed.contains("refs/tags/v0.1.1"), "{listed}");
}

/// Releases `pending_demo`'s 0.1.1 while `holder` is GitHub's Latest
/// release (`None`: no release is), and returns the `make_latest` the create
/// request carried, or `None` when no create request was sent.
#[cfg(unix)]
fn make_latest_sent(label: &str, holder: Option<&str>) -> (Option<String>, String) {
    let root = pending_demo(label);
    add_bare_origin(&root);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(404).body("Not Found");
    });
    server.mock(|when, then| {
        when.method(GET).path("/repos/oakoss/oakum/releases/latest");
        match holder {
            Some(tag) => then.status(200).json_body(json!({ "tag_name": tag })),
            None => then.status(404).body("Not Found"),
        };
    });
    let sent = |value: &'static str| {
        server.mock(|when, then| {
            when.method(POST)
                .path("/repos/oakoss/oakum/releases")
                .body_includes(format!("\"make_latest\":\"{value}\""));
            then.status(201).json_body(json!({
                "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
            }));
        })
    };
    let (yes, no) = (sent("true"), sent("false"));
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .output()
        .expect("release");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let value = match (yes.calls(), no.calls()) {
        (1, 0) => Some(String::from("true")),
        (0, 1) => Some(String::from("false")),
        _ => None,
    };
    (value, stderr)
}

#[cfg(unix)]
#[test]
fn a_release_takes_latest_only_from_none_or_an_older_version_of_its_package() {
    for (holder, expected) in [
        (None, "true"),
        (Some("v0.1.0"), "true"),
        (Some("demo-v0.1.0"), "true"),
        (Some("v0.2.0"), "false"),
        (Some("other/v9.0.0"), "false"),
    ] {
        let (sent, stderr) = make_latest_sent("latest-holder", holder);
        assert_eq!(
            sent.as_deref(),
            Some(expected),
            "holder {holder:?}: stderr={stderr}"
        );
        // Said only when Latest stays on another package's release.
        assert_eq!(
            stderr.contains("Latest stays on"),
            holder == Some("other/v9.0.0"),
            "holder {holder:?}: stderr={stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_release_that_was_not_created_says_nothing_about_latest() {
    let root = pending_demo("latest-uncreated");
    add_bare_origin(&root);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(404).body("Not Found");
    });
    server.mock(|when, then| {
        when.method(GET).path("/repos/oakoss/oakum/releases/latest");
        then.status(500).body("boom");
    });
    server.mock(|when, then| {
        when.method(POST).path("/repos/oakoss/oakum/releases");
        then.status(422).body("Validation Failed");
    });
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .output()
        .expect("release");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        !stderr.contains("created without taking Latest"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn a_prerelease_declines_latest_without_reading_it() {
    let root = temp_git_repo("latest-prerelease");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.2.0-rc.1");
    commit(&root, "version");
    add_bare_origin(&root);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.2.0-rc.1");
        then.status(404).body("Not Found");
    });
    let holder = server.mock(|when, then| {
        when.method(GET).path("/repos/oakoss/oakum/releases/latest");
        then.status(200).json_body(json!({ "tag_name": "v0.1.0" }));
    });
    let create = server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/releases")
            .body_includes("\"make_latest\":\"false\"");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.2.0-rc.1"
        }));
    });
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .output()
        .expect("release");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    create.assert();
    holder.assert_calls(0);
    assert!(!stderr.contains("Latest"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn a_release_whose_latest_holder_cannot_be_read_declines_latest_and_says_so() {
    let root = pending_demo("latest-unread");
    add_bare_origin(&root);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(404).body("Not Found");
    });
    server.mock(|when, then| {
        when.method(GET).path("/repos/oakoss/oakum/releases/latest");
        then.status(500).body("boom");
    });
    let create = server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/releases")
            .body_includes("\"make_latest\":\"false\"");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .output()
        .expect("release");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr={stderr}");
    create.assert_calls(1);
    assert!(
        stderr.contains("could not read which release is Latest"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn honor_git_calls_repo_gpg_program() {
    let root = pending_demo("honor-git");
    add_bare_origin(&root);
    let tools = sibling(&root, "sign");
    fs::create_dir_all(&tools).expect("sign tools");
    let log = tools.join("fake-gpg.log");
    let stub = tools.join("fake-gpg");
    let editor_ran = tools.join("editor-ran");
    let editor = tools.join("fake-editor");
    install_executable(
        &stub,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$0 $*\" >> '{}'\nexit 1\n",
            log.display()
        ),
    );
    install_executable(
        &editor,
        format!(
            "#!/bin/sh\necho ran >> '{}'\nexit 1\n",
            editor_ran.display()
        ),
    );
    git(
        &root,
        &["config", "gpg.program", stub.to_str().expect("utf-8 stub")],
    );
    git(&root, &["config", "tag.gpgsign", "true"]);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env("GIT_EDITOR", editor.to_str().expect("utf-8 editor"))
        .output()
        .expect("release");
    let recorded = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        recorded.contains("fake-gpg"),
        "gpg log: {recorded:?} stdout={} stderr={}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        !out.status.success(),
        "stdout={} stderr={} gpg log: {recorded:?}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(!editor_ran.exists(), "editor ran");
    create.assert_calls(0);
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

#[test]
fn github_release_already_exists_creates_no_tag() {
    let root = pending_demo("github-exists");
    add_bare_origin(&root);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(200).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1",
            "tag_name": "v0.1.1"
        }));
    });
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("already has a release"), "{stderr}");
    create.assert_calls(0);
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

/// A tag one commit back whose release is missing is the failure this tool
/// exists to catch, and where HEAD sits has nothing to do with it. The release
/// is created against the commit the tag already names.
#[test]
fn current_tag_behind_head_is_resumed() {
    let root = temp_git_repo("local-other");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "version");
    git(&root, &["tag", "v0.1.1"]);
    fs::write(root.join("later.txt"), "moved").expect("later");
    commit(&root, "later");
    let tagged = commit_at(&root, "v0.1.1");
    add_bare_origin(&root);
    let server = MockServer::start();
    let lookup = mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        !stdout_of(&out).contains("nothing to release"),
        "{}",
        stdout_of(&out)
    );
    // `preflight` is the one place the release question is asked, so a
    // resumed tag costs exactly one lookup.
    assert_eq!(lookup.calls(), 1);
    create.assert();
    assert_eq!(
        commit_at(&root, "v0.1.1"),
        tagged,
        "resuming must release the tag where it stands, not move it"
    );
    assert_ne!(
        git_stdout(&root, &["rev-parse", "v0.1.1^{}"]),
        head_sha(&root)
    );
}

#[test]
fn resumes_github_release_when_head_tag_already_exists() {
    let root = pending_demo("resume");
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    let stdout = stdout_of(&out);
    assert!(out.status.success(), "{stdout}{}", stderr_of(&out));
    assert!(!stdout.contains("nothing to release"), "{stdout}");
    create.assert();
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/releases/tag/v0.1.1"),
        "{stdout}"
    );
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

/// Build metadata does not make a tag a different release (ADR-0030), so a
/// `tag-format` that appends some names 0.1.1's tag, to `release` as to `check`.
#[test]
fn a_tag_format_adding_build_metadata_still_names_the_version() {
    let root = pending_demo("tag-format-build");
    write_release_config(&root, "tag-format = \"v{{ version }}+ci\"\n");
    git(&root, &["tag", "v0.1.0+ci", "v0.1.0"]);
    git(&root, &["tag", "-d", "v0.1.0"]);
    fold_into_version(&root);
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1+ci");
    let create = mock_create(&server, "v0.1.1+ci", 201);
    let out = release_cmd(&root, &server);
    let stderr = stderr_of(&out);
    assert!(out.status.success(), "{}{stderr}", stdout_of(&out));
    create.assert();
    assert!(
        local_tags(&root).contains("v0.1.1+ci"),
        "{}",
        local_tags(&root)
    );
}

/// A run that pushed `v0.1.1+ci` and failed before its GitHub release must
/// find that tag again, not render `v0.1.1+ci+ci` and call it done.
#[test]
fn a_tag_with_build_metadata_resumes_its_pushed_tag() {
    for (label, format, tag, titled) in [
        (
            "format",
            Some("v{{ version }}+ci"),
            "v0.1.1+ci",
            "demo 0.1.1 ",
        ),
        ("by-hand", None, "v0.1.1+b", "demo 0.1.1+b "),
    ] {
        let root = pending_demo(&format!("build-resume-{label}"));
        if let Some(format) = format {
            write_release_config(&root, &format!("tag-format = \"{format}\"\n"));
            git(&root, &["tag", "v0.1.0+ci", "v0.1.0"]);
            git(&root, &["tag", "-d", "v0.1.0"]);
        }
        fold_into_version(&root);
        add_bare_origin(&root);
        git(&root, &["tag", tag]);
        git(&root, &["push", "origin", &format!("refs/tags/{tag}")]);
        let server = MockServer::start();
        mock_lookup_empty(&server, tag);
        let create = mock_create(&server, tag, 201);
        let out = release_cmd(&root, &server);
        let (stdout, stderr) = (stdout_of(&out), stderr_of(&out));
        assert!(out.status.success(), "{label}: {stdout}{stderr}");
        assert!(!stdout.contains("nothing to release"), "{label}: {stdout}");
        // A fresh run of the format titles the release with the manifest's
        // version; a tag made by hand keeps its own.
        assert!(
            stdout.contains(&format!("{titled}{tag}")),
            "{label}: {stdout}"
        );
        create.assert();
    }
}

/// A tag naming the pending version under another name, as ADR-0030 reads
/// `v0.1.1+b` or `demo@0.1.1`, refuses when the release scan never read it,
/// rather than letting the run tag 0.1.1 a second time.
#[test]
fn an_unread_tag_naming_the_pending_version_is_unverified() {
    for (tag, remote) in [
        ("v0.1.1+b", true),
        ("v0.1.1+b", false),
        ("demo@0.1.1", true),
    ] {
        let root = pending_demo(&format!("unread-{}-{remote}", tag.replace('@', "-")));
        add_bare_origin(&root);
        if remote {
            git(&root, &["tag", tag]);
            git(&root, &["push", "origin", &format!("refs/tags/{tag}")]);
            git(&root, &["tag", "-d", tag]);
        } else {
            fs::write(root.join("stray.txt"), "x").expect("stray");
            commit(&root, "stray");
            git(&root, &["tag", tag]);
            git(&root, &["reset", "-q", "--hard", "HEAD~1"]);
        }
        let server = MockServer::start();
        mock_lookup_empty(&server, "v0.1.1");
        let create = mock_create(&server, "v0.1.1", 201);
        let out = release_cmd(&root, &server);
        let (stdout, stderr) = (stdout_of(&out), stderr_of(&out));
        assert_eq!(
            out.status.code(),
            Some(2),
            "{tag} remote={remote}: {stdout}{stderr}"
        );
        let named = if remote {
            format!("has tag `{tag}`, which names demo 0.1.1")
        } else {
            format!("the tag that exists for that version is `{tag}`")
        };
        assert!(stderr.contains(&named), "{tag} remote={remote}: {stderr}");
        create.assert_calls(0);
        assert!(
            !local_tags(&root).lines().any(|tag| tag == "v0.1.1"),
            "{tag} remote={remote}: {}",
            local_tags(&root)
        );
    }
}

/// The unread-tag scan's remote listing is the one preflight decides against.
#[test]
fn a_pending_release_lists_the_remote_tags_once() {
    let root = pending_demo("pending-one-listing");
    add_bare_origin(&root);
    let events = root.container().join("trace2-listing.event");
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env("GIT_TRACE2_EVENT", &events)
        .output()
        .expect("release");
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    let listings = fs::read_to_string(&events)
        .expect("trace2 events")
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| {
            event["event"] == "start" && event["argv"].get(1).is_some_and(|arg| arg == "ls-remote")
        })
        .count();
    assert_eq!(listings, 1);
}

#[test]
fn resumes_github_release_when_annotated_head_tag_already_exists() {
    let root = pending_demo("resume-annotated");
    add_bare_origin(&root);
    git(&root, &["tag", "-a", "v0.1.1", "-m", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    let stdout = stdout_of(&out);
    assert!(out.status.success(), "{stdout}{}", stderr_of(&out));
    assert!(!stdout.contains("nothing to release"), "{stdout}");
    create.assert();
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/releases/tag/v0.1.1"),
        "{stdout}"
    );
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

#[test]
fn existing_github_release_on_head_tag_is_nothing_to_release() {
    let root = pending_demo("resume-found");
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    let server = MockServer::start();
    let lookup = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(200).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1",
            "tag_name": "v0.1.1"
        }));
    });
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        stdout_of(&out).contains("nothing to release"),
        "{}",
        stdout_of(&out)
    );
    lookup.assert();
    create.assert_calls(0);
}

#[test]
fn resume_lookup_500_is_unverified_and_creates_no_release() {
    let root = pending_demo("resume-500");
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(500).body("boom");
    });
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    create.assert_calls(0);
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

#[test]
fn create_release_500_reports_pushed_and_keeps_the_tag() {
    let root = pending_demo("partial");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 500);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("tags are not deleted"), "{stderr}");
    assert!(stderr.contains("  v0.1.1 (pushed)"), "{stderr}");
    assert!(stderr.contains("remaining:\n  v0.1.1"), "{stderr}");
    create.assert();
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
    let listed = git_stdout(&root, &["ls-remote", "--tags", "origin"]);
    assert!(listed.contains("refs/tags/v0.1.1"), "{listed}");
}

/// The release exists once GitHub says so. With nobody to receive its URL the
/// run must not read as ok, the class must survive the partial-failure
/// wrapper (exit 2, one `unverified:` token, at the front), and the stage line
/// must say the release was created — a reader who is told `(pushed)` will
/// create it a second time.
#[test]
fn a_release_url_nobody_can_receive_is_not_success() {
    let root = pending_demo("dead-stdout");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let writer = support::dead_stdout();
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .stdout(writer)
        .output()
        .expect("release");
    let stderr = stderr_of(&out);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert_eq!(
        stderr.matches("unverified:").count(),
        1,
        "one verdict, said once: {stderr}"
    );
    assert!(
        stderr.contains("unverified: release stopped; tags are not deleted"),
        "{stderr}"
    );
    assert!(stderr.contains("  v0.1.1 (released)"), "{stderr}");
    assert!(
        stderr.contains("remaining: none"),
        "a released tag is not outstanding: {stderr}"
    );
    assert!(
        stderr.contains("created, but its URL could not be delivered to stdout"),
        "{stderr}"
    );
    create.assert();
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
    let listed = git_stdout(&root, &["ls-remote", "--tags", "origin"]);
    assert!(listed.contains("refs/tags/v0.1.1"), "{listed}");
}

/// With `GITHUB_REPOSITORY` unset the slug derives from the github.com
/// origin — `Op::RemoteUrl`'s one production consumer, which no test spawned
/// before (0 of 1558 traced spawns).
#[test]
fn the_slug_derives_from_a_github_origin_without_the_env() {
    let root = temp_git_repo("slug-derive");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    git(
        &root,
        &["remote", "add", "origin", "git@github.com:oakoss/demo.git"],
    );
    let server = MockServer::start();
    let lookup = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/demo/releases/tags/v0.1.0");
        then.status(200).json_body(json!({
            "html_url": "https://github.com/oakoss/demo/releases/tag/v0.1.0",
            "tag_name": "v0.1.0"
        }));
    });
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env_remove("GITHUB_REPOSITORY")
        .output()
        .expect("release");
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        stdout_of(&out).contains("nothing to release"),
        "{}",
        stdout_of(&out)
    );
    lookup.assert();
}

/// A signing program is a local-classed child that can prompt past every
/// suppression (measured: a gpg.program reading /dev/tty was invoked and
/// never returned), so the deadline rides every git child, not only the
/// remote-classed ones.
#[cfg(unix)]
#[test]
fn a_blocking_signing_program_meets_the_deadline() {
    let root = pending_demo("deadline-signing");
    add_bare_origin(&root);
    let gpg = sibling(&root, "deadline-signing-gpg");
    let pids = sibling(&root, "deadline-signing-pids");
    install_executable(
        &gpg,
        format!(
            "#!/bin/sh\nsleep 60 &\necho \"$$ $!\" >{}\nwait\n",
            pids.display()
        ),
    );
    git(&root, &["config", "tag.gpgSign", "true"]);
    git(
        &root,
        &["config", "gpg.program", gpg.to_str().expect("utf-8")],
    );
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);

    let _turn = deadline_turn();
    let started = std::time::Instant::now();
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env("OAKUM_REMOTE_DEADLINE", "2")
        .output()
        .expect("release");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(30),
        "the deadline must bound the signing program's sleep"
    );
    let stderr = stderr_of(&out);
    // The signer never wrote the tag, and the local re-read says so: a plain
    // failure with nothing completed, not an unknown stage.
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("completed: none"), "{stderr}");
    assert!(
        stderr.contains("git tag v0.1.1 failed: gave up after 2s"),
        "{stderr}"
    );
    assert!(stderr.contains("signing program"), "{stderr}");
    // The signer reads as `sh` from macOS `ps`, by its script name from Linux /proc.
    assert!(
        stderr.contains("killed git and what was still running under it (`")
            && stderr.contains("`sleep`)"),
        "{stderr}"
    );
    assert!(!stderr.contains("unverified"), "{stderr}");
    create.assert_calls(0);
    let pids = fs::read_to_string(&pids).expect("the signer recorded its pids");
    let survivors: Vec<&str> = pids
        .split_whitespace()
        .filter(|pid| still_running(pid))
        .collect();
    // A red run must not leave its sleeper for the tests after it.
    for pid in &survivors {
        let _ = Command::new("kill").args(["-9", pid]).status();
    }
    assert!(
        survivors.is_empty(),
        "{survivors:?} from `{}` outlived oakum: {stderr}",
        pids.trim()
    );
}

/// Polls briefly: a killed process can stay a zombie until init reaps it.
#[cfg(unix)]
fn still_running(pid: &str) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let stat = Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .expect("ps");
        let stat = String::from_utf8_lossy(&stat.stdout);
        let stat = stat.trim();
        if stat.is_empty() || stat.starts_with('Z') {
            return false;
        }
        if std::time::Instant::now() >= deadline {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// `release` under a `git` that runs `script` (with `REAL` standing for the
/// real git) and a two-second deadline; every case stops before a release is
/// created. Returns the exit code and stderr.
#[cfg(unix)]
fn release_under_git_shim(label: &str, script: &str) -> (Option<i32>, String) {
    release_under_git_shim_after(label, script, |_| ())
}

#[cfg(unix)]
fn release_under_git_shim_after(
    label: &str,
    script: &str,
    prepare: impl Fn(&Fixture),
) -> (Option<i32>, String) {
    let root = pending_demo(label);
    prepare(&root);
    add_bare_origin(&root);
    let real = ambient_tool("git");
    let shim = path_shim(
        &root,
        "git",
        format!(
            "#!/bin/sh\n{}\nexec {real} \"$@\"\n",
            script.replace("REAL", &real.display().to_string()),
            real = real.display()
        ),
    );
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let _turn = deadline_turn();
    let out = oakum_release(&root)
        .arg("release")
        .env("PATH", path_prefixed_by(&shim))
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env("OAKUM_REMOTE_DEADLINE", "2")
        .output()
        .expect("release");
    create.assert_calls(0);
    (out.status.code(), stderr_of(&out))
}

/// A push that never answers is unverified only until the re-read settles
/// it: the stop is then a plain failure naming the stage the re-read shows.
/// One real child killed at the deadline; every re-read outcome, for tag and
/// push alike, is a unit test in `cli/release.rs`.
#[cfg(unix)]
#[test]
fn a_child_that_never_answers_takes_the_stage_the_reread_shows() {
    let (code, stderr) = release_under_git_shim(
        "deadline-push-landed",
        "if [ \"$1\" = push ]; then REAL \"$@\" >/dev/null 2>&1; exec sleep 60; fi",
    );
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("  v0.1.1 (pushed)"), "{stderr}");
    assert!(stderr.contains("gave up after 2s"), "{stderr}");
    assert!(!stderr.contains("unverified"), "{stderr}");
}

/// The changelog read refuses an answered failure (see the non-UTF-8 test)
/// but keeps one that never answered unverified.
#[cfg(unix)]
#[test]
fn a_changelog_read_that_never_answers_is_unverified() {
    // A resumed tag skips the walk, so only the release body reads it.
    for (label, resumed, purpose, stopped) in [
        (
            "deadline-changelog-read",
            false,
            "to place the tag",
            "no tag was created",
        ),
        (
            "deadline-changelog-resumed",
            true,
            "for the release body",
            "no release was created",
        ),
    ] {
        let (code, stderr) = release_under_git_shim_after(
            label,
            // The query rides stdin, so only the flag shows in the arguments.
            "case \"$*\" in *--follow-symlinks*) exec sleep 60;; esac",
            |root| {
                fs::write(
                    root.join("CHANGELOG.md"),
                    "# Changelog\n\n## 0.1.1\n\n- fix\n",
                )
                .expect("changelog");
                fold_into_version(root);
                if resumed {
                    git(root, &["tag", "v0.1.1"]);
                }
            },
        );
        assert_eq!(code, Some(2), "{label}: {stderr}");
        assert!(
            stderr.contains("unverified: could not read CHANGELOG.md"),
            "{label}: {stderr}"
        );
        assert!(stderr.contains(purpose), "{label}: {stderr}");
        assert!(stderr.contains(stopped), "{label}: {stderr}");
    }
}

/// A `git tag` that never answered over a failed local re-read names no
/// stage; one that answered wrote nothing and keeps its exit.
#[cfg(unix)]
#[test]
fn a_tag_over_a_failed_reread_is_unverified_only_when_it_never_answered() {
    let reread_fails = "if [ -e \"$marker\" ] && [ \"$1\" = rev-parse ]; then echo 'fatal: injected' >&2; exit 128; fi";
    let (code, stderr) = release_under_git_shim(
        "deadline-tag-reread-fails",
        &format!(
            "marker=\"$(dirname \"$0\")/tagged\"\n\
             if [ \"$1\" = tag ]; then : > \"$marker\"; exec sleep 60; fi\n{reread_fails}"
        ),
    );
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("v0.1.1 (whether the tag was written is unverified)"),
        "{stderr}"
    );
    assert_eq!(stderr.matches("unverified: ").count(), 1, "{stderr}");

    let (code, stderr) = release_under_git_shim(
        "answered-tag-reread-fails",
        &format!(
            "marker=\"$(dirname \"$0\")/tagged\"\n\
             if [ \"$1\" = tag ]; then : > \"$marker\"; echo 'fatal: cannot lock ref' >&2; exit 128; fi\n{reread_fails}"
        ),
    );
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("completed: none"), "{stderr}");
    assert!(!stderr.contains("unverified"), "{stderr}");
}

/// When the re-read fails too, no stage can be named and the run stays
/// unverified, with the verdict said once at the front.
#[cfg(unix)]
#[test]
fn a_push_that_never_answers_over_a_failed_reread_is_unverified() {
    let (code, stderr) = release_under_git_shim(
        "deadline-push-reread-fails",
        "marker=\"$(dirname \"$0\")/pushed\"\n\
         if [ \"$1\" = push ]; then : > \"$marker\"; exec sleep 60; fi\n\
         if [ \"$1\" = ls-remote ] && [ -e \"$marker\" ]; then echo 'fatal: unreachable' >&2; exit 128; fi",
    );
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("tagged; whether the push landed is unverified"),
        "{stderr}"
    );
    assert_eq!(stderr.matches("unverified: ").count(), 1, "{stderr}");
}

/// The push names `refs/tags/<name>`: with a branch of the same name, a bare
/// `<name>` would push the branch instead (measured mutant).
#[test]
fn a_tag_that_shares_a_branch_name_pushes_the_tag_ref() {
    let root = pending_demo("tag-branch-name");
    git(&root, &["branch", "v0.1.1"]);
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    let listed = git_stdout(&root, &["ls-remote", "origin"]);
    assert!(listed.contains("refs/tags/v0.1.1"), "{listed}");
    assert!(
        !listed.contains("refs/heads/v0.1.1"),
        "the branch must not ride along: {listed}"
    );
}

/// The ref reached the remote before the child died, so `(tagged)` — the
/// stage from before the push — would send the user to delete a local tag
/// whose remote twin already triggered the workflow. The remote is re-read.
#[cfg(unix)]
#[test]
fn a_push_that_lands_but_dies_reports_pushed() {
    let root = pending_demo("push-dies");
    add_bare_origin(&root);
    let shim_dir = sibling(&root, "push-dies-shim");
    fs::create_dir_all(&shim_dir).expect("shim dir");
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("which git")
            .stdout,
    )
    .expect("utf-8");
    let shim = shim_dir.join("git");
    install_executable(
        &shim,
        format!(
            "#!/bin/sh\nif [ \"$1\" = push ]; then\n  {real} \"$@\"\n  kill -9 $$\nfi\n\
             exec {real} \"$@\"\n",
            real = real.trim()
        ),
    );
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = oakum_release(&root)
        .arg("release")
        .env("PATH", path_prefixed_by(&shim_dir))
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .output()
        .expect("release");
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("  v0.1.1 (pushed)"), "{stderr}");
    assert!(!stderr.contains("(tagged)"), "{stderr}");
    assert!(stderr.contains("terminated by a signal"), "{stderr}");
    create.assert_calls(0);
    let listed = git_stdout(&root, &["ls-remote", "--tags", "origin"]);
    assert!(listed.contains("refs/tags/v0.1.1"), "{listed}");
}

/// When the re-read fails too, no stage can honestly be named: the outcome is
/// the third one, not a guess.
#[cfg(unix)]
#[test]
fn a_dead_push_whose_reread_fails_is_unverified() {
    let root = pending_demo("push-dies-blind");
    add_bare_origin(&root);
    let marker = sibling(&root, "push-dies-blind-marker");
    let _ = fs::remove_file(&marker);
    let shim_dir = sibling(&root, "push-dies-blind-shim");
    fs::create_dir_all(&shim_dir).expect("shim dir");
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("which git")
            .stdout,
    )
    .expect("utf-8");
    let shim = shim_dir.join("git");
    install_executable(
        &shim,
        format!(
            "#!/bin/sh\ncase \"$1\" in\n\
             push) {real} \"$@\"; touch {marker}; kill -9 $$ ;;\n\
             ls-remote) if [ -e {marker} ]; then echo 'fatal: down' >&2; exit 128; fi ;;\n\
             esac\nexec {real} \"$@\"\n",
            real = real.trim(),
            marker = marker.display()
        ),
    );
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = oakum_release(&root)
        .arg("release")
        .env("PATH", path_prefixed_by(&shim_dir))
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .output()
        .expect("release");
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(
        stderr.contains("whether the push landed is unverified"),
        "{stderr}"
    );
    assert!(
        stderr.contains("whether the tag landed failed too"),
        "the continuation must render without a gap: {stderr}"
    );
    assert!(!stderr.contains("(tagged)"), "{stderr}");
    create.assert_calls(0);
}

#[test]
fn dirty_resume_creates_no_github_release() {
    let root = pending_demo("dirty-resume");
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    fs::write(root.join("extra.txt"), "dirty").expect("dirty file");
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("dirty"), "{stderr}");
    create.assert_calls(0);
}

#[test]
fn an_unattributable_unread_tag_does_not_block_pending_packages() {
    for remote in [true, false] {
        let root = temp_git_repo(&format!("pending-leftover-{remote}"));
        write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
        commit(&root, "init");
        git(&root, &["tag", "alpha/v0.1.0"]);
        git(&root, &["tag", "beta/v0.1.0"]);
        write_workspace(&root, &[("alpha", "0.2.0"), ("beta", "0.2.0")]);
        commit(&root, "version");
        add_bare_origin(&root);
        if remote {
            git(&root, &["tag", "v0.2.0"]);
            git(&root, &["push", "origin", "refs/tags/v0.2.0"]);
            git(&root, &["tag", "-d", "v0.2.0"]);
        } else {
            fs::write(root.join("stray.txt"), "x").expect("stray");
            commit(&root, "stray");
            git(&root, &["tag", "v0.2.0"]);
            git(&root, &["reset", "-q", "--hard", "HEAD~1"]);
        }
        let server = MockServer::start();
        mock_lookup_empty(&server, "alpha%2Fv0.2.0");
        mock_lookup_empty(&server, "beta%2Fv0.2.0");
        let create_alpha = mock_create(&server, "alpha/v0.2.0", 201);
        let create_beta = mock_create(&server, "beta/v0.2.0", 201);
        let out = release_cmd(&root, &server);
        assert!(
            out.status.success(),
            "remote={remote}: {}{}",
            stdout_of(&out),
            stderr_of(&out)
        );
        create_alpha.assert();
        create_beta.assert();
    }
}

#[test]
fn pending_sibling_is_not_blocked_by_older_current_tag() {
    let root = temp_git_repo("sibling");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.1")]);
    commit(&root, "version");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.0");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let create_alpha = mock_create(&server, "alpha/v0.1.0", 201);
    let create_beta = mock_create(&server, "beta/v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create_alpha.assert();
    create_beta.assert();
    assert_eq!(
        commit_at(&root, "alpha/v0.1.0"),
        commit_at(&root, "HEAD~1"),
        "resuming must release the tag where it stands, not move it"
    );
    assert!(
        local_tags(&root).contains("beta/v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

#[cfg(unix)]
#[test]
fn push_failure_after_tag_reports_tagged() {
    let root = pending_demo("push-fail");
    let remote = add_bare_origin(&root);
    let hook = remote.join("hooks/pre-receive");
    install_executable(&hook, "#!/bin/sh\nexit 1\n");
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("v0.1.1 (tagged)"), "{stderr}");
    assert!(!stderr.contains("(pushed)"), "{stderr}");
    create.assert_calls(0);
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

#[test]
fn pending_with_token_and_no_remote_is_unverified() {
    let root = pending_demo("no-remote");
    let server = MockServer::start();
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("no remotes"), "{stderr}");
    create.assert_calls(0);
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

#[test]
fn tag_format_whitespace_creates_no_tag() {
    let root = pending_demo("ws-fmt");
    write_release_config(&root, "tag-format = \"v {{ version }}\"\n");
    commit(&root, "config");
    add_bare_origin(&root);
    let server = MockServer::start();
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("whitespace"), "{stderr}");
    create.assert_calls(0);
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

#[test]
fn tag_format_invalid_ref_creates_no_tag() {
    let root = pending_demo("bad-ref");
    write_release_config(&root, "tag-format = \"foo..bar\"\n");
    commit(&root, "config");
    add_bare_origin(&root);
    let server = MockServer::start();
    let create = mock_create(&server, "foo..bar", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("invalid git ref"), "{stderr}");
    create.assert_calls(0);
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

#[test]
fn tag_format_unreadable_shape_creates_no_tag() {
    let root = pending_demo("unread-fmt");
    write_release_config(&root, "tag-format = \"release-{{ version }}\"\n");
    commit(&root, "config");
    add_bare_origin(&root);
    let server = MockServer::start();
    let create = mock_create(&server, "release-0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("leftover"), "{stderr}");
    create.assert_calls(0);
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

#[test]
fn dirty_worktree_creates_no_tag() {
    let root = pending_demo("dirty");
    add_bare_origin(&root);
    fs::write(root.join("extra.txt"), "dirty").expect("dirty file");
    let server = MockServer::start();
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("dirty"), "{stderr}");
    create.assert_calls(0);
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

#[test]
fn untagged_pending_plans_the_manifest_version() {
    let root = temp_git_repo("untagged");
    cargo_package(&root, "demo", "0.2.0");
    commit(&root, "init");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.2.0");
    let create = mock_create(&server, "v0.2.0", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    assert!(
        local_tags(&root).contains("v0.2.0"),
        "{}",
        local_tags(&root)
    );
    assert_annotated(&root, "v0.2.0");
}

/// The `0.1.0` a first `version` writes from `0.0.0`. Its changelog section is
/// all that separates it from the placeholder
/// `no_tag_at_head_answers_locally_without_a_token` leaves untagged.
#[test]
fn a_first_0_1_0_with_its_changelog_section_is_tagged() {
    let root = temp_git_repo("first-release");
    cargo_package(&root, "demo", "0.1.0");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.0\n\n- first\n",
    )
    .expect("changelog");
    commit(&root, "init");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.0");
    let create = mock_create(&server, "v0.1.0", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

/// A `## <name>@<version>` heading, as a monorepo-style template writes it,
/// marks the first `0.1.0` as written by `version` too.
#[test]
fn a_first_0_1_0_under_a_name_at_version_heading_is_tagged() {
    let root = temp_git_repo("first-release-name-at");
    cargo_package(&root, "demo", "0.1.0");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## demo@0.1.0\n\n- first\n",
    )
    .expect("changelog");
    commit(&root, "init");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.0");
    // The body is the section under the heading, not the title fallback.
    let create = mock_create_with_body(&server, "- first\\n");
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

/// A placeholder whose changelog cannot be read may owe a tag, so `release`
/// must not answer `nothing to release` for it.
#[test]
fn an_unreadable_placeholder_changelog_refuses_rather_than_skipping() {
    let root = temp_git_repo("unreadable-release");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join("CHANGELOG.md/inner")).expect("changelog dir");
    fs::write(root.join("CHANGELOG.md/inner/keep"), "").expect("keep");
    commit(&root, "init");
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(!stdout.contains("nothing to release"), "{stdout}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("CHANGELOG.md"), "{stderr}");
    assert!(local_tags(&root).trim().is_empty(), "{}", local_tags(&root));
}

#[test]
fn tag_format_collision_creates_no_tag() {
    let root = temp_git_repo("collide");
    write_workspace(&root, &[("alpha", "0.2.0"), ("beta", "0.2.0")]);
    write_release_config(&root, "tag-format = \"v{{ version }}\"\n");
    commit(&root, "init");
    add_bare_origin(&root);
    let server = MockServer::start();
    let create = mock_create(&server, "v0.2.0", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("more than one package"), "{stderr}");
    create.assert_calls(0);
    assert!(local_tags(&root).trim().is_empty(), "{}", local_tags(&root));
}

/// `migrate` refuses to derive a bare `tag-format` above one tag-managed
/// package (`okm-404.19`), so this refusal is the last thing between a
/// hand-written config and a tag nothing owns. Two versions, not one: at a
/// shared version `tag_format_collision_creates_no_tag` refuses first.
#[test]
fn a_bare_tag_format_over_two_packages_refuses_as_leftover() {
    let root = temp_git_repo("bare-leftover");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.2.0")]);
    write_release_config(&root, "tag-format = \"v{{ version }}\"\n");
    commit(&root, "init");
    add_bare_origin(&root);
    let server = MockServer::start();
    let create = mock_create(&server, "v0.2.0", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("tag-format rendered `v0.2.0`, which later check would treat as leftover"),
        "the refusal names the tag it rendered: {stderr}"
    );
    create.assert_calls(0);
    assert!(local_tags(&root).trim().is_empty(), "{}", local_tags(&root));
}

#[test]
fn tags_two_packages_one_at_a_time() {
    let root = temp_git_repo("two");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.1"), ("beta", "0.1.1")]);
    commit(&root, "version");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.1");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let create_alpha = mock_create(&server, "alpha/v0.1.1", 201);
    let create_beta = mock_create(&server, "beta/v0.1.1", 500);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("alpha/v0.1.1"), "{stderr}");
    assert!(stderr.contains("beta/v0.1.1 (pushed)"), "{stderr}");
    assert!(stderr.contains("tags are not deleted"), "{stderr}");
    create_alpha.assert();
    create_beta.assert();
    assert!(
        local_tags(&root).contains("alpha/v0.1.1"),
        "{}",
        local_tags(&root)
    );
    assert!(
        local_tags(&root).contains("beta/v0.1.1"),
        "{}",
        local_tags(&root)
    );
    assert_annotated(&root, "alpha/v0.1.1");
    assert_annotated(&root, "beta/v0.1.1");
}

/// Each create reads the holder again, and a release that leaves Latest on
/// another package's says so.
#[test]
fn each_release_in_a_run_reads_latest_and_leaves_another_packages() {
    let root = temp_git_repo("two-latest");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.1"), ("beta", "0.1.1")]);
    commit(&root, "version");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.1");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let holder = server.mock(|when, then| {
        when.method(GET).path("/repos/oakoss/oakum/releases/latest");
        then.status(200)
            .json_body(json!({ "tag_name": "alpha/v0.1.0" }));
    });
    let create = |tag: &str, latest: &str| {
        server.mock(|when, then| {
            when.method(POST)
                .path("/repos/oakoss/oakum/releases")
                .body_includes(format!("\"tag_name\":\"{tag}\""))
                .body_includes(format!("\"make_latest\":\"{latest}\""));
            then.status(201).json_body(json!({
                "html_url": format!("https://github.com/oakoss/oakum/releases/tag/{tag}")
            }));
        })
    };
    let (alpha, beta) = (
        create("alpha/v0.1.1", "true"),
        create("beta/v0.1.1", "false"),
    );
    let out = release_cmd(&root, &server);
    let stderr = stderr_of(&out);
    assert!(out.status.success(), "{stderr}");
    alpha.assert();
    beta.assert();
    holder.assert_calls(2);
    assert!(
        stderr.contains("beta/v0.1.1: Latest stays on alpha/v0.1.0"),
        "{stderr}"
    );
}

#[test]
fn both_intent_mechanisms_off_creates_no_tag() {
    let root = pending_demo("no-intent");
    write_release_config(
        &root,
        "change-files = false\nconventional-commits = false\n",
    );
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(stderr.contains("change-files"), "{stderr}");
    assert!(stderr.contains("conventional-commits"), "{stderr}");
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

#[test]
fn no_downstream_workflow_is_a_completed_look() {
    let root = pending_demo("no-dist");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = server.mock(|when, then| {
        when.method(GET).path("/repos/oakoss/oakum/actions/runs");
        then.status(200)
            .json_body(json!({ "total_count": 0, "workflow_runs": [] }));
    });
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let stderr = stderr_of(&out);
    assert!(stderr.contains("no downstream workflow"), "{stderr}");
    create.assert();
    runs.assert_calls(0);
}

#[test]
fn tag_workflow_run_confirms_the_handoff() {
    let root = pending_demo("dist-run");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.1",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let stdout = stdout_of(&out);
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "{stdout}"
    );
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

/// A resumed tag sits behind HEAD, and the workflow its push starts belongs to
/// the commit the tag names. Keying the handoff at HEAD instead looks for a run
/// at a commit that was never tagged, and reports `unverified` forever.
#[test]
fn resumed_tag_confirms_the_handoff_at_its_own_commit() {
    let root = temp_git_repo("resume-handoff");
    cargo_package(&root, "demo", "0.1.0");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    fs::write(root.join("later.txt"), "moved").expect("later");
    commit(&root, "later");
    add_bare_origin(&root);
    let tagged = commit_at(&root, "v0.1.0");
    assert_ne!(tagged, head_sha(&root), "the tag must sit behind HEAD");
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.0");
    let create = mock_create(&server, "v0.1.0", 201);
    let runs = mock_workflow_hits(
        &server,
        &tagged,
        &[
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.0",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        stdout_of(&out).contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "{}",
        stdout_of(&out)
    );
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

/// The commonest resume: the tag was pushed, HEAD moved on, and only the
/// GitHub release is missing. `preflight` compares the advertised tag against
/// the tag's own commit — comparing it against HEAD refuses this outright.
#[test]
fn resumed_tag_already_pushed_is_released_where_it_stands() {
    let root = temp_git_repo("resume-pushed");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    add_bare_origin(&root);
    git(&root, &["push", "origin", "refs/tags/v0.1.0"]);
    fs::write(root.join("later.txt"), "moved").expect("later");
    commit(&root, "later");
    assert_ne!(
        commit_at(&root, "v0.1.0"),
        head_sha(&root),
        "the tag must sit behind HEAD"
    );
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.0");
    let create = mock_create(&server, "v0.1.0", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
}

/// A resumed tag and a pending tag sit at different commits, so the handoff
/// keeps a snapshot per commit. Sharing one bucket lets the older commit's run
/// read as a leftover; run id 9 is reused at both commits to catch that.
#[test]
fn mixed_commit_plan_snapshots_each_commit_separately() {
    let root = temp_git_repo("mixed-commit-handoff");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.1")]);
    commit(&root, "version");
    add_bare_origin(&root);
    let older = commit_at(&root, "alpha/v0.1.0");
    let head = head_sha(&root);
    assert_ne!(older, head, "alpha must sit behind HEAD");
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.0");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let create_alpha = mock_create(&server, "alpha/v0.1.0", 201);
    let create_beta = mock_create(&server, "beta/v0.1.1", 201);
    let head_runs = mock_workflow_hits(
        &server,
        &head,
        &[
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "beta/v0.1.1",
            },
        ],
    );
    let older_runs = mock_workflow_hits(
        &server,
        &older,
        &[
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "alpha/v0.1.0",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create_alpha.assert();
    create_beta.assert();
    assert_eq!(
        head_runs.iter().map(httpmock::Mock::calls).sum::<usize>(),
        2
    );
    assert_eq!(
        older_runs.iter().map(httpmock::Mock::calls).sum::<usize>(),
        2
    );
}

/// Snapshots for every commit precede every write, so a look that fails on the
/// second commit cannot leave the first tag pushed and released with no report.
/// Taking the snapshot inside the release loop instead releases `beta` first.
#[test]
fn second_commit_snapshot_failure_creates_no_release() {
    let root = temp_git_repo("snapshot-second-commit");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.1")]);
    commit(&root, "version");
    add_bare_origin(&root);
    let older = commit_at(&root, "alpha/v0.1.0");
    let head = head_sha(&root);
    assert_ne!(older, head, "alpha must sit behind HEAD");
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.0");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let create_alpha = mock_create(&server, "alpha/v0.1.0", 201);
    let create_beta = mock_create(&server, "beta/v0.1.1", 201);
    mock_workflow_hits(&server, &head, &[RunHit::Empty]);
    mock_workflow_hits(&server, &older, &[RunHit::Fail(500)]);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    assert!(
        stderr_of(&out).contains("unverified"),
        "{}",
        stderr_of(&out)
    );
    create_alpha.assert_calls(0);
    create_beta.assert_calls(0);
    assert!(
        !local_tags(&root).contains("beta/v0.1.1"),
        "no tag may be cut before every snapshot is taken: {}",
        local_tags(&root)
    );
}

/// A tag left on a commit that history rewrote away: `v0.1.1` was cut, the
/// commit was reset out, and the manifest bumped to 0.1.1 again on the
/// surviving line. The package reads as pending and is planned at HEAD, so
/// only `preflight`'s local-tag check stands between oakum and a release
/// against abandoned history.
#[test]
fn local_tag_on_rewound_history_creates_no_release() {
    let root = temp_git_repo("rewound-tag");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "version");
    git(&root, &["tag", "v0.1.1"]);
    let abandoned = commit_at(&root, "v0.1.1");
    git(&root, &["reset", "--hard", "HEAD~1"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "again");
    add_bare_origin(&root);
    assert_ne!(abandoned, head_sha(&root), "the tag must be off the line");
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    assert!(
        stderr_of(&out).contains("local tag `v0.1.1` points at"),
        "{}",
        stderr_of(&out)
    );
    create.assert_calls(0);
}

/// The plan interleaves commits: `[beta@head, alpha@older, gamma@head]`, so the
/// tag sharing a commit with `beta` is not the next one. `absorb` must scan
/// every later tag — a next-only check skips it, and the leftover run 999 that
/// appears at HEAD then confirms `gamma`'s handoff instead of its own run.
#[test]
fn absorb_scans_every_later_tag_for_a_shared_commit() {
    let root = temp_git_repo("interleaved-absorb");
    write_workspace(
        &root,
        &[("alpha", "0.1.0"), ("beta", "0.1.0"), ("gamma", "0.1.0")],
    );
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    write_workspace(
        &root,
        &[("alpha", "0.1.0"), ("beta", "0.1.1"), ("gamma", "0.1.0")],
    );
    commit(&root, "version");
    git(&root, &["tag", "gamma/v0.1.0"]);
    add_bare_origin(&root);
    let older = commit_at(&root, "alpha/v0.1.0");
    let head = head_sha(&root);
    assert_ne!(older, head, "alpha must sit behind HEAD");
    assert_eq!(
        commit_at(&root, "gamma/v0.1.0"),
        head,
        "gamma must sit at HEAD"
    );
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.0");
    mock_lookup_empty(&server, "gamma%2Fv0.1.0");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let create_alpha = mock_create(&server, "alpha/v0.1.0", 201);
    let create_beta = mock_create(&server, "beta/v0.1.1", 201);
    let create_gamma = mock_create(&server, "gamma/v0.1.0", 201);
    let path = ".github/workflows/dist.yml";
    mock_workflow_hits(
        &server,
        &head,
        &[
            RunHit::Empty,
            RunHit::Runs {
                ids: vec![100],
                path: path.into(),
                branch: "beta/v0.1.1",
            },
            RunHit::Runs {
                ids: vec![100, 999],
                path: path.into(),
                branch: "gamma/v0.1.0",
            },
            RunHit::Runs {
                ids: vec![100, 999, 101],
                path: path.into(),
                branch: "gamma/v0.1.0",
            },
        ],
    );
    mock_workflow_hits(
        &server,
        &older,
        &[
            RunHit::Empty,
            RunHit::Runs {
                ids: vec![200],
                path: path.into(),
                branch: "alpha/v0.1.0",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let stdout = stdout_of(&out);
    create_alpha.assert();
    create_beta.assert();
    create_gamma.assert();
    assert!(stdout.contains("/actions/runs/101"), "{stdout}");
    assert!(
        !stdout.contains("/actions/runs/999"),
        "a run absorbed before this tag was pushed must not confirm it: {stdout}"
    );
}

/// A workflow added after the tag was cut cannot have run at that tag: GitHub
/// evaluates workflows at the tagged commit, where nothing listens. The
/// listener set is read from that tree, so the release completes as a
/// completed look with no listener — not an unverified poll for a run that
/// could never exist.
#[test]
fn a_listener_added_after_the_tag_is_no_listener_at_that_commit() {
    let root = temp_git_repo("listener-after-tag");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    commit(&root, "workflow");
    add_bare_origin(&root);
    let tagged = commit_at(&root, "v0.1.0");
    assert_ne!(tagged, head_sha(&root), "the tag must predate the workflow");
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.0");
    let create = mock_create(&server, "v0.1.0", 201);
    let runs = mock_workflow_hits(&server, &tagged, &[RunHit::Empty, RunHit::Empty]);
    let out = release_cmd(&root, &server);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("no downstream workflow listens for tags"),
        "{stderr}"
    );
    assert!(stderr.contains(&tagged), "{stderr}");
    for mock in &runs {
        assert_eq!(mock.calls(), 0, "no run can exist there, so none is polled");
    }
    create.assert();
}

/// The other cell of the remote-or-token gate: a remote is present and only the
/// token is missing, with no tagged version to ask about.
#[test]
fn remote_but_no_token_with_nothing_to_look_at_answers_locally() {
    let root = temp_git_repo("remote-no-token");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    add_bare_origin(&root);
    let (ok, stdout, stderr) = run_release(&root);
    assert!(ok, "a local answer must not refuse: {stdout}{stderr}");
    assert!(stdout.contains("nothing to release"), "{stdout}");
}

#[test]
fn missing_tag_workflow_run_is_unverified() {
    let root = pending_demo("dist-miss");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_runs(&server, &sha, ".github/workflows/dist.yml", true);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("no workflow run"), "{stderr}");
    assert!(stderr.contains("v0.1.1 (released)"), "{stderr}");
    assert!(!stderr.contains("remaining:\n  v0.1.1"), "{stderr}");
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
    create.assert();
    runs.assert_calls(2);
}

/// A private repository refuses the runs read to a token without Actions read:
/// before the first tag that stops the release with no tag written, after it
/// the tag stands; either way the look did not happen, so neither exits 1.
#[test]
fn a_refused_workflow_runs_read_is_unverified_before_and_after_the_tag() {
    for (label, hits, tagged) in [
        ("before", &[RunHit::Fail(403)][..], false),
        ("after", &[RunHit::Empty, RunHit::Fail(403)][..], true),
    ] {
        let root = pending_demo(&format!("runs-refused-{label}"));
        write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
        fold_into_version(&root);
        add_bare_origin(&root);
        let sha = head_sha(&root);
        let server = MockServer::start();
        mock_lookup_empty(&server, "v0.1.1");
        let create = mock_create(&server, "v0.1.1", 201);
        mock_workflow_hits(&server, &sha, hits);
        let out = release_cmd(&root, &server);
        let stderr = stderr_of(&out);
        assert_eq!(out.status.code(), Some(2), "{label}: {stderr}");
        assert!(
            stderr.contains("needs Actions read: `actions: read` in the job's `permissions`"),
            "{label}: {stderr}"
        );
        assert_eq!(
            local_tags(&root).contains("v0.1.1"),
            tagged,
            "{label}: {}",
            local_tags(&root)
        );
        assert_eq!(create.calls(), usize::from(tagged), "{label}");
    }
}

#[test]
fn dists_dispatch_releases_workflow_refuses_before_tagging() {
    for with_listener in [false, true] {
        let root = pending_demo(&format!("dist-dispatch-{with_listener}"));
        write_workflow(
            &root,
            "release.yml",
            "# This file was autogenerated by dist: https://axodotdev.github.io/cargo-dist\n\
             on:\n  pull_request:\n  workflow_dispatch:\n    inputs:\n      tag:\n        type: string\n\
             jobs:\n  host:\n    runs-on: ubuntu-latest\n    steps:\n      - run: gh release create \"$TAG\"\n",
        );
        write_workflow(&root, "pullfrog.yml", "on:\n  workflow_dispatch:\n");
        if with_listener {
            write_workflow(&root, "docs.yml", "on:\n  push:\n    tags: ['v*']\n");
        }
        fold_into_version(&root);
        add_bare_origin(&root);
        let server = MockServer::start();
        mock_lookup_empty(&server, "v0.1.1");
        let create = mock_create(&server, "v0.1.1", 201);
        let out = release_cmd(&root, &server);
        let stderr = stderr_of(&out);
        assert_eq!(
            out.status.code(),
            Some(1),
            "listener={with_listener}: {stderr}"
        );
        assert!(
            stderr.contains(".github/workflows/release.yml at `")
                && stderr.contains("dist's dispatch-releases workflow")
                && !stderr.contains("pullfrog"),
            "listener={with_listener}: {stderr}"
        );
        assert_eq!(
            local_tags(&root).trim(),
            "v0.1.0",
            "listener={with_listener}"
        );
        create.assert_calls(0);
    }
}

#[test]
fn dispatch_only_workflow_is_named_and_the_release_goes_on() {
    let root = pending_demo("dispatch");
    write_workflow(
        &root,
        "dist.yml",
        "on:\n  workflow_dispatch:\n    inputs:\n      tag:\n        type: string\n",
    );
    fold_into_version(&root);
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = server.mock(|when, then| {
        when.method(GET).path("/repos/oakoss/oakum/actions/runs");
        then.status(200)
            .json_body(json!({ "total_count": 0, "workflow_runs": [] }));
    });
    let out = release_cmd(&root, &server);
    let stderr = stderr_of(&out);
    assert!(out.status.success(), "{}{stderr}", stdout_of(&out));
    assert!(
        stderr.contains(
            ".github/workflows/dist.yml runs only on workflow_dispatch, which a tag push does not start"
        ),
        "{stderr}"
    );
    assert!(
        local_tags(&root).lines().any(|tag| tag == "v0.1.1"),
        "{}",
        local_tags(&root)
    );
    create.assert();
    runs.assert_calls(0);
}

#[test]
fn other_jobs_run_does_not_confirm_the_handoff() {
    let root = pending_demo("own-job");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_runs(&server, &sha, ".github/workflows/release.yml", false);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
    create.assert();
    runs.assert_calls(2);
}

#[test]
fn branch_push_workflow_is_a_completed_look() {
    let root = pending_demo("branch-push");
    write_workflow(&root, "release.yml", "on: push\n");
    commit(&root, "workflow");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = server.mock(|when, then| {
        when.method(GET).path("/repos/oakoss/oakum/actions/runs");
        then.status(200)
            .json_body(json!({ "total_count": 0, "workflow_runs": [] }));
    });
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let stderr = stderr_of(&out);
    assert!(stderr.contains("no downstream workflow"), "{stderr}");
    create.assert();
    runs.assert_calls(0);
}

#[test]
fn later_tag_does_not_reuse_an_earlier_run() {
    let root = temp_git_repo("reuse-run");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.1"), ("beta", "0.1.1")]);
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    commit(&root, "version");
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.1");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let create_alpha = mock_create(&server, "alpha/v0.1.1", 201);
    let create_beta = mock_create(&server, "beta/v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "alpha/v0.1.1",
            },
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "alpha/v0.1.1",
            },
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "beta/v0.1.1",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("beta/v0.1.1 (released)"), "{stderr}");
    assert!(!stderr.contains("remaining:\n  beta/v0.1.1"), "{stderr}");
    create_alpha.assert();
    create_beta.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 4);
    assert!(
        local_tags(&root).contains("alpha/v0.1.1"),
        "{}",
        local_tags(&root)
    );
    assert!(
        local_tags(&root).contains("beta/v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

#[test]
fn later_tag_confirms_a_new_run() {
    let root = temp_git_repo("new-run");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.1"), ("beta", "0.1.1")]);
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    commit(&root, "version");
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.1");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let create_alpha = mock_create(&server, "alpha/v0.1.1", 201);
    let create_beta = mock_create(&server, "beta/v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "alpha/v0.1.1",
            },
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "alpha/v0.1.1",
            },
            RunHit::Run {
                id: 10,
                path: ".github/workflows/dist.yml".into(),
                branch: "beta/v0.1.1",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let stdout = stdout_of(&out);
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "{stdout}"
    );
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/actions/runs/10"),
        "{stdout}"
    );
    create_alpha.assert();
    create_beta.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 4);
}

#[test]
fn sibling_listener_run_does_not_confirm_a_later_tag() {
    let root = temp_git_repo("sibling-run");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.1"), ("beta", "0.1.1")]);
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    write_workflow(&root, "other.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    commit(&root, "version");
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.1");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let create_alpha = mock_create(&server, "alpha/v0.1.1", 201);
    let create_beta = mock_create(&server, "beta/v0.1.1", 201);
    let page = RunHit::Page(vec![
        (
            9,
            ".github/workflows/dist.yml".into(),
            "push",
            Some("alpha/v0.1.1"),
        ),
        (
            10,
            ".github/workflows/other.yml".into(),
            "push",
            Some("beta/v0.1.1"),
        ),
    ]);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[RunHit::Empty, page.clone(), page.clone(), page],
    );
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stdout = stdout_of(&out);
    let stderr = stderr_of(&out);
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("https://github.com/oakoss/oakum/actions/runs/10"),
        "{stdout}"
    );
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("beta/v0.1.1 (released)"), "{stderr}");
    create_alpha.assert();
    create_beta.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 4);
}

#[test]
fn late_sibling_run_does_not_confirm_a_later_tag() {
    let root = temp_git_repo("late-sibling");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.1"), ("beta", "0.1.1")]);
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    write_workflow(&root, "other.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    commit(&root, "version");
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.1");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let create_alpha = mock_create(&server, "alpha/v0.1.1", 201);
    let create_beta = mock_create(&server, "beta/v0.1.1", 201);
    let page = RunHit::Page(vec![
        (
            9,
            ".github/workflows/dist.yml".into(),
            "push",
            Some("alpha/v0.1.1"),
        ),
        (
            10,
            ".github/workflows/other.yml".into(),
            "push",
            Some("beta/v0.1.1"),
        ),
    ]);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "alpha/v0.1.1",
            },
            page.clone(),
            page,
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stdout = stdout_of(&out);
    let stderr = stderr_of(&out);
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("https://github.com/oakoss/oakum/actions/runs/10"),
        "{stdout}"
    );
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("beta/v0.1.1 (released)"), "{stderr}");
    create_alpha.assert();
    create_beta.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 4);
}

#[test]
fn absorb_500_after_first_confirm_leaves_later_tag() {
    let root = temp_git_repo("absorb-500");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.1"), ("beta", "0.1.1")]);
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    commit(&root, "version");
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.1");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let create_alpha = mock_create(&server, "alpha/v0.1.1", 201);
    let create_beta = mock_create(&server, "beta/v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "alpha/v0.1.1",
            },
            RunHit::Fail(500),
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stdout = stdout_of(&out);
    let stderr = stderr_of(&out);
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "{stdout}"
    );
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("alpha/v0.1.1 (released)"), "{stderr}");
    assert!(stderr.contains("remaining:\n  beta/v0.1.1"), "{stderr}");
    create_alpha.assert();
    create_beta.assert_calls(0);
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 3);
}

#[test]
fn absorb_run_without_path_does_not_confirm_a_later_tag() {
    let root = temp_git_repo("absorb-no-path");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.1"), ("beta", "0.1.1")]);
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    write_workflow(&root, "other.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    commit(&root, "version");
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.1");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let create_alpha = mock_create(&server, "alpha/v0.1.1", 201);
    let create_beta = mock_create(&server, "beta/v0.1.1", 201);
    let allowed = (
        9,
        Some(".github/workflows/dist.yml".into()),
        Some("push"),
        None,
    );
    let later = RunHit::Page(vec![
        (
            9,
            ".github/workflows/dist.yml".into(),
            "push",
            Some("alpha/v0.1.1"),
        ),
        (
            10,
            ".github/workflows/other.yml".into(),
            "push",
            Some("beta/v0.1.1"),
        ),
    ]);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "alpha/v0.1.1",
            },
            RunHit::Incomplete(vec![allowed, (10, None, Some("push"), None)]),
            later,
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stdout = stdout_of(&out);
    let stderr = stderr_of(&out);
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("https://github.com/oakoss/oakum/actions/runs/10"),
        "{stdout}"
    );
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("beta/v0.1.1 (released)"), "{stderr}");
    create_alpha.assert();
    create_beta.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 4);
}

#[test]
fn stale_run_on_head_does_not_confirm() {
    let root = pending_demo("stale-run");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_runs(&server, &sha, ".github/workflows/dist.yml", false);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("v0.1.1 (released)"), "{stderr}");
    create.assert();
    runs.assert_calls(2);
}

#[test]
fn missing_run_path_is_unverified() {
    let root = pending_demo("no-path");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::RunWithoutPath { id: 9 },
            RunHit::RunWithoutPath { id: 9 },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

#[test]
fn unreadable_workflow_is_unverified() {
    let root = pending_demo("bad-yaml");
    write_workflow(&root, "dist.yml", "on: 42\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("on: block is not readable"), "{stderr}");
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
    create.assert_calls(0);
}

#[test]
fn an_unparseable_workflow_is_refused_by_the_pin_scan_before_the_handoff_look() {
    let root = pending_demo("bad-yaml-pin");
    write_workflow(&root, "dist.yml", "on: [\n");
    commit(&root, "workflow");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("unverified: `.github/workflows/dist.yml` is not valid YAML"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("on: block is not readable"),
        "the pin scan refuses first, once: {stderr}"
    );
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
    create.assert_calls(0);
}

#[test]
fn a_malformed_bump_file_refuses_the_release_by_name() {
    let root = pending_demo("malformed-bump");
    fs::write(root.join(".changeset/bad.md"), "not a bump file\n").expect("bad");
    commit(&root, "bad bump file");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("`bad.md` is not a bump file: bump file must start with --- on line 1"),
        "{stderr}"
    );
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
    create.assert_calls(0);
}

#[test]
fn a_missing_install_pin_refuses_the_release() {
    let root = git_repo("release", "pin-missing");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/_config.toml"), "").expect("config");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "version");
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("no oakum install pin"), "{stderr}");
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

/// The gate lets a missing pin through to the precondition, so it is reported
/// beside the release's other looks rather than ahead of them.
#[test]
fn a_missing_install_pin_joins_the_other_unverified_looks() {
    let root = git_repo("release", "pin-missing-beside-ambiguity");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/_config.toml"), "").expect("config");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    git(&root, &["tag", "v0.2.0"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "version");
    let (code, stdout, stderr) = run_release_exit(&root);
    assert_eq!(code, Some(2), "{stdout}{stderr}");
    let ambiguity = stderr
        .find("leftover tag ambiguity")
        .unwrap_or_else(|| panic!("the tag look ran: {stderr}"));
    assert!(
        stderr.contains(
            "keep the tag for the version that commit's manifest names and delete the other"
        ),
        "the refusal names its fix: {stderr}"
    );
    let pin = stderr
        .find("also unverified: no oakum install pin")
        .unwrap_or_else(|| panic!("the pin look joined it: {stderr}"));
    assert!(ambiguity < pin, "{stderr}");
}

#[test]
fn ci_dispatch_button_is_a_completed_look() {
    let root = pending_demo("ci-button");
    write_workflow(&root, "release.yml", "on: push\n");
    write_workflow(
        &root,
        "ci.yml",
        "on:\n  pull_request:\n  push:\n    branches: [main]\n  workflow_dispatch:\n",
    );
    commit(&root, "workflow");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = server.mock(|when, then| {
        when.method(GET).path("/repos/oakoss/oakum/actions/runs");
        then.status(200)
            .json_body(json!({ "total_count": 0, "workflow_runs": [] }));
    });
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let stderr = stderr_of(&out);
    assert!(stderr.contains("no downstream workflow"), "{stderr}");
    create.assert();
    runs.assert_calls(0);
}

#[test]
fn leftover_plus_new_run_confirms() {
    let root = pending_demo("leftover-new");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.1",
            },
            RunHit::Runs {
                ids: vec![9, 10],
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.1",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let stdout = stdout_of(&out);
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/actions/runs/10"),
        "{stdout}"
    );
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

#[test]
fn confirm_second_look_finds_the_run() {
    let root = pending_demo("second-look");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.1",
            },
        ],
    );
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env("OAKUM_HANDOFF_FAST", "2")
        .output()
        .expect("release");
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let stdout = stdout_of(&out);
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "{stdout}"
    );
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 3);
}

#[test]
fn confirm_look_count_does_not_see_a_later_run() {
    let root = pending_demo("look-cap");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Empty,
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.1",
            },
        ],
    );
    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env("OAKUM_HANDOFF_FAST", "2")
        .output()
        .expect("release");
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stdout = stdout_of(&out);
    let stderr = stderr_of(&out);
    assert!(
        !stdout.contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "{stdout}"
    );
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("after 2 looks"), "{stderr}");
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 3);
}

#[test]
fn snapshot_500_creates_no_tag() {
    let root = pending_demo("snap-500");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(&server, &sha, &[RunHit::Fail(500)]);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
    create.assert_calls(0);
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 1);
}

#[test]
fn tag_listener_plus_dispatch_sibling_confirms() {
    let root = pending_demo("sibling-dispatch");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    write_workflow(
        &root,
        "manual.yml",
        "on:\n  workflow_dispatch:\n    inputs: {}\n",
    );
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.1",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

#[test]
fn confirm_500_after_release_reports_released() {
    let root = pending_demo("confirm-500");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(&server, &sha, &[RunHit::Empty, RunHit::Fail(500)]);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("v0.1.1 (released)"), "{stderr}");
    assert_eq!(
        stderr.matches("v0.1.1").count(),
        1,
        "the tag must be named once, at one stage: {stderr}"
    );
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

#[test]
fn dispatch_event_does_not_confirm() {
    let root = pending_demo("dispatch-event");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Event {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                event: "workflow_dispatch",
                branch: None,
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

#[test]
fn create_event_confirms_the_handoff() {
    let root = pending_demo("create-event");
    write_workflow(&root, "dist.yml", "on: create\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Event {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                event: "create",
                branch: Some("v0.1.1"),
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let stdout = stdout_of(&out);
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "{stdout}"
    );
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

#[test]
fn pull_request_event_does_not_confirm() {
    let root = pending_demo("pr-event");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Event {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                event: "pull_request",
                branch: None,
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

#[test]
fn tags_ignore_workflow_confirms_the_handoff() {
    let root = pending_demo("tags-ignore");
    write_workflow(
        &root,
        "dist.yml",
        "on:\n  push:\n    tags-ignore:\n      - '*-dev'\n",
    );
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Empty,
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.1",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let stdout = stdout_of(&out);
    assert!(
        stdout.contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "{stdout}"
    );
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

/// The tag is already on the remote, so this invocation pushes nothing — and
/// a run that predates the invocation cannot be its handoff, even one
/// carrying this tag's name: the workflow may have been disabled or deleted
/// since it ran, and nothing this invocation did produced it. The release is
/// still created; the handoff reports at once that no push was made, rather
/// than polling for a run that could only predate it or borrowing one.
#[test]
fn leftover_run_does_not_confirm_a_tag_this_invocation_never_pushed() {
    let root = pending_demo("resume-leftover");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    git(&root, &["tag", "-d", "v0.1.1"]);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.1",
            },
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.1",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stdout = stdout_of(&out);
    let stderr = stderr_of(&out);
    assert!(
        !stdout.contains("https://github.com/oakoss/oakum/actions/runs/9"),
        "a pre-existing run must not be reported as this tag's handoff: {stdout}"
    );
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("pushed nothing"), "{stderr}");
    assert!(stderr.contains("v0.1.1 (released)"), "{stderr}");
    create.assert();
    // The pre-push snapshot is the only runs read: knowing no push was made,
    // the handoff answers without polling.
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 1);
}

#[test]
fn leftover_without_path_does_not_confirm_when_path_appears() {
    let root = pending_demo("leftover-no-path");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::RunWithoutPath { id: 9 },
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.1",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("v0.1.1 (released)"), "{stderr}");
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

#[test]
fn snapshot_304_creates_no_tag() {
    let root = pending_demo("snap-304");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(&server, &sha, &[RunHit::Fail(304)]);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("not fresh"), "{stderr}");
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
    create.assert_calls(0);
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 1);
}

#[test]
fn leftover_without_event_does_not_confirm_when_event_appears() {
    let root = pending_demo("leftover-no-event");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(
        &server,
        &sha,
        &[
            RunHit::RunWithoutEvent {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
            },
            RunHit::Run {
                id: 9,
                path: ".github/workflows/dist.yml".into(),
                branch: "v0.1.1",
            },
        ],
    );
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("v0.1.1 (released)"), "{stderr}");
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

#[test]
fn confirm_304_after_release_is_unverified() {
    let root = pending_demo("confirm-304");
    write_workflow(&root, "dist.yml", "on:\n  push:\n    tags:\n      - '*'\n");
    fold_into_version(&root);
    add_bare_origin(&root);
    let sha = head_sha(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let runs = mock_workflow_hits(&server, &sha, &[RunHit::Empty, RunHit::Fail(304)]);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("v0.1.1 (released)"), "{stderr}");
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
    create.assert();
    assert_eq!(runs.iter().map(httpmock::Mock::calls).sum::<usize>(), 2);
}

/// The four tag shapes the resume never asks about (okm-e9e.21): each must
/// refuse as `unverified` naming what could not be read, never print a bare
/// `nothing to release`.
#[test]
fn a_tag_on_unreachable_history_is_unverified_not_nothing() {
    let root = temp_git_repo("unreachable-tag");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    fs::write(root.join("second.txt"), "x").expect("second");
    commit(&root, "second");
    git(&root, &["tag", "v0.1.0"]);
    git(&root, &["reset", "--hard", "HEAD~1"]);
    // A branch sharing the tag's name: `%(refname:short)` would shorten the
    // tag to `tags/v0.1.0` and hide it from the scan (measured, git 2.55).
    git(&root, &["branch", "v0.1.0"]);
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(!stdout.contains("nothing to release"), "{stdout}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("unreachable"), "{stderr}");
    assert!(stderr.contains("`v0.1.0`"), "{stderr}");
}

#[test]
fn a_remote_only_tag_is_unverified_not_nothing() {
    let root = temp_git_repo("remote-only-tag");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    add_bare_origin(&root);
    git(&root, &["push", "origin", "refs/tags/v0.1.0"]);
    git(&root, &["tag", "-d", "v0.1.0"]);
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(!stdout.contains("nothing to release"), "{stdout}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("exists on remote"), "{stderr}");
    assert!(
        stderr.contains("`git fetch -- origin tag v0.1.0`"),
        "{stderr}"
    );
}

#[test]
fn a_tag_format_drifted_from_the_existing_tag_is_unverified_not_nothing() {
    let root = temp_git_repo("drifted-tag");
    cargo_package(&root, "demo", "0.1.0");
    write_release_config(&root, "tag-format = \"release-{{ version }}\"\n");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(!stdout.contains("nothing to release"), "{stdout}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("`release-0.1.0`"), "{stderr}");
    assert!(stderr.contains("`v0.1.0`"), "{stderr}");
}

#[test]
fn an_unpublishable_package_is_not_pending_without_tag_opt_in() {
    let root = temp_git_repo("private-no-tag");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"internal\"\nversion = \"0.2.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n",
    )
    .expect("Cargo.toml");
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(root.join("src/lib.rs"), "").expect("lib.rs");
    write_release_config(&root, "");
    commit(&root, "init");
    let (ok, stdout, stderr) = run_release(&root);
    assert!(ok, "{stdout}{stderr}");
    assert!(stdout.contains("nothing to release"), "{stdout}");
}

#[test]
fn an_unpublishable_package_is_pending_when_private_packages_tag_is_true() {
    let root = temp_git_repo("private-tag-opt-in");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"internal\"\nversion = \"0.2.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n",
    )
    .expect("Cargo.toml");
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(root.join("src/lib.rs"), "").expect("lib.rs");
    write_release_config(&root, "[private-packages]\ntag = true\n");
    commit(&root, "init");
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(!stdout.contains("nothing to release"), "{stdout}");
    assert!(
        stderr.contains("no remotes") || stderr.contains("never released"),
        "{stderr}"
    );
}

/// Narrowing `include` to one package uses the bare default: that package is
/// the only bare-tag candidate.
#[test]
fn include_one_package_uses_bare_tag_names() {
    let root = temp_git_repo("include-uses-bare");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    write_release_config(&root, "include = [\"alpha\"]\n");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.1"), ("beta", "0.1.0")]);
    commit(&root, "version");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create_bare = mock_create(&server, "v0.1.1", 201);
    let create_alpha = mock_create(&server, "alpha/v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create_bare.assert();
    create_alpha.assert_calls(0);
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

/// An unpublishable sibling does not force the multi-package write default.
#[test]
fn unpublishable_sibling_uses_bare_tag_names() {
    let root = temp_git_repo("unpublishable-uses-bare");
    write_workspace(&root, &[("alpha", "0.1.0"), ("probe", "0.1.0")]);
    fs::write(
        root.join("probe/Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
    )
    .expect("probe manifest");
    write_release_config(&root, "");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.1"), ("probe", "0.1.0")]);
    fs::write(
        root.join("probe/Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
    )
    .expect("probe manifest");
    commit(&root, "version");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create_bare = mock_create(&server, "v0.1.1", 201);
    let create_prefixed = mock_create(&server, "alpha/v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create_bare.assert();
    create_prefixed.assert_calls(0);
    assert!(
        local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

#[test]
fn an_excluded_package_is_not_pending_for_release() {
    let root = temp_git_repo("exclude-not-pending");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    write_release_config(&root, "exclude = [\"beta\"]\n");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.1")]);
    commit(&root, "bump beta only");
    add_bare_origin(&root);
    git(&root, &["push", "origin", "refs/tags/v0.1.0"]);
    let server = MockServer::start();
    let lookup = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.0");
        then.status(200).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.0",
            "tag_name": "v0.1.0"
        }));
    });
    let create_beta = mock_create(&server, "beta/v0.1.1", 201);
    let create_bare = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        stdout_of(&out).contains("nothing to release"),
        "{}",
        stdout_of(&out)
    );
    lookup.assert();
    create_beta.assert_calls(0);
    create_bare.assert_calls(0);
}

/// The gate mirrors the tag evaluation's scope: a package the release never
/// versions cannot owe it a tag, so an unpublishable sibling's stray tag
/// must not refuse a workspace whose publishable packages are fully
/// released.
#[test]
fn an_unpublishable_packages_stray_tag_does_not_refuse_the_release() {
    let root = temp_git_repo("private-stray-tag");
    write_workspace(
        &root,
        &[("alpha", "0.1.0"), ("beta", "0.1.0"), ("internal", "0.1.0")],
    );
    fs::write(
        root.join("internal/Cargo.toml"),
        "[package]\nname = \"internal\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
    )
    .expect("private manifest");
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    // The shape that would refuse were `internal` in scope: its rendered tag
    // exists only on unreachable history.
    git(&root, &["checkout", "-q", "--detach", "HEAD"]);
    git(&root, &["commit", "--allow-empty", "-m", "stray"]);
    git(&root, &["tag", "internal/v0.1.0"]);
    git(&root, &["checkout", "-q", "main"]);
    add_bare_origin(&root);
    let server = MockServer::start();
    for tag in ["alpha%2Fv0.1.0", "beta%2Fv0.1.0"] {
        server.mock(|when, then| {
            when.method(GET)
                .path(format!("/repos/oakoss/oakum/releases/tags/{tag}"));
            then.status(200).json_body(json!({
                "html_url": format!("https://github.com/oakoss/oakum/releases/tag/{tag}"),
                "tag_name": tag
            }));
        });
    }
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        stdout_of(&out).contains("nothing to release"),
        "{}",
        stdout_of(&out)
    );
}

/// The remote can hold this version's tag under an earlier tag-format; the
/// exact-name consult alone would miss it and print `nothing to release`.
#[test]
fn a_remote_only_tag_under_an_earlier_format_is_unverified_not_nothing() {
    let root = temp_git_repo("remote-old-format-tag");
    cargo_package(&root, "demo", "0.1.0");
    write_release_config(&root, "tag-format = \"release-{{ version }}\"\n");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    add_bare_origin(&root);
    git(&root, &["push", "origin", "refs/tags/v0.1.0"]);
    git(&root, &["tag", "-d", "v0.1.0"]);
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(!stdout.contains("nothing to release"), "{stdout}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("`v0.1.0`"), "{stderr}");
    assert!(stderr.contains("release-0.1.0"), "{stderr}");
}

/// The local twin of the remote case below: a bare version tag on
/// unreachable history is adjudicated by nothing — the reachable walk never
/// groups it with the tags sharing its commit — so it must refuse rather
/// than let a verdict rest on a tag nobody could read.
#[test]
fn a_local_unattributable_unreachable_tag_is_unverified_not_nothing() {
    let root = temp_git_repo("local-leftover-tag");
    write_workspace(&root, &[("beta", "0.1.0"), ("zeta", "0.1.0")]);
    commit(&root, "init");
    // An earlier tag-format keeps zeta current while its rendered name
    // (`zeta/v0.1.0`) is absent, so the scan runs instead of settling.
    git(&root, &["tag", "zeta-v0.1.0"]);
    fs::write(root.join("stray.txt"), "x").expect("stray");
    commit(&root, "stray");
    // Sorts before `zeta-v0.1.0`, so the unattributable arm is reached first.
    git(&root, &["tag", "v0.1.0"]);
    git(&root, &["reset", "--hard", "HEAD~1"]);
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(!stdout.contains("nothing to release"), "{stdout}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("`v0.1.0`"), "{stderr}");
    assert!(stderr.contains("could not be attributed"), "{stderr}");
}

/// A bare version tag in a multi-package workspace resolves to no single
/// package on its own — the leftover class. On the remote, nothing upstream
/// adjudicates it, so dropping it silently would decide a release state from
/// a tag nobody could read.
#[test]
fn an_unattributable_remote_tag_is_unverified_not_nothing() {
    let root = temp_git_repo("remote-leftover-tag");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    add_bare_origin(&root);
    git(&root, &["push", "origin", "refs/tags/v0.1.0"]);
    git(&root, &["tag", "-d", "v0.1.0"]);
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(!stdout.contains("nothing to release"), "{stdout}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("`v0.1.0`"), "{stderr}");
    assert!(stderr.contains("could not be attributed"), "{stderr}");
}

/// The unread-tags scan consults the reachable listing without its own
/// shallow gate; the shallow refusal upstream in the tag evaluation is what
/// keeps a shallow clone's empty listing from reading as unreachable tags.
#[test]
fn a_shallow_clone_refuses_before_the_unread_tags_scan() {
    let root = temp_git_repo("shallow-release");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    fs::write(root.join("second.txt"), "x").expect("second");
    commit(&root, "second");
    git(&root, &["tag", "v0.1.0"]);
    let clone = sibling(&root, "shallow");
    git(
        &root,
        &[
            "-c",
            "protocol.file.allow=always",
            "clone",
            "--depth=1",
            "--no-tags",
            "--no-local",
            root.to_str().expect("utf-8"),
            clone.to_str().expect("utf-8"),
        ],
    );
    let (ok, stdout, stderr) = run_release(&clone);
    assert!(!ok, "{stdout}{stderr}");
    assert!(stderr.contains("shallow"), "{stderr}");
    assert!(
        !stderr.contains("unreachable"),
        "a shallow clone must refuse as shallow, not misread its empty \
         listing as unreachable tags: {stderr}"
    );
}

/// Release reads every local tag, so a remote that fetches one branch may
/// have left some out; with `tagOpt --tags` the same run gets past the scan.
#[test]
fn a_single_branch_remote_refuses_before_the_unread_tags_scan() {
    let root = temp_git_repo("single-branch-release");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    add_bare_origin(&root);
    git(
        &root,
        &[
            "config",
            "--replace-all",
            "remote.origin.fetch",
            "+refs/heads/main:refs/remotes/origin/main",
        ],
    );
    let narrowed = "fetches only +refs/heads/main:refs/remotes/origin/main";
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains(narrowed), "{stderr}");

    git(&root, &["config", "remote.origin.tagOpt", "--tags"]);
    let (_, stdout, stderr) = run_release(&root);
    assert!(!stderr.contains(narrowed), "{stdout}{stderr}");
}

/// Generality inferred: measured on git 2.55.0/darwin only — a tag whose
/// object was deleted reads as absent on both the reachable walk and the
/// peel, while the plain ref listing still shows it.
#[test]
fn a_corrupt_tag_object_is_unverified_not_nothing() {
    let root = temp_git_repo("corrupt-tag");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "-a", "-m", "v0.1.0", "v0.1.0"]);
    let object = git_stdout(&root, &["rev-parse", "refs/tags/v0.1.0"]);
    fs::remove_file(
        root.join(".git/objects")
            .join(&object[..2])
            .join(&object[2..]),
    )
    .expect("delete tag object");
    let (ok, stdout, stderr) = run_release(&root);
    assert!(!ok, "{stdout}{stderr}");
    assert!(!stdout.contains("nothing to release"), "{stdout}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("cannot be read"), "{stderr}");
    assert!(stderr.contains(&object), "{stderr}");
}

fn mock_lookup_empty<'a>(server: &'a MockServer, encoded_tag: &str) -> httpmock::Mock<'a> {
    server.mock(|when, then| {
        when.method(GET)
            .path(format!("/repos/oakoss/oakum/releases/tags/{encoded_tag}"));
        then.status(404).body("Not Found");
    })
}

fn mock_create<'a>(server: &'a MockServer, tag: &str, status: u16) -> httpmock::Mock<'a> {
    let body = format!("\"tag_name\":\"{tag}\"");
    let url = format!("https://github.com/oakoss/oakum/releases/tag/{tag}");
    server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/releases")
            .body_includes(body);
        then.status(status).json_body(json!({ "html_url": url }));
    })
}

fn release_cmd(root: &Path, server: &MockServer) -> std::process::Output {
    oakum_release(root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .output()
        .expect("release")
}

fn stdout_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn write_release_config(root: &Path, extra: &str) {
    pinned_config(root);
    fs::write(root.join(".changeset/_config.toml"), extra).expect("config");
}

/// Publishable members, which is what nearly every test in this file needs: a
/// release cuts tags for packages a registry would accept. The unpublishable
/// sibling is `support::fixture::private_workspace`, which differs by exactly
/// the `publish = false` line.
fn write_workspace(root: &Path, members: &[(&str, &str)]) {
    let listed = members
        .iter()
        .map(|(name, _)| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(", ");
    fs::write(
        root.join("Cargo.toml"),
        format!("[workspace]\nresolver = \"2\"\nmembers = [{listed}]\n"),
    )
    .expect("workspace");
    for (name, version) in members {
        let dir = root.join(name);
        fs::create_dir_all(dir.join("src")).expect("src");
        fs::write(
            dir.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n"),
        )
        .expect("member Cargo.toml");
        fs::write(dir.join("src/lib.rs"), "").expect("lib.rs");
    }
}

/// A fake ssh that is also a working local transport: it records the arguments
/// git passed, then serves the request from a bare repository on disk. Without
/// that, `ls-remote` fails and the push is never reached — which is why the
/// push arm went unmeasured while every other remote in this file was a plain
/// path that never invokes ssh.
#[cfg(unix)]
fn local_ssh_transport(root: &Path, bare: &Path, log: &Path) -> std::path::PathBuf {
    let script = root.join("fake-ssh");
    install_executable(
        &script,
        format!(
            "#!/bin/sh\nargs=\"$*\"\nfor a in \"$@\"; do last=$a; done\n\
             for a in \"$@\"; do [ \"$a\" = -G ] && {{ printf 'probe :: %s\\n' \"$args\" >> {log}; exit 0; }}; done\n\
             verb=${{last%% *}}\nprintf '%s :: %s\\n' \"$verb\" \"$args\" >> {log}\n\
             exec git \"${{verb#git-}}\" {bare}\n",
            log = log.display(),
            bare = bare.display()
        ),
    );
    script
}

#[cfg(unix)]
#[test]
fn the_tag_push_refuses_prompts() {
    let root = pending_demo("push-batchmode");
    let bare = sibling(&root, "push-batchmode.git");
    git(&root, &["init", "--bare", bare.to_str().expect("utf-8")]);
    git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "git@example.invalid:demo/demo.git",
        ],
    );
    // Outside the checkout: `release` refuses to tag a dirty worktree.
    let log = sibling(&root, "push-batchmode-ssh.log");
    let _ = fs::remove_file(&log);
    let script = local_ssh_transport(root.container(), &bare, &log);

    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(404).body("Not Found");
    });
    let create = server.mock(|when, then| {
        when.method(POST).path("/repos/oakoss/oakum/releases");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });

    let out = oakum_release(&root)
        .arg("release")
        .env("GITHUB_TOKEN", "token")
        .env("GITHUB_API_URL", server.base_url())
        .env("GITHUB_REPOSITORY", "oakoss/oakum")
        .env("GIT_SSH_COMMAND", script.to_str().expect("utf-8"))
        .output()
        .expect("release");
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    create.assert();

    let recorded = fs::read_to_string(&log).unwrap_or_default();
    let push = recorded
        .lines()
        .find(|line| line.starts_with("git-receive-pack ::"))
        .unwrap_or_else(|| panic!("no push reached the transport; recorded: {recorded:?}"));
    assert!(
        push.contains("-o BatchMode=yes"),
        "the tag push can still stop at an ssh prompt; recorded: {push:?}"
    );
}

/// A `[skip ci]` trailer usually sits in the body, not the subject. Reading only
/// the subject would tag and release a commit that asked not to be.
#[test]
fn skip_ci_in_the_commit_body_creates_no_tag() {
    let root = temp_git_repo("skip-body");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    git(&root, &["add", "-A"]);
    git(
        &root,
        &[
            "commit",
            "--no-verify",
            "-m",
            "chore: release demo 0.1.1",
            "-m",
            "[skip ci]",
        ],
    );
    add_bare_origin(&root);
    let server = MockServer::start();
    let lookup = mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    let stderr = stderr_of(&out);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("skip-ci"), "{stderr}");
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
    // One read-only lookup precedes the refusal: the gate keys on the push
    // set preflight settles, so preflight's release question is asked first.
    lookup.assert_calls(1);
    create.assert_calls(0);
}

/// The surviving PR-A oracle decisions, replayed against real commits now
/// that git owns the parse: a whitespace-padded value, a mixed prose block
/// carrying a git-generated trailer, and a folded value all refuse.
#[test]
fn the_trailer_oracle_corpus_still_refuses_on_real_commits() {
    for (label, message) in [
        ("padded", "chore: release demo 0.1.1\n\nskip-checks:  True"),
        (
            "mixed",
            "chore: release demo 0.1.1\n\nbody text\nSigned-off-by: a\nskip-checks: true",
        ),
        ("folded", "chore: release demo 0.1.1\n\nskip-checks:\n true"),
    ] {
        let root = temp_git_repo(&format!("trailer-{label}"));
        cargo_package(&root, "demo", "0.1.0");
        commit(&root, "init");
        git(&root, &["tag", "v0.1.0"]);
        cargo_package(&root, "demo", "0.1.1");
        git(&root, &["add", "-A"]);
        git(
            &root,
            &["commit", "--no-verify", "--cleanup=verbatim", "-m", message],
        );
        add_bare_origin(&root);
        let server = MockServer::start();
        let lookup = mock_lookup_empty(&server, "v0.1.1");
        let create = mock_create(&server, "v0.1.1", 201);
        let out = release_cmd(&root, &server);
        let stderr = stderr_of(&out);
        assert!(!out.status.success(), "{label}: {stderr}");
        assert!(stderr.contains("skip-ci"), "{label}: {stderr}");
        lookup.assert_calls(1);
        create.assert_calls(0);
    }
}

/// The trailer travels a real commit end to end: git's own parser extracts
/// it, so the documented `skip-checks: true` form refuses exactly as the
/// bracketed annotations do.
#[test]
fn skip_checks_trailer_on_a_real_commit_creates_no_tag() {
    let root = temp_git_repo("skip-trailer");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    git(&root, &["add", "-A"]);
    git(
        &root,
        &[
            "commit",
            "--no-verify",
            "-m",
            "chore: release demo 0.1.1",
            "-m",
            "skip-checks: true",
        ],
    );
    add_bare_origin(&root);
    let server = MockServer::start();
    let lookup = mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    let stderr = stderr_of(&out);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("skip-ci"), "{stderr}");
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
    // One read-only lookup precedes the refusal: the gate keys on the push
    // set preflight settles, so preflight's release question is asked first.
    lookup.assert_calls(1);
    create.assert_calls(0);
}

#[test]
fn a_foreign_changelog_title_does_not_stop_a_release() {
    let root = pending_demo("body-foreign-title");
    fs::write(
        root.join("CHANGELOG.md"),
        "# @scope/demo\n\n## 0.1.1 (2026-09-08)\n\n### Fixed\n\n- a fix\n\n## 0.1.0 (2026-09-01)\n\n- first\n",
    )
    .expect("changelog");
    fold_into_version(&root);
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    git(&root, &["tag", "-d", "v0.1.1"]);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/releases")
            .body_includes("\"body\":\"### Fixed\\n\\n- a fix\\n\"");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "release reads the section under any title; only version refuses: {}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    assert!(
        !stderr_of(&out).contains("does not start with"),
        "{}",
        stderr_of(&out)
    );
}

#[test]
fn release_body_is_the_changelog_section_for_the_version() {
    let root = pending_demo("body-from-changelog");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1 (2026-09-08)\n\n### Fixed\n\n- a fix\n\n## 0.1.0 (2026-09-01)\n\n- first\n\nGenerated by oakum 0.1.4.\n",
    )
    .expect("changelog");
    fold_into_version(&root);
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    git(&root, &["tag", "-d", "v0.1.1"]);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/releases")
            .body_includes("\"body\":\"### Fixed\\n\\n- a fix\\n\"");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    assert!(
        !stdout_of(&out).contains("release body:"),
        "{}",
        stdout_of(&out)
    );
}

/// A crate and an npm package at the root, both released at 0.1.0 and
/// versioned to 0.1.1, with `log` as the `CHANGELOG.md` they share.
fn shared_changelog_release(label: &str, log: &str) -> Fixture {
    let root = temp_git_repo(label);
    let write = |version: &str| {
        cargo_package(&root, "demo", version);
        fs::write(
            root.join("package.json"),
            format!(r#"{{"name":"demo-js","version":"{version}"}}"#),
        )
        .expect("package.json");
    };
    write("0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "demo/v0.1.0"]);
    git(&root, &["tag", "demo-js/v0.1.0"]);
    write("0.1.1");
    fs::write(root.join("CHANGELOG.md"), log).expect("changelog");
    commit(&root, "version");
    add_bare_origin(&root);
    root
}

/// In a shared changelog each release takes its own named entry; a bare
/// heading speaks for neither package, so no tag is cut until it is named.
#[test]
fn a_shared_changelog_gives_each_release_its_own_entry() {
    let root = shared_changelog_release(
        "shared-changelog-named-body",
        "# Changelog\n\n## demo-js@0.1.1\n\n- js note\n\n## demo@0.1.1\n\n- crate note\n",
    );
    let server = MockServer::start();
    mock_lookup_empty(&server, "demo%2Fv0.1.1");
    mock_lookup_empty(&server, "demo-js%2Fv0.1.1");
    let crate_body = mock_create_with_body(&server, "- crate note\\n");
    let js_body = mock_create_with_body(&server, "- js note\\n");
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    crate_body.assert();
    js_body.assert();

    let root = shared_changelog_release(
        "shared-changelog-bare-body",
        "# Changelog\n\n## 0.1.1\n\n- js note\n\n## 0.1.1\n\n- crate note\n",
    );
    let server = MockServer::start();
    let create = server.mock(|when, then| {
        when.method(POST).path("/repos/oakoss/oakum/releases");
        then.status(201);
    });
    let out = release_cmd(&root, &server);
    assert_eq!(out.status.code(), Some(1), "{}", stderr_of(&out));
    assert!(
        stderr_of(&out).contains(
            "CHANGELOG.md is shared by more than one package, so `## 0.1.1` names none of them"
        ),
        "{}",
        stderr_of(&out)
    );
    create.assert_calls(0);
    assert!(local_tags(&root).contains("demo/v0.1.0"));
    assert!(
        !local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

const NAMED_LOG: &str =
    "# Changelog\n\n## demo-js@0.1.1\n\n- js note\n\n## demo@0.1.1\n\n- crate note\n";

/// Headings named after the version commit leave its bare ones, which may be a
/// sibling's, so which commit to tag cannot be told: here the bare `## 0.1.1`
/// was written for `demo-js`, and `demo` was set by hand a commit later.
#[test]
fn headings_named_after_the_version_commit_leave_the_tag_to_a_human() {
    let both_bare = shared_changelog_release(
        "shared-changelog-renamed-later",
        "# Changelog\n\n## 0.1.1\n\n- js note\n\n## 0.1.1\n\n- crate note\n",
    );
    let sibling_bare = shared_changelog_release(
        "shared-changelog-sibling-bare",
        "# Changelog\n\n## 0.1.1\n\n- js note\n",
    );
    cargo_package(&sibling_bare, "demo", "0.1.0");
    commit(&sibling_bare, "chore: demo-js alone");
    cargo_package(&sibling_bare, "demo", "0.1.1");
    commit(&sibling_bare, "chore: demo by hand");
    for root in [both_bare, sibling_bare] {
        fs::write(root.join("CHANGELOG.md"), NAMED_LOG).expect("changelog");
        commit(&root, "docs: name the changelog headings");
        let server = MockServer::start();
        mock_lookup_empty(&server, "demo%2Fv0.1.1");
        mock_lookup_empty(&server, "demo-js%2Fv0.1.1");
        let create = server.mock(|when, then| {
            when.method(POST).path("/repos/oakoss/oakum/releases");
            then.status(201);
        });
        let out = release_cmd(&root, &server);
        assert_eq!(out.status.code(), Some(2), "{}", stderr_of(&out));
        assert!(
            stderr_of(&out).contains("tag the release by hand, then run release"),
            "{}",
            stderr_of(&out)
        );
        create.assert_calls(0);
        assert!(
            !local_tags(&root).contains("demo/v0.1.1"),
            "{}",
            local_tags(&root)
        );
    }
}

/// A version an older oakum wrote under a bare heading is neither written nor
/// absent once the changelog is shared, so commits-only planning, which reads
/// from that version's tag or from its section, refuses.
#[test]
fn planning_past_a_bare_heading_in_a_shared_changelog_refuses() {
    let root = shared_changelog_release(
        "shared-changelog-bare-plan",
        "# Changelog\n\n## 0.1.1 (2026-10-01)\n\n- js note\n\n## 0.1.1 (2026-10-01)\n\n- crate note\n",
    );
    fs::write(
        root.join(".changeset/_config.toml"),
        "change-files = false\nconventional-commits = true\n",
    )
    .expect("config");
    let out = oakum_release(&root).arg("status").output().expect("status");
    assert_eq!(out.status.code(), Some(1), "{}", stderr_of(&out));
    assert!(
        stderr_of(&out).contains("so `## 0.1.1` names none of them"),
        "{}",
        stderr_of(&out)
    );
}

/// An HTML block the changelog never closes could run the release body into
/// every older entry, so no tag is cut until it is closed.
#[test]
fn a_changelog_left_open_cuts_no_tag() {
    for (opener, block) in [
        ("<!-- draft", "an HTML comment"),
        ("<pre>", "a `<pre>` block"),
    ] {
        let root = pending_demo("open-html-release");
        fs::write(
            root.join("CHANGELOG.md"),
            format!("# Changelog\n\n## 0.1.1\n\n- fix\n{opener}\n\n## 0.1.0\n\n- first\n"),
        )
        .expect("changelog");
        fold_into_version(&root);
        add_bare_origin(&root);
        let server = MockServer::start();
        let create = server.mock(|when, then| {
            when.method(POST).path("/repos/oakoss/oakum/releases");
            then.status(201);
        });
        let out = release_cmd(&root, &server);
        assert_eq!(out.status.code(), Some(1), "{}", stderr_of(&out));
        assert!(
            stderr_of(&out).contains(&format!("CHANGELOG.md leaves {block} open from line 6")),
            "{}",
            stderr_of(&out)
        );
        create.assert_calls(0);
        assert!(
            !local_tags(&root).contains("v0.1.1"),
            "{}",
            local_tags(&root)
        );
    }
}

/// Runs `release` against a mock GitHub that creates `tag`, and returns the
/// commit the tag was cut at.
fn released_at(root: &Fixture, tag: &str) -> String {
    add_bare_origin(root);
    let server = MockServer::start();
    mock_lookup_empty(&server, tag);
    let create = mock_create(&server, tag, 201);
    let out = release_cmd(root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    git_stdout(root, &["rev-parse", &format!("{tag}^{{commit}}")])
}

/// okm-mqd4: a commit that lands before a delayed `release` stays after the
/// tag, so the next plan reads it rather than releasing it unplanned.
#[test]
fn the_tag_goes_on_the_commit_that_set_the_version() {
    let root = pending_demo("tag-version-commit");
    let version = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    commit(&root, "fix: after the version commit");

    assert_eq!(released_at(&root, "v0.1.1"), version);
}

/// A manifest edit that keeps the version is not where the version was set.
#[test]
fn the_walk_passes_a_manifest_edit_that_keeps_the_version() {
    let root = pending_demo("tag-walks-back");
    let version = head_sha(&root);
    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("manifest");
    fs::write(
        root.join("Cargo.toml"),
        manifest.replace(
            "edition = \"2021\"",
            "edition = \"2021\"\ndescription = \"demo\"",
        ),
    )
    .expect("edit");
    commit(&root, "chore: describe demo");
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    commit(&root, "fix: after the version commit");

    assert_eq!(released_at(&root, "v0.1.1"), version);
}

/// A version a merge brought in was set, on `main`'s line, by the merge.
#[test]
fn a_version_merged_in_is_tagged_at_the_merge() {
    let root = temp_git_repo("tag-merge-only");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    git(&root, &["checkout", "-q", "-b", "rel"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "version");
    git(&root, &["checkout", "-q", "main"]);
    fs::write(root.join("README.md"), "docs\n").expect("readme");
    commit(&root, "docs: readme");
    git(&root, &["merge", "-q", "--no-ff", "rel", "-m", "merge rel"]);
    let merge = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    commit(&root, "fix: after the merge");

    assert_eq!(released_at(&root, "v0.1.1"), merge);
}

#[test]
fn an_npm_package_is_tagged_where_its_version_was_set() {
    let root = temp_git_repo("tag-npm");
    let manifest = |version: &str| format!("{{\"name\": \"demo\", \"version\": \"{version}\"}}\n");
    fs::write(root.join("package.json"), manifest("0.1.0")).expect("manifest");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    fs::write(root.join("package.json"), manifest("0.1.1")).expect("bump");
    commit(&root, "version");
    let version = head_sha(&root);
    fs::write(root.join("index.js"), "// later\n").expect("edit");
    commit(&root, "fix: after the version commit");

    assert_eq!(released_at(&root, "v0.1.1"), version);
}

/// An inherited version is set where `[workspace.package]` changed it, which
/// the member's own manifest never shows.
#[test]
fn an_inherited_version_is_tagged_where_the_workspace_set_it() {
    let root = temp_git_repo("tag-inherited");
    let workspace = |version: &str| {
        format!(
            "[workspace]\nmembers = [\"crates/demo\"]\nresolver = \"2\"\n\n[workspace.package]\nversion = \"{version}\"\n"
        )
    };
    fs::write(root.join("Cargo.toml"), workspace("0.1.0")).expect("root");
    fs::create_dir_all(root.join("crates/demo/src")).expect("member");
    fs::write(
        root.join("crates/demo/Cargo.toml"),
        "[package]\nname = \"demo\"\nversion.workspace = true\nedition = \"2021\"\n",
    )
    .expect("member manifest");
    fs::write(root.join("crates/demo/src/lib.rs"), "").expect("lib");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    fs::write(root.join("Cargo.toml"), workspace("0.1.1")).expect("bump");
    commit(&root, "version");
    let version = head_sha(&root);
    fs::write(root.join("crates/demo/src/lib.rs"), "// later\n").expect("edit");
    commit(&root, "fix: after the version commit");

    assert_eq!(released_at(&root, "v0.1.1"), version);
}

/// The commit an adoption should tag changed no manifest, so the walk cannot
/// find it: `release` refuses, and the hand-made tag it asks for resumes.
fn refused_until_tagged_by_hand(root: &Fixture) {
    let adopted = head_sha(root);
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    commit(root, "fix: after adoption");

    let (code, _, stderr) = run_release_exit(root);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("has no changelog section for it"),
        "{stderr}"
    );
    assert!(stderr.contains("tag the release by hand"), "{stderr}");
    assert_eq!(local_tags(root).trim(), "");

    git(root, &["tag", "v0.2.0", &adopted]);
    assert_eq!(released_at(root, "v0.2.0"), adopted);
}

/// Adopting oakum: the crate has said 0.2.0 since it was created, and the
/// changelog arrives later, so no commit set the version.
#[test]
fn a_version_held_since_creation_is_refused_until_tagged_by_hand() {
    let root = temp_git_repo("tag-first-release");
    cargo_package(&root, "demo", "0.2.0");
    commit(&root, "feat: create demo");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.2.0\n\n- first\n",
    )
    .expect("log");
    commit(&root, "chore: adopt oakum");

    refused_until_tagged_by_hand(&root);
}

/// A version bumped by hand or another tool before adoption was set on a
/// commit without its changelog section.
#[test]
fn a_version_bumped_before_adoption_is_refused_until_tagged_by_hand() {
    let root = temp_git_repo("tag-first-bumped");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "feat: create demo");
    cargo_package(&root, "demo", "0.2.0");
    commit(&root, "chore: bump by a previous tool");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.2.0\n\n- first\n",
    )
    .expect("log");
    commit(&root, "chore: adopt oakum");

    refused_until_tagged_by_hand(&root);
}

/// The same holds after an earlier release: a section written after the bump
/// leaves no manifest commit to tag.
#[test]
fn a_changelog_section_written_after_the_bump_refuses_the_tag() {
    let root = temp_git_repo("tag-section-after-bump");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "chore: bump by hand");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1\n\n- fix\n",
    )
    .expect("log");
    commit(&root, "docs: changelog");
    add_bare_origin(&root);

    let (code, _, stderr) = run_release_exit(&root);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("has no changelog section for it"),
        "{stderr}"
    );
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

/// A first release `version` wrote carries its changelog section, so its tag
/// stays on the version commit like any other.
#[test]
fn a_first_release_written_by_version_is_tagged_at_the_version_commit() {
    let root = temp_git_repo("tag-first-by-version");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "feat: create demo");
    cargo_package(&root, "demo", "0.2.0");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.2.0\n\n- first\n",
    )
    .expect("log");
    commit(&root, "chore(release): version packages");
    let version = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    commit(&root, "fix: after the version commit");

    assert_eq!(released_at(&root, "v0.2.0"), version);
}

/// A tag HEAD cannot reach leaves the package untagged, not first released
/// at `HEAD`.
#[test]
fn a_package_whose_tag_is_unreachable_is_tagged_at_the_version_commit() {
    let root = temp_git_repo("tag-unreachable");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["checkout", "-q", "-b", "side"]);
    fs::write(root.join("src/lib.rs"), "// side\n").expect("side");
    commit(&root, "side");
    git(&root, &["tag", "v0.1.0"]);
    git(&root, &["checkout", "-q", "main"]);
    cargo_package(&root, "demo", "0.1.1");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1\n\n- fix\n",
    )
    .expect("log");
    commit(&root, "version");
    let version = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    commit(&root, "fix: after the version commit");

    assert_eq!(released_at(&root, "v0.1.1"), version);
}

/// A root package can inherit its own workspace's version.
#[test]
fn a_root_package_inheriting_its_version_is_tagged_where_it_was_set() {
    let root = temp_git_repo("tag-root-inherited");
    let manifest = |version: &str| {
        format!(
            "[package]\nname = \"demo\"\nversion.workspace = true\nedition = \"2021\"\n\n[workspace]\n\n[workspace.package]\nversion = \"{version}\"\n"
        )
    };
    fs::write(root.join("Cargo.toml"), manifest("0.1.0")).expect("manifest");
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(root.join("src/lib.rs"), "").expect("lib");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    fs::write(root.join("Cargo.toml"), manifest("0.1.1")).expect("bump");
    commit(&root, "version");
    let version = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    commit(&root, "fix: after the version commit");

    assert_eq!(released_at(&root, "v0.1.1"), version);
}

/// A manifest that does not parse might be where the version was set, so the
/// walk refuses rather than tag a later commit.
#[test]
fn an_unreadable_manifest_in_the_run_refuses_the_tag() {
    let root = pending_demo("tag-unreadable");
    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("manifest");
    fs::write(
        root.join("Cargo.toml"),
        format!("{manifest}this is [[ not toml\n"),
    )
    .expect("break");
    commit(&root, "broken manifest");
    fs::write(root.join("Cargo.toml"), &manifest).expect("repair");
    commit(&root, "repair manifest");
    add_bare_origin(&root);

    let (code, _, stderr) = run_release_exit(&root);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("names no version oakum can read"),
        "{stderr}"
    );
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

fn npm_demo(label: &str) -> Fixture {
    let root = temp_git_repo(label);
    fs::write(root.join("package.json"), npm_manifest(Some("0.1.0"))).expect("manifest");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    root
}

fn npm_manifest(version: Option<&str>) -> String {
    version.map_or_else(
        || String::from("{\"name\": \"demo\"}\n"),
        |version| format!("{{\"name\": \"demo\", \"version\": \"{version}\"}}\n"),
    )
}

/// A `package.json` created at its version has no earlier writer, so the
/// commit that created it set the version.
#[test]
fn an_npm_package_created_at_its_version_is_tagged_where_it_appeared() {
    let root = temp_git_repo("tag-npm-created");
    fs::write(root.join("package.json"), npm_manifest(Some("0.2.0"))).expect("manifest");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.2.0\n\n- first\n",
    )
    .expect("log");
    commit(&root, "feat: create demo");
    let created = head_sha(&root);
    fs::write(root.join("index.js"), "// later\n").expect("edit");
    commit(&root, "fix: after creation");

    assert_eq!(released_at(&root, "v0.2.0"), created);
}

#[test]
fn an_unreadable_package_json_in_the_run_refuses_the_tag() {
    let root = npm_demo("tag-npm-unreadable");
    fs::write(root.join("package.json"), npm_manifest(Some("0.1.1"))).expect("bump");
    commit(&root, "version");
    fs::write(root.join("package.json"), "{ not json\n").expect("break");
    commit(&root, "broken manifest");
    fs::write(root.join("package.json"), npm_manifest(Some("0.1.1"))).expect("repair");
    commit(&root, "repair manifest");
    add_bare_origin(&root);

    let (code, _, stderr) = run_release_exit(&root);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("names no version oakum can read"),
        "{stderr}"
    );
}

/// A version that went away and came back was set where it came back, not at
/// `HEAD`.
#[test]
fn a_version_restored_after_going_away_is_tagged_where_it_returned() {
    let root = npm_demo("tag-npm-restored");
    fs::write(root.join("package.json"), npm_manifest(None)).expect("drop");
    commit(&root, "chore: drop the version");
    fs::write(root.join("package.json"), npm_manifest(Some("0.1.1"))).expect("bump");
    commit(&root, "version");
    let version = head_sha(&root);
    fs::write(root.join("index.js"), "// later\n").expect("edit");
    commit(&root, "fix: after the version commit");

    assert_eq!(released_at(&root, "v0.1.1"), version);
}

/// An inheriting member whose workspace names no version is not a manifest
/// cargo accepts, so the walk cannot read past it.
#[test]
fn an_inherited_version_the_workspace_drops_refuses_the_tag() {
    let root = temp_git_repo("tag-inherited-dropped");
    let workspace = |version: Option<&str>| {
        let package = version.map_or_else(String::new, |version| {
            format!("\n[workspace.package]\nversion = \"{version}\"\n")
        });
        format!("[workspace]\nmembers = [\"crates/demo\"]\nresolver = \"2\"\n{package}")
    };
    fs::write(root.join("Cargo.toml"), workspace(Some("0.1.0"))).expect("root");
    fs::create_dir_all(root.join("crates/demo/src")).expect("member");
    fs::write(
        root.join("crates/demo/Cargo.toml"),
        "[package]\nname = \"demo\"\nversion.workspace = true\nedition = \"2021\"\n",
    )
    .expect("member manifest");
    fs::write(root.join("crates/demo/src/lib.rs"), "").expect("lib");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    fs::write(root.join("Cargo.toml"), workspace(Some("0.1.1"))).expect("bump");
    commit(&root, "version");
    fs::write(root.join("Cargo.toml"), workspace(None)).expect("drop");
    commit(&root, "drop the workspace version");
    fs::write(root.join("Cargo.toml"), workspace(Some("0.1.1"))).expect("restore");
    commit(&root, "restore the workspace version");
    add_bare_origin(&root);

    let (code, _, stderr) = run_release_exit(&root);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("crates/demo/Cargo.toml or Cargo.toml"),
        "{stderr}"
    );
}

/// `log.showSignature` prints verification lines before each hash; the walk
/// must read only the hashes.
#[cfg(unix)]
#[test]
fn signed_history_with_show_signature_still_finds_the_version_commit() {
    let root = temp_git_repo("tag-signed");
    let key = sibling(&root, "signing-key");
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .status()
        .expect("ssh-keygen");
    assert!(status.success());
    let signed = |message: &str| {
        git(&root, &["add", "-A"]);
        git(
            &root,
            &[
                "-c",
                "gpg.format=ssh",
                "-c",
                "gpg.ssh.program=ssh-keygen",
                "-c",
                &format!("user.signingkey={}", key.display()),
                "commit",
                "-q",
                "-S",
                "-m",
                message,
            ],
        );
    };
    cargo_package(&root, "demo", "0.1.0");
    signed("init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    signed("version");
    let version = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    signed("fix: after the version commit");
    git(&root, &["config", "log.showSignature", "true"]);
    let log = git_stdout(&root, &["log", "--format=%H"]);
    assert!(
        log.lines()
            .any(|line| !(line.len() == 40 && line.bytes().all(|b| b.is_ascii_hexdigit()))),
        "the log carries no signature lines to strip:\n{log}"
    );

    assert_eq!(released_at(&root, "v0.1.1"), version);
}

/// The walk reads committed history, so a version only the working tree holds
/// is refused as uncommitted, not as one no commit set.
#[test]
fn an_uncommitted_version_is_refused_as_a_dirty_tree() {
    let root = temp_git_repo("tag-uncommitted");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    add_bare_origin(&root);

    let (code, _, stderr) = run_release_exit(&root);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("working tree is dirty"), "{stderr}");
}

/// A walk that finds no commit setting the version is a look that failed, not
/// a reason to tag `HEAD`.
#[cfg(unix)]
#[test]
fn a_walk_that_finds_no_version_commit_is_unverified() {
    let (code, stderr) = release_under_git_shim(
        "tag-walk-empty",
        "case \"$*\" in *--first-parent*--format=%H*) exit 0;; esac",
    );
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stderr.contains("unverified: no commit along"), "{stderr}");
}

/// The tag goes on the version commit, so the gate reads that commit: a clean
/// commit after a skip-ci version commit does not clear it, and a skip-ci
/// commit after a clean one does not trip it.
#[test]
fn the_skip_ci_gate_reads_the_version_commit_not_head() {
    let root = temp_git_repo("skip-version-commit");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "version [skip ci]");
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    commit(&root, "fix: clean");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let out = release_cmd(&root, &server);
    let stderr = stderr_of(&out);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("a later commit does not move it"),
        "{stderr}"
    );

    let root = pending_demo("skip-after-version-commit");
    let version = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    commit(&root, "docs: later [skip ci]");
    assert_eq!(released_at(&root, "v0.1.1"), version);
}

/// okm-mqd4's acceptance: with commits-only intent, a fix that lands between
/// the version commit and `release` is planned after the tag.
#[test]
fn a_fix_landing_before_release_is_planned_after_the_tag() {
    let root = temp_git_repo("tag-commits-only");
    fs::write(
        root.join(".changeset/_config.toml"),
        "change-files = false\nconventional-commits = true\n",
    )
    .expect("config");
    cargo_package(&root, "alpha", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    fs::write(root.join("src/lib.rs"), "// first\n").expect("edit");
    commit(&root, "fix(alpha): first fix");
    let out = oakum_release(&root)
        .arg("version")
        .output()
        .expect("version");
    assert!(out.status.success(), "{}", stderr_of(&out));
    commit(&root, "chore(release): version packages");
    let version = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// second\n").expect("edit");
    commit(&root, "fix(alpha): second fix");

    assert_eq!(released_at(&root, "v0.1.1"), version);
    let out = oakum_release(&root)
        .args(["status", "--json"])
        .output()
        .expect("status");
    let state = crate::support::output_schema::release_state(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(state["packages"][0]["from"], "0.1.1", "{state}");
    assert_eq!(state["packages"][0]["to"], "0.1.2", "{state}");
}

#[test]
fn release_body_falls_back_to_the_title_and_says_so() {
    let root = pending_demo("body-no-changelog");
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    git(&root, &["tag", "-d", "v0.1.1"]);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/releases")
            .body_includes("\"body\":\"demo 0.1.1\\n\"");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    });
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("release body: no CHANGELOG.md at ")
            && stderr.contains("; using the title"),
        "{stderr}"
    );
    assert!(
        !stdout_of(&out).contains("release body:"),
        "{}",
        stdout_of(&out)
    );
}

fn mock_create_with_body<'a>(server: &'a MockServer, body_fragment: &str) -> httpmock::Mock<'a> {
    let needle = format!("\"body\":\"{body_fragment}\"");
    server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/releases")
            .body_includes(needle);
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1"
        }));
    })
}

#[test]
fn resumed_release_body_comes_from_the_tagged_commit() {
    let root = pending_demo("body-resumed");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1 (2026-09-08)\n\n- from the tag\n",
    )
    .expect("changelog");
    commit(&root, "changelog");
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1 (2026-09-08)\n\n- rewritten after the tag\n",
    )
    .expect("changelog");
    commit(&root, "later edit");
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create_with_body(&server, "- from the tag\\n");
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
}

#[test]
fn empty_section_falls_back_to_the_title_and_says_so() {
    let root = pending_demo("body-empty-section");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1 (2026-09-08)\n\n## 0.1.0 (2026-09-01)\n\n- first\n",
    )
    .expect("changelog");
    fold_into_version(&root);
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    git(&root, &["tag", "-d", "v0.1.1"]);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create_with_body(&server, "demo 0.1.1\\n");
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    assert!(
        stderr_of(&out)
            .contains("release body: CHANGELOG.md has an empty 0.1.1 section; using the title"),
        "{}",
        stderr_of(&out)
    );
}

#[test]
fn prerelease_body_matches_its_own_section() {
    let root = temp_git_repo("body-prerelease");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1-rc.1");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1-rc.1 (2026-09-08)\n\n- rc note\n\n## 0.1.0 (2026-09-01)\n\n- first\n",
    )
    .expect("changelog");
    commit(&root, "version");
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1-rc.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1-rc.1"]);
    git(&root, &["tag", "-d", "v0.1.1-rc.1"]);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1-rc.1");
    let create = server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/releases")
            .body_includes("\"body\":\"- rc note\\n\"");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1-rc.1"
        }));
    });
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
}

#[test]
fn member_changelog_is_read_from_the_member_directory() {
    let root = temp_git_repo("body-member");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    commit(&root, "init");
    git(&root, &["tag", "alpha/v0.1.0"]);
    git(&root, &["tag", "beta/v0.1.0"]);
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.1")]);
    fs::write(
        root.join("beta/CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1 (2026-09-08)\n\n- member fix\n",
    )
    .expect("changelog");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1 (2026-09-08)\n\n- WRONG root file\n",
    )
    .expect("root changelog");
    commit(&root, "version");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%2Fv0.1.0");
    mock_lookup_empty(&server, "beta%2Fv0.1.1");
    let _create_alpha = mock_create(&server, "alpha/v0.1.0", 201);
    let create = server.mock(|when, then| {
        when.method(POST)
            .path("/repos/oakoss/oakum/releases")
            .body_includes("\"body\":\"- member fix\\n\"");
        then.status(201).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/beta/v0.1.1"
        }));
    });
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
}

#[test]
fn a_changelog_blob_that_is_not_utf8_refuses_before_tagging() {
    let root = pending_demo("body-not-utf8");
    fs::write(
        root.join("CHANGELOG.md"),
        b"# Changelog\n\n## 0.1.1\n\n\xe9\xff\xfe\n",
    )
    .expect("changelog");
    fold_into_version(&root);
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("could not read CHANGELOG.md at ")
            && stderr.contains("to place the tag")
            && stderr.contains("not valid UTF-8")
            && stderr.contains("no tag was created")
            && !stderr.contains("unverified"),
        "{stderr}"
    );
    create.assert_calls(0);
    assert!(
        !local_tags(&root).contains("v0.1.1"),
        "{}",
        local_tags(&root)
    );
}

/// A resumed tag skips the walk, so the release body is its only changelog
/// read.
#[test]
fn a_resumed_tag_whose_changelog_is_not_utf8_refuses_the_release() {
    let root = pending_demo("body-not-utf8-resumed");
    fs::write(
        root.join("CHANGELOG.md"),
        b"# Changelog\n\n## 0.1.1\n\n\xe9\xff\xfe\n",
    )
    .expect("changelog");
    fold_into_version(&root);
    git(&root, &["tag", "v0.1.1"]);
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    let stderr = stderr_of(&out);
    assert!(!out.status.success(), "{}", stdout_of(&out));
    assert!(
        stderr.contains("could not read CHANGELOG.md at ")
            && stderr.contains("for the release body")
            && stderr.contains("not valid UTF-8")
            && stderr.contains("no release was created")
            && !stderr.contains("unverified"),
        "{stderr}"
    );
    create.assert_calls(0);
}

/// A symlinked changelog is followed within the commit, so a section written
/// after a hand bump is seen through the link.
#[cfg(unix)]
#[test]
fn a_symlinked_changelog_section_written_after_the_bump_refuses_the_tag() {
    let root = temp_git_repo("tag-symlinked-section");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join("docs")).expect("docs");
    fs::write(root.join("docs/CHANGES.md"), "# Changelog\n").expect("log");
    std::os::unix::fs::symlink("docs/CHANGES.md", root.join("CHANGELOG.md")).expect("link");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "chore: bump by hand");
    fs::write(
        root.join("docs/CHANGES.md"),
        "# Changelog\n\n## 0.1.1\n\n- fix\n",
    )
    .expect("section");
    commit(&root, "docs: changelog");
    add_bare_origin(&root);

    let (code, _, stderr) = run_release_exit(&root);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("has no changelog section for it"),
        "{stderr}"
    );
}

/// The same link, with the section written in the version commit, tags it.
#[cfg(unix)]
#[test]
fn a_symlinked_changelog_written_with_the_version_is_tagged_there() {
    let root = temp_git_repo("tag-symlinked-version");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join("docs")).expect("docs");
    fs::write(root.join("docs/CHANGES.md"), "# Changelog\n").expect("log");
    std::os::unix::fs::symlink("docs/CHANGES.md", root.join("CHANGELOG.md")).expect("link");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    fs::write(
        root.join("docs/CHANGES.md"),
        "# Changelog\n\n## 0.1.1\n\n- fix\n",
    )
    .expect("section");
    commit(&root, "version");
    let version = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    commit(&root, "fix: after the version commit");

    assert_eq!(released_at(&root, "v0.1.1"), version);
}

/// A link leading outside the repository cannot be read at the commit.
#[cfg(unix)]
#[test]
fn a_changelog_linked_outside_the_repository_is_unverified() {
    let root = temp_git_repo("tag-symlinked-outside");
    cargo_package(&root, "demo", "0.1.0");
    std::os::unix::fs::symlink("../outside.md", root.join("CHANGELOG.md")).expect("link");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1");
    commit(&root, "version");
    fs::write(
        sibling(&root, "outside.md"),
        "# Changelog\n\n## 0.1.1\n\n- fix\n",
    )
    .expect("outside");
    add_bare_origin(&root);

    let (code, _, stderr) = run_release_exit(&root);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("unverified: CHANGELOG.md at ")
            && stderr.contains("is a symlink git will not follow"),
        "{stderr}"
    );
    assert_eq!(local_tags(&root).trim(), "v0.1.0");
}

/// The file `HEAD`'s changelog resolves to was itself a link at the version
/// commit: each commit's changelog is followed through that commit's own
/// links, so a later relayout neither hides nor invents its section.
#[cfg(unix)]
#[test]
fn each_commit_reads_its_changelog_through_its_own_links() {
    use std::os::unix::fs::symlink;
    // (label, set up at init, write at the version commit, relayout after,
    // whether the version commit held the section)
    type Step = fn(&Fixture);
    let cases: [(&str, Step, Step, Step, bool); 3] = [
        (
            "tag-relinked",
            |root| {
                fs::write(root.join("old.md"), "# Changelog\n").expect("old");
                symlink("old.md", root.join("CHANGES.md")).expect("inner link");
                symlink("CHANGES.md", root.join("CHANGELOG.md")).expect("link");
            },
            |root| {
                fs::write(root.join("old.md"), "# Changelog\n\n## 0.1.1\n\n- fix\n")
                    .expect("section");
            },
            |root| {
                fs::remove_file(root.join("CHANGES.md")).expect("unlink");
                fs::write(
                    root.join("CHANGES.md"),
                    "# Changelog\n\n## 0.1.1\n\n- fix\n",
                )
                .expect("file");
            },
            true,
        ),
        (
            "tag-moved-behind-link",
            |root| fs::write(root.join("CHANGELOG.md"), "# Changelog\n").expect("log"),
            |root| {
                fs::write(
                    root.join("CHANGELOG.md"),
                    "# Changelog\n\n## 0.1.1\n\n- fix\n",
                )
                .expect("section");
            },
            |root| {
                fs::create_dir_all(root.join("docs")).expect("docs");
                fs::rename(root.join("CHANGELOG.md"), root.join("docs/CHANGELOG.md"))
                    .expect("move");
                symlink("docs/CHANGELOG.md", root.join("CHANGELOG.md")).expect("link");
            },
            true,
        ),
        (
            "tag-retargeted",
            |root| {
                fs::write(root.join("old.md"), "# Changelog\n").expect("old");
                fs::write(root.join("new.md"), "# Changelog\n\n## 0.1.1\n\n- fix\n").expect("new");
                symlink("old.md", root.join("CHANGELOG.md")).expect("link");
            },
            |_| {},
            |root| {
                fs::remove_file(root.join("CHANGELOG.md")).expect("unlink");
                symlink("new.md", root.join("CHANGELOG.md")).expect("retarget");
            },
            false,
        ),
    ];
    for (label, init, with_version, relayout, held) in cases {
        let root = temp_git_repo(label);
        cargo_package(&root, "demo", "0.1.0");
        init(&root);
        commit(&root, "init");
        git(&root, &["tag", "v0.1.0"]);
        cargo_package(&root, "demo", "0.1.1");
        with_version(&root);
        commit(&root, "version");
        let version = head_sha(&root);
        relayout(&root);
        commit(&root, "docs: relayout the changelog");
        if held {
            assert_eq!(released_at(&root, "v0.1.1"), version, "{label}");
        } else {
            let (code, _, stderr) = run_release_exit(&root);
            assert_eq!(code, Some(2), "{label}: {stderr}");
            assert!(
                stderr.contains("has no changelog section for it"),
                "{label}: {stderr}"
            );
        }
    }
}

/// `HEAD`'s changelog is read from git: a working tree that index flags or a
/// sparse checkout leave unlike `HEAD`, with `git status` silent, cannot hide
/// a section written after a hand bump.
#[test]
fn a_working_tree_hiding_heads_section_still_refuses() {
    for (label, hide) in [
        ("tag-skip-worktree", "--skip-worktree"),
        ("tag-assume-unchanged", "--assume-unchanged"),
        ("tag-sparse", "sparse"),
    ] {
        let root = temp_git_repo(label);
        cargo_package(&root, "demo", "0.1.0");
        fs::write(root.join("CHANGELOG.md"), "# Changelog\n").expect("log");
        commit(&root, "init");
        git(&root, &["tag", "v0.1.0"]);
        cargo_package(&root, "demo", "0.1.1");
        commit(&root, "chore: bump by hand");
        fs::write(
            root.join("CHANGELOG.md"),
            "# Changelog\n\n## 0.1.1\n\n- fix\n",
        )
        .expect("section");
        commit(&root, "docs: changelog");
        if hide == "sparse" {
            git(
                &root,
                &[
                    "sparse-checkout",
                    "set",
                    "--no-cone",
                    "/*",
                    "!/CHANGELOG.md",
                ],
            );
            assert!(!root.join("CHANGELOG.md").exists(), "{label}");
        } else {
            git(&root, &["update-index", hide, "CHANGELOG.md"]);
            fs::write(root.join("CHANGELOG.md"), "# Changelog\n").expect("hide");
        }
        assert_eq!(git_stdout(&root, &["status", "--porcelain"]), "", "{label}");
        add_bare_origin(&root);

        let (code, _, stderr) = run_release_exit(&root);
        assert_eq!(code, Some(2), "{label}: {stderr}");
        assert!(
            stderr.contains("has no changelog section for it"),
            "{label}: {stderr}"
        );
    }
}

/// Links along the way, a directory link or a chain, resolve as the working
/// tree resolves them, at `HEAD` and at the version commit alike.
#[cfg(unix)]
#[test]
fn a_changelog_reached_through_links_is_read_at_both_ends() {
    use std::os::unix::fs::symlink;
    for (label, link, written_with_version) in [
        ("tag-dirlink-after", "docs/CHANGES.md", false),
        ("tag-dirlink-with", "docs/CHANGES.md", true),
        ("tag-chain-after", "notes.md", false),
        ("tag-chain-with", "notes.md", true),
    ] {
        let root = temp_git_repo(label);
        cargo_package(&root, "demo", "0.1.0");
        fs::create_dir_all(root.join("real")).expect("real");
        fs::write(root.join("real/CHANGES.md"), "# Changelog\n").expect("log");
        symlink("real", root.join("docs")).expect("dir link");
        symlink("real/CHANGES.md", root.join("notes.md")).expect("chain link");
        symlink(link, root.join("CHANGELOG.md")).expect("link");
        commit(&root, "init");
        git(&root, &["tag", "v0.1.0"]);
        cargo_package(&root, "demo", "0.1.1");
        let section = "# Changelog\n\n## 0.1.1\n\n- fix\n";
        if written_with_version {
            fs::write(root.join("real/CHANGES.md"), section).expect("section");
        }
        commit(&root, "version");
        let version = head_sha(&root);
        if written_with_version {
            fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
            commit(&root, "fix: after the version commit");
            assert_eq!(released_at(&root, "v0.1.1"), version, "{label}");
        } else {
            fs::write(root.join("real/CHANGES.md"), section).expect("section");
            commit(&root, "docs: changelog");
            add_bare_origin(&root);
            let (code, _, stderr) = run_release_exit(&root);
            assert_eq!(code, Some(2), "{label}: {stderr}");
            assert!(
                stderr.contains("has no changelog section for it"),
                "{label}: {stderr}"
            );
        }
    }
}

#[test]
fn a_fenced_shell_comment_does_not_end_the_release_body() {
    let root = pending_demo("body-fenced");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1 (2026-09-08)\n\nInstall it:\n\n```sh\n# grab the binary\ncargo install oakum\n```\n\nThen run it.\n\n## 0.1.0\n\n- first\n",
    )
    .expect("changelog");
    fold_into_version(&root);
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create_with_body(
        &server,
        "Install it:\\n\\n```sh\\n# grab the binary\\ncargo install oakum\\n```\\n\\nThen run it.\\n",
    );
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    assert!(
        !stderr_of(&out).contains("release body:"),
        "{}",
        stderr_of(&out)
    );
}

#[test]
fn a_trailing_hard_break_survives_into_the_release_body() {
    let root = pending_demo("body-hard-break");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1 (2026-09-08)\n\nline one  \nline two\n",
    )
    .expect("changelog");
    fold_into_version(&root);
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create_with_body(&server, "line one  \\nline two\\n");
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
}

#[test]
fn a_resumed_tag_with_its_release_already_created_never_reads_its_changelog() {
    let root = pending_demo("body-already-released");
    fs::write(
        root.join("CHANGELOG.md"),
        b"# Changelog\n\n## 0.1.1\n\n\xe9\xff\xfe\n",
    )
    .expect("changelog");
    commit(&root, "changelog");
    add_bare_origin(&root);
    git(&root, &["tag", "v0.1.1"]);
    git(&root, &["push", "origin", "refs/tags/v0.1.1"]);
    let server = MockServer::start();
    let lookup = server.mock(|when, then| {
        when.method(GET)
            .path("/repos/oakoss/oakum/releases/tags/v0.1.1");
        then.status(200).json_body(json!({
            "html_url": "https://github.com/oakoss/oakum/releases/tag/v0.1.1",
            "tag_name": "v0.1.1"
        }));
    });
    let create = mock_create(&server, "v0.1.1", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        stdout_of(&out).contains("nothing to release"),
        "{}",
        stdout_of(&out)
    );
    lookup.assert_calls(1);
    create.assert_calls(0);
}

/// The body is read through the link in the tagged commit's own tree, as the
/// tag's placement reads it.
#[cfg(unix)]
#[test]
fn a_symlinked_changelog_supplies_the_release_body() {
    // A resumed tag skips placement, so the body's own read follows the link.
    for (label, resumed) in [("body-symlink", false), ("body-symlink-resumed", true)] {
        let root = pending_demo(label);
        fs::write(
            root.join("CHANGELOG.real.md"),
            "# Changelog\n\n## 0.1.1 (2026-09-08)\n\n- behind the link\n",
        )
        .expect("real changelog");
        std::os::unix::fs::symlink("CHANGELOG.real.md", root.join("CHANGELOG.md"))
            .expect("symlink");
        fold_into_version(&root);
        if resumed {
            git(&root, &["tag", "v0.1.1"]);
        }
        add_bare_origin(&root);
        let server = MockServer::start();
        mock_lookup_empty(&server, "v0.1.1");
        let create = mock_create_with_body(&server, "- behind the link\\n");
        let out = release_cmd(&root, &server);
        let stderr = stderr_of(&out);
        assert!(out.status.success(), "{label}: {}{stderr}", stdout_of(&out));
        create.assert();
        assert!(!stderr.contains("release body:"), "{label}: {stderr}");
    }
}

/// A link git will not follow to a file in the tagged commit falls back to
/// the title and says why; a link whose target was never committed, as when
/// it is gitignored, is not reported as no changelog.
#[cfg(unix)]
#[test]
fn an_unfollowable_changelog_link_is_named_in_the_fallback_notice() {
    use std::os::unix::fs::symlink;
    type Link = fn(&Fixture);
    let cases: [(&str, Link, &str); 2] = [
        (
            "body-symlink-loop",
            |root| {
                symlink("CHANGES.md", root.join("CHANGELOG.md")).expect("symlink");
                symlink("CHANGELOG.md", root.join("CHANGES.md")).expect("loop");
            },
            " is a symlink loop; using the title",
        ),
        (
            "body-symlink-dangling",
            |root| symlink("nowhere.md", root.join("CHANGELOG.md")).expect("symlink"),
            " is a symlink to a path not in that commit; using the title",
        ),
    ];
    for (label, link, notice) in cases {
        let root = pending_demo(label);
        link(&root);
        fold_into_version(&root);
        git(&root, &["tag", "v0.1.1"]);
        add_bare_origin(&root);
        let server = MockServer::start();
        mock_lookup_empty(&server, "v0.1.1");
        let create = mock_create_with_body(&server, "demo 0.1.1\\n");
        let out = release_cmd(&root, &server);
        let stderr = stderr_of(&out);
        assert!(out.status.success(), "{label}: {}{stderr}", stdout_of(&out));
        create.assert();
        assert!(
            stderr.contains("release body: CHANGELOG.md at ") && stderr.contains(notice),
            "{label}: {stderr}"
        );
    }
}

/// A link to a gitignored file names no section in any commit, so no later
/// commit added one: the version commit holds the same release inputs as
/// `HEAD` and is tagged.
#[cfg(unix)]
#[test]
fn a_changelog_linked_to_an_ignored_file_tags_the_version_commit() {
    let root = pending_demo("tag-ignored-changelog");
    fs::write(root.join(".gitignore"), "CHANGELOG.real.md\n").expect("ignore");
    fs::write(
        root.join("CHANGELOG.real.md"),
        "# Changelog\n\n## 0.1.1\n\n- local only\n",
    )
    .expect("ignored changelog");
    std::os::unix::fs::symlink("CHANGELOG.real.md", root.join("CHANGELOG.md")).expect("symlink");
    fold_into_version(&root);
    let version = head_sha(&root);
    fs::write(root.join("src/lib.rs"), "// later\n").expect("edit");
    commit(&root, "fix: after the version commit");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create_with_body(&server, "demo 0.1.1\\n");
    let out = release_cmd(&root, &server);
    let stderr = stderr_of(&out);
    assert!(out.status.success(), "{}{stderr}", stdout_of(&out));
    create.assert();
    assert_eq!(commit_at(&root, "v0.1.1"), version);
    assert!(
        stderr.contains(" is a symlink to a path not in that commit; using the title"),
        "{stderr}"
    );
}

/// ADR-0014 ignores build metadata, so a `+build` release's body comes from
/// the bare heading too.
#[test]
fn a_build_release_takes_its_body_from_the_bare_heading() {
    let root = temp_git_repo("body-bare-build");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    cargo_package(&root, "demo", "0.1.1+build.5");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.1\n\n- built\n",
    )
    .expect("changelog");
    commit(&root, "version");
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1+build.5");
    let create = mock_create_with_body(&server, "- built\\n");
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
}

#[test]
fn a_missing_heading_falls_back_to_the_title_and_names_the_next_step() {
    let root = pending_demo("body-no-heading");
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## 0.1.0 (2026-09-01)\n\n- first\n",
    )
    .expect("changelog");
    fold_into_version(&root);
    add_bare_origin(&root);
    let server = MockServer::start();
    mock_lookup_empty(&server, "v0.1.1");
    let create = mock_create_with_body(&server, "demo 0.1.1\\n");
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create.assert();
    assert!(
        stderr_of(&out).contains(
            "release body: CHANGELOG.md has no `## 0.1.1` heading; using the title (run `oakum version` before releasing, or add the section)"
        ),
        "{}",
        stderr_of(&out)
    );
}

/// `migrate` writes `tag-format = "{{ package }}@{{ version }}"` unprompted
/// when it derives that shape from a repository's existing tags. A
/// package-bearing template is already exercised here through `DEFAULT_MULTI`
/// wherever two packages are tag-managed and `tag-format` is unset — measured:
/// rendering the package term empty fails 13 tests. What nothing covers is an
/// explicitly *configured* package-bearing template over a multi-package
/// release: mutating `tag_template_for` to ignore a configured format above one
/// tag-managed package left only this test and one other red (`okm-404.31`).
#[test]
fn a_package_bearing_tag_format_cuts_a_tag_for_each_package() {
    let root = temp_git_repo("package-at-version");
    write_workspace(&root, &[("alpha", "0.1.0"), ("beta", "0.1.0")]);
    write_release_config(&root, "tag-format = \"{{ package }}@{{ version }}\"\n");
    commit(&root, "init");
    git(&root, &["tag", "alpha@0.1.0"]);
    git(&root, &["tag", "beta@0.1.0"]);
    write_workspace(&root, &[("alpha", "0.2.0"), ("beta", "0.3.0")]);
    commit(&root, "version");
    add_bare_origin(&root);

    let server = MockServer::start();
    mock_lookup_empty(&server, "alpha%400.2.0");
    mock_lookup_empty(&server, "beta%400.3.0");
    let create_alpha = mock_create(&server, "alpha@0.2.0", 201);
    let create_beta = mock_create(&server, "beta@0.3.0", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create_alpha.assert();
    create_beta.assert();
    let tags = local_tags(&root);
    assert!(tags.contains("alpha@0.2.0"), "{tags}");
    assert!(tags.contains("beta@0.3.0"), "{tags}");
    assert_annotated(&root, "alpha@0.2.0");
    assert_annotated(&root, "beta@0.3.0");
}

/// The shape the whole okm-404 epic came from: an all-private monorepo tagged
/// `name@version`, releasing several packages at once. Every ingredient was
/// tested separately — the tag axis deciding taggability on a single package,
/// a package-bearing `tag-format` over publishable members — and the
/// combination was not, which is the one `migrate` derives a config for
/// (`okm-404.31`).
#[test]
fn an_all_private_workspace_tags_every_member_on_the_tag_axis() {
    let root = temp_git_repo("private-monorepo-release");
    let members = [("pr-kit", "0.1.0"), ("prose", "0.1.0")];
    private_workspace(&root, &members);
    write_release_config(
        &root,
        "tag-format = \"{{ package }}@{{ version }}\"\n[private-packages]\ntag = true\n",
    );
    commit(&root, "init");
    tag_members_at_version(&root, &members);
    // Both members move, so one run cuts both tags.
    private_workspace(&root, &[("pr-kit", "0.2.0"), ("prose", "0.3.0")]);
    commit(&root, "version");
    add_bare_origin(&root);

    let server = MockServer::start();
    mock_lookup_empty(&server, "pr-kit%400.2.0");
    mock_lookup_empty(&server, "prose%400.3.0");
    let create_kit = mock_create(&server, "pr-kit@0.2.0", 201);
    let create_prose = mock_create(&server, "prose@0.3.0", 201);
    let out = release_cmd(&root, &server);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    create_kit.assert();
    create_prose.assert();
    let tags = local_tags(&root);
    assert!(tags.contains("pr-kit@0.2.0"), "{tags}");
    assert!(tags.contains("prose@0.3.0"), "{tags}");
    assert_annotated(&root, "pr-kit@0.2.0");
    assert_annotated(&root, "prose@0.3.0");
}
