//! `oakum init` (`okm-0f4`).

use crate::support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
#[cfg(unix)]
use std::process::{Command, Output};
#[cfg(unix)]
use support::fixture::git_env;
use support::fixture::{
    cargo_package, commit, git, git_repo, mock_action_pins, mock_release_pin, oakum, oakum_exit,
    Fixture, APP_TOKEN_PIN, CHECKOUT_PIN, DOWNLOAD_PIN, PNPM_SETUP_PIN, UPLOAD_PIN,
};
use support::repo_files::{write_install_pin, BINARY_VERSION, TOOL_VERSION_WARNING};
#[cfg(unix)]
use support::tools::path_prefixed_by;
use support::NPM_INSTALL_STEP;

use httpmock::prelude::*;
use serde_json::json;

fn temp_repo(label: &str) -> Fixture {
    support::fixture::fake_git_dir_repo("init", label)
}

fn init(root: &Path) -> std::process::Output {
    let server = mock_action_pins();
    oakum(root)
        .args(["init"])
        .env("GITHUB_API_URL", server.base_url())
        .output()
        .expect("oakum init")
}

fn init_args(root: &Path, args: &[&str]) -> std::process::Output {
    let server = mock_action_pins();
    oakum(root)
        .args(["init"])
        .args(args)
        .env("GITHUB_API_URL", server.base_url())
        .output()
        .expect("oakum init")
}

/// `init` needs the network only to pin the workflow it prints, so a failed
/// lookup says that, and that nothing was written.
#[test]
fn a_failed_pin_lookup_says_why_init_needs_the_network() {
    let root = temp_repo("pins-offline");
    cargo_package(&root, "demo", "0.1.0");
    let output = oakum(&root)
        .args(["init"])
        .env("GITHUB_API_URL", "http://127.0.0.1:9")
        .output()
        .expect("oakum init");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("GitHub request to /repos/actions/checkout/releases/latest failed")
            && stderr.contains("pins `actions/checkout`")
            && stderr.contains("nothing is written until it has them")
            && stderr.contains("`GITHUB_API_URL`"),
        "{stderr}"
    );
    assert!(!root.join(".changeset").exists(), "{stderr}");
}

/// Runs `oakum init` on a pseudo-TTY via python3. `answers` is comma-separated
/// lines sent when each wizard prompt appears (change-files, conventional-commits,
/// versioning). Use an empty segment for the default at that step.
#[cfg(unix)]
fn init_on_tty(root: &Path, api_url: &str, init_args: &[&str], answers: &str) -> Output {
    init_on_tty_with(root, api_url, init_args, answers, false, None)
}

/// `dead_stderr` hands the child a pipe whose reader is already gone, so the
/// first prompt's write is refused; stdin stays a pty so `--interactive` is
/// admitted. `swap_to_dir` is replaced by a directory at the first prompt.
#[cfg(unix)]
fn init_on_tty_with(
    root: &Path,
    api_url: &str,
    init_args: &[&str],
    answers: &str,
    dead_stderr: bool,
    swap_to_dir: Option<&Path>,
) -> Output {
    const SCRIPT: &str = r#"
import errno
import os
import pty
import select
import subprocess
import sys

def dead_pipe():
    r, w = os.pipe()
    os.close(r)
    return w

def read_pty(master):
    try:
        return os.read(master, 4096)
    except OSError as err:
        if err.errno == errno.EIO:
            return b""
        raise

dead_stderr = sys.argv[5] == "1"
cmd = [sys.argv[1], "init", *sys.argv[6:]]
master, slave = pty.openpty()
proc = subprocess.Popen(
    cmd,
    cwd=sys.argv[2],
    stdin=slave,
    stdout=slave,
    stderr=dead_pipe() if dead_stderr else slave,
    env={**os.environ, "GITHUB_API_URL": sys.argv[4]},
    close_fds=True,
)
os.close(slave)
output = b""
answers_raw = sys.argv[3]
answers = answers_raw.split(",") if answers_raw else []
markers = [
    b"change-files [",
    b"conventional-commits [",
    b"versioning [",
]
answered = set()
while True:
    ready, _, _ = select.select([master], [], [], 15)
    if not ready:
        break
    chunk = read_pty(master)
    if not chunk:
        break
    output += chunk
    for index, marker in enumerate(markers):
        if index in answered or marker not in output:
            continue
        swap = os.environ.get("OAKUM_TEST_TOUCH_DIR")
        if swap and index == 0:
            os.remove(swap)
            os.mkdir(swap)
        answer = answers[index] if index < len(answers) else ""
        os.write(master, (answer + "\n").encode())
        answered.add(index)
        break
while True:
    ready, _, _ = select.select([master], [], [], 5)
    if not ready:
        break
    chunk = read_pty(master)
    if not chunk:
        break
    output += chunk
try:
    code = proc.wait(timeout=30)
except subprocess.TimeoutExpired:
    proc.kill()
    proc.wait()
    sys.stdout.buffer.write(output)
    sys.stdout.buffer.write(b"DRIVER: child did not exit; killed\n")
    sys.exit(124)
sys.stdout.buffer.write(output)
sys.exit(code)
"#;
    let mut command = Command::new("python3");
    git_env(&mut command, root);
    command
        .arg("-c")
        .arg(SCRIPT)
        .arg(env!("CARGO_BIN_EXE_oakum"))
        .arg(root)
        .arg(answers)
        .arg(api_url)
        .arg(if dead_stderr { "1" } else { "0" });
    for arg in init_args {
        command.arg(arg);
    }
    if let Some(path) = swap_to_dir {
        command.env("OAKUM_TEST_TOUCH_DIR", path);
    }
    command.output().expect("python3 pty init")
}

/// The `next:` lines this repository's state owes, without the ones every
/// fresh run prints.
fn owed_steps(stdout: &str) -> Vec<&str> {
    const EVERY_RUN: [&str; 4] = [
        "next: `oakum workflow` prints the workflow alone",
        "next: run `oakum add`",
        "next: run `oakum status`",
        "next: `versioning`, `change-files`, and `conventional-commits` are in",
    ];
    stdout
        .lines()
        .filter(|line| {
            line.starts_with("next: ") && !EVERY_RUN.iter().any(|fixed| line.starts_with(fixed))
        })
        .collect()
}

fn config_path(root: &Path) -> PathBuf {
    root.join(".changeset/_config.toml")
}

fn schema_path(root: &Path) -> PathBuf {
    root.join(".changeset/_schema.json")
}

fn readme_path(root: &Path) -> PathBuf {
    root.join(".changeset/README.md")
}

fn assert_no_oakum_files(root: &Path) {
    assert!(!config_path(root).exists());
    assert!(!schema_path(root).exists());
    assert!(!readme_path(root).exists());
    assert!(!root.join(".github").exists());
}

fn assert_readme_documents_add_flags(root: &Path) {
    let readme = fs::read_to_string(readme_path(root)).expect("readme");
    support::assert_shipped_changeset_readme(&readme);
}

/// A Cargo repository installs through `taiki-e/install-action` in every job;
/// `ubuntu-latest` has no `cargo-binstall` for a bare `run:` to call, and the
/// npm line belongs to npm workspaces only.
fn assert_cargo_install_step(stdout: &str) {
    let uses = "      - uses: taiki-e/install-action@";
    let steps: Vec<&str> = stdout
        .match_indices(uses)
        .map(|(at, _)| &stdout[at + uses.len()..])
        .collect();
    assert_eq!(steps.len(), 4, "{stdout}");
    for step in steps {
        let (pin, rest) = step.split_once('\n').expect("the uses line ends");
        let (commit, tag) = pin.split_once(" # v").expect("`<commit> # <tag>`");
        assert!(
            commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
            "{pin}"
        );
        assert!(semver::Version::parse(tag).is_ok(), "{pin}");
        assert!(
            rest.starts_with(&format!(
                "        with:\n          tool: oakum@{BINARY_VERSION}\n"
            )),
            "{stdout}"
        );
    }
    assert!(!stdout.contains("cargo binstall"), "{stdout}");
    assert!(!stdout.contains("npm i -g"), "{stdout}");
}

#[test]
fn empty_repo_writes_three_files_and_prints_workflow() {
    let root = temp_repo("empty");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("created .changeset/_config.toml"),
        "{stdout}"
    );
    assert!(
        stdout.contains("created .changeset/_schema.json"),
        "{stdout}"
    );
    assert!(stdout.contains("created .changeset/README.md"), "{stdout}");
    assert_readme_documents_add_flags(&root);
    assert_cargo_install_step(&stdout);
    assert!(stdout.contains("oakum check"), "{stdout}");
    assert!(
        stdout.contains(
            "  check:\n    if: github.event_name == 'pull_request'\n    runs-on: ubuntu-latest\n"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("pnpm/action-setup"), "{stdout}");
    assert!(
        !stdout.contains("if: github.event_name == 'pull_request' ||"),
        "{stdout}"
    );
    support::assert_pr_status_step(&stdout);
    assert!(
        stdout.contains("contents: read\n      pull-requests: write"),
        "{stdout}"
    );
    assert_eq!(stdout.matches("fetch-depth: 0").count(), 3, "{stdout}");
    assert_eq!(
        stdout
            .matches(&format!("actions/checkout@{CHECKOUT_PIN}"))
            .count(),
        4,
        "{stdout}"
    );
    assert!(!stdout.contains("actions/checkout@v4"), "{stdout}");
    assert!(!stdout.contains("actions/checkout@v7.0.1"), "{stdout}");
    assert!(stdout.contains("oakum ci version-pr"), "{stdout}");
    assert!(stdout.contains("oakum release"), "{stdout}");
    assert!(
        stdout.contains(
            "  version:\n    if: github.event_name == 'push' && github.ref == format('refs/heads/{0}', github.event.repository.default_branch)\n"
        ) && stdout.contains(
            "  release:\n    if: github.event_name == 'push' && github.ref == format('refs/heads/{0}', github.event.repository.default_branch)\n"
        ),
        "{stdout}"
    );
    // `release` reads the tag's workflow runs, which a private repository
    // refuses a token without Actions read.
    assert!(
        stdout
            .contains("    permissions:\n      contents: write\n      actions: read\n    steps:\n"),
        "{stdout}"
    );
    assert_eq!(stdout.matches("needs:").count(), 1, "{stdout}");
    assert!(stdout.contains("  post:\n    needs: check\n"), "{stdout}");
    assert!(
        stdout.contains("git config user.name \"github-actions[bot]\"")
            && stdout.contains(
                "git config user.email \"41898282+github-actions[bot]@users.noreply.github.com\""
            ),
        "{stdout}"
    );
    // The literal is correct for the token this workflow ships with, and wrong
    // for any other. A reader swapping in an app token — which is what a bot
    // push needs to retrigger CI — changes the author of every release commit
    // and tag without a line here saying so (`okm-404.10`).
    assert!(
        stdout.contains("carry this as their tagger")
            && stdout.contains("Swap the token and swap this too"),
        "the identity must say what it signs and that it travels with the token: {stdout}"
    );
    assert!(!stdout.contains("1Password"), "{stdout}");
    assert!(!stdout.contains("op run"), "{stdout}");
    assert!(
        stdout.contains("github.event.repository.default_branch"),
        "{stdout}"
    );
    assert!(stdout.contains("${{ secrets.GITHUB_TOKEN }}"), "{stdout}");
    assert!(stdout.contains("uninstall"), "{stdout}");
    assert!(stdout.contains("no packages found"), "{stdout}");

    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(!config.contains("github-actions[bot]"), "{config}");
    assert!(!config.contains("user.name"), "{config}");
    assert!(config.contains("versioning = \"zero-major\""), "{config}");
    assert!(config.contains("change-files = true"), "{config}");
    assert!(config.contains("conventional-commits = true"), "{config}");
    oakum::config::parse(&config).expect("written config parses");

    let schema = fs::read_to_string(schema_path(&root)).expect("schema");
    assert_eq!(schema, oakum::config::schema_json());
    assert!(readme_path(&root).is_file());
    assert!(!root.join(".github").exists());
}

#[test]
fn a_fresh_run_ends_with_what_to_do_next() {
    let root = temp_repo("next-steps");
    let output = init(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert!(
        stdout.contains(
            "next: `oakum workflow` prints the workflow alone and writes nothing, so `mkdir -p .github/workflows && oakum workflow > oakum.yml.new && mv oakum.yml.new .github/workflows/oakum.yml` saves it\n"
        ),
        "{stdout}"
    );
    assert!(
        stdout.ends_with(concat!(
            "next: run `oakum add` on each branch whose change should release, to write its bump file\n",
            "next: run `oakum status` to see what would release\n",
            "next: `versioning`, `change-files`, and `conventional-commits` are in `.changeset/_config.toml`; change them there\n",
        )),
        "{stdout}"
    );
    // Printed after the files are written, the wizard could set nothing.
    assert!(!stdout.contains("--interactive"), "{stdout}");
}

/// The workflow is `init`'s deliverable and is written nowhere else. With
/// nobody to receive it the three files are already on disk, so the run must
/// not read as ok: exit 2, and stderr says what landed and what did not.
#[test]
fn a_workflow_nobody_can_receive_is_not_success() {
    let root = temp_repo("dead-stdout");
    let server = mock_action_pins();
    let writer = support::dead_stdout();
    let output = oakum(&root)
        .args(["init"])
        .env("GITHUB_API_URL", server.base_url())
        .stdout(writer)
        .output()
        .expect("oakum init");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("unverified: the record `created .changeset/_schema.json` and, after it,"),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "the record `created .changeset/README.md`, the record `created .changeset/_config.toml`, the workflow to paste, the uninstall line, the workflow step, the pin step, the next steps could not be delivered to stdout"
        ),
        "the writes after the refusal still happen, and the workflow is named with them: {stderr}"
    );
    assert!(
        root.join(".changeset/_config.toml").is_file()
            && root.join(".changeset/_schema.json").is_file()
            && root.join(".changeset/README.md").is_file(),
        "every file landed despite the refusal"
    );
}

#[test]
fn second_run_is_idempotent() {
    let root = temp_repo("idempotent");
    assert!(init(&root).status.success());
    let config_before = fs::read_to_string(config_path(&root)).expect("config");
    let schema_before = fs::read_to_string(schema_path(&root)).expect("schema");
    let readme_before = fs::read_to_string(readme_path(&root)).expect("readme");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("already initialized"), "{stdout}");
    assert!(
        !stdout.contains("created .changeset/_config.toml"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("created .changeset/_schema.json"),
        "{stdout}"
    );
    assert!(!stdout.contains("created .changeset/README.md"), "{stdout}");
    assert_eq!(
        fs::read_to_string(config_path(&root)).expect("config"),
        config_before
    );
    assert_eq!(
        fs::read_to_string(schema_path(&root)).expect("schema"),
        schema_before
    );
    assert_eq!(
        fs::read_to_string(readme_path(&root)).expect("readme"),
        readme_before
    );
}

#[test]
fn checkout_lookup_failure_is_unverified_and_writes_nothing() {
    let root = temp_repo("checkout-500");
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/actions/checkout/releases/latest");
        then.status(500);
    });
    let output = oakum(&root)
        .args(["init"])
        .env("GITHUB_API_URL", server.base_url())
        .output()
        .expect("oakum init");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unverified: GitHub /repos/actions/checkout/releases/latest returned 500"),
        "the mocked status, not any unreachable host: {stderr}"
    );
    assert_no_oakum_files(&root);
}

#[test]
fn the_printed_workflow_carries_the_pin_check_reads() {
    let root = git_repo("init", "workflow-round-trip");
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    let output = init(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    fs::create_dir_all(root.join(".github/workflows")).expect("workflows");
    fs::write(
        root.join(".github/workflows/oakum.yml"),
        support::scaffolded_workflow(&stdout),
    )
    .expect("paste");
    commit(&root, "adopt");
    git(&root, &["tag", "v0.1.0"]);

    let (code, stdout, stderr) = oakum_exit(&root, &["check"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        !stderr.contains(TOOL_VERSION_WARNING),
        "a config init just wrote is not deprecated: {stderr}"
    );
}

/// The install pin is the version (ADR-0038); a key nothing reads would only
/// earn the deprecation warning on the next command.
#[test]
fn init_writes_no_tool_version() {
    let root = temp_repo("no-tool-version");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(!config.contains("tool-version"), "{config}");
}

/// A dangling root manifest declares nothing, as an absent one does. As a pin
/// source it is refused, so init still writes and exits 1.
#[cfg(unix)]
#[test]
fn a_dangling_root_manifest_declares_no_package_manager() {
    let root = temp_repo("npm-dangling-manifest");
    fs::write(
        root.join("pnpm-workspace.yaml"),
        "packages:\n  - packages/*\n",
    )
    .expect("workspace yaml");
    fs::create_dir_all(root.join("packages/a")).expect("member dir");
    fs::write(
        root.join("packages/a/package.json"),
        "{\"name\": \"a\", \"version\": \"0.1.0\"}\n",
    )
    .expect("member");
    std::os::unix::fs::symlink("missing.json", root.join("package.json")).expect("symlink");

    let output = init(&root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("`package.json` is a symlink to `missing.json`, which does not exist"),
        "{stderr}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("        with:\n          version: "),
        "{stdout}"
    );
}

#[test]
fn knope_toml_names_migrate_and_writes_nothing() {
    let root = temp_repo("knope");
    fs::write(root.join("knope.toml"), "").expect("knope");
    let output = init(&root);
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("knope\tknope.toml"), "{stdout}");
    assert!(stderr.contains("oakum migrate"), "{stderr}");
    assert_no_oakum_files(&root);
}

#[test]
fn bump_files_without_config_name_migrate() {
    let root = temp_repo("orphan-bump");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/feat.md"), "---\n---\nnote\n").expect("bump");
    let output = init(&root);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("oakum migrate"));
    assert!(!config_path(&root).exists());
    assert!(!schema_path(&root).exists());
    assert!(!readme_path(&root).exists());
}

#[test]
fn instruction_file_is_reported_and_init_continues() {
    let root = temp_repo("agents");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/AGENTS.md"), "notes\n").expect("agents");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("AGENTS.md"), "{stdout}");
    assert!(!stderr.contains("oakum migrate"), "{stderr}");
    assert!(config_path(&root).is_file());
}

/// Two occupants report in sorted order, not in `read_dir` order — the same
/// repository must not print a different report on a different filesystem.
///
/// Unmeasurable on APFS: removing the sort leaves this green, because APFS
/// returns these two names sorted anyway. The sibling sort in `migrate.rs` is
/// pinned for real by `a_copied_bump_file_says_where_it_came_from_and_names_the_leftover`,
/// whose `.bumpy/` fixture this filesystem does return unsorted.
#[test]
fn instruction_files_report_in_a_stable_order() {
    let root = temp_repo("agents-order");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    // Written in reverse, so passing cannot be an accident of creation order.
    fs::write(root.join(".changeset/CLAUDE.md"), "notes\n").expect("claude");
    fs::write(root.join(".changeset/AGENTS.md"), "notes\n").expect("agents");
    let output = init(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let agents = stdout.find("AGENTS.md").expect("AGENTS.md reported");
    let claude = stdout.find("CLAUDE.md").expect("CLAUDE.md reported");
    assert!(agents < claude, "{stdout}");
}

#[test]
fn a_pin_ahead_of_the_binary_names_the_install() {
    let root = temp_repo("mismatch");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    // A `tool-version` naming this binary must not override the pin.
    fs::write(
        config_path(&root),
        format!("tool-version = \"{BINARY_VERSION}\"\n"),
    )
    .expect("config");
    write_install_pin(&root, "9.9.9");
    let output = init(&root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("install oakum `9.9.9`"), "{stderr}");
    assert!(!stderr.contains("oakum upgrade"), "{stderr}");
}

/// A pin can exist before any config does, so the gate runs on a fresh
/// repository too, before anything is written.
#[test]
fn a_mismatched_pin_stops_init_on_a_fresh_repository() {
    let root = temp_repo("fresh-mismatch");
    write_install_pin(&root, "0.0.1");
    let output = init(&root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "this binary is `{BINARY_VERSION}` but the install pin is `0.0.1` \
             (.github/workflows/release.yml); raise the pin in \
             .github/workflows/release.yml to `{BINARY_VERSION}`"
        )),
        "{stderr}"
    );
    assert!(
        !root.join(".changeset").exists(),
        "nothing written on refusal"
    );
}

#[test]
fn init_without_pin_succeeds_and_names_the_pin() {
    let root = temp_repo("no-pin");
    let output = init(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(config_path(&root).is_file(), "init still writes its files");
    // The printed workflow installs oakum at a version, which `check` reads as
    // the pin, so a second pin is not advised.
    assert!(
        stdout.contains(&format!(
            "next: no oakum install pin yet; `tool: oakum@{BINARY_VERSION}` in the printed \
             workflow is the pin: commit the workflow under `.github/workflows/`"
        )),
        "{stdout}"
    );
    assert!(!stdout.contains("under `[tools]`"), "{stdout}");

    // A rerun prints no workflow, so the advice names a pin to add.
    let rerun = init(&root);
    let stdout = String::from_utf8_lossy(&rerun.stdout);
    assert_eq!(rerun.status.code(), Some(0));
    assert!(
        stdout.contains(&format!(
            "already initialized\n\
             next: `oakum workflow` prints the workflow alone and writes nothing, so \
             `mkdir -p .github/workflows && oakum workflow > oakum.yml.new && \
             mv oakum.yml.new .github/workflows/oakum.yml` saves it\n\
             next: no oakum install pin in `.github/workflows`, `.github/actions`, \
             `package.json`, `.mise.toml`, `mise.toml`, or a Cargo workspace member named \
             `oakum`; pin this binary's version: add \
             `\"github:oakoss/oakum\" = \"{BINARY_VERSION}\"` under `[tools]` in `.mise.toml`"
        )),
        "{stdout}"
    );
}

/// The writes still happen, but a look that failed must not exit like one that
/// found nothing: the no-pin run above is the control.
#[test]
fn unsettled_pins_let_init_write_and_exit_unverified() {
    let disagree = temp_repo("pins-disagree");
    write_install_pin(&disagree, BINARY_VERSION);
    fs::write(
        disagree.join(".mise.toml"),
        "[tools]\n\"github:oakoss/oakum\" = \"0.0.1\"\n",
    )
    .expect("mise pin");
    let invalid = temp_repo("pin-invalid-yaml");
    fs::create_dir_all(invalid.join(".github/workflows")).expect("workflows");
    fs::write(invalid.join(".github/workflows/release.yml"), "jobs: [\n").expect("bad yaml");
    for (root, said) in [
        (&disagree, "install pins disagree"),
        (
            &invalid,
            "`.github/workflows/release.yml` is not valid YAML",
        ),
    ] {
        let output = init(root);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{said}: {stderr}");
        assert!(config_path(root).is_file(), "{said}: files still written");
        assert!(stdout.contains(&format!("next: {said}")), "{stdout}");
        assert!(
            !stdout.contains("in the printed workflow is the pin"),
            "{said}: not told to commit another pin: {stdout}"
        );
        assert!(
            stderr.contains(&format!("unverified: initialized files were kept; {said}")),
            "{stderr}"
        );

        let rerun = init(root);
        let stderr = String::from_utf8_lossy(&rerun.stderr);
        assert_eq!(rerun.status.code(), Some(2), "{said} rerun: {stderr}");
        assert!(stderr.contains(said), "{stderr}");
    }
}

/// A link to nothing where a pin source would be is refused, not read as an
/// absent pin: read as absent, init would exit 0.
#[cfg(unix)]
#[test]
fn a_dangling_pin_source_lets_init_write_and_exit_refused() {
    let root = temp_repo("pin-dangling");
    fs::create_dir_all(root.join(".github")).expect("github");
    std::os::unix::fs::symlink("nowhere", root.join(".github/workflows")).expect("dangling");
    let output = init(&root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(config_path(&root).is_file(), "files still written");
    assert!(
        stderr.contains("`.github/workflows` is a symlink to `nowhere`, which does not exist"),
        "{stderr}"
    );
}

#[test]
fn init_with_a_matching_pin_names_no_pin_step() {
    let root = temp_repo("pinned");
    write_install_pin(&root, BINARY_VERSION);
    let output = init(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0));
    assert!(owed_steps(&stdout).is_empty(), "{stdout}");
}

#[test]
fn explicit_versioning_that_disagrees_is_refused() {
    let root = temp_repo("disagree");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(config_path(&root), "versioning = \"semver\"\n").expect("config");
    let output = init_args(&root, &["--versioning", "zero-major"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("versioning"), "{stderr}");
    assert!(stderr.contains("semver"), "{stderr}");
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(config.contains("versioning = \"semver\""), "{config}");
}

#[test]
fn versioning_semver_is_written_explicitly() {
    let root = temp_repo("semver");
    let output = init_args(&root, &["--versioning", "semver"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(config.contains("versioning = \"semver\""), "{config}");
    oakum::config::parse(&config).expect("written config parses");
}

#[test]
fn existing_readme_is_not_overwritten() {
    let root = temp_repo("keep-readme");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/README.md"), "keep me\n").expect("readme");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(readme_path(&root)).expect("readme"),
        "keep me\n"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "remove `.changeset/_schema.json` and `.changeset/_config.toml` to uninstall"
        ),
        "{stdout}"
    );
    assert!(
        !stdout.contains("`.changeset/README.md` to uninstall"),
        "{stdout}"
    );
}

#[test]
fn a_readme_that_is_not_utf8_is_kept() {
    let root = temp_repo("binary-readme");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    let bytes = b"keep \xff me\n";
    fs::write(root.join(".changeset/README.md"), bytes).expect("readme");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(readme_path(&root)).expect("readme"), bytes);
}

/// An earlier oakum's README is oakum's own, out of date, so `init` brings it
/// current rather than keep text a release since corrected.
#[test]
fn an_earlier_releases_readme_is_replaced() {
    let root = temp_repo("replace-readme");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    let shipped = fs::read_to_string(
        support::workspace_root().join("crates/oakum/src/cli/changeset-readme-shipped/v0.9.2.txt"),
    )
    .expect("shipped readme");
    fs::write(root.join(".changeset/README.md"), shipped).expect("readme");
    let output = init(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("replaced .changeset/README.md"), "{stdout}");
    assert_readme_documents_add_flags(&root);
}

#[test]
fn interactive_without_a_tty_names_flags() {
    let root = temp_repo("no-tty");
    let output = oakum(&root)
        .args(["init", "--interactive"])
        .stdin(Stdio::null())
        .output()
        .expect("oakum init");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--interactive"), "{stderr}");
    assert!(stderr.contains("--versioning"), "{stderr}");
    assert!(stderr.contains("--change-files"), "{stderr}");
    assert!(stderr.contains("--conventional-commits"), "{stderr}");
    assert_no_oakum_files(&root);
}

#[test]
fn change_files_only_is_written_explicitly() {
    let root = temp_repo("change-files-off");
    let output = init_args(&root, &["--change-files", "false"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(config.contains("change-files = false"), "{config}");
    assert!(config.contains("conventional-commits = true"), "{config}");
    oakum::config::parse(&config).expect("written config parses");
    // The plan reads no bump file, so `oakum add` would release nothing.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("oakum add"), "{stdout}");
    assert!(
        stdout.contains(
            "next: write commits as conventional commits (`feat:`, `fix:`), which the plan reads as release intent\n"
        ),
        "{stdout}"
    );
}

#[test]
fn conventional_commits_only_is_written_explicitly() {
    let root = temp_repo("conventional-commits-off");
    let output = init_args(&root, &["--conventional-commits", "false"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(config.contains("conventional-commits = false"), "{config}");
    assert!(config.contains("change-files = true"), "{config}");
    oakum::config::parse(&config).expect("written config parses");
}

#[test]
fn explicit_change_files_disagreement_on_already_initialized_is_refused() {
    let root = temp_repo("disagree-change-files");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(
        config_path(&root),
        "change-files = true\nconventional-commits = true\nversioning = \"zero-major\"\n",
    )
    .expect("config");
    let output = init_args(&root, &["--change-files", "false"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("change-files"), "{stderr}");
    assert!(stderr.contains("true"), "{stderr}");
}

#[test]
fn explicit_conventional_commits_disagreement_on_already_initialized_is_refused() {
    let root = temp_repo("disagree-conventional-commits");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(
        config_path(&root),
        "change-files = true\nconventional-commits = true\nversioning = \"zero-major\"\n",
    )
    .expect("config");
    let output = init_args(&root, &["--conventional-commits", "false"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("conventional-commits"), "{stderr}");
    assert!(stderr.contains("true"), "{stderr}");
}

#[test]
fn bare_change_files_flag_defaults_to_true() {
    let root = temp_repo("bare-change-files");
    let output = init_args(&root, &["--change-files"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(config.contains("change-files = true"), "{config}");
    oakum::config::parse(&config).expect("written config parses");
}

#[test]
fn bare_conventional_commits_flag_defaults_to_true() {
    let root = temp_repo("bare-conventional-commits");
    let output = init_args(&root, &["--conventional-commits"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(config.contains("conventional-commits = true"), "{config}");
    oakum::config::parse(&config).expect("written config parses");
}

#[test]
fn both_intent_mechanisms_disabled_is_refused() {
    let root = temp_repo("no-intent");
    let output = init_args(
        &root,
        &["--change-files", "false", "--conventional-commits", "false"],
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("change-files"), "{stderr}");
    assert!(stderr.contains("conventional-commits"), "{stderr}");
    assert_no_oakum_files(&root);
}

/// A prompt nobody can receive cannot be answered: with stderr's reader gone
/// the first prompt's write is refused, `ask` propagates it, and the wizard
/// stops before writing a file.
#[cfg(unix)]
#[test]
fn a_prompt_nobody_can_receive_stops_the_wizard() {
    let root = temp_repo("dead-stderr");
    let server = mock_action_pins();
    let output = init_on_tty_with(
        &root,
        &server.base_url(),
        &["--interactive"],
        "",
        true,
        None,
    );
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("DRIVER: child did not exit"),
        "the wizard hung instead of refusing: {output:?}"
    );
    // Exactly 1, the refusal's own code: a wizard that ran blind on an empty
    // read would be killed by the driver at 124, and a hang is not a refusal.
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_no_oakum_files(&root);
}

#[cfg(unix)]
#[test]
fn tty_interactive_defaults_match_flagless_init() {
    let root = temp_repo("tty-defaults");
    let server = mock_action_pins();
    let output = init_on_tty(&root, &server.base_url(), &["--interactive"], ",,");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(combined.contains("change-files ["), "{combined}");
    assert!(combined.contains("conventional-commits ["), "{combined}");
    assert!(combined.contains("versioning ["), "{combined}");
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(config.contains("change-files = true"), "{config}");
    assert!(config.contains("conventional-commits = true"), "{config}");
    assert!(config.contains("versioning = \"zero-major\""), "{config}");
}

/// A `package.json` swapped for a directory at the prompt does not turn an
/// npm workspace's workflow into the Cargo one.
#[cfg(unix)]
#[test]
fn tty_interactive_decides_the_install_path_before_the_prompt() {
    let root = temp_repo("tty-npm-swap");
    let manifest = root.join("package.json");
    fs::write(
        &manifest,
        "{\"name\": \"demo\", \"version\": \"0.1.0\", \"packageManager\": \"pnpm@10.0.0\"}\n",
    )
    .expect("package.json");
    let server = mock_action_pins();
    let output = init_on_tty_with(
        &root,
        &server.base_url(),
        &["--interactive"],
        ",,",
        false,
        Some(&manifest),
    );
    assert!(manifest.is_dir(), "the driver never swapped package.json");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains(NPM_INSTALL_STEP.trim()), "{stdout}");
    assert!(!stdout.contains("taiki-e/install-action"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn tty_interactive_refuses_both_intent_mechanisms_disabled() {
    let root = temp_repo("tty-both-off");
    let server = mock_action_pins();
    let output = init_on_tty(&root, &server.base_url(), &["--interactive"], "n,n");
    assert!(!output.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(combined.contains("change-files ["), "{combined}");
    assert!(combined.contains("conventional-commits ["), "{combined}");
    assert!(!combined.contains("versioning ["), "{combined}");
    assert!(combined.contains("change-files"), "{combined}");
    assert!(combined.contains("conventional-commits"), "{combined}");
    assert_no_oakum_files(&root);
}

#[cfg(unix)]
#[test]
fn tty_interactive_honors_predeclared_flags_without_extra_prompts() {
    let root = temp_repo("tty-partial-flags");
    let server = mock_action_pins();
    let output = init_on_tty(
        &root,
        &server.base_url(),
        &[
            "--interactive",
            "--versioning",
            "semver",
            "--change-files",
            "false",
        ],
        "",
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!combined.contains("versioning ["), "{combined}");
    assert!(!combined.contains("change-files ["), "{combined}");
    assert!(combined.contains("conventional-commits ["), "{combined}");
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(config.contains("change-files = false"), "{config}");
    assert!(config.contains("conventional-commits = true"), "{config}");
    assert!(config.contains("versioning = \"semver\""), "{config}");
}

#[test]
fn malformed_package_json_is_unverified_and_writes_nothing() {
    let root = temp_repo("bad-json");
    fs::write(root.join("package.json"), "{").expect("json");
    let output = init(&root);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert_no_oakum_files(&root);
}

#[test]
fn interactive_on_mismatched_version_names_the_install_first() {
    let root = temp_repo("interactive-mismatch");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(config_path(&root), "").expect("config");
    write_install_pin(&root, "9.9.9");
    let output = oakum(&root)
        .args(["init", "--interactive"])
        .stdin(Stdio::null())
        .output()
        .expect("oakum init");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("install oakum `9.9.9`"), "{stderr}");
    assert!(!stderr.contains("--interactive"), "{stderr}");
}

#[test]
fn first_init_replaces_a_stale_schema() {
    let root = temp_repo("stale-schema");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(schema_path(&root), "{}\n").expect("stale schema");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let schema = fs::read_to_string(schema_path(&root)).expect("schema");
    assert_eq!(schema, oakum::config::schema_json());
}

#[cfg(unix)]
#[test]
fn changeset_directory_symlink_is_followed() {
    use std::os::unix::fs::symlink;

    let root = temp_repo("changeset-link");
    fs::create_dir(root.join("actual-changeset")).expect("target");
    symlink("actual-changeset", root.join(".changeset")).expect("symlink");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join("actual-changeset/_config.toml").is_file());
    assert!(config_path(&root).is_file());
}

#[test]
fn already_initialized_does_not_create_a_missing_readme() {
    let root = temp_repo("no-readme");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(config_path(&root), "").expect("config");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("already initialized"), "{stdout}");
    assert!(!readme_path(&root).exists());
    assert!(!schema_path(&root).exists());
}

#[test]
fn already_initialized_refuses_a_missing_template_file() {
    let root = temp_repo("missing-tpl");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(config_path(&root), "tag-format = { file = \"notes.md\" }\n").expect("config");
    let output = init(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "missing template file must fail: stdout={stdout} stderr={err}"
    );
    assert!(err.contains("failed to resolve template"), "{err}");
    assert!(err.contains("tag-format"), "{err}");
    assert!(!stdout.contains("already initialized"), "{stdout}");
    assert_eq!(
        fs::read_to_string(config_path(&root)).expect("config"),
        "tag-format = { file = \"notes.md\" }\n"
    );
    assert!(!schema_path(&root).exists());
    assert!(!readme_path(&root).exists());
}

#[test]
fn npm_workspace_template_provisions_pnpm_before_every_oakum_step() {
    let root = temp_repo("npm");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"demo\", \"version\": \"0.1.0\"}\n",
    )
    .expect("package.json");
    pnpm_workspace(&root);
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let setup = format!(
        "      - uses: pnpm/action-setup@{PNPM_SETUP_PIN}\n        with:\n          version: "
    );
    assert_eq!(stdout.matches(&setup).count(), 4, "{stdout}");
    let version_line = stdout
        .lines()
        .find_map(|line| line.strip_prefix("          version: "))
        .expect("version line");
    let probe = support::command_on_path("pnpm")
        .arg("--version")
        .current_dir(&root)
        .output()
        .expect("pnpm --version");
    let local = String::from_utf8_lossy(&probe.stdout).trim().to_owned();
    assert_eq!(version_line, local, "{stdout}");
    assert_eq!(
        stdout
            .matches(&format!(
                "          version: {version_line}\n{NPM_INSTALL_STEP}"
            ))
            .count(),
        4,
        "{stdout}"
    );
}

/// Discovery reads a lockfile-free root as npm's unless `pnpm-workspace.yaml`
/// says pnpm.
fn pnpm_workspace(root: &Path) {
    fs::write(root.join("pnpm-workspace.yaml"), "packages: []\n").expect("pnpm-workspace.yaml");
}

/// Each JavaScript manager, as the files that make discovery choose it, with
/// the commands its workflow runs and its dependency step names.
struct Manager {
    label: &'static str,
    markers: &'static [(&'static str, &'static str)],
    /// A declared Yarn 2+ owes no `corepack use` step beside the dependency.
    declares: Option<&'static str>,
    exec: &'static str,
    add: &'static str,
    /// `None` where the frozen install passes with no lockfile.
    frozen: Option<&'static str>,
}

const MANAGERS: [Manager; 4] = [
    Manager {
        label: "pnpm",
        markers: &[("pnpm-workspace.yaml", "packages: []\n")],
        declares: None,
        exec: "pnpm exec oakum",
        add: "pnpm add -D",
        frozen: Some("the workflow's `pnpm install --frozen-lockfile` fails without a committed `pnpm-lock.yaml`"),
    },
    Manager {
        label: "npm",
        markers: &[],
        declares: None,
        exec: "npm exec --offline -- oakum",
        add: "npm install -D -E",
        frozen: Some("the workflow's `npm ci` fails without a committed `package-lock.json` or `npm-shrinkwrap.json`"),
    },
    Manager {
        label: "yarn-berry",
        markers: &[("yarn.lock", "__metadata:\n  version: 8\n")],
        declares: Some("yarn@4.5.0"),
        exec: "yarn oakum",
        add: "yarn add -D",
        frozen: Some("the workflow's `yarn install --immutable` fails without a committed `yarn.lock`"),
    },
    Manager {
        label: "yarn-classic",
        markers: &[("yarn.lock", "# yarn lockfile v1\n")],
        declares: None,
        exec: "yarn oakum",
        add: "yarn add -D -W",
        frozen: None,
    },
];

impl Manager {
    /// The root `package.json` with `dev_dependencies`, and the files that
    /// make discovery choose this manager.
    fn repository(&self, root: &Path, dev_dependencies: &str) {
        let declared = self.declares.map_or_else(String::new, |spec| {
            format!("\"packageManager\": \"{spec}\", ")
        });
        fs::write(
            root.join("package.json"),
            format!(
                "{{\"name\": \"demo\", \"version\": \"0.1.0\", {declared}\"devDependencies\": {{{dev_dependencies}}}}}\n"
            ),
        )
        .expect("package.json");
        for (name, text) in self.markers {
            fs::write(root.join(name), text).expect("marker");
        }
    }

    fn dependency_step(&self) -> String {
        format!(
            "next: the printed workflow runs `{}`, which needs `@oakoss/oakum` in \
             `package.json`: run `{} @oakoss/oakum@{BINARY_VERSION}` and commit what it changes",
            self.exec, self.add
        )
    }
}

/// The workflow's `oakum` runs only a dependency, so a repository pinned some
/// other way is told to add one too, and one with no pin is told once, not
/// twice.
#[test]
fn a_repository_without_the_dependency_is_told_to_add_it_with_its_manager() {
    for manager in &MANAGERS {
        let label = manager.label;
        let unpinned = temp_repo(&format!("{label}-no-dependency"));
        manager.repository(&unpinned, "");
        let mise_pinned = temp_repo(&format!("{label}-mise-pinned"));
        manager.repository(&mise_pinned, "");
        fs::write(
            mise_pinned.join(".mise.toml"),
            format!("[tools]\n\"github:oakoss/oakum\" = \"{BINARY_VERSION}\"\n"),
        )
        .expect("mise pin");
        for root in [&unpinned, &mise_pinned] {
            let output = init(root);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(0), "{label}: {stderr}");
            assert_eq!(owed_steps(&stdout).len(), 1, "{label}: {stdout}");
            assert!(
                stdout.contains(&manager.dependency_step()),
                "{label}: {stdout}"
            );
            assert_eq!(
                stdout.contains("fails without a committed"),
                manager.frozen.is_some(),
                "{label}: {stdout}"
            );
            if let Some(frozen) = manager.frozen {
                assert!(stdout.contains(frozen), "{label}: {stdout}");
            }
            // `post` installs from the base commit, which lacks both until merge.
            assert!(
                stdout.contains(
                    "the pull request that adds them fails its `post` job once, which installs from the base branch"
                ),
                "{label}: {stdout}"
            );
        }

        let listed = temp_repo(&format!("{label}-dependency"));
        manager.repository(&listed, &format!("\"@oakoss/oakum\": \"{BINARY_VERSION}\""));
        let output = init(&listed);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{label}: {stdout}");
        assert!(owed_steps(&stdout).is_empty(), "{label}: {stdout}");
    }
}

/// The printed JavaScript workflow names no version, so the devDependency
/// stays the one pin `check` reads, and the committed workflow adds no second
/// one.
#[test]
fn check_reads_the_dependency_beside_each_printed_javascript_workflow() {
    for manager in &MANAGERS {
        let label = manager.label;
        let root = git_repo("init", &format!("{label}-check-pin"));
        manager.repository(&root, &format!("\"@oakoss/oakum\": \"{BINARY_VERSION}\""));
        let output = init(&root);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{label}: {stdout}");
        assert!(
            stdout.contains(&format!("      - run: {} check --strict\n", manager.exec)),
            "{label}: {stdout}"
        );
        fs::create_dir_all(root.join(".github/workflows")).expect("workflows");
        fs::write(
            root.join(".github/workflows/oakum.yml"),
            support::scaffolded_workflow(&stdout),
        )
        .expect("workflow");
        commit(&root, "chore: adopt oakum");
        assert_eq!(install_pin_outcome(&root), "ok", "{label}");

        // The control: without the devDependency the workflow alone pins nothing.
        manager.repository(&root, "");
        assert_eq!(install_pin_outcome(&root), "unverified", "{label}");
    }
}

fn install_pin_outcome(root: &Path) -> String {
    let (code, out, err) = oakum_exit(root, &["check", "--json"]);
    let report = crate::support::output_schema::check_report(&out);
    let look = report["looks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|look| look["look"] == "install pin")
        .unwrap_or_else(|| panic!("{code:?}: no install-pin look: {out}\n{err}"));
    look["outcome"].as_str().unwrap_or_default().to_owned()
}

#[test]
fn npm_workspace_with_package_manager_field_omits_the_version_input() {
    let root = temp_repo("npm-package-manager");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"demo\", \"version\": \"0.1.0\", \"packageManager\": \"pnpm@10.0.0\"}\n",
    )
    .expect("package.json");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let setup = format!("      - uses: pnpm/action-setup@{PNPM_SETUP_PIN}\n{NPM_INSTALL_STEP}");
    assert_eq!(stdout.matches(&setup).count(), 4, "{stdout}");
    assert!(
        !stdout.contains("        with:\n          version:"),
        "{stdout}"
    );
}

#[test]
fn pnpm_setup_lookup_failure_is_unverified_and_writes_nothing() {
    let root = temp_repo("npm-pnpm-500");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"demo\", \"version\": \"0.1.0\"}\n",
    )
    .expect("package.json");
    pnpm_workspace(&root);
    let server = MockServer::start();
    mock_release_pin(&server, "actions/checkout", CHECKOUT_PIN);
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/pnpm/action-setup/releases/latest");
        then.status(500);
    });
    let output = oakum(&root)
        .args(["init"])
        .env("GITHUB_API_URL", server.base_url())
        .output()
        .expect("oakum init");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unverified: GitHub /repos/pnpm/action-setup/releases/latest"),
        "{stderr}"
    );
    assert_no_oakum_files(&root);
}

/// A lookup GitHub refused got no pin either, so it is unverified and says
/// why init asked; a refused token also says how to go without one, and a
/// refusal with no token sent does not blame one.
#[test]
fn a_refused_pin_lookup_is_unverified_and_says_why() {
    for (status, token, anonymous) in [
        (401, Some("expired"), true),
        (401, None, false),
        (403, Some("expired"), false),
    ] {
        let root = temp_repo(&format!("checkout-{status}-{}", token.is_some()));
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET)
                .path("/repos/actions/checkout/releases/latest");
            then.status(status)
                .json_body(json!({ "message": "Bad credentials" }));
        });
        let mut command = oakum(&root);
        command
            .args(["init"])
            .env("GITHUB_API_URL", server.base_url())
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN");
        if let Some(token) = token {
            command.env("GITHUB_TOKEN", token);
        }
        let output = command.output().expect("oakum init");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{status}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "unverified: GitHub /repos/actions/checkout/releases/latest returned {status}"
            )) && stderr.contains("nothing is written until it has them"),
            "{stderr}"
        );
        assert_eq!(
            stderr.contains("unsetting both makes it anonymous"),
            anonymous,
            "{stderr}"
        );
        assert_no_oakum_files(&root);
    }
}

/// Every action the workflow names is looked up before anything is written,
/// so a commit GitHub would not give for any one of them writes nothing.
#[test]
fn a_failed_lookup_for_any_action_writes_nothing() {
    let pins = [
        ("actions/checkout", CHECKOUT_PIN),
        ("pnpm/action-setup", PNPM_SETUP_PIN),
        ("actions/upload-artifact", UPLOAD_PIN),
        ("actions/download-artifact", DOWNLOAD_PIN),
        ("actions/create-github-app-token", APP_TOKEN_PIN),
    ];
    for (failing, _) in pins {
        let root = temp_repo(&format!("fail-{}", failing.replace('/', "-")));
        fs::write(
            root.join("package.json"),
            "{\"name\": \"demo\", \"version\": \"0.1.0\"}\n",
        )
        .expect("package.json");
        pnpm_workspace(&root);
        let server = MockServer::start();
        for (repo, pin) in pins {
            if repo == failing {
                let tag = pin.split_once(" # ").expect("pin").1;
                server.mock(|when, then| {
                    when.method(GET)
                        .path(format!("/repos/{repo}/releases/latest"));
                    then.status(200).json_body(json!({ "tag_name": tag }));
                });
                server.mock(|when, then| {
                    when.method(GET)
                        .path(format!("/repos/{repo}/commits/refs/tags/{tag}"));
                    then.status(500);
                });
            } else {
                mock_release_pin(&server, repo, pin);
            }
        }
        let output = oakum(&root)
            .args(["init", "--app"])
            .env("GITHUB_API_URL", server.base_url())
            .output()
            .expect("oakum init");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{failing}: {stderr}");
        assert!(
            stderr.contains(&format!("/repos/{failing}/commits/refs/tags/")),
            "{failing}: {stderr}"
        );
        assert_no_oakum_files(&root);
    }
}

/// The tag is half the pin; a commit GitHub would not name leaves the workflow
/// as unprintable as a missing tag.
#[test]
fn a_failed_tag_commit_lookup_is_unverified_and_writes_nothing() {
    let root = temp_repo("checkout-commit-500");
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/actions/checkout/releases/latest");
        then.status(200).json_body(json!({ "tag_name": "v9.9.9" }));
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/actions/checkout/commits/refs/tags/v9.9.9");
        then.status(500);
    });
    let output = oakum(&root)
        .args(["init"])
        .env("GITHUB_API_URL", server.base_url())
        .output()
        .expect("oakum init");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains(
            "unverified: GitHub /repos/actions/checkout/commits/refs/tags/v9.9.9 returned 500"
        ) && stderr.contains("to the commits of their latest releases"),
        "{stderr}"
    );
    assert_no_oakum_files(&root);
}

/// The flags only shape what prints: naming the default token prints the
/// default workflow, a named secret and the App each say what they still need,
/// and a rerun, which prints no workflow, refuses them rather than drop them.
#[test]
fn the_token_flags_shape_the_printed_workflow_and_say_what_it_needs() {
    let default = temp_repo("token-default");
    let named_default = temp_repo("token-github-token");
    let plain = init(&default);
    let named = init_args(&named_default, &["--token", "GITHUB_TOKEN"]);
    assert_eq!(
        support::scaffolded_workflow(&String::from_utf8_lossy(&named.stdout)),
        support::scaffolded_workflow(&String::from_utf8_lossy(&plain.stdout)),
    );

    let named = temp_repo("token-named");
    let output = init_args(&named, &["--token", "RELEASE_PAT"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert_eq!(
        stdout
            .matches("GITHUB_TOKEN: ${{ secrets.RELEASE_PAT || github.token }}")
            .count(),
        3,
        "{stdout}"
    );
    assert!(
        stdout.contains("next: the printed workflow reads the `RELEASE_PAT` secret"),
        "{stdout}"
    );
    assert!(
        stdout.contains("oakum workflow --token RELEASE_PAT > oakum.yml.new"),
        "the save step prints the same workflow: {stdout}"
    );

    let app = temp_repo("token-app");
    let output = init_args(&app, &["--app"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert_eq!(
        stdout
            .matches(&format!(
                "uses: actions/create-github-app-token@{APP_TOKEN_PIN}"
            ))
            .count(),
        3,
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "next: the printed workflow mints a GitHub App token, which needs the App installed \
             on this repository and its client ID and private key stored as the `APP_CLIENT_ID` \
             and `APP_PRIVATE_KEY` secrets"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("oakum workflow --app > oakum.yml.new"),
        "{stdout}"
    );

    for flags in [&["--app"][..], &["--token", "RELEASE_PAT"][..]] {
        let rerun = init_args(&app, flags);
        let stderr = String::from_utf8_lossy(&rerun.stderr);
        assert_eq!(rerun.status.code(), Some(1), "{flags:?}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "`{}` shapes the workflow `init` prints, and a repository oakum already manages gets none; run without it, and `oakum workflow {}` prints the workflow",
                flags[0],
                flags.join(" ")
            )),
            "{stderr}"
        );
    }
    let rerun = init(&app);
    assert_eq!(
        rerun.status.code(),
        Some(0),
        "the control: a rerun without a flag"
    );
}

#[test]
fn check_step_identifies_the_version_pr_by_repository_not_just_branch_name() {
    let root = temp_repo("guard");
    let output = init(&root);
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(support::SCAFFOLDED_VERSION_PR_SKIP),
        "{stdout}"
    );
}

/// `SCAFFOLDED_VERSION_PR_SKIP` pins the bytes; this reads them as GitHub
/// will. The folded `if: >-` is one value only while every continuation line
/// keeps its indentation — the drift that once turned the same guard in
/// `ci.yml` into a three-line expression, which no substring notices.
#[test]
fn the_printed_workflow_parses_and_folds_the_check_guard_into_one_line() {
    let root = temp_repo("parse");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let workflow = support::scaffolded_workflow(&stdout);
    let value: serde_json::Value = serde_saphyr::from_str(workflow)
        .unwrap_or_else(|err| panic!("the workflow is not YAML: {err}\n{workflow}"));
    let jobs = value["jobs"]
        .as_object()
        .unwrap_or_else(|| panic!("`jobs` is not a mapping:\n{workflow}"));
    for name in ["check", "post", "version", "release"] {
        assert!(
            jobs.get(name).is_some_and(|job| job["steps"].is_array()),
            "job `{name}` has no `steps` sequence:\n{workflow}"
        );
    }
    assert_eq!(jobs["post"]["needs"], "check", "{workflow}");
    let guard = jobs["check"]["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|step| step["run"] == "oakum check --strict")
        .and_then(|step| step["if"].as_str())
        .unwrap_or_else(|| panic!("no `oakum check --strict` step with an `if`:\n{workflow}"));
    assert!(
        !guard.contains('\n'),
        "the check guard folded into more than one line: {guard:?}"
    );
    assert!(
        guard.contains("github.head_ref") && guard.contains("head.repo.full_name"),
        "the check guard lost a term: {guard:?}"
    );
}

#[test]
fn dev_engines_package_manager_also_omits_the_version_input() {
    let root = temp_repo("npm-dev-engines");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"demo\", \"version\": \"0.1.0\", \"devEngines\": {\"packageManager\": {\"name\": \"pnpm\", \"version\": \"10\"}}}\n",
    )
    .expect("package.json");
    pnpm_workspace(&root);
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout
            .matches(&format!(
                "pnpm/action-setup@{PNPM_SETUP_PIN}\n{NPM_INSTALL_STEP}"
            ))
            .count(),
        4,
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn a_dev_engines_array_range_is_the_version_input() {
    let root = temp_repo("npm-dev-engines-range");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"demo\", \"version\": \"0.1.0\", \"devEngines\": {\"packageManager\": [{\"name\": \"pnpm\", \"version\": \">=10 <12\"}]}}\n",
    )
    .expect("package.json");
    pnpm_workspace(&root);
    let shim_dir = support::tools::path_shim(
        &root,
        "pnpm",
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'asked for its version' >&2; exit 1; fi\nexec {} \"$@\"\n",
            support::tools::ambient_tool("pnpm").display()
        ),
    );
    let server = mock_action_pins();
    let output = oakum(&root)
        .args(["init"])
        .env("PATH", path_prefixed_by(&shim_dir))
        .env("GITHUB_API_URL", server.base_url())
        .output()
        .expect("oakum init");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout
            .matches("        with:\n          version: \">=10 <12\"\n")
            .count(),
        4,
        "{stdout}"
    );
    assert!(!root.join("pnpm-lock.yaml").exists());
}

#[test]
fn an_empty_dev_engines_version_refuses_before_init_writes() {
    let root = temp_repo("npm-dev-engines-empty");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"demo\", \"version\": \"0.1.0\", \"devEngines\": {\"packageManager\": [{\"name\": \"pnpm\", \"version\": \"\"}]}}\n",
    )
    .expect("package.json");
    pnpm_workspace(&root);
    let output = init(&root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("gives pnpm an empty version"), "{stderr}");
    assert_no_oakum_files(&root);
    assert!(!root.join("pnpm-lock.yaml").exists(), "{stderr}");
}

/// The shim fails `pnpm --version`, so a green run means pnpm was never asked.
#[cfg(unix)]
#[test]
fn a_dev_engines_array_passes_its_exact_pnpm_as_the_version_input() {
    let root = temp_repo("npm-dev-engines-array");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"demo\", \"version\": \"0.1.0\", \"devEngines\": {\"packageManager\": [{\"name\": \"pnpm\", \"version\": \"10.34.5\"}]}}\n",
    )
    .expect("package.json");
    pnpm_workspace(&root);
    let shim_dir = support::tools::path_shim(
        &root,
        "pnpm",
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'asked for its version' >&2; exit 1; fi\nexec {} \"$@\"\n",
            support::tools::ambient_tool("pnpm").display()
        ),
    );
    let server = mock_action_pins();
    let output = oakum(&root)
        .args(["init"])
        .env("PATH", path_prefixed_by(&shim_dir))
        .env("GITHUB_API_URL", server.base_url())
        .output()
        .expect("oakum init");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout
            .matches("        with:\n          version: 10.34.5\n")
            .count(),
        4,
        "{stdout}"
    );
    assert!(!root.join("pnpm-lock.yaml").exists());
}

/// The action reads `packageManager` itself and refuses a `version` input
/// that disagrees with it.
#[test]
fn package_manager_wins_over_a_dev_engines_array() {
    let root = temp_repo("npm-package-manager-and-array");
    let probe = support::command_on_path("pnpm")
        .arg("--version")
        .current_dir(&root)
        .output()
        .expect("pnpm --version");
    assert!(probe.status.success(), "{probe:?}");
    let running = String::from_utf8(probe.stdout).expect("utf-8");
    fs::write(
        root.join("package.json"),
        format!(
            "{{\"name\": \"demo\", \"version\": \"0.1.0\", \"packageManager\": \"pnpm@{}\", \"devEngines\": {{\"packageManager\": [{{\"name\": \"pnpm\", \"version\": \"10.34.5\"}}]}}}}\n",
            running.trim()
        ),
    )
    .expect("package.json");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.matches("        with:\n          version: ").count(),
        0,
        "{stdout}"
    );
}

#[test]
fn manifests_action_setup_cannot_read_a_version_from_still_get_the_input() {
    for (label, manifest) in [
        (
            "bare",
            r#"{"name": "demo", "version": "0.1.0", "packageManager": "pnpm"}"#,
        ),
        (
            "at",
            r#"{"name": "demo", "version": "0.1.0", "packageManager": "pnpm@"}"#,
        ),
        (
            "engines-null",
            r#"{"name": "demo", "version": "0.1.0", "devEngines": {"packageManager": null}}"#,
        ),
        (
            "engines-no-version",
            r#"{"name": "demo", "version": "0.1.0", "devEngines": {"packageManager": {"name": "pnpm"}}}"#,
        ),
    ] {
        let root = temp_repo(&format!("npm-undeclared-{label}"));
        fs::write(root.join("package.json"), format!("{manifest}\n")).expect("package.json");
        pnpm_workspace(&root);
        let output = init(&root);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{label}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            stdout.matches("        with:\n          version: ").count(),
            4,
            "{label}: {stdout}"
        );
    }
}

#[test]
fn an_unsupported_package_manager_is_refused() {
    for (label, declared) in [
        ("empty", r#""""#),
        ("other", r#""deno@2.0.0""#),
        ("number", "42"),
    ] {
        let root = temp_repo(&format!("npm-unsupported-{label}"));
        fs::write(
            root.join("package.json"),
            format!(r#"{{"name": "demo", "version": "0.1.0", "packageManager": {declared}}}"#),
        )
        .expect("package.json");
        let output = init(&root);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{label}: {stderr}");
        assert!(
            stderr.contains("oakum reads only pnpm, npm, Yarn and Bun workspaces"),
            "{label}: {stderr}"
        );
        assert!(!root.join(".changeset").exists(), "{label}: wrote config");
    }
}

#[cfg(unix)]
#[test]
fn pnpm_version_probe_failure_is_unverified_and_writes_nothing() {
    use std::process::Command;
    let root = temp_repo("npm-pnpm-version-shim");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"demo\", \"version\": \"0.1.0\"}\n",
    )
    .expect("package.json");
    pnpm_workspace(&root);
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v pnpm"])
            .output()
            .expect("which pnpm")
            .stdout,
    )
    .expect("utf-8");
    let shim_dir = root.parent().expect("parent").join(format!(
        "{}-shim",
        root.file_name().expect("name").to_string_lossy()
    ));
    fs::create_dir_all(&shim_dir).expect("shim dir");
    support::tools::install_executable(
        &shim_dir.join("pnpm"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'ERR_PNPM_BROKEN explanation' >&2; exit 0; fi\nexec {real} \"$@\"\n",
            real = real.trim()
        ),
    );
    let path = path_prefixed_by(&shim_dir);
    let server = mock_action_pins();
    let output = oakum(&root)
        .args(["init"])
        .env("PATH", &path)
        .env("GITHUB_API_URL", server.base_url())
        .output()
        .expect("oakum init");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unverified: pnpm version for the workflow: `pnpm --version` printed nothing (stderr: ERR_PNPM_BROKEN explanation)"),
        "{stderr}"
    );
    assert!(stderr.contains("fix pnpm on PATH"), "{stderr}");
    assert_no_oakum_files(&root);
}

/// A schema `init` may not read is not stale: it is refused, unverified,
/// before anything is written.
#[cfg(unix)]
#[test]
fn an_unreadable_schema_is_not_replaced() {
    use crate::support::fixture::Sealed;
    let root = temp_repo("unreadable-schema");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    let schema = root.join(".changeset/_schema.json");
    fs::write(&schema, oakum::config::schema_json()).expect("schema");
    let output = {
        let _sealed = Sealed::set(&schema, 0o000);
        init(&root)
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stdout}{stderr}");
    assert!(stderr.contains(".changeset/_schema.json"), "{stderr}");
    assert!(!stdout.contains("replaced"), "{stdout}");
    assert!(!root.join(".changeset/_config.toml").exists(), "{stdout}");
}

#[test]
fn a_stale_schema_is_replaced_and_said_so() {
    let root = temp_repo("stale-schema");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(root.join(".changeset/_schema.json"), "{\"stale\": true}\n").expect("schema");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("replaced .changeset/_schema.json"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("created .changeset/_schema.json"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "remove `.changeset/_schema.json`, `.changeset/README.md`, and `.changeset/_config.toml` to uninstall"
        ),
        "{stdout}"
    );
}

#[test]
fn a_stray_staging_file_is_reported_and_init_continues() {
    let root = temp_repo("staging-file");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(
        root.join(".changeset/._config.toml.oakum-write.4242.123456.0"),
        "partial",
    )
    .expect("staging file");
    let output = init(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "`.changeset/._config.toml.oakum-write.4242.123456.0` is an oakum staging file; if no oakum run is in progress, remove it"
        ),
        "{stdout}"
    );
    assert!(config_path(&root).is_file());
}

#[test]
fn a_stray_staging_file_is_reported_when_already_initialized() {
    let root = temp_repo("staging-file-again");
    let first = init(&root);
    assert!(first.status.success());
    fs::write(
        root.join(".changeset/._schema.json.oakum-write.4242.123456.0"),
        "partial",
    )
    .expect("staging file");
    let output = init(&root);
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "`.changeset/._schema.json.oakum-write.4242.123456.0` is an oakum staging file"
        ),
        "{stdout}"
    );
    assert!(stdout.contains("already initialized"), "{stdout}");
}

#[test]
fn a_changeset_that_is_a_file_names_the_listing_failure() {
    let root = temp_repo("changeset-is-a-file");
    fs::write(root.join(".changeset"), "not a directory\n").expect("file");
    let output = init(&root);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to read `.changeset`"),
        "the listing failure is named, not swallowed: {stderr}"
    );
}

/// `init` writes `private-packages` off, so a workspace whose packages are all
/// private gets a config `check` then refuses. Saying so where the config was
/// written beats letting the next command be the one to mention it.
#[test]
fn init_on_an_all_private_workspace_says_the_config_manages_nothing() {
    let root = temp_repo("init-all-private");
    fs::write(
        root.join("package.json"),
        "{\n  \"name\": \"demo\",\n  \"version\": \"0.1.0\",\n  \"private\": true\n}\n",
    )
    .expect("package.json");
    let output = init(&root);
    assert!(output.status.success(), "init still writes its files");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("every selected package is private"),
        "names the state it just wrote: {stderr}"
    );
    assert!(
        stderr.contains("private-packages.version = true"),
        "and names the fix: {stderr}"
    );
}

/// The guidance is about the config on disk, not about stdout, so a reader
/// who went away does not cost the caller the line that names the fix.
#[test]
fn the_all_private_guidance_survives_a_refused_stdout() {
    let root = temp_repo("init-all-private-dead-stdout");
    fs::write(
        root.join("package.json"),
        "{\n  \"name\": \"demo\",\n  \"version\": \"0.1.0\",\n  \"private\": true\n}\n",
    )
    .expect("package.json");
    let server = mock_action_pins();
    let writer = support::dead_stdout();
    let output = oakum(&root)
        .args(["init"])
        .env("GITHUB_API_URL", server.base_url())
        .stdout(writer)
        .output()
        .expect("oakum init");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("private-packages.version = true"),
        "the fix is named beside the refusal: {stderr}"
    );
}
