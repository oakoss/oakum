//! `oakum migrate` (`okm-de5`).

use crate::support;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Output;
use std::process::{Command, Stdio};
#[cfg(unix)]
use support::fixture::git_env;
use support::fixture::{
    cargo_package, commit, git_repo, mock_action_pins, oakum, private_workspace,
    tag_members_at_version, Fixture, CHECKOUT_PIN, PNPM_SETUP_PIN,
};
use support::repo_files::{write_install_pin, BINARY_VERSION};
use support::repo_state::RepoState;
use support::tools::hermetic_path;
#[cfg(unix)]
use support::tools::install_executable;
#[cfg(unix)]
use support::tools::{path_shim, HERMETIC_TOOLS};

use httpmock::prelude::*;

/// A real repository, so a look that reaches git answers about this fixture
/// rather than failing. A bare `.git` directory here is caught only by
/// `the_ordinary_fixture_reaches_a_real_tag`: every other assertion in this
/// file is a `contains`, and a failed git read passes one (`okm-404.29`).
fn temp_repo(label: &str) -> Fixture {
    git_repo("migrate", label)
}

/// `oakum migrate` under a hermetic PATH (`okm-404.49`): the fixture decides
/// which tools the child can find, not the machine.
fn migrate_command(root: &Fixture) -> Command {
    let mut command = oakum(root);
    command
        .arg("migrate")
        .env("PATH", hermetic_path(root, None));
    command
}

fn migrate(root: &Fixture) -> std::process::Output {
    let server = mock_action_pins();
    migrate_command(root)
        .arg("--yes")
        .env("GITHUB_API_URL", server.base_url())
        .output()
        .expect("oakum migrate")
}

fn migrate_args(root: &Fixture, args: &[&str]) -> std::process::Output {
    let server = mock_action_pins();
    migrate_command(root)
        .args(args)
        .env("GITHUB_API_URL", server.base_url())
        .output()
        .expect("oakum migrate")
}

/// Runs `oakum migrate` on a pseudo-TTY via python3. Sends `answer` when the
/// confirmation prompt appears; pass `None` when the run should not prompt.
#[cfg(unix)]
fn migrate_on_tty(
    root: &Fixture,
    api_url: &str,
    migrate_args: &[&str],
    answer: Option<&str>,
) -> Output {
    migrate_on_tty_touching(root, api_url, migrate_args, answer, None, false)
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum Touch<'a> {
    Write(&'a Path, &'a str),
    Directory(&'a Path),
}

/// Like [`migrate_on_tty`], applying `touch_before_answer` once the prompt is
/// up and before the answer goes in, to exercise the look `migrate` takes
/// again after the prompt. `dead_stderr` hands the child a pipe whose reader
/// is already gone, so the prompt's write is refused; stdin stays a pty so the
/// prompt is attempted.
#[cfg(unix)]
fn migrate_on_tty_touching(
    root: &Fixture,
    api_url: &str,
    migrate_args: &[&str],
    answer: Option<&str>,
    touch_before_answer: Option<Touch<'_>>,
    dead_stderr: bool,
) -> Output {
    const SCRIPT: &str = r#"
import errno
import os
import pty
import select
import subprocess
import sys

def read_pty(master):
    try:
        return os.read(master, 4096)
    except OSError as err:
        if err.errno == errno.EIO:
            return b""
        raise

def dead_pipe():
    r, w = os.pipe()
    os.close(r)
    return w

dead_stderr = sys.argv[5] == "1"
cmd = [sys.argv[1], "migrate", *sys.argv[6:]]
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
answer = sys.argv[3]
while True:
    ready, _, _ = select.select([master], [], [], 15)
    if not ready:
        break
    chunk = read_pty(master)
    if not chunk:
        break
    output += chunk
    if answer and b"Apply these changes?" in output:
        touch = os.environ.get("OAKUM_TEST_TOUCH_PATH")
        if touch:
            with open(touch, "w") as handle:
                handle.write(os.environ.get("OAKUM_TEST_TOUCH_BODY", ""))
        swap = os.environ.get("OAKUM_TEST_TOUCH_DIR")
        if swap:
            os.remove(swap)
            os.mkdir(swap)
        os.write(master, answer.encode())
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
    command.env("PATH", hermetic_path(root, None));
    command
        .arg("-c")
        .arg(SCRIPT)
        .arg(env!("CARGO_BIN_EXE_oakum"))
        .arg(root)
        .arg(answer.unwrap_or(""))
        .arg(api_url)
        .arg(if dead_stderr { "1" } else { "0" });
    for arg in migrate_args {
        command.arg(arg);
    }
    match touch_before_answer {
        Some(Touch::Write(path, body)) => {
            command
                .env("OAKUM_TEST_TOUCH_PATH", path)
                .env("OAKUM_TEST_TOUCH_BODY", body);
        }
        Some(Touch::Directory(path)) => {
            command.env("OAKUM_TEST_TOUCH_DIR", path);
        }
        None => {}
    }
    command.output().expect("python3 pty migrate")
}

fn config_path(root: &Path) -> PathBuf {
    root.join(".changeset/_config.toml")
}

/// The property every `migrate` fixture rests on: the child's PATH holds only
/// what the fixture built, so a release tool installed on the machine cannot
/// reach it. Asserted on the PATH's shape rather than on the
/// machine's tools, so it fails the same way on a host with nothing installed.
#[cfg(unix)]
#[test]
fn the_hermetic_path_carries_nothing_from_the_machine() {
    let root = temp_repo("hermetic-path");
    let path = hermetic_path(&root, None);
    let entries: Vec<PathBuf> = std::env::split_paths(&path).collect();
    assert!(
        !entries.is_empty() && entries.iter().all(|dir| dir.starts_with(root.container())),
        "every entry must be inside the fixture container: {entries:?}"
    );
    let bin = &entries[0];
    let mut linked: Vec<String> = fs::read_dir(bin)
        .unwrap_or_else(|err| panic!("read {}: {err}", bin.display()))
        .map(|entry| {
            entry
                .unwrap_or_else(|err| panic!("entry of {}: {err}", bin.display()))
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    linked.sort_unstable();
    assert!(
        linked
            .iter()
            .all(|name| HERMETIC_TOOLS.contains(&name.as_str())),
        "the hermetic bin carries more than the named tools: {linked:?}"
    );
    for required in ["git", "cargo", "sh"] {
        assert!(
            linked.iter().any(|name| name == required),
            "{required} missing: {linked:?}"
        );
    }
    let probe = Command::new("sh")
        .args([
            "-c",
            "command -v git && command -v cargo && \
             ! command -v bumpy && ! command -v changeset && ! command -v knope",
        ])
        .env("PATH", &path)
        .output()
        .expect("sh");
    assert!(
        probe.status.success(),
        "git and cargo resolve, the source tools do not:\n{}{}",
        String::from_utf8_lossy(&probe.stdout),
        String::from_utf8_lossy(&probe.stderr)
    );
}

/// Default fixtures have no runnable source tool → writes kept, exit unverified.
///
/// The code is `2`, not merely non-zero: a migration that applied and could not
/// be verified is the outcome `1` would hide behind a migration that failed.
fn assert_migrate_unverified_kept(output: &std::process::Output, root: &Path) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}{stderr}");
    assert_eq!(
        output.status.code(),
        Some(2),
        "expected the unverified exit code; stdout={stdout}\nstderr={stderr}"
    );
    assert!(
        combined.contains("unverified"),
        "output must name unverified: {combined}"
    );
    assert!(
        combined.contains("source-tool before-plan unavailable")
            || combined.contains("no packages discovered"),
        "{combined}"
    );
    assert!(
        combined.contains("will exit unverified")
            || combined.contains("plan comparison skipped: no packages discovered"),
        "{combined}"
    );
    // Banner alone is not load-bearing; resolve_before_proof prints it before conclude.
    if combined.contains("will exit unverified") {
        assert!(
            combined.contains("source-tool before-plan unavailable"),
            "Simulated path must fail with unavailable, not only the banner: {combined}"
        );
    }
    assert!(
        config_path(root).is_file(),
        "migrate must keep writes on unverified fallback"
    );
}

#[test]
fn nothing_to_migrate_names_init() {
    let root = temp_repo("empty");
    let output = migrate(&root);
    // A refusal, not an unverified outcome: nothing was written and nothing
    // went unlooked-at, so this is the code an unverified run must not share.
    assert_eq!(output.status.code(), Some(1));
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("oakum init"), "{err}");
    assert!(!config_path(&root).exists());
}

#[test]
fn quoted_unscoped_keys_are_rewritten() {
    let root = temp_repo("quoted");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog", "access": "public"}"#,
    )
    .expect("config");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let body = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert_eq!(body, "---\ncore: minor\n---\nnote\n");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("pending:"), "{stdout}");
    assert!(stdout.contains("leave `access` behind"), "{stdout}");
    assert!(stdout.contains("not carried over: `access`"), "{stdout}");
    assert!(stdout.contains("leave `changelog` behind"), "{stdout}");
    assert!(stdout.contains("rewrote .changeset/feat.md"), "{stdout}");
    assert!(stdout.contains("remaining"), "{stdout}");
    assert!(
        stdout.contains("- publish: `oakum release` only tags and creates the GitHub release"),
        "{stdout}"
    );
    assert!(
        stdout.contains("- the version PR opens on branch `oakum/version-packages`"),
        "{stdout}"
    );
    assert!(
        stdout.contains("plan comparison: 1 package(s) planned by the oakum simulation and by oakum; match (unverified: changesets did not run)"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "remove `.changeset/_schema.json`, `.changeset/README.md`, and `.changeset/_config.toml` to uninstall"
        ),
        "{stdout}"
    );
    // Printed after the writes, the wizard could set nothing.
    assert!(!stdout.contains("--interactive"), "{stdout}");
    assert_eq!(
        stdout
            .matches(&format!("actions/checkout@{CHECKOUT_PIN}"))
            .count(),
        4,
        "{stdout}"
    );
    assert!(!stdout.contains("actions/checkout@v4"), "{stdout}");
    let config = fs::read_to_string(config_path(&root)).expect("oakum config");
    assert!(config.contains("versioning = \"semver\""), "{config}");
    // `okm-404.9`: the non-default, and below 1.0.0 the most consequential line
    // in the file. The plan names it and the reason, against the same config the
    // write produces — a printed value the file does not carry would be worse
    // than the silence it replaces.
    assert!(
        stdout.contains("  write `versioning = \"semver\"` (changesets takes 0.1.3 to 1.0.0, and renumbering an established release line is not a migration's job; oakum's own default is `zero-major`)"),
        "{stdout}"
    );
    assert!(root.join(".changeset/config.json").is_file());
    let readme = fs::read_to_string(root.join(".changeset/README.md")).expect("readme");
    support::assert_shipped_changeset_readme(&readme);
}

/// The install pin is the version (ADR-0038); a key nothing reads would only
/// earn the deprecation warning on the next command.
#[test]
fn migrate_writes_no_tool_version() {
    let root = temp_repo("no-tool-version");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("oakum config");
    assert!(!config.contains("tool-version"), "{config}");
}

#[test]
fn checkout_lookup_failure_is_unverified_and_writes_nothing() {
    let root = temp_repo("checkout-500");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/repos/actions/checkout/releases/latest");
        then.status(500);
    });
    let output = migrate_command(&root)
        .arg("--yes")
        .env("GITHUB_API_URL", server.base_url())
        .output()
        .expect("oakum migrate");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(
        stderr.contains("/repos/actions/checkout/releases/latest"),
        "{stderr}"
    );
    assert!(stderr.contains("500"), "{stderr}");
    assert!(!config_path(&root).exists());
    assert!(!root.join(".changeset/_schema.json").exists());
    assert!(!root.join(".changeset/README.md").exists());
    let body = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert_eq!(body, "---\n\"core\": minor\n---\nnote\n");
}

/// A `knope.toml` that exists and cannot be read used to fall back to the
/// `release` workflow silently, and that workflow's output then became the
/// before-plan. A divergence from it reported `the release plan changed` at
/// exit 1 — the code reserved for a verified finding — on evidence produced by
/// a guess about which workflow the repository declares.
#[cfg(unix)]
#[test]
fn an_unreadable_knope_config_is_unverified_rather_than_a_guessed_workflow() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_repo("knope-unreadable");
    cargo_package(&root, "core", "0.1.0");
    let config = root.join("knope.toml");
    fs::write(&config, "[workflows.prepare-release]\n").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": patch\n---\nnote\n",
    )
    .expect("bump");
    commit(&root, "seed");
    // A shim, so the run reaches the workflow-name read rather than stopping at
    // the binary lookup. Without one this passes only where knope happens to be
    // installed — measured: green on a machine with knope 0.23.0 on PATH, red on
    // CI, which has none.
    let shim_dir = path_shim(&root, "knope", "#!/bin/sh\nexit 0\n");
    fs::set_permissions(&config, fs::Permissions::from_mode(0o000)).expect("chmod");

    let output = migrate_with_path(&root, &shim_dir);
    fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).expect("restore");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("could not read `knope.toml`"),
        "the reason names the file oakum could not read: {stdout}"
    );
    assert!(
        !stdout.contains("before-plan from knope"),
        "a guess is not a before-plan: {stdout}"
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "unverified, not a finding: {stdout}{stderr}"
    );
}

#[test]
fn knope_sets_zero_major_and_warns_about_readme() {
    let root = temp_repo("knope");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": patch\n---\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("config");
    let bump = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert_eq!(bump, "---\ncore: patch\n---\n");
    assert!(config.contains("versioning = \"zero-major\""), "{config}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "  write `versioning = \"zero-major\"` (knope holds a breaking change below 1.0.0)"
        ),
        "{stdout}"
    );
    assert!(stdout.contains("knope.toml"), "{stdout}");
    assert!(stdout.contains("aborts knope"), "{stdout}");
    assert!(!stdout.contains("remove .changeset/"), "{stdout}");
    assert!(
        stdout.contains("- check any commit or CI gate that reads `.changeset/*.md`"),
        "{stdout}"
    );
    assert!(root.join("knope.toml").is_file());
}

/// `migrate` writes its files and then delivers the records and the workflow.
/// With nobody to receive them every write still happens and the run exits
/// unverified naming each line that never arrived. The plan comparison runs
/// first and passes here, so the refusal is the only verdict; a comparison
/// that fails outranks it, as it outranks the gate look.
#[cfg(unix)]
#[test]
fn a_record_nobody_can_receive_is_not_success() {
    let root = temp_repo("dead-stdout");
    cargo_package(&root, "core", "1.0.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\ncore: patch\n---\nnote\n",
    )
    .expect("bump");
    let shim_dir = path_shim(
        &root,
        "changeset",
        r#"#!/bin/sh
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf '%s\n' '{"releases":[{"name":"core","type":"patch","oldVersion":"1.0.0","newVersion":"1.0.1"}]}' > "$out"
exit 0
"#,
    );
    let output = migrate_with_path_stdout(&root, &shim_dir, support::dead_stdout());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains(
            "unverified: migrated files were kept; the record `created .changeset/_schema.json` and, after it,"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("the record `created .changeset/_config.toml`, the workflow to paste, the uninstall line could not be delivered to stdout"),
        "the owned files are still written after the refusal, and the workflow is named with them: {stderr}"
    );
    assert!(
        !stderr.contains("before-plan"),
        "the comparison passed, so the refused record is the verdict: {stderr}"
    );
    assert!(
        config_path(&root).is_file(),
        "the config landed before the refusal"
    );
}

/// A plan comparison that could not run and a refused record are the same
/// class: one verdict names both, so a caller with an empty stdout still
/// learns that the files were written.
#[test]
fn a_refused_record_joins_an_unverified_comparison() {
    let root = temp_repo("dead-stdout-no-source-tool");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": patch\n---\n",
    )
    .expect("bump");
    let server = mock_action_pins();
    let writer = support::dead_stdout();
    let output = migrate_command(&root)
        .arg("--yes")
        .env("GITHUB_API_URL", server.base_url())
        .stdout(writer)
        .output()
        .expect("oakum migrate");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("source-tool before-plan unavailable")
            && stderr.contains("; and the record `rewrote .changeset/feat.md`"),
        "one verdict, both causes: {stderr}"
    );
    assert_eq!(stderr.matches("unverified:").count(), 1, "{stderr}");
    assert!(config_path(&root).is_file());
}

#[test]
fn knope_plus_scoped_package_refuses_and_writes_nothing() {
    let root = temp_repo("scoped-knope");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"@oakum/cli\": minor\n---\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("@oakum/cli"), "{err}");
    assert!(err.contains("knope.toml"), "{err}");
    assert!(!config_path(&root).exists());
    assert!(!root.join(".changeset/_schema.json").exists());
    assert!(!root.join(".changeset/README.md").exists());
    let body = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert!(body.contains("\"@oakum/cli\""), "{body}");
}

#[test]
fn already_migrated_is_idempotent() {
    let root = temp_repo("again");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\n",
    )
    .expect("bump");
    fs::write(root.join(".changeset/config.json"), "{}").expect("json");
    let first = migrate(&root);
    assert_migrate_unverified_kept(&first, &root);
    let bump_before = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert_eq!(bump_before, "---\ncore: minor\n---\n");
    let config_before = fs::read_to_string(config_path(&root)).expect("config");
    let output = migrate(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("already migrated"), "{stdout}");
    assert!(
        stdout.contains("already migrated\nremaining: no oakum install pin"),
        "a rerun still names the pin: {stdout}"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/feat.md")).expect("bump"),
        bump_before
    );
    assert_eq!(
        fs::read_to_string(config_path(&root)).expect("config"),
        config_before
    );
}

#[test]
fn already_migrated_refuses_a_missing_template_file() {
    let root = temp_repo("missing-tpl");
    fs::create_dir(root.join(".changeset")).expect("dir");
    let body = "tag-format = { file = \"notes.md\" }\n";
    fs::write(config_path(&root), body).expect("config");
    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "missing template file must fail: stdout={stdout} stderr={err}"
    );
    assert!(err.contains("failed to resolve template"), "{err}");
    assert!(err.contains("tag-format"), "{err}");
    assert!(!stdout.contains("already migrated"), "{stdout}");
    assert_eq!(
        fs::read_to_string(config_path(&root)).expect("config"),
        body
    );
    assert!(!root.join(".changeset/_schema.json").exists());
}

#[test]
fn versioning_flag_overrides_inference() {
    let root = temp_repo("override");
    fs::write(root.join("knope.toml"), "").expect("knope");
    let output = migrate_args(&root, &["--versioning", "semver", "--yes"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(config.contains("versioning = \"semver\""), "{config}");
}

#[test]
fn instruction_file_is_warned() {
    let root = temp_repo("agents");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/AGENTS.md"), "notes\n").expect("agents");
    let output = migrate(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("AGENTS.md"), "{stdout}");
    assert!(
        stdout.contains("aborts knope") || stdout.contains("`AGENTS.md`"),
        "{stdout}"
    );
    // Before the plan, which is where a reader can still act on it. Nothing
    // pinned the position, so moving the print after `pending:` passed the
    // whole suite.
    assert!(
        stdout.find("AGENTS.md").expect("the occupant line")
            < stdout.find("pending:").expect("the plan"),
        "{stdout}"
    );
}

#[test]
fn malformed_later_file_does_not_rewrite_earlier_files() {
    let root = temp_repo("partial");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/a.md"), "---\n\"core\": minor\n---\n").expect("a");
    fs::write(root.join(".changeset/b.md"), "not a bump file\n").expect("b");
    let output = migrate(&root);
    assert!(!output.status.success());
    let body = fs::read_to_string(root.join(".changeset/a.md")).expect("a");
    assert!(body.contains("\"core\""), "{body}");
    assert!(!config_path(&root).exists());
}

#[test]
fn knope_with_none_level_refuses() {
    let root = temp_repo("knope-none");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/feat.md"), "---\ncore: none\n---\n").expect("bump");
    let output = migrate(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("a `none` entry is unsafe while knope.toml is present"),
        "{err}"
    );
    assert!(!config_path(&root).exists());
}

#[test]
fn changesets_none_level_is_preserved() {
    let root = temp_repo("changesets-none");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/cover.md"),
        "---\n\"core\": none\n---\ncovered without a release\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let body = fs::read_to_string(root.join(".changeset/cover.md")).expect("bump");
    assert_eq!(body, "---\ncore: none\n---\ncovered without a release\n");
    assert!(config_path(&root).is_file());
}

#[test]
fn bumpy_none_level_is_preserved() {
    let root = temp_repo("bumpy-none");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/cover.md"),
        "---\n\"core\": none\n---\ncovered without a release\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let body = fs::read_to_string(root.join(".changeset/cover.md")).expect("copied");
    assert_eq!(body, "---\ncore: none\n---\ncovered without a release\n");
    assert!(root.join(".bumpy/cover.md").is_file());
    assert!(config_path(&root).is_file());
}

#[test]
fn changesets_empty_frontmatter_is_preserved() {
    let root = temp_repo("changesets-empty");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/empty.md"),
        "---\n---\nintentionally releaseless\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let body = fs::read_to_string(root.join(".changeset/empty.md")).expect("bump");
    assert_eq!(body, "---\n---\nintentionally releaseless\n");
    assert!(config_path(&root).is_file());
}

#[test]
fn bumpy_empty_frontmatter_is_preserved() {
    let root = temp_repo("bumpy-empty");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/empty.md"),
        "---\n---\nintentionally releaseless\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let body = fs::read_to_string(root.join(".changeset/empty.md")).expect("copied");
    assert_eq!(body, "---\n---\nintentionally releaseless\n");
    assert!(root.join(".bumpy/empty.md").is_file());
    assert!(config_path(&root).is_file());
}

#[test]
fn knope_with_empty_frontmatter_refuses() {
    let root = temp_repo("knope-empty");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/empty.md"), "---\n---\nnote\n").expect("empty");
    let output = migrate(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("empty frontmatter is unsafe while knope.toml is present"),
        "{err}"
    );
    assert!(!config_path(&root).exists());
}

/// Both source paths are probed on every migration, so one of them is normally
/// absent. Reporting that absence as a fault would tell every changesets user
/// a setting may have been dropped from a file that never existed — the
/// confusion this reporting exists to prevent, inverted.
#[test]
fn a_migration_with_no_stale_source_config_says_nothing_about_one() {
    let root = temp_repo("no-stale-source-config");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\ncore: minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stdout.contains("could not use") && !stderr.contains("could not use"),
        "an absent source config is not an unreadable one: stdout={stdout}\nstderr={stderr}"
    );
}

/// A broken symlink reports `NotFound` exactly as an absent file does. Reading
/// that as absence is the invariant's own failure: oakum looked, could not
/// resolve it, and would have said nothing while dropping whatever the target
/// set.
#[cfg(unix)]
#[test]
fn a_dangling_symlink_at_a_source_config_is_reported_not_read_as_absent() {
    let root = temp_repo("dangling-source-config");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    std::os::unix::fs::symlink("./nope.json", root.join(".changeset/config.json"))
        .expect("dangling symlink");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\ncore: minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "`.changeset/config.json` is a symlink to `./nope.json`, which does not exist"
        ),
        "names what it found rather than treating it as absent: {stderr}"
    );
}

/// Without a pin every writer refuses, so a reader who installed globally
/// would meet that refusal with the migration already applied.
#[test]
fn migrate_lists_the_pin_step_first() {
    let root = temp_repo("unpinned-remaining-step");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\ncore: minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    // The workflow printed below installs oakum at a version, which `check`
    // reads as the pin, so the step names that line rather than a second pin.
    assert!(
        stdout.contains(&format!(
            "remaining (oakum does not perform these):\n\
             - no oakum install pin yet; `tool: oakum@{BINARY_VERSION}` in the printed workflow \
             is the pin: commit the workflow under `.github/workflows/`\n"
        )),
        "the pin step leads the remaining steps: {stdout}"
    );
    assert!(!stdout.contains("cargo binstall"), "{stdout}");
    assert!(
        !stdout.contains("pnpm add -D"),
        "and not the other ecosystem's, which this repository cannot run: {stdout}"
    );
}

/// The workflow this same run prints installs through npm, so a pin step
/// quoting `cargo binstall` would contradict it two screens down (`okm-404.8`).
#[test]
fn an_npm_workspace_is_told_to_pin_with_the_npm_command() {
    let root = temp_repo("unpinned-npm-remaining-step");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"demo\", \"version\": \"0.1.0\"}\n",
    )
    .expect("package.json");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    let output = migrate_args(&root, &["--yes"]);
    // No `changeset` on the hermetic PATH, so the run is kept unverified; the
    // remaining step under test is printed either way.
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!(
            "- the printed workflow runs `npm exec --offline -- oakum`, which needs `@oakoss/oakum` in \
             `package.json`: run `npm install -D -E @oakoss/oakum@{BINARY_VERSION}`"
        )),
        "quoting the npm command: {stdout}"
    );
    assert!(
        !stdout.contains("in the printed workflow is the pin"),
        "the npm workflow names no version, so it is not a pin: {stdout}"
    );
    assert!(
        !stdout.contains("cargo binstall"),
        "and not cargo's, which this repository cannot run: {stdout}"
    );
}

/// `migrate` prints the same workflow `init` does, so it takes the same flags,
/// and an already-migrated rerun, which prints none, refuses them.
#[test]
fn the_app_flag_shapes_the_printed_workflow_and_a_rerun_refuses_it() {
    let root = temp_repo("token-app");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    let output = migrate_args(&root, &["--yes", "--app"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(config_path(&root).is_file(), "{stdout}");
    assert!(
        stdout.contains("- the printed workflow mints a GitHub App token")
            && stdout.contains("`APP_CLIENT_ID` and `APP_PRIVATE_KEY` secrets"),
        "{stdout}"
    );
    assert!(
        stdout.contains("GITHUB_TOKEN: ${{ steps.app-token.outputs.token || github.token }}"),
        "{stdout}"
    );

    // A rerun restores a missing owned file; a refused one must not.
    fs::remove_file(root.join(".changeset/README.md")).expect("remove README");
    let rerun = migrate_args(&root, &["--yes", "--app"]);
    let stderr = String::from_utf8_lossy(&rerun.stderr);
    assert_eq!(rerun.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("`--app` shapes the workflow `migrate` prints"),
        "{stderr}"
    );
    assert!(!root.join(".changeset/README.md").exists(), "{stderr}");

    let rerun = migrate_args(&root, &["--yes"]);
    assert_eq!(
        rerun.status.code(),
        Some(0),
        "the control: a rerun without a flag"
    );
    assert!(root.join(".changeset/README.md").is_file());
}

/// A repository that already pins oakum is not told to pin it again.
#[test]
fn a_pinned_repository_is_not_told_to_pin_again() {
    let root = temp_repo("pinned-no-remaining-step");
    cargo_package(&root, "core", "0.1.0");
    fs::write(
        root.join(".mise.toml"),
        format!(
            "[tools]\n\"cargo:oakum\" = \"{}\"\n",
            env!("CARGO_PKG_VERSION")
        ),
    )
    .expect("mise pin");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\ncore: minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("remaining (oakum does not perform these):"),
        "the section the negative assertion depends on: {stdout}"
    );
    assert!(
        !stdout.contains("install pin"),
        "an existing pin needs no step: {stdout}"
    );
}

/// A converted note keeps its headings verbatim, so one `check --strict` will
/// refuse is a step `migrate` leaves, named as `check` names it.
#[test]
fn a_converted_note_with_a_section_heading_is_a_remaining_step() {
    // A bumpy note is named where it was written, not where it came from.
    for (label, source, note, listed) in [
        ("stray", ".changeset", "## Migration\n\nrun it\n", true),
        ("clean", ".changeset", "#### Migration\n\nrun it\n", false),
        ("bumpy", ".bumpy", "## Migration\n\nrun it\n", true),
    ] {
        let root = temp_repo(&format!("migrate-heading-{label}"));
        cargo_package(&root, "core", "0.1.0");
        fs::create_dir(root.join(source)).expect("dir");
        if source == ".bumpy" {
            fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
        } else {
            fs::write(
                root.join(".changeset/config.json"),
                r#"{"access": "public"}"#,
            )
            .expect("config");
        }
        fs::write(
            root.join(source).join("feat.md"),
            format!("---\ncore: minor\n---\n\n{note}"),
        )
        .expect("bump");
        let output = migrate(&root);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let Some((_, remaining)) = stdout.split_once("remaining (oakum does not perform these):")
        else {
            panic!("{label}: no remaining section: {stdout}");
        };
        assert_eq!(
            remaining.contains("\n- `.changeset/feat.md` has a heading at a changelog section's level (`## Migration`)")
                && remaining.contains("make it `####` or bold text"),
            listed,
            "{label}: {stdout}"
        );
    }
}

/// `check --strict` refuses a bump file naming a package the workspace lacks
/// before anything else, so that entry is a remaining step too, named where
/// the file was written.
#[test]
fn an_unknown_package_is_a_remaining_step() {
    for (source, written) in [
        (".changeset", ".changeset/feat.md"),
        (".bumpy", ".changeset/feat.md"),
    ] {
        let root = temp_repo(&format!("migrate-unknown{}", source.replace('.', "-")));
        cargo_package(&root, "core", "0.1.0");
        fs::create_dir(root.join(source)).expect("dir");
        if source == ".bumpy" {
            fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
        } else {
            fs::write(
                root.join(".changeset/config.json"),
                r#"{"access": "public"}"#,
            )
            .expect("config");
        }
        fs::write(
            root.join(source).join("feat.md"),
            "---\ncore: minor\nghost: patch\n---\n\nfix\n",
        )
        .expect("bump");
        let output = migrate(&root);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let Some((_, remaining)) = stdout.split_once("remaining (oakum does not perform these):")
        else {
            panic!("{source}: no remaining section: {stdout}");
        };
        assert!(
            remaining.contains(&format!(
                "\n- bump file `{written}` names package `ghost`, which is not in the workspace"
            )),
            "{source}: {stdout}"
        );
    }
}

/// A project pnpm lists with no `version` is in the workspace, so the step
/// asks for a version rather than telling the reader to drop the entry.
#[test]
fn an_unversioned_pnpm_project_is_asked_for_a_version() {
    let root = temp_repo("migrate-unknown-unversioned");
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
        ("a", "{\"name\":\"a\",\"version\":\"1.0.0\"}\n"),
        ("b", "{\"name\":\"b\"}\n"),
    ] {
        fs::create_dir_all(root.join("packages").join(name)).expect("dir");
        fs::write(
            root.join("packages").join(name).join("package.json"),
            manifest,
        )
        .expect("manifest");
    }
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\na: minor\nb: patch\n---\n\nfix\n",
    )
    .expect("bump");
    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Some((_, remaining)) = stdout.split_once("remaining (oakum does not perform these):")
    else {
        panic!("no remaining section: {stdout}");
    };
    assert!(
        remaining.contains(
            "names package `b`, which is not in the workspace; pnpm lists `b` with no `version`"
        ) && !remaining.contains("delete its line"),
        "{stdout}"
    );
}

/// A pin source oakum cannot read does not stop `migrate` from writing, and the
/// step names what could not be read rather than dropping it.
#[test]
fn an_unreadable_pin_source_still_gets_the_pin_step() {
    let root = git_repo("migrate", "pin-source-unreadable");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir_all(root.join(".github/workflows")).expect("workflows dir");
    fs::write(root.join(".github/workflows/release.yml"), "jobs: [\n").expect("bad yaml");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    commit(&root, "seed");
    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "remaining (oakum does not perform these):\n\
             - `.github/workflows/release.yml` is not valid YAML\n"
        ),
        "an unreadable pin source leads the remaining steps: {stdout}"
    );
}

/// An empty `knope.toml` migrates cleanly, so the exit reads only the pin.
fn knope_repo(label: &str) -> Fixture {
    let root = temp_repo(label);
    fs::write(root.join("knope.toml"), "").expect("knope");
    root
}

/// The writes still happen, but a look that failed must not exit like one that
/// found nothing, so the no-pin run is the control.
#[test]
fn unsettled_pins_let_migrate_write_and_exit_unverified() {
    let none = knope_repo("pin-none");
    let output = migrate(&none);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("- no oakum install pin yet"),
        "the control looked and found nothing"
    );

    let disagree = knope_repo("pins-disagree");
    write_install_pin(&disagree, BINARY_VERSION);
    fs::write(
        disagree.join(".mise.toml"),
        "[tools]\n\"github:oakoss/oakum\" = \"0.0.1\"\n",
    )
    .expect("mise pin");
    let invalid = knope_repo("pin-invalid-yaml");
    fs::create_dir_all(invalid.join(".github/workflows")).expect("workflows");
    fs::write(invalid.join(".github/workflows/release.yml"), "jobs: [\n").expect("bad yaml");
    for (root, said) in [
        (&disagree, "install pins disagree"),
        (
            &invalid,
            "`.github/workflows/release.yml` is not valid YAML",
        ),
    ] {
        let output = migrate(root);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{said}: {stderr}");
        assert!(config_path(root).is_file(), "{said}: files still written");
        assert!(
            stdout.contains(&format!(
                "remaining (oakum does not perform these):\n- {said}"
            )),
            "{stdout}"
        );
        assert!(
            !stdout.contains("in the printed workflow is the pin"),
            "{said}: not told to commit another pin: {stdout}"
        );
        assert!(
            stderr.contains(&format!("unverified: migrated files were kept; {said}")),
            "{stderr}"
        );

        let rerun = migrate(root);
        let stdout = String::from_utf8_lossy(&rerun.stdout);
        let stderr = String::from_utf8_lossy(&rerun.stderr);
        assert_eq!(rerun.status.code(), Some(2), "{said} rerun: {stderr}");
        assert!(
            stdout.contains(&format!("already migrated\nremaining: {said}")),
            "{stdout}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_dangling_pin_source_lets_migrate_write_and_exit_refused() {
    let root = knope_repo("pin-dangling");
    std::os::unix::fs::symlink("nowhere", root.join(".mise.toml")).expect("dangling");
    let output = migrate(&root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(config_path(&root).is_file(), "files still written");
    assert!(
        stderr.contains("`.mise.toml` is a symlink to `nowhere`, which does not exist"),
        "{stderr}"
    );
}

/// Most of this file's tests traverse the unread arm through a fake `.git`
/// without asserting it: replacing that arm with `NoTags` left the whole suite
/// green. Collapsing "we did not look" into "never released" needs an
/// assertion of its own.
#[test]
fn a_repository_whose_tags_cannot_be_read_says_so() {
    let root = git_repo("migrate", "tags-unreadable");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    commit(&root, "seed");
    // A file where git expects its directory: the read fails rather than
    // finding an empty history.
    fs::remove_dir_all(root.join(".git")).expect("remove git dir");
    fs::write(root.join(".git"), "not a repository\n").expect("git file");
    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("not derived: `tag-format` (could not read the existing tags:"),
        "names the look that failed: {stdout}"
    );
    assert!(
        !stdout.contains("carried over: `tag-format"),
        "and derives nothing from a history it never read: {stdout}"
    );
}

/// The guard on `temp_repo` being a real repository: a fixture built the
/// ordinary way must reach a tag and derive from it, not report that it could
/// not look. Where `.git` is an empty directory every tag read fails, and no
/// other `contains` assertion in this file can tell that apart from success.
#[test]
fn the_ordinary_fixture_reaches_a_real_tag() {
    let root = temp_repo("fixture-reads-tags");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    commit(&root, "seed");
    support::fixture::git(&root, &["tag", "-a", "v0.1.0", "-m", "v0.1.0"]);
    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("could not read the existing tags"),
        "a real repository is readable: {stdout}"
    );
    // One tag-managed package, so the bare shape is both derivable and the
    // default — derived, and therefore not written as a config line.
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(!config.contains("tag-format"), "{config}");
    assert!(
        !stdout.contains("not derived: `tag-format`"),
        "the read succeeded, so nothing is reported as unread: {stdout}"
    );
}

/// The unreadable-history test above breaks `.git` outright, so it reaches the
/// unread arm without ever running the completeness guard `read_tag_names`
/// calls first. Measured: deleting that call left all 2156 tests green. A
/// suppressed clone lists tags successfully over a set git never fetched,
/// which is the case only this guard catches. `reachable_tags.rs` owns the
/// clone-shaped fixtures; this covers migrate's wiring to the same guard.
#[test]
fn a_tag_suppressed_clone_is_not_read_as_a_complete_history() {
    let root = tagged_monorepo("tags-suppressed", &[("pr-kit", "0.1.0")]);
    support::fixture::git(
        &root,
        &["config", "--local", "remote.origin.tagOpt", "--no-tags"],
    );
    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("not derived: `tag-format` (could not read the existing tags:"),
        "a suppressed clone is a look that failed, not an absent history: {stdout}"
    );
    assert!(
        stdout.contains("tagOpt --no-tags"),
        "and the reason names the condition: {stdout}"
    );
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(
        !config.contains("tag-format"),
        "nothing is derived from tags oakum could not trust: {config}"
    );
}

/// Migrate reads every tag, so a remote that fetches one branch, as
/// `git clone --single-branch` leaves it, may have left some out; the remedy
/// printed (`tagOpt --tags`) clears the report.
#[test]
fn a_single_branch_clone_is_not_read_as_a_complete_history() {
    let root = tagged_monorepo("tags-single-branch", &[("pr-kit", "0.1.0")]);
    support::fixture::git(
        &root,
        &[
            "config",
            "--local",
            "--replace-all",
            "remote.origin.fetch",
            "+refs/heads/main:refs/remotes/origin/main",
        ],
    );
    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("not derived: `tag-format` (could not read the existing tags:"),
        "{stdout}"
    );
    assert!(
        stdout.contains("fetches only +refs/heads/main:refs/remotes/origin/main"),
        "{stdout}"
    );
}

/// A bare shape with several tag-managed packages is the failure this whole
/// derivation exists to prevent: `release` reads such a tag as leftover
/// ambiguity, so writing it would hand the reader a config the next command
/// refuses. Measured to be reachable when the two readers of the tag-managed
/// count disagree, which is why one value feeds both.
#[test]
fn bare_tags_with_several_tag_managed_packages_write_no_config_line() {
    let root = tagged_monorepo("bare-multi-managed", &[]);
    for version in ["0.1.0", "0.2.0"] {
        let tag = format!("v{version}");
        support::fixture::git(&root, &["tag", "-a", &tag, "-m", &tag]);
    }
    let output = migrate(&root);
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(
        !config.contains("tag-format"),
        "a bare shape cannot name which package a tag belongs to: {config}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("names no package"),
        "and the remaining steps say why: {stdout}"
    );
}

/// Nothing else writes a config carrying both lines, so nothing else would
/// notice them colliding or swapping.
#[test]
fn a_config_carrying_both_a_tag_format_and_private_packages_writes_both() {
    let root = tagged_monorepo(
        "both-config-lines",
        &[("pr-kit", "0.1.0"), ("prose", "0.1.0")],
    );
    migrate(&root);
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(
        config.contains("tag-format = \"{{ package }}@{{ version }}\""),
        "the derived shape: {config}"
    );
    assert!(
        config.contains("private-packages = { version = true, tag = true }"),
        "and the carried opt-in beside it: {config}"
    );
}

/// A workspace with several tag-managed packages already tagged in oakum's own
/// default shape writes no `tag-format`: a key that restates a default is what
/// ADR-0004 keeps out. Nothing else exercises a tag-managed count above one.
#[test]
fn several_tag_managed_packages_at_the_default_shape_write_no_config_line() {
    let root = tagged_monorepo(
        "default-shape-multi",
        &[("pr-kit", "0.1.0"), ("prose", "0.1.0")],
    );
    support::fixture::git(&root, &["tag", "-d", "pr-kit@0.1.0"]);
    support::fixture::git(&root, &["tag", "-d", "prose@0.1.0"]);
    for member in ["pr-kit", "prose"] {
        let tag = format!("{member}/v0.1.0");
        support::fixture::git(&root, &["tag", "-a", &tag, "-m", &tag]);
    }
    let output = migrate(&root);
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(
        !config.contains("tag-format"),
        "the derived shape is the default already: {config}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("carried over: `tag-format"),
        "and nothing claims otherwise: {stdout}"
    );
}

/// A cutover's strongest argument was reachable only by noticing a phrase in
/// `oakum version --help` and then reading `_schema.json` (`okm-404.18`). The
/// run names it instead — and this pins that it reaches the run, which is where
/// a feature written, tested and never wired would otherwise pass unnoticed.
#[test]
fn the_run_names_what_the_repository_can_retire() {
    let root = temp_repo("adoptable");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("bumpy config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");

    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);

    // Both headings, and their order: slicing on one alone made the negative
    // assertion below vacuous whenever the section moved above the steps.
    let steps = stdout
        .find("remaining (oakum does not perform these):")
        .expect("the remaining steps");
    let adoptable = stdout.find("also available").expect("the adoptable list");
    assert!(
        steps < adoptable,
        "what can be adopted follows what is still owed: {stdout}"
    );
    assert!(
        !stdout[steps..adoptable].contains("extra-files"),
        "not filed under remaining steps: {}",
        &stdout[steps..adoptable]
    );

    // `okm-404.18` asks for extra-files *first*, so the order is asserted and
    // not merely described in a failure message.
    let list = &stdout[adoptable..];
    let first = list.find("`extra-files`").expect("the extra-files bullet");
    let second = list.find("ADR-0031").expect("the changelog bullet");
    assert!(first < second, "extra-files leads the list: {list}");
    assert!(
        list[first..].contains("ADR-0033"),
        "extra-files cites its ADR: {list}"
    );
}

/// `gitUser` decided who authored every release commit and tag, and oakum has
/// no counterpart — so it is a step the reader owes, not a key to forget
/// (`okm-404.10`). The unit test pins the sentence; this pins that it reaches
/// the run, which was measured surviving without it.
#[test]
fn git_user_reaches_the_remaining_steps() {
    let root = temp_repo("bumpy-git-user");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        r#"{"gitUser": {"name": "oakoss[bot]", "email": "bot@oakoss.dev"}}"#,
    )
    .expect("bumpy config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");

    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("`gitUser` from `.bumpy/_config.json` was not carried over"),
        "{stdout}"
    );
    assert!(
        stdout.contains("who authored release commits and tags"),
        "the step names the consequence, not just the key: {stdout}"
    );
}

/// Two sources contributing different axes are unioned into one written line.
/// A per-file report that quoted a whole config line would name a line neither
/// file produced, which is the report disagreeing with the write.
#[test]
fn two_sources_contributing_different_axes_report_what_each_gave() {
    let root = temp_repo("two-source-axes");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"privatePackages": {"version": true}}"#,
    )
    .expect("changesets config");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        r#"{"privatePackages": {"tag": true}}"#,
    )
    .expect("bumpy config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("carry `privatePackages.version` from `.changeset/config.json`"),
        "names what that file gave: {stdout}"
    );
    assert!(
        stdout.contains("carry `privatePackages.tag` from `.bumpy/_config.json`"),
        "names what the other gave: {stdout}"
    );
    let config = fs::read_to_string(config_path(&root)).expect("oakum config");
    assert!(
        config.contains("private-packages = { version = true, tag = true }"),
        "the write is their union: {config}"
    );
    assert!(
        stdout.contains("write `private-packages = { version = true, tag = true }`"),
        "and the report names that union once: {stdout}"
    );
}

/// Both source tools load their config through JSON5-tolerant readers, so a
/// `//` note or a trailing comma is a file they accept and `serde_json` does
/// not. A stale config from the other tool must not stop a migration it plays
/// no part in; it is reported and skipped, because a dropped setting has to be
/// visible rather than assumed absent.
#[test]
fn an_unparseable_source_config_is_reported_and_the_migration_continues() {
    let root = temp_repo("stale-source-config");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        "{\n  // a note someone left\n  \"baseBranch\": \"main\"\n}\n",
    )
    .expect("stale config");
    let output = migrate(&root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("could not use `.bumpy/_config.json`"),
        "names the file it skipped: {stderr}"
    );
    assert!(
        stderr.contains("no settings carried from it"),
        "says what the skip cost: {stderr}"
    );
    // The summary copy is the record a reader scrolls back to; without this the
    // line can be deleted and every migrate test still passes.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("could not use `.bumpy/_config.json`"),
        "and the closing summary keeps it: {stdout}"
    );
    assert!(
        config_path(&root).exists(),
        "the migration still wrote its config"
    );
}

/// A fake `bumpy` under `node_modules/.bin`, agreeing with oakum's plan. Nothing
/// here is on `PATH`: that is the whole point of the fixture.
#[cfg(unix)]
fn devdependency_bumpy(root: &Path, releases: &str) {
    let bin_dir = root.join("node_modules/.bin");
    fs::create_dir_all(&bin_dir).expect("node_modules/.bin");
    install_executable(
        &bin_dir.join("bumpy"),
        format!("#!/bin/sh\nprintf '%s' '{{\"releases\": [{releases}]}}'\n"),
    );
}

/// `okm-404.3`: `npm i -g` and Homebrew put `oakum` on `PATH` and a
/// devDependency's binaries nowhere near it, so the recommended install used to
/// leave every migration unverified. The parity check is the one thing `migrate`
/// exists to do that it cannot do alone, and this is the install that has it.
#[cfg(unix)]
#[test]
fn a_source_tool_installed_only_as_a_devdependency_is_found_and_run() {
    let root = temp_repo("bumpy-devdependency");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    devdependency_bumpy(
        &root,
        r#"{"name": "core", "oldVersion": "0.1.0", "newVersion": "0.2.0", "type": "minor"}"#,
    );

    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "a runnable source tool verifies the plan; stdout={stdout}\nstderr={stderr}"
    );
    assert!(
        stdout.contains("plan comparison: before-plan from bumpy"),
        "the comparison is against bumpy, not against oakum twice: {stdout}"
    );
    assert!(
        stdout.contains("plan comparison: 1 package(s) planned by bumpy and by oakum; match")
            && !stdout.contains("unverified"),
        "{stdout}"
    );
}

/// A source tool that never answers ends `migrate` unverified at the deadline
/// rather than hanging it, and the reason names the tool and the variable.
#[cfg(unix)]
#[test]
fn a_source_tool_that_hangs_is_killed_at_the_deadline() {
    let root = temp_repo("bumpy-hangs");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    let bin_dir = root.join("node_modules/.bin");
    fs::create_dir_all(&bin_dir).expect("node_modules/.bin");
    install_executable(
        &bin_dir.join("bumpy"),
        format!(
            "#!/bin/sh\nexec {} 60\n",
            support::tools::ambient_tool("sleep").display()
        ),
    );

    let server = mock_action_pins();
    let started = std::time::Instant::now();
    let output = migrate_command(&root)
        .arg("--yes")
        .env("GITHUB_API_URL", server.base_url())
        .env("OAKUM_REMOTE_DEADLINE", "1")
        .output()
        .expect("oakum migrate");

    assert!(
        started.elapsed() < std::time::Duration::from_secs(30),
        "took {:?}",
        started.elapsed()
    );
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("`bumpy` gave no answer within 1s")
            && stdout.contains("OAKUM_REMOTE_DEADLINE"),
        "{stdout}"
    );
}

/// The negative half: the same fixture with nothing to find still reaches the
/// simulation, so the test above measures the lookup rather than the fixture.
#[cfg(unix)]
#[test]
fn a_source_tool_nowhere_on_disk_stays_unverified_and_names_both_places() {
    let root = temp_repo("bumpy-nowhere");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("`bumpy` not found (no local `node_modules/.bin/bumpy`, none on PATH)"),
        "the reason names both places, because installing differently fixes only one: {stdout}"
    );
}

/// `okm-404.4`: the old verb said a transformation happened in place. It did
/// not — the file is copied and the original is left where the old tool still
/// counts it, which in a repository whose workflow still runs the old tool on
/// every push to `main` is a duplicate release on the merge commit.
#[test]
fn a_copied_bump_file_says_where_it_came_from_and_names_the_leftover() {
    let root = temp_repo("bumpy-leftovers");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(
        root.join(".bumpy/fix.md"),
        "---\n\"core\": patch\n---\nother\n",
    )
    .expect("bump");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("  write .changeset/feat.md from .bumpy/feat.md"),
        "the plan says copy, not rewrite: {stdout}"
    );
    // Sorted, not in `read_dir` order: the plan is what a reader approves at the
    // prompt, and the same repository must not print a different one per machine.
    assert!(
        stdout
            .find("  write .changeset/feat.md")
            .expect("feat line")
            < stdout.find("  write .changeset/fix.md").expect("fix line"),
        "{stdout}"
    );
    assert!(
        stdout.contains("wrote .changeset/feat.md from .bumpy/feat.md"),
        "and so does the applied line: {stdout}"
    );
    assert!(
        !stdout.contains("  rewrite .changeset/feat.md"),
        "the old verb is gone: {stdout}"
    );
    assert!(
        stdout.contains(
            "- remove the bump files oakum copied out and left behind (`.bumpy/feat.md`, `.bumpy/fix.md`); the old tool still counts them, so a workflow still wired to it releases the same packages a second time"
        ),
        "every leftover is named: {stdout}"
    );
    // ADR-0003: `migrate` does not own `.bumpy/`, so naming them is all it may
    // do. The assertion is here so a later change to "move" fails loudly.
    assert!(root.join(".bumpy/feat.md").is_file(), "original kept");
    assert!(root.join(".bumpy/fix.md").is_file(), "original kept");
    assert!(root.join(".changeset/feat.md").is_file(), "copy written");
}

/// The control: a file already in `.changeset/` is rewritten where it lies, so
/// the verb stays `rewrite` and there is nothing left behind to name.
#[test]
fn a_file_already_in_the_changeset_directory_is_still_rewritten_in_place() {
    let root = temp_repo("changesets-in-place");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("  rewrite .changeset/feat.md"), "{stdout}");
    assert!(
        !stdout.contains("remove the bump files oakum copied out"),
        "nothing was copied, so nothing is owed: {stdout}"
    );
}

/// `okm-404.24`, from the claude-plugins field record: adopting oakum broke that
/// repository's own commit gate, because a `PreToolUse` hook grepped
/// `.bumpy/*.md` and started rejecting valid oakum bump files. Repointing it is
/// the reader's work; seeing that it exists is cheap.
#[test]
fn a_gate_pointed_at_the_old_bump_file_directory_is_named() {
    let root = temp_repo("bumpy-gate");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::create_dir_all(root.join(".claude/hooks")).expect("hooks dir");
    fs::write(
        root.join(".claude/hooks/require-bump-file.sh"),
        "#!/bin/sh\ngit diff --cached --name-only -- '.bumpy/*.md' | grep -q .\n",
    )
    .expect("hook");
    // A second, so the NUL split and the join are exercised: with one match a
    // mangled separator is invisible.
    fs::create_dir_all(root.join(".github/workflows")).expect("workflows dir");
    fs::write(
        root.join(".github/workflows/gate.yml"),
        "on: push\njobs:\n  gate:\n    runs-on: ubuntu-latest\n    steps:\n      - run: ls .bumpy/\n",
    )
    .expect("workflow");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "- check what names the old bump-file directory (`.claude/hooks/require-bump-file.sh`, `.github/workflows/gate.yml`); oakum cannot tell a commit or CI gate from a mention in prose"
        ),
        "both names, comma-joined, on one line: {stdout}"
    );
}

/// An exported `GIT_LITERAL_PATHSPECS` makes the look's `:(exclude)` pathspecs
/// literal file names that match nothing, so a gate would read as absent.
#[test]
fn an_inherited_pathspec_setting_does_not_hide_a_gate() {
    let root = temp_repo("bumpy-gate-literal-pathspecs");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::create_dir_all(root.join(".claude/hooks")).expect("hooks dir");
    fs::write(
        root.join(".claude/hooks/require-bump-file.sh"),
        "#!/bin/sh\ngit diff --cached --name-only -- '.bumpy/*.md' | grep -q .\n",
    )
    .expect("hook");
    commit(&root, "seed");

    let server = mock_action_pins();
    let output = migrate_command(&root)
        .arg("--yes")
        .env("GITHUB_API_URL", server.base_url())
        .env("GIT_LITERAL_PATHSPECS", "1")
        .output()
        .expect("oakum migrate");
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "- check what names the old bump-file directory (`.claude/hooks/require-bump-file.sh`)"
        ),
        "{stdout}"
    );
}

/// Three narrowings carry the whole signal-to-noise of this look, and each was
/// measured to matter: without `:(exclude)<dir>` a bump file mentioning its own
/// directory is named as a gate; without `:(exclude).changeset` a migrated copy
/// is; and with the `.` in `.bumpy` left unescaped in the `-E` pattern it
/// matches any character, so `git grep` names `xbumpy/` too.
#[test]
fn the_gate_look_names_neither_the_old_directory_nor_oakums_nor_a_regex_near_miss() {
    let root = temp_repo("bumpy-gate-exclusions");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    // Its own directory, in a bump file's prose: ordinary, and not a gate.
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nMoved release notes out of .bumpy/ into the new layout\n",
    )
    .expect("bump");
    fs::create_dir(root.join(".changeset")).expect("changeset dir");
    fs::write(
        root.join(".changeset/old.md"),
        "---\n\"core\": patch\n---\nwas .bumpy/old.md\n",
    )
    .expect("changeset");
    fs::create_dir(root.join("scripts")).expect("scripts dir");
    fs::write(root.join("scripts/publish.sh"), "#!/bin/sh\nls xbumpy/\n").expect("near miss");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    // Anchored on the line that must appear rather than one that must not: a
    // negative assertion passes silently the day the wording it names changes,
    // which is how this test went vacuous once already.
    assert!(
        stdout.contains(
            "- no file in the index outside `.changeset/` names the old bump-file directory"
        ),
        "none of these is a mention of the old directory: {stdout}"
    );
}

/// The `unverified:` arm end to end. It is the one line in this feature carrying
/// the token AGENTS.md's three-outcome rule is about, and the exit code has to
/// agree with it — a run that prints `unverified:` and hands the shell a 0 is
/// the collapse ADR-0034 closes.
#[test]
fn a_gate_look_that_fails_says_unverified_and_exits_two() {
    let root = temp_repo("bumpy-gate-unreadable");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::create_dir_all(root.join(".claude/hooks")).expect("hooks dir");
    fs::write(
        root.join(".claude/hooks/require-bump-file.sh"),
        "#!/bin/sh\nls .bumpy/\n",
    )
    .expect("hook");
    commit(&root, "seed");
    // A truncated index: git exits 128 with a diagnostic, which is a failure to
    // look and not an absence of gates. An unreadable worktree file cannot stand
    // in: `--cached` reads the index and never stats the worktree.
    let index = root.join(".git/index");
    let truncated: Vec<u8> = fs::read(&index)
        .expect("index")
        .into_iter()
        .take(8)
        .collect();
    fs::write(&index, truncated).expect("truncate");

    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains(
            "- unverified: oakum could not look for files gating on the old bump-file directory"
        ),
        "{stdout}"
    );
    let step = stdout
        .lines()
        .find(|line| line.starts_with("- unverified: oakum could not look"))
        .expect("the step");
    assert!(
        step.ends_with("will reject oakum's bump files"),
        "one bullet, diagnostic and all: {step}"
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "the word and the code agree: {stdout}{stderr}"
    );
}

/// A gate is as likely to be spelled without the trailing slash as with it, and
/// searching only for `.bumpy/` missed the first while the printed line claimed
/// a search that covered it.
#[test]
fn a_gate_spelled_without_the_trailing_slash_is_still_named() {
    let root = temp_repo("bumpy-gate-no-slash");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::create_dir_all(root.join(".claude/hooks")).expect("hooks dir");
    fs::write(
        root.join(".claude/hooks/require-bump-file.sh"),
        "#!/bin/sh\ngit diff --cached --name-only | grep '^\\.bumpy'\n",
    )
    .expect("hook");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "- check what names the old bump-file directory (`.claude/hooks/require-bump-file.sh`)"
        ),
        "{stdout}"
    );
}

/// The search matches at a token boundary. Dropping the trailing slash was
/// right — a gate spelled `grep '^\.bumpy'` needs it — but the bare literal
/// also matched `.bumpyrc` and `my-app.bumpysomething`, and the line then told
/// the reader to go and check them.
#[test]
fn a_token_that_merely_starts_with_the_directory_name_is_not_named() {
    let root = temp_repo("bumpy-token-prefix");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::create_dir(root.join("sub")).expect("sub");
    fs::write(root.join("sub/a.txt"), "the .bumpyrc file\n").expect("a");
    fs::write(root.join("sub/b.txt"), "my-app.bumpysomething\n").expect("b");
    fs::write(root.join("sub/c.txt"), "https://example.com/x.bumpyz\n").expect("c");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "- no file in the index outside `.changeset/` names the old bump-file directory"
        ),
        "{stdout}"
    );
    for absent in ["a.txt", "b.txt", "c.txt"] {
        assert!(!stdout.contains(absent), "{absent} is not a gate: {stdout}");
    }
}

/// An index that is merely missing is not an empty repository. The files are in
/// HEAD, a gate among them was never searched, and calling that "nothing
/// tracked" exited 0 over a live gate.
#[test]
fn a_missing_index_over_a_repository_with_commits_is_unverified() {
    let root = temp_repo("bumpy-missing-index");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::create_dir_all(root.join(".claude/hooks")).expect("hooks dir");
    fs::write(
        root.join(".claude/hooks/require-bump-file.sh"),
        "#!/bin/sh\nls .bumpy/\n",
    )
    .expect("hook");
    commit(&root, "seed");
    fs::remove_file(root.join(".git/index")).expect("remove index");

    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("index lists no file while HEAD has commits"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("has no commit"),
        "a broken index is not an empty repository: {stdout}"
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "a gate among the committed files was not searched: {stdout}{stderr}"
    );
}

/// A tracked gate that is not materialized in the worktree — a sparse
/// checkout's `skip-worktree` entry — used to be passed over at exit 0 with no
/// diagnostic, leaving a complete-sounding list missing the one gate that
/// matters. The search reads the index, so it is found.
#[test]
fn a_gate_not_materialized_in_the_worktree_is_still_named() {
    let root = temp_repo("bumpy-gate-skip-worktree");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::create_dir_all(root.join(".claude/hooks")).expect("hooks dir");
    let gate = root.join(".claude/hooks/require-bump-file.sh");
    fs::write(&gate, "#!/bin/sh\nls .bumpy/\n").expect("hook");
    commit(&root, "seed");
    support::fixture::git(
        &root,
        &[
            "update-index",
            "--skip-worktree",
            ".claude/hooks/require-bump-file.sh",
        ],
    );
    fs::remove_file(&gate).expect("unmaterialize");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "- check what names the old bump-file directory (`.claude/hooks/require-bump-file.sh`)"
        ),
        "the index is what answers, not the worktree: {stdout}"
    );
}

/// A worktree that tracks nothing is not a worktree oakum searched. Neither a
/// failure nor a clean result — `git grep` had nothing to read.
#[test]
fn a_worktree_that_tracks_nothing_says_so_rather_than_reporting_no_gates() {
    let root = temp_repo("bumpy-untracked");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("- git reports no commit and its index lists no file"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("no file in the index outside"),
        "searched nothing is not searched and found none: {stdout}"
    );
}

/// A changesets repository has no old directory to repoint anything at, but a
/// gate reading `.changeset/*.md` by the old frontmatter shape may reject
/// oakum's bump files, and oakum cannot look for one (`okm-404.41`).
#[test]
fn a_changesets_migration_is_told_to_check_gates_reading_the_kept_directory() {
    let root = temp_repo("changesets-no-gates");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    // Every gate line shares this stem, so one assertion cannot be disarmed by
    // rewording an arm.
    assert!(
        !stdout.contains("bump-file directory"),
        "a changesets migration has no old directory to repoint anything at: {stdout}"
    );
    assert!(
        stdout.contains("- check any commit or CI gate that reads `.changeset/*.md`"),
        "{stdout}"
    );
}

/// knope alone, with no bump file yet for changesets detection to find, still
/// gets the note: oakum writes its bump files into `.changeset/`.
#[test]
fn a_knope_only_migration_is_told_to_check_changeset_gates() {
    let root = temp_repo("knope-only-changeset-note");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    commit(&root, "seed");
    // No `.changeset/`, so changesets detection has nothing to find.
    assert!(!root.join(".changeset").exists());

    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("- check any commit or CI gate that reads `.changeset/*.md`"),
        "{stdout}{stderr}"
    );
}

/// A source that never kept `.changeset/` is not told oakum writes over it.
#[test]
fn a_release_please_migration_is_not_told_about_changeset_gates() {
    let root = temp_repo("release-please-no-changeset-note");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("release-please-config.json"), "{}").expect("config");
    commit(&root, "seed");

    let output = migrate(&root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("- remove release-please-config.json (release-please)"),
        "the run reached the remaining steps: {stdout}{stderr}"
    );
    assert!(
        !stdout.contains("gate that reads `.changeset/*.md`"),
        "{stdout}"
    );
}

/// The negative half: the same fixture without a gate says nothing, so the test
/// above measures the look rather than a line that always prints.
#[test]
fn a_repository_with_no_such_gate_is_not_told_to_repoint_one() {
    let root = temp_repo("bumpy-no-gate");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("check what names the old bump-file directory"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("- unverified: oakum could not look"),
        "a look that ran is not a look that failed: {stdout}"
    );
    // The positive half: this fixture tracks files, so the report must say it
    // searched and found none — not that there was nothing to search.
    assert!(
        stdout.contains(
            "- no file in the index outside `.changeset/` names the old bump-file directory"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("index lists no file"), "{stdout}");
    assert!(
        stdout.contains("- no hook in `.git/hooks` names the old bump-file directory"),
        "{stdout}"
    );
}

/// A bumpy repository with `.bumpy/` committed and a `bumpy` shim that agrees
/// with oakum, so a run exits 0 unless the gate look says otherwise.
#[cfg(unix)]
fn bumpy_repo_with_shim(label: &str) -> (Fixture, PathBuf) {
    let root = temp_repo(label);
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    let shim_dir = bumpy_shim(&root, "minor", "0.2.0");
    commit(&root, "seed");
    (root, shim_dir)
}

#[cfg(unix)]
const BUMPY_HOOK: &str = "#!/bin/sh\ngit diff --cached --name-only | grep -q '^\\.bumpy/'\n";

#[cfg(unix)]
fn write_hook(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;

    fs::write(path, BUMPY_HOOK).expect("hook");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

/// `okm-404.42`: the classic commit gate is `.git/hooks/pre-commit`, which git
/// never tracks, so the index search cannot see it. A `.sample` is a template
/// git does not run, whatever it says.
#[cfg(unix)]
#[test]
fn a_gate_in_the_hooks_directory_is_named() {
    let (root, shim_dir) = bumpy_repo_with_shim("bumpy-hook-gate");
    write_hook(&root.join(".git/hooks/pre-commit"), 0o755);
    write_hook(&root.join(".git/hooks/commit-msg.sample"), 0o755);

    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "a found hook is a step, not a failure: {stdout}{stderr}"
    );
    assert!(
        stdout.contains(
            "- check the hooks git runs that name the old bump-file directory (`.git/hooks/pre-commit`)"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("commit-msg.sample"), "{stdout}");
    assert!(
        !stdout.contains("- no hook in"),
        "a hook was found: {stdout}"
    );
}

/// With `core.hooksPath` set, git runs hooks from there and never from
/// `.git/hooks/`, so the look follows it.
#[cfg(unix)]
#[test]
fn the_hooks_directory_follows_core_hooks_path() {
    let (root, shim_dir) = bumpy_repo_with_shim("bumpy-hooks-path");
    write_hook(&root.join(".git/hooks/pre-commit"), 0o755);
    let elsewhere = root.container().join("shared-hooks");
    fs::create_dir(&elsewhere).expect("hooks dir");
    write_hook(&elsewhere.join("pre-push"), 0o755);
    support::fixture::git(
        &root,
        &[
            "config",
            "core.hooksPath",
            elsewhere.to_str().expect("utf-8 path"),
        ],
    );

    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    let step = stdout
        .lines()
        .find(|line| line.starts_with("- check the hooks git runs"))
        .unwrap_or_else(|| panic!("a hook step: {stdout}"));
    assert!(step.contains("shared-hooks/pre-push`"), "{step}");
    assert!(
        !step.contains(".git/hooks/pre-commit"),
        "git does not run it: {step}"
    );
}

/// receive-pack runs its hooks from the git dir, so a relative
/// `core.hooksPath` resolves there for a push into this repository, and
/// against the root for a commit (measured, git 2.56.1).
#[cfg(unix)]
#[test]
fn a_receive_hook_under_a_relative_hooks_path_is_named() {
    // An inherited relative git dir resolves against the root, as for git.
    for (label, git_env) in [
        ("bumpy-receive-hook", None),
        ("bumpy-receive-hook-git-dir", Some("GIT_DIR")),
        ("bumpy-receive-hook-common-dir", Some("GIT_COMMON_DIR")),
    ] {
        let (root, shim_dir) = bumpy_repo_with_shim(label);
        for dir in [".git/rel-hooks", "rel-hooks"] {
            fs::create_dir(root.join(dir)).expect("hooks dir");
        }
        write_hook(&root.join(".git/rel-hooks/pre-receive"), 0o755);
        write_hook(&root.join(".git/rel-hooks/pre-commit"), 0o755);
        write_hook(&root.join("rel-hooks/pre-receive"), 0o755);
        support::fixture::git(&root, &["config", "core.hooksPath", "rel-hooks"]);

        let server = mock_action_pins();
        let mut command = support::fixture::oakum(&root);
        command
            .args(["migrate", "--yes"])
            .env("GITHUB_API_URL", server.base_url())
            .env("PATH", hermetic_path(&root, Some(&shim_dir)));
        if let Some(name) = git_env {
            command.env(name, ".git");
        }
        let output = command.output().expect("oakum migrate");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{git_env:?}: {stdout}{stderr}"
        );
        assert!(
            stdout.contains(
                "- check the hooks git runs that name the old bump-file directory (`.git/rel-hooks/pre-receive`)"
            ),
            "git runs neither pre-commit nor rel-hooks/pre-receive: {git_env:?}: {stdout}"
        );
    }
}

/// Under `extensions.worktreeConfig`, each worktree's own `core.hooksPath`
/// says where a push to it runs hooks (measured, git 2.56.1).
#[cfg(unix)]
#[test]
fn each_worktree_receives_under_its_own_hooks_path() {
    let (root, shim_dir) = bumpy_repo_with_shim("bumpy-receive-hook-worktree-config");
    for dir in ["main-hooks", "linked-hooks"] {
        fs::create_dir(root.join(".git").join(dir)).expect("hooks dir");
        write_hook(&root.join(".git").join(dir).join("pre-receive"), 0o755);
    }
    support::fixture::git(&root, &["config", "extensions.worktreeConfig", "true"]);
    support::fixture::git(
        &root,
        &["config", "--worktree", "core.hooksPath", "main-hooks"],
    );
    let linked = root.container().join("linked");
    support::fixture::git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            linked.to_str().expect("utf-8 path"),
            "-b",
            "linked",
        ],
    );
    support::fixture::git(
        &linked,
        &["config", "--worktree", "core.hooksPath", "linked-hooks"],
    );

    let server = mock_action_pins();
    let output = support::fixture::oakum(&linked)
        .args(["migrate", "--yes"])
        .env("GITHUB_API_URL", server.base_url())
        .env("PATH", hermetic_path(&root, Some(&shim_dir)))
        .output()
        .expect("oakum migrate");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    let step = stdout
        .lines()
        .find(|line| line.starts_with("- check the hooks git runs"))
        .unwrap_or_else(|| panic!("a hook step: {stdout}"));
    let main = fs::canonicalize(root.join(".git/main-hooks/pre-receive")).expect("hook path");
    assert!(step.contains(&format!("`{}`", main.display())), "{step}");
    assert!(
        !step.contains(".git/linked-hooks/"),
        "the main worktree does not run the linked one's hooks: {step}"
    );
}

/// Set empty, `core.hooksPath` is a setting git reads, not a look that failed.
#[cfg(unix)]
#[test]
fn an_empty_hooks_path_is_read_rather_than_unverified() {
    let (root, shim_dir) = bumpy_repo_with_shim("bumpy-empty-hooks-path");
    support::fixture::git(&root, &["config", "core.hooksPath", ""]);

    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("- no hook in `./` names the old bump-file directory"),
        "{stdout}"
    );
}

/// From a linked worktree, a push to the main worktree runs the hooks under
/// the common git dir.
#[cfg(unix)]
#[test]
fn a_linked_worktree_reads_the_main_worktrees_receive_hooks() {
    let (root, shim_dir) = bumpy_repo_with_shim("bumpy-receive-hook-linked");
    fs::create_dir(root.join(".git/rel-hooks")).expect("hooks dir");
    write_hook(&root.join(".git/rel-hooks/pre-receive"), 0o755);
    support::fixture::git(&root, &["config", "core.hooksPath", "rel-hooks"]);
    let linked = root.container().join("linked");
    support::fixture::git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            linked.to_str().expect("utf-8 path"),
            "-b",
            "linked",
        ],
    );

    let server = mock_action_pins();
    let output = support::fixture::oakum(&linked)
        .args(["migrate", "--yes"])
        .env("GITHUB_API_URL", server.base_url())
        .env("PATH", hermetic_path(&root, Some(&shim_dir)))
        .output()
        .expect("oakum migrate");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    let step = stdout
        .lines()
        .find(|line| line.starts_with("- check the hooks git runs"))
        .unwrap_or_else(|| panic!("a hook step: {stdout}"));
    let hook = fs::canonicalize(root.join(".git/rel-hooks/pre-receive")).expect("hook path");
    assert!(step.contains(&format!("`{}`", hook.display())), "{step}");
}

/// A linked worktree has its own git dir, but git runs the hooks of the
/// repository's common dir.
#[cfg(unix)]
#[test]
fn a_linked_worktree_reads_the_common_hooks_directory() {
    let (root, shim_dir) = bumpy_repo_with_shim("bumpy-hook-worktree");
    write_hook(&root.join(".git/hooks/pre-commit"), 0o755);
    let linked = root.container().join("linked");
    support::fixture::git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            linked.to_str().expect("utf-8 path"),
            "-b",
            "linked",
        ],
    );

    let server = mock_action_pins();
    let output = support::fixture::oakum(&linked)
        .args(["migrate", "--yes"])
        .env("GITHUB_API_URL", server.base_url())
        .env("PATH", hermetic_path(&root, Some(&shim_dir)))
        .output()
        .expect("oakum migrate");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    let step = stdout
        .lines()
        .find(|line| line.starts_with("- check the hooks git runs"))
        .unwrap_or_else(|| panic!("a hook step: {stdout}"));
    let common = fs::canonicalize(root.join(".git/hooks/pre-commit")).expect("hook path");
    assert!(step.contains(&format!("`{}`", common.display())), "{step}");
}

/// A hook git would run that oakum could not read is a gate it did not look
/// for: unverified, naming the hook, never the silence of an empty find.
#[cfg(unix)]
#[test]
fn an_unreadable_hook_is_unverified_rather_than_absent() {
    use std::os::unix::fs::PermissionsExt;

    let (root, shim_dir) = bumpy_repo_with_shim("bumpy-hook-unreadable");
    let hook = root.join(".git/hooks/pre-commit");
    write_hook(&hook, 0o111);

    let output = migrate_with_path(&root, &shim_dir);
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o644)).expect("restore");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stdout}{stderr}");
    let step = stdout
        .lines()
        .find(|line| line.starts_with("- unverified: oakum could not look"))
        .unwrap_or_else(|| panic!("an unverified step: {stdout}"));
    assert!(step.contains("`.git/hooks/pre-commit`"), "{step}");
    assert!(stderr.contains("`.git/hooks/pre-commit`"), "{stderr}");
    assert!(!stdout.contains("- no hook in"), "{stdout}");
}

/// What git would not run is no hook, whatever it says or however unreadable
/// it is (measured, git 2.56.0): a `pre-commit` linked to nothing ("cannot
/// find a hook"), a `pre-push` without an execute bit ("ignored because it's
/// not set as executable"), and a `pre-commit.bak` ("unknown hook event").
#[cfg(unix)]
#[test]
fn only_what_git_would_run_counts_as_a_hook() {
    let (root, shim_dir) = bumpy_repo_with_shim("bumpy-hook-not-run");
    let hooks = root.join(".git/hooks");
    std::os::unix::fs::symlink("/nonexistent", hooks.join("pre-commit")).expect("symlink");
    write_hook(&hooks.join("pre-push"), 0o644);
    // Executable, so only its name keeps it out; unreadable, so reading it
    // would show.
    write_hook(&hooks.join("pre-commit.bak"), 0o111);

    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("- no hook in `.git/hooks` names the old bump-file directory"),
        "{stdout}"
    );
}

/// `core.hooksPath` naming a file: git runs no hook from it.
#[cfg(unix)]
#[test]
fn a_hooks_path_that_is_a_file_holds_no_hook() {
    let (root, shim_dir) = bumpy_repo_with_shim("bumpy-hooks-path-file");
    support::fixture::git(&root, &["config", "core.hooksPath", "/dev/null"]);

    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("- no hook in `/dev/null` names the old bump-file directory"),
        "{stdout}"
    );
}

/// A hooks directory whose name ends in a space is read under that name, not
/// the trimmed one beside it.
#[cfg(unix)]
#[test]
fn a_hooks_path_ending_in_a_space_is_read_as_named() {
    let (root, shim_dir) = bumpy_repo_with_shim("bumpy-hooks-path-space");
    fs::create_dir(root.join("my-hooks ")).expect("hooks dir");
    write_hook(&root.join("my-hooks /pre-commit"), 0o755);
    fs::create_dir(root.join("my-hooks")).expect("decoy dir");
    support::fixture::git(&root, &["config", "core.hooksPath", "my-hooks "]);

    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains(
            "- check the hooks git runs that name the old bump-file directory (`my-hooks /pre-commit`)"
        ),
        "{stdout}"
    );
}

/// A bumpy repository where `other` points `gate.sh` at `.bumpy/` and `main`
/// edits either the same file (`conflict`) or a different one, then merged.
/// The shim agrees with oakum's plan, so the gate look is the run's only
/// source of an unverified exit.
#[cfg(unix)]
fn merged_bumpy_repo(label: &str, conflict: bool) -> (Fixture, PathBuf) {
    let root = temp_repo(label);
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    fs::write(root.join("gate.sh"), "#!/bin/sh\nexit 0\n").expect("gate");
    let shim_dir = bumpy_shim(&root, "minor", "0.2.0");
    commit(&root, "seed");
    support::fixture::git(&root, &["checkout", "-q", "-b", "other"]);
    fs::write(root.join("gate.sh"), "#!/bin/sh\nls .bumpy/ | grep -q .\n").expect("theirs");
    commit(&root, "theirs");
    support::fixture::git(&root, &["checkout", "-q", "main"]);
    let ours = if conflict { "gate.sh" } else { "README.md" };
    fs::write(root.join(ours), "#!/bin/sh\nexit 1\n").expect("ours");
    commit(&root, "ours");
    let merge = support::fixture::git_output(&root, &["merge", "--no-edit", "other"]);
    assert_eq!(
        merge.status.success(),
        !conflict,
        "{}",
        String::from_utf8_lossy(&merge.stdout)
    );
    (root, shim_dir)
}

/// `okm-2ppr.2`: `git grep --cached` skips an unmerged entry and exits 1 in
/// silence, so a gate in a conflicted file read as "no file names it" at exit 0.
/// The same gate merged cleanly is the run that looked: found, exit 0.
#[cfg(unix)]
#[test]
fn a_gate_in_a_conflicted_file_is_unverified_not_absent() {
    let (root, shim_dir) = merged_bumpy_repo("bumpy-gate-conflicted", true);
    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stdout}{stderr}");
    let step = stdout
        .lines()
        .find(|line| line.starts_with("- unverified: oakum could not look"))
        .unwrap_or_else(|| panic!("an unverified step: {stdout}"));
    assert!(
        step.contains("unmerged") && step.contains("`gate.sh`"),
        "{step}"
    );
    assert!(
        stderr.contains("`gate.sh`"),
        "the verdict names it: {stderr}"
    );
    assert!(!stdout.contains("- no file in the index"), "{stdout}");

    let (clean, shim_dir) = merged_bumpy_repo("bumpy-gate-merged", false);
    let output = migrate_with_path(&clean, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("- check what names the old bump-file directory (`gate.sh`)"),
        "{stdout}"
    );
    assert!(!stdout.contains("unmerged"), "{stdout}");
}

/// `okm-404.13`: `versionCommitMessage` is an exact equivalent of oakum's
/// `commit-message` and was left behind for the reader to restore by hand.
/// `changelog` is not an equivalent — bumpy's appends PR and author links —
/// so it is named as a decision rather than translated.
#[test]
fn a_source_commit_message_is_carried_and_a_lossy_key_is_named() {
    let root = temp_repo("bumpy-commit-message");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        r#"{"versionCommitMessage": "chore(release): cut \"the\" c:\\packages", "changelog": ["github", {"internalAuthors": ["jbabin91"]}]}"#,
    )
    .expect("config");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("config");
    // A basic string with the two characters TOML gives meaning escaped.
    assert!(
        config.contains(r#"commit-message = "chore(release): cut \"the\" c:\\packages""#),
        "{config}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("not carried over: `versionCommitMessage`"),
        "an exact equivalent is carried, not left behind: {stdout}"
    );
    // Announced before the write, in the escaped form the file receives: a
    // config key that appears without having been named is the defect
    // okm-404.7 fixed for `version`, and announcing the decoded value printed
    // something that was neither written nor valid TOML.
    assert!(
        stdout.contains(r#"as `commit-message = "chore(release): cut \"the\" c:\\packages"`"#),
        "the plan the reader approves names the line it writes: {stdout}"
    );
    assert!(
        stdout.contains(
            "carried over: `versionCommitMessage` from `.bumpy/_config.json` as `commit-message`"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("- decide what `changelog` from `.bumpy/_config.json` should become: oakum's nearest setting is `template`, which does not mean the same thing, so oakum wrote neither"),
        "{stdout}"
    );
}

/// A refusal beside a winner: the reader is told the restore is optional and
/// which file the written message came from. Without that, following the step
/// silently replaces a `commit-message` oakum had just carried from elsewhere.
#[test]
fn a_refused_message_beside_a_carried_one_says_which_one_was_written() {
    let root = temp_repo("commit-message-refused-beside-carried");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public", "versionCommitMessage": "chore: from changesets"}"#,
    )
    .expect("changesets config");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        r#"{"versionCommitMessage": "chore: {{ version }}"}"#,
    )
    .expect("bumpy config");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(
        config.contains(r#"commit-message = "chore: from changesets""#),
        "{config}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("by hand only if you want it instead of the one oakum wrote from `.changeset/config.json`"),
        "the step names what is already written: {stdout}"
    );
}

/// Whitespace slipped every guard: `ci version-pr` trims before rendering, so a
/// whitespace-only message was carried, written, announced — and then failed the
/// release run with "commit-message template rendered an empty string".
#[test]
fn a_whitespace_only_commit_message_is_refused_rather_than_written() {
    let root = temp_repo("commit-message-blank");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        r#"{"versionCommitMessage": "   "}"#,
    )
    .expect("config");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(!config.contains("commit-message"), "{config}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("because it is only whitespace"), "{stdout}");
}

/// The default plus padding is the default. Comparing untrimmed made it a
/// carried value, writing a config line whose rendered effect restates what
/// oakum writes anyway — the ADR-0004 case `SameAsDefault` exists to stop.
#[test]
fn a_padded_default_commit_message_writes_no_config_line() {
    let root = temp_repo("commit-message-padded-default");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        r#"{"versionCommitMessage": "  chore(release): version packages  "}"#,
    )
    .expect("config");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(!config.contains("commit-message"), "{config}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("is what oakum writes anyway"), "{stdout}");
}

/// Two source files stating different messages: oakum writes one, so it
/// announces one and names the other. Announcing both said two messages were
/// written when one was, and the loser appeared in no list at all.
#[test]
fn a_second_source_commit_message_is_named_rather_than_lost() {
    let root = temp_repo("commit-message-two-sources");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public", "versionCommitMessage": "chore: from changesets"}"#,
    )
    .expect("changesets config");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        r#"{"versionCommitMessage": "chore: from bumpy"}"#,
    )
    .expect("bumpy config");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(
        config.contains(r#"commit-message = "chore: from changesets""#),
        "{config}"
    );
    assert!(
        !config.contains("from bumpy"),
        "one line is written: {config}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.matches("carry `versionCommitMessage`").count(),
        1,
        "one write, one announcement: {stdout}"
    );
    assert!(
        stdout.contains("- `versionCommitMessage` in `.bumpy/_config.json` was not carried: `.changeset/config.json` states one too"),
        "the loser is named: {stdout}"
    );
}

/// A message oakum will not write is a remaining step naming why, not the
/// generic "not carried" line — which says a counterpart does not exist, when in
/// this case one does and the value cannot use it. Measured: `{{version}}` in a
/// carried message fails to render at `ci version-pr`, and `{% … %}` renders to
/// a different message without failing at all.
#[test]
fn a_commit_message_oakum_cannot_write_is_named_with_its_reason() {
    for (label, message, why) in [
        (
            "template",
            r"chore(release): {{ version }}",
            "it holds template syntax",
        ),
        (
            "control",
            r"line one\nline two",
            "it holds a control character",
        ),
        (
            "module",
            "./scripts/commit-msg.js",
            "it names a module rather than a message",
        ),
    ] {
        let root = temp_repo(&format!("commit-message-{label}"));
        cargo_package(&root, "core", "0.1.0");
        fs::create_dir(root.join(".bumpy")).expect("dir");
        fs::write(
            root.join(".bumpy/_config.json"),
            format!(r#"{{"versionCommitMessage": "{message}"}}"#),
        )
        .expect("config");
        commit(&root, "seed");

        let output = migrate(&root);
        assert_migrate_unverified_kept(&output, &root);
        let config = fs::read_to_string(config_path(&root)).expect("config");
        assert!(!config.contains("commit-message"), "{label}: {config}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains(&format!(
                "- restore `versionCommitMessage` from `.bumpy/_config.json` by hand: oakum could not carry it because {why}"
            )),
            "{label}: {stdout}"
        );
    }
}

/// A message equal to what `ci version-pr` writes anyway is not carried: a
/// config line restating a default is what ADR-0004 exists to keep out, and it
/// is the value a bumpy repository usually holds.
#[test]
fn a_source_commit_message_equal_to_the_default_writes_no_config_line() {
    let root = temp_repo("bumpy-default-commit-message");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        r#"{"versionCommitMessage": "chore(release): version packages"}"#,
    )
    .expect("config");
    commit(&root, "seed");

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(!config.contains("commit-message"), "{config}");
    // And says so, rather than reporting a setting oakum reproduces exactly as
    // one it left behind.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "- `versionCommitMessage` in `.bumpy/_config.json` is what oakum writes anyway"
        ),
        "{stdout}"
    );
    assert!(
        !stdout.contains("not carried over: `versionCommitMessage`"),
        "{stdout}"
    );
}

#[test]
fn bumpy_private_packages_are_carried_into_the_oakum_config() {
    let root = temp_repo("bumpy-private-packages");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        r#"{"privatePackages": {"version": true, "tag": true}, "baseBranch": "main"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("oakum config");
    assert!(
        config.contains("\nprivate-packages = { version = true, tag = true }\n"),
        "{config}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "  carry `privatePackages.version` and `privatePackages.tag` from `.bumpy/_config.json`"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("  write `private-packages = { version = true, tag = true }`"),
        "the pending line names the line the write produces: {stdout}"
    );
    // The provenance is chosen here, not only rendered: a hardcoded tool name
    // would still read correctly on the changesets and knope fixtures.
    assert!(
        stdout.contains("  write `versioning = \"semver\"` (bumpy takes 0.1.3 to 1.0.0,"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "carried over: `privatePackages.version` and `privatePackages.tag` from `.bumpy/_config.json`"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("leave `baseBranch` behind in `.bumpy/_config.json`"),
        "{stdout}"
    );
    assert!(
        stdout.contains("not carried over: `baseBranch` (`.bumpy/_config.json` is untouched)"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("`privatePackages` (not an oakum"),
        "{stdout}"
    );
}

#[test]
fn changesets_private_packages_carry_one_axis_at_a_time() {
    let root = temp_repo("changesets-private-tag");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"privatePackages": {"tag": true}}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\ncore: minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("oakum config");
    assert!(
        config.contains("\nprivate-packages = { version = false, tag = true }\n"),
        "{config}"
    );
}

#[test]
fn a_source_config_without_private_packages_writes_no_such_key() {
    let root = temp_repo("bumpy-no-private-packages");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        r#"{"baseBranch": "main"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("oakum config");
    assert!(!config.contains("private-packages"), "{config}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("carried over: `privatePackages`"),
        "{stdout}"
    );
    assert!(
        stdout.contains("not carried over: `baseBranch` (`.bumpy/_config.json` is untouched)"),
        "{stdout}"
    );
}

#[test]
fn a_non_boolean_private_packages_axis_is_reported_and_skipped() {
    let root = temp_repo("bumpy-private-packages-bad");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(
        root.join(".bumpy/_config.json"),
        r#"{"privatePackages": {"version": "yes"}}"#,
    )
    .expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains(
            "`privatePackages.version` in `.bumpy/_config.json` is `\"yes\"`, not a boolean"
        ),
        "names the value it could not read: {err}"
    );
    assert!(
        err.contains("no settings carried from it"),
        "says what the skip cost: {err}"
    );
    assert!(
        config_path(&root).exists(),
        "an unusable source setting does not stop the migration"
    );
}

#[test]
fn bumpy_pending_files_are_copied_into_changeset() {
    let root = temp_repo("bumpy");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let body = fs::read_to_string(root.join(".changeset/feat.md")).expect("copied");
    assert_eq!(body, "---\ncore: minor\n---\nnote\n");
    assert!(root.join(".bumpy/feat.md").is_file());
    assert!(config_path(&root).is_file());
}

#[test]
fn knope_pre1_feature_is_expected_plan_divergence() {
    let root = temp_repo("knope-feature");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/feat.md"), "---\ncore: minor\n---\n").expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("pending:"), "{stdout}");
    assert!(
        stdout.contains("knope maps a pending feature on a pre-1.0 package to patch"),
        "{stdout}"
    );
    assert!(!stdout.contains("unexpected difference"), "{stdout}");
    assert!(config_path(&root).is_file());
}

#[test]
fn knope_pre1_patch_plans_match() {
    let root = temp_repo("knope-patch");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/feat.md"), "---\ncore: patch\n---\n").expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("will exit unverified"), "{stdout}");
    assert!(!stdout.contains("unexpected difference"), "{stdout}");
}

#[test]
fn unexpected_plan_difference_keeps_transform() {
    let root = temp_repo("plan-diff");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/feat.md"), "---\ncore: major\n---\n").expect("bump");
    let output = migrate_args(&root, &["--versioning", "semver", "--yes"]);
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("plan comparison: unexpected difference"),
        "{stdout}"
    );
    assert!(
        stdout.contains("core (cargo)"),
        "unexpected banner should name a package under compare: {stdout}"
    );
    assert!(stderr.contains("migrated files were kept"), "{stderr}");
    assert!(
        !stderr.contains("unverified"),
        "unexpected diffs are hard failures, not unverified: {stderr}"
    );
    assert!(stdout.contains("remaining"), "{stdout}");
    let remaining = stdout.find("remaining").expect("remaining");
    let banner = stdout
        .find("plan comparison: unexpected difference")
        .expect("banner");
    assert!(remaining > banner, "{stdout}");
    let bump = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert_eq!(bump, "---\ncore: major\n---\n");
    assert!(config_path(&root).is_file());
}

#[test]
fn unknown_package_is_reported_not_dropped() {
    let root = temp_repo("unknown");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"ghost\": minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("unknown package `ghost` in `.changeset/feat.md`"),
        "{stdout}"
    );
    let body = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert_eq!(body, "---\nghost: minor\n---\nnote\n");
}

#[test]
fn changeset_subdirectory_is_reported() {
    let root = temp_repo("subdir");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir_all(root.join(".changeset/nested")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": patch\n---\n",
    )
    .expect("bump");
    fs::write(root.join(".changeset/nested/skip.md"), "ignored\n").expect("nested");
    fs::write(
        root.join(".changeset/nested/quoted.md"),
        "---\n\"core\": patch\n---\n",
    )
    .expect("nested bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("subdirectory `.changeset/nested` (ignored)"),
        "{stdout}"
    );
    let nested = fs::read_to_string(root.join(".changeset/nested/skip.md")).expect("nested");
    assert_eq!(nested, "ignored\n");
    let nested_bump =
        fs::read_to_string(root.join(".changeset/nested/quoted.md")).expect("nested bump");
    assert_eq!(nested_bump, "---\n\"core\": patch\n---\n");
}

#[test]
fn knope_pre1_major_plans_match_without_flag() {
    let root = temp_repo("knope-major");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/feat.md"), "---\ncore: major\n---\n").expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("will exit unverified"), "{stdout}");
    assert!(!stdout.contains("unexpected difference"), "{stdout}");
}

#[test]
fn knope_pre1_feature_cascade_is_expected_divergence() {
    let root = temp_repo("knope-cascade");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"lib\", \"app\"]\n",
    )
    .expect("workspace");
    fs::create_dir_all(root.join("lib/src")).expect("lib src");
    fs::write(
        root.join("lib/Cargo.toml"),
        "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("lib manifest");
    fs::write(root.join("lib/src/lib.rs"), "").expect("lib src");
    fs::create_dir_all(root.join("app/src")).expect("app src");
    fs::write(
        root.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ncore = { path = \"../lib\", version = \"0.1.0\" }\n",
    )
    .expect("app manifest");
    fs::write(root.join("app/src/lib.rs"), "").expect("app src");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/feat.md"), "---\ncore: minor\n---\n").expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("knope maps a pending feature on a pre-1.0 package to patch"),
        "{stdout}"
    );
    assert!(!stdout.contains("unexpected difference"), "{stdout}");
}

#[test]
fn knope_pre1_feature_transitive_cascade_is_expected_divergence() {
    let root = temp_repo("knope-transitive");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"lib\", \"mid\", \"app\"]\n",
    )
    .expect("workspace");
    fs::create_dir_all(root.join("lib/src")).expect("lib src");
    fs::write(
        root.join("lib/Cargo.toml"),
        "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("lib manifest");
    fs::write(root.join("lib/src/lib.rs"), "").expect("lib src");
    fs::create_dir_all(root.join("mid/src")).expect("mid src");
    fs::write(
        root.join("mid/Cargo.toml"),
        "[package]\nname = \"mid\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ncore = { path = \"../lib\", version = \"0.1.0\" }\n",
    )
    .expect("mid manifest");
    fs::write(root.join("mid/src/lib.rs"), "").expect("mid src");
    fs::create_dir_all(root.join("app/src")).expect("app src");
    fs::write(
        root.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nmid = { path = \"../mid\", version = \"=0.1.0\" }\n",
    )
    .expect("app manifest");
    fs::write(root.join("app/src/lib.rs"), "").expect("app src");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/feat.md"), "---\ncore: minor\n---\n").expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("knope maps a pending feature on a pre-1.0 package to patch"),
        "{stdout}"
    );
    assert!(!stdout.contains("unexpected difference"), "{stdout}");
}

#[test]
fn quoted_rewrite_is_listed_as_pending() {
    let root = temp_repo("pending-rewrite");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("pending:"), "{stdout}");
    assert!(stdout.contains("rewrite .changeset/feat.md"), "{stdout}");
    let body = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert_eq!(body, "---\ncore: minor\n---\nnote\n");
}

#[test]
fn mixed_known_and_unknown_packages_are_kept() {
    let root = temp_repo("mixed-unknown");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\ncore: patch\n\"ghost\": minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("unknown package `ghost` in `.changeset/feat.md`"),
        "{stdout}"
    );
    let body = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert_eq!(body, "---\ncore: patch\nghost: minor\n---\nnote\n");
}

#[test]
fn bump_files_without_packages_are_unverified() {
    let root = temp_repo("unverified");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("plan comparison skipped: no packages discovered"),
        "{stdout}"
    );
    assert!(!stdout.contains("unknown package"), "{stdout}");
    assert!(stdout.contains("remaining"), "{stdout}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(stderr.contains("migrated files were kept"), "{stderr}");
    assert!(config_path(&root).is_file());
    let body = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert_eq!(body, "---\ncore: minor\n---\nnote\n");
}

#[test]
fn bumpy_files_without_packages_are_unverified() {
    let root = temp_repo("unverified-bumpy");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(
        root.join(".bumpy/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    let output = migrate(&root);
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("plan comparison skipped: no packages discovered"),
        "{stdout}"
    );
    assert!(stdout.contains("remaining"), "{stdout}");
    assert!(stderr.contains("unverified"), "{stderr}");
    assert!(config_path(&root).is_file());
}

#[test]
fn a_mismatched_pin_refuses() {
    let root = temp_repo("toolver");
    fs::create_dir(root.join(".changeset")).expect("changeset");
    fs::write(config_path(&root), "").expect("config");
    write_install_pin(&root, "9.9.9");
    let output = migrate(&root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("install oakum `9.9.9`"), "{stderr}");
    assert!(
        !root.join(".changeset/_schema.json").exists(),
        "schema written on refusal"
    );
    assert!(
        !root.join(".changeset/README.md").exists(),
        "readme written on refusal"
    );
}

/// A pin can exist before any oakum config does.
#[test]
fn a_mismatched_pin_stops_migrate_on_a_fresh_repository() {
    let root = temp_repo("fresh-mismatch");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\ncore: minor\n---\nnote\n",
    )
    .expect("bump");
    write_install_pin(&root, "0.0.1");
    let output = migrate(&root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "raise the pin in .github/workflows/release.yml to `{BINARY_VERSION}`"
        )),
        "{stderr}"
    );
    assert!(!config_path(&root).exists(), "config written on refusal");
}

#[test]
fn non_tty_without_yes_refuses_after_the_plan_and_writes_nothing() {
    let root = temp_repo("non-tty-stdin");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    let before = RepoState::capture(&root);
    let server = mock_action_pins();
    let mut child = migrate_command(&root)
        .env("GITHUB_API_URL", server.base_url())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"y\n")
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait");
    assert!(
        !output.status.success(),
        "non-TTY without --yes must refuse"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("pending:"),
        "the plan is still shown: {stdout}"
    );
    assert!(stdout.contains("rewrite .changeset/feat.md"), "{stdout}");
    assert!(
        stderr.contains("stdin is not a terminal; rerun with --yes to apply the changes above"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("Apply these changes?"),
        "non-TTY must not prompt: {stderr}"
    );
    RepoState::assert_unchanged(&before, &root, "non-TTY refusal");
}

#[cfg(unix)]
#[test]
fn tty_decline_leaves_repository_unchanged() {
    let root = temp_repo("tty-decline");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    let bump_before = fs::read(root.join(".changeset/feat.md")).expect("bump");
    let before = RepoState::capture(&root);
    let server = mock_action_pins();
    let output = migrate_on_tty(&root, &server.base_url(), &[], Some("n\n"));
    assert!(
        !output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("Apply these changes?"),
        "TTY must prompt: {combined}"
    );
    let prompt_at = combined
        .find("Apply these changes?")
        .expect("prompt position");
    let before_prompt = &combined[..prompt_at];
    assert!(before_prompt.contains("pending:"), "{combined}");
    assert!(
        before_prompt.contains("rewrite .changeset/feat.md"),
        "{combined}"
    );
    assert!(
        combined.contains("migration cancelled"),
        "decline must name cancellation: {combined}"
    );
    RepoState::assert_unchanged(&before, &root, "TTY decline");
    assert!(!config_path(&root).exists());
    assert_eq!(
        fs::read(root.join(".changeset/feat.md")).expect("bump"),
        bump_before
    );
}
/// A question that cannot be shown cannot be answered. With stderr's reader
/// gone the prompt's write is refused and the run stops before any write —
/// exit 1, the refusal's own code, not the driver's 124 for a wizard that ran
/// blind on an empty read.
#[cfg(unix)]
#[test]
fn a_prompt_nobody_can_receive_stops_the_migration() {
    let root = temp_repo("dead-stderr-prompt");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    let server = mock_action_pins();
    let output = migrate_on_tty_touching(&root, &server.base_url(), &[], None, None, true);
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("DRIVER: child did not exit"),
        "the run hung instead of refusing: {output:?}"
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        !config_path(&root).exists(),
        "nothing is written before the answer"
    );
}

#[cfg(unix)]
#[test]
fn tty_yes_skips_prompt_and_migrates() {
    let root = temp_repo("tty-yes");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    let server = mock_action_pins();
    let output = migrate_on_tty(&root, &server.base_url(), &["--yes"], None);
    assert_migrate_unverified_kept(&output, &root);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !combined.contains("Apply these changes?"),
        "TTY --yes must skip the prompt: {combined}"
    );
    assert!(config_path(&root).is_file());
    let body = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert_eq!(body, "---\ncore: minor\n---\nnote\n");
}

#[test]
fn yes_flag_migrates_on_non_tty() {
    let root = temp_repo("yes-flag");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    let output = migrate_args(&root, &["--yes"]);
    assert_migrate_unverified_kept(&output, &root);
    assert!(config_path(&root).is_file());
}

#[cfg(unix)]
fn migrate_with_path(root: &Fixture, path_prefix: &Path) -> std::process::Output {
    migrate_with_path_stdout(root, path_prefix, Stdio::piped())
}

#[cfg(unix)]
fn migrate_with_path_stdout(
    root: &Fixture,
    path_prefix: &Path,
    stdout: Stdio,
) -> std::process::Output {
    let server = mock_action_pins();
    migrate_command(root)
        .arg("--yes")
        .env("GITHUB_API_URL", server.base_url())
        .env("PATH", hermetic_path(root, Some(path_prefix)))
        .stdout(stdout)
        .output()
        .expect("oakum migrate")
}

/// A `bumpy` on PATH whose `status --json` plans one release for `core` from
/// 0.1.0: agreeing with oakum or not is the caller's choice of `kind`.
#[cfg(unix)]
fn bumpy_shim(root: &Fixture, kind: &str, new_version: &str) -> PathBuf {
    let shim_dir = path_shim(
        root,
        "bumpy",
        format!(
            r#"#!/bin/sh
if [ "$1" = status ] && [ "$2" = --json ]; then
  printf '%s\n' '{{"releases":[{{"name":"core","type":"{kind}","oldVersion":"0.1.0","newVersion":"{new_version}"}}],"packageNames":["core"],"bumpFiles":[]}}'
  exit 0
fi
exit 1
"#
        ),
    );
    shim_dir
}

/// A definitive finding outranks a look that did not happen. The source tool
/// disagreed with oakum — the parity check's whole purpose — and the gate look
/// also failed; reporting the second would tell a caller the transform went
/// unverified when oakum had verified that it changed the release plan. The CI
/// recipe in `docs/guide/github-actions.md` fails only on `1`, so the wrong
/// order here waves a corrupted transform through.
#[cfg(unix)]
#[test]
fn a_plan_divergence_outranks_a_failed_gate_look() {
    let root = temp_repo("bumpy-divergence-and-gate-failure");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    let shim_dir = bumpy_shim(&root, "major", "9.9.9");
    commit(&root, "seed");
    let index = root.join(".git/index");
    let truncated: Vec<u8> = fs::read(&index)
        .expect("index")
        .into_iter()
        .take(8)
        .collect();
    fs::write(&index, truncated).expect("truncate");

    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("plan comparison: unexpected difference"),
        "{stdout}"
    );
    assert!(
        stderr.contains("the release plan changed"),
        "the finding reaches stderr, not the gate's excuse: {stderr}"
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "a finding is exit 1 even when a look also failed: {stdout}{stderr}"
    );
}

/// A finding outranks a refused record for the exit code, and still carries
/// it: a caller with an empty stdout is told the plan changed and that the
/// files were written, in one line.
#[cfg(unix)]
#[test]
fn a_finding_still_names_a_refused_record() {
    let root = temp_repo("bumpy-divergence-dead-stdout");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    let shim_dir = bumpy_shim(&root, "major", "9.9.9");
    commit(&root, "seed");
    let output = migrate_with_path_stdout(&root, &shim_dir, support::dead_stdout());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error: migrated files were kept; the release plan changed; and the record `wrote .changeset/feat.md from .bumpy/feat.md`"),
        "{stderr}"
    );
    assert_eq!(
        stderr.matches("migrated files were kept").count(),
        1,
        "{stderr}"
    );
}

/// An unverified comparison and a failed gate look share their opening
/// clause; joined, it is said once.
#[cfg(unix)]
#[test]
fn a_joined_verdict_says_kept_once() {
    let root = temp_repo("bumpy-no-tool-and-gate-failure");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    commit(&root, "seed");
    let index = root.join(".git/index");
    let truncated: Vec<u8> = fs::read(&index)
        .expect("index")
        .into_iter()
        .take(8)
        .collect();
    fs::write(&index, truncated).expect("truncate");
    let output = migrate(&root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("source-tool before-plan unavailable")
            && stderr.contains("; and oakum could not look for files gating"),
        "{stderr}"
    );
    assert_eq!(
        stderr.matches("migrated files were kept").count(),
        1,
        "{stderr}"
    );
}

/// A refused record and a failed gate look are the same class, and the look's
/// own step went to the same dead stdout, so the one verdict carries both.
#[cfg(unix)]
#[test]
fn a_refused_record_still_names_a_failed_gate_look() {
    let root = temp_repo("bumpy-dead-stdout-and-gate-failure");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    let shim_dir = bumpy_shim(&root, "minor", "0.2.0");
    commit(&root, "seed");
    let index = root.join(".git/index");
    let truncated: Vec<u8> = fs::read(&index)
        .expect("index")
        .into_iter()
        .take(8)
        .collect();
    fs::write(&index, truncated).expect("truncate");

    let output = migrate_with_path_stdout(&root, &shim_dir, support::dead_stdout());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("could not be delivered to stdout")
            && stderr.contains(
                "; and oakum could not look for files gating on the old bump-file directory"
            ),
        "one verdict, both causes: {stderr}"
    );
    assert_eq!(stderr.matches("unverified:").count(), 1, "{stderr}");
}

/// `code()` is `None` exactly when a signal killed the child, and the old
/// `unwrap_or(-1)` rendered that as `exited -1` — a status no shell reports,
/// sending a reader debugging an OOM or sandbox kill after the wrong thing. The
/// git layer in this same crate already says it properly.
#[cfg(unix)]
#[test]
fn a_source_tool_killed_by_a_signal_is_not_reported_as_exit_minus_one() {
    let root = temp_repo("bumpy-signalled");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    let shim_dir = path_shim(&root, "bumpy", "#!/bin/sh\nkill -9 $$\n");

    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("was terminated by a signal"), "{stdout}");
    assert!(!stdout.contains("exited -1"), "{stdout}");
}

/// An error envelope is not a status document. `#[serde(default)]` on
/// `releases` made any JSON object deserialize to zero releases, so a crashing
/// bumpy's `{"error": …}` at exit 1 was read as an empty plan and certified as
/// the before-plan. The spec licenses "exit 1 with no releases", which is a
/// different sentence.
#[cfg(unix)]
#[test]
fn a_bumpy_error_envelope_is_not_read_as_an_empty_plan() {
    let root = temp_repo("bumpy-error-envelope");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    let shim_dir = path_shim(
        &root,
        "bumpy",
        r#"#!/bin/sh
printf '%s' '{"error":"database is locked","code":"EBUSY"}'
exit 1
"#,
    );

    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("before-plan from bumpy"),
        "a crash is not a before-plan: {stdout}"
    );
    assert!(
        !stdout.contains("read as nothing pending"),
        "the carve-out is for no releases, not for no status document: {stdout}"
    );
    assert_eq!(output.status.code(), Some(2), "{stdout}");
}

/// The carve-out reads a child that did not exit 0, so a difference measured
/// against it is not evidence the transform changed anything — the tool may
/// simply have crashed. knope and changesets refuse such a plan outright; bumpy
/// is the only arm that accepts one, and it was the only arm that could turn a
/// failed child into a definitive exit 1.
#[cfg(unix)]
#[test]
fn a_divergence_from_a_convention_read_plan_is_unverified_not_a_finding() {
    let root = temp_repo("bumpy-convention-divergence");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    // Exit 1, no releases, nothing on stderr: the convention. oakum plans a
    // minor for `core`, so the two disagree.
    let shim_dir = path_shim(
        &root,
        "bumpy",
        r#"#!/bin/sh
printf '%s' '{"releases":[],"packageNames":["core"],"bumpFiles":[]}'
exit 1
"#,
    );

    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("read as nothing pending"),
        "the reading is printed, so the difference is attributable: {stdout}"
    );
    assert!(
        stderr.contains("unverified"),
        "a crashed tool is not proof the transform broke: {stderr}"
    );
    assert_eq!(output.status.code(), Some(2), "{stdout}{stderr}");
}

#[cfg(unix)]
#[test]
fn bumpy_source_plan_shim_exits_verified() {
    let root = temp_repo("bumpy-shim-ok");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    let shim_dir = bumpy_shim(&root, "minor", "0.2.0");
    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("before-plan from bumpy"), "{stdout}");
    assert!(!stderr.contains("unverified"), "{stderr}");
    assert!(config_path(&root).is_file());
}

#[cfg(unix)]
#[test]
fn bumpy_broken_shim_exits_unverified() {
    let root = temp_repo("bumpy-shim-bad");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    let shim_dir = path_shim(
        &root,
        "bumpy",
        r"#!/bin/sh
echo 'not-json' >&1
exit 0
",
    );
    let output = migrate_with_path(&root, &shim_dir);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("source tool bumpy not runnable"),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn changesets_source_plan_shim_exits_verified() {
    let root = temp_repo("changeset-shim-ok");
    cargo_package(&root, "core", "1.0.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\ncore: patch\n---\nnote\n",
    )
    .expect("bump");
    let shim_dir = path_shim(
        &root,
        "changeset",
        r#"#!/bin/sh
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ -z "$out" ]; then
  echo "missing --output" >&2
  exit 1
fi
printf '%s\n' '{"releases":[{"name":"core","type":"patch","oldVersion":"1.0.0","newVersion":"1.0.1"}]}' > "$out"
exit 0
"#,
    );
    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("before-plan from changesets"), "{stdout}");
    assert!(
        stdout.contains("plan comparison: 1 package(s) planned by changesets and by oakum; match"),
        "{stdout}"
    );
    assert!(!stderr.contains("unverified"), "{stderr}");
}

/// A project oakum cannot read leaves an npm release unverified (ADR-0046),
/// refused before anything is written even when changesets answers.
#[cfg(unix)]
#[test]
fn changesets_beside_an_unread_project_exits_unverified() {
    let root = temp_repo("changeset-shim-unread");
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
    for (dir, file, text) in [
        (
            "core",
            "package.json",
            r#"{"name":"core","version":"1.0.0"}"#,
        ),
        ("glue", "package.yaml", "name: glue\nprivate: true"),
    ] {
        fs::create_dir_all(root.join("packages").join(dir)).expect("project");
        fs::write(
            root.join("packages").join(dir).join(file),
            format!("{text}\n"),
        )
        .expect("manifest");
    }
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\ncore: patch\n---\nnote\n",
    )
    .expect("bump");
    let shim_dir = path_shim(
        &root,
        "changeset",
        r#"#!/bin/sh
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf '%s\n' '{"releases":[{"name":"core","type":"patch","oldVersion":"1.0.0","newVersion":"1.0.1"}]}' > "$out"
exit 0
"#,
    );
    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(2),
        "stdout={stdout}\nstderr={stderr}"
    );
    assert!(
        stderr.contains("oakum does not read `packages/glue/package.yaml`"),
        "stdout={stdout}\nstderr={stderr}"
    );
    assert!(
        !root.join(".changeset/_config.toml").exists(),
        "refused before writing: stdout={stdout}\nstderr={stderr}"
    );
}

/// A tool that answers and exits while something it started still holds its
/// output has not finished answering: the plan it wrote is not trusted.
#[cfg(unix)]
#[test]
fn a_changesets_answer_still_held_open_at_the_deadline_is_unverified() {
    let root = temp_repo("changeset-shim-stalled");
    cargo_package(&root, "core", "1.0.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\ncore: patch\n---\nnote\n",
    )
    .expect("bump");
    let shim_dir = path_shim(
        &root,
        "changeset",
        format!(
            r#"#!/bin/sh
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf '%s\n' '{{"releases":[{{"name":"core","type":"patch","oldVersion":"1.0.0","newVersion":"1.0.1"}}]}}' > "$out"
{} 5 &
exit 0
"#,
            support::tools::ambient_tool("sleep").display()
        ),
    );

    let server = mock_action_pins();
    let output = migrate_command(&root)
        .arg("--yes")
        .env("GITHUB_API_URL", server.base_url())
        .env("PATH", hermetic_path(&root, Some(&shim_dir)))
        .env("OAKUM_REMOTE_DEADLINE", "1")
        .output()
        .expect("oakum migrate");

    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("`changeset` exited but something it spawned still held its output open")
            && stdout.contains("OAKUM_REMOTE_DEADLINE"),
        "{stdout}"
    );
}

/// The empty case is the normal one — a repository is usually migrated right
/// after a release, with nothing pending — so the comparison designed to prove
/// the transform is most often run over two empty plans, which agree no matter
/// what the transform does (`okm-404.6`).
#[cfg(unix)]
#[test]
fn nothing_pending_on_either_side_is_not_called_a_match() {
    let root = temp_repo("changeset-shim-empty");
    cargo_package(&root, "core", "1.0.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog"}"#,
    )
    .expect("config");
    let shim_dir = path_shim(
        &root,
        "changeset",
        r#"#!/bin/sh
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ -z "$out" ]; then
  echo "missing --output" >&2
  exit 1
fi
printf '%s\n' '{"releases":[]}' > "$out"
exit 0
"#,
    );
    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "plan comparison: nothing pending under changesets or oakum; the transform was not exercised"
        ),
        "{stdout}"
    );
    assert!(
        !stdout.contains("; match"),
        "two empty plans agree trivially, which is not a match: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn knope_source_plan_shim_expected_fallout_exits_verified() {
    let root = temp_repo("knope-shim-ok");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/feat.md"), "---\ncore: minor\n---\n").expect("bump");
    // Real knope maps 0.x feature → patch; oakum after → minor.
    // Shim uses knope ≥0.23 `version = …` form.
    let shim_dir = path_shim(
        &root,
        "knope",
        r#"#!/bin/sh
echo "Would add the following to Cargo.toml: version = 0.1.1"
exit 0
"#,
    );
    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("before-plan from knope"), "{stdout}");
    assert!(
        stdout.contains("knope maps a pending feature on a pre-1.0 package to patch"),
        "{stdout}"
    );
    assert!(!stderr.contains("unverified"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn knope_failed_exit_with_scrape_is_unverified() {
    let root = temp_repo("knope-shim-fail-exit");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/feat.md"), "---\ncore: patch\n---\n").expect("bump");
    let shim_dir = path_shim(
        &root,
        "knope",
        r#"#!/bin/sh
echo "Would add the following to Cargo.toml: version = 0.1.1"
exit 1
"#,
    );
    let output = migrate_with_path(&root, &shim_dir);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("source tool knope not runnable"),
        "{stdout}"
    );
}

/// knope prints nothing and exits 0 when nothing is pending, the usual time
/// to migrate; that is an empty before-plan to compare, not an unavailable
/// tool.
#[cfg(unix)]
#[test]
fn knope_silent_dry_run_is_an_empty_before_plan() {
    let root = temp_repo("knope-shim-nothing-pending");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    let shim_dir = path_shim(&root, "knope", "#!/bin/sh\nexit 0\n");
    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("plan comparison: before-plan from knope"),
        "{stdout}"
    );
    assert!(
        stdout.contains("plan comparison: nothing pending under knope or oakum"),
        "{stdout}"
    );
    assert!(!stderr.contains("unverified"), "{stderr}");
}

/// oakum maps no scope to a package, so knope's `scopes` lists are named among
/// the remaining steps rather than dropped without a word.
#[cfg(unix)]
#[test]
fn knope_scopes_lists_are_named_as_not_carried_over() {
    let root = temp_repo("knope-scopes");
    cargo_package(&root, "core", "0.1.0");
    fs::write(
        root.join("knope.toml"),
        "[package]\nversioned_files = [\"Cargo.toml\"]\nscopes = [\"engine\", \"cli\"]\n",
    )
    .expect("knope");
    let shim_dir = path_shim(&root, "knope", "#!/bin/sh\nexit 0\n");
    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "- knope `scopes` for the package (`engine`, `cli`) were not carried over: oakum maps no scope to a package"
        ),
        "{stdout}"
    );

    let monorepo = temp_repo("knope-scopes-packages");
    cargo_package(&monorepo, "core", "0.1.0");
    fs::write(
        monorepo.join("knope.toml"),
        "[packages.core]\nversioned_files = [\"Cargo.toml\"]\nscopes = [\"engine\"]\n",
    )
    .expect("knope");
    let shim_dir = path_shim(&monorepo, "knope", "#!/bin/sh\nexit 0\n");
    let stdout =
        String::from_utf8_lossy(&migrate_with_path(&monorepo, &shim_dir).stdout).into_owned();
    assert!(
        stdout.contains("- knope `scopes` for `core` (`engine`) were not carried over"),
        "{stdout}"
    );

    let plain = temp_repo("knope-no-scopes");
    cargo_package(&plain, "core", "0.1.0");
    fs::write(
        plain.join("knope.toml"),
        "[package]\nversioned_files = [\"Cargo.toml\"]\n",
    )
    .expect("knope");
    let shim_dir = path_shim(&plain, "knope", "#!/bin/sh\nexit 0\n");
    let stdout = String::from_utf8_lossy(&migrate_with_path(&plain, &shim_dir).stdout).into_owned();
    assert!(!stdout.contains("knope `scopes`"), "{stdout}");

    let empty = temp_repo("knope-empty-scopes");
    cargo_package(&empty, "core", "0.1.0");
    fs::write(empty.join("knope.toml"), "[package]\nscopes = []\n").expect("knope");
    let shim_dir = path_shim(&empty, "knope", "#!/bin/sh\nexit 0\n");
    let stdout = String::from_utf8_lossy(&migrate_with_path(&empty, &shim_dir).stdout).into_owned();
    assert!(!stdout.contains("knope `scopes`"), "{stdout}");
}

/// A `knope.toml` oakum cannot parse is named in one step, not a parse error
/// drawn across the list.
#[cfg(unix)]
#[test]
fn an_invalid_knope_toml_is_one_step_saying_scopes_were_not_read() {
    let root = temp_repo("knope-invalid-toml");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "[package\n").expect("knope");
    let shim_dir = path_shim(&root, "knope", "#!/bin/sh\nexit 0\n");
    let stdout = String::from_utf8_lossy(&migrate_with_path(&root, &shim_dir).stdout).into_owned();
    let step = stdout
        .lines()
        .find(|line| line.starts_with("- could not look for knope `scopes`"))
        .unwrap_or_else(|| panic!("{stdout}"));
    assert!(step.ends_with("any it had were not carried over"), "{step}");
}

/// A workflow with no `PrepareRelease` step also exits 0 silently, pending
/// work or not (measured on knope 0.22.4 and 0.23.2): knope did not plan, so
/// its silence is no before-plan.
#[cfg(unix)]
#[test]
fn knope_silence_from_a_workflow_that_never_plans_is_unverified() {
    let root = temp_repo("knope-shim-no-prepare");
    cargo_package(&root, "core", "0.1.0");
    fs::write(
        root.join("knope.toml"),
        "[[workflows]]\nname = \"release\"\n\n[[workflows.steps]]\ntype = \"Release\"\n",
    )
    .expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/fix.md"), "---\ncore: patch\n---\n").expect("bump");
    let shim_dir = path_shim(&root, "knope", "#!/bin/sh\nexit 0\n");
    let output = migrate_with_path(&root, &shim_dir);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("`release` workflow has no `PrepareRelease` step, so knope did not plan"),
        "{stdout}"
    );

    let planning = temp_repo("knope-shim-prepare");
    cargo_package(&planning, "core", "0.1.0");
    fs::write(
        planning.join("knope.toml"),
        "[[workflows]]\nname = \"release\"\n\n[[workflows.steps]]\ntype = \"PrepareRelease\"\n\n[[workflows.steps]]\ntype = \"Release\"\n",
    )
    .expect("knope");
    let shim_dir = path_shim(&planning, "knope", "#!/bin/sh\nexit 0\n");
    let output = migrate_with_path(&planning, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("before-plan from knope"), "{stdout}");
}

/// Silence from knope beside a pending bump file is still its answer, so a
/// plan oakum derives that knope does not is a finding, not a guess.
#[cfg(unix)]
#[test]
fn knope_silent_dry_run_beside_a_bump_file_is_a_finding() {
    let root = temp_repo("knope-shim-silent-pending");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/fix.md"), "---\ncore: patch\n---\n").expect("bump");
    let shim_dir = path_shim(&root, "knope", "#!/bin/sh\nexit 0\n");
    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("plan comparison: before-plan from knope"),
        "{stdout}"
    );
    assert_eq!(output.status.code(), Some(1), "{stdout}{stderr}");
}

#[cfg(unix)]
#[test]
fn knope_empty_scrape_is_unverified() {
    let root = temp_repo("knope-shim-empty");
    cargo_package(&root, "core", "0.1.0");
    fs::write(root.join("knope.toml"), "").expect("knope");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/feat.md"), "---\ncore: patch\n---\n").expect("bump");
    let shim_dir = path_shim(
        &root,
        "knope",
        r#"#!/bin/sh
echo "Would delete: .changeset/feat.md"
exit 0
"#,
    );
    let output = migrate_with_path(&root, &shim_dir);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("source tool knope not runnable"),
        "{stdout}"
    );
    // The reader sees what knope said instead of a plan.
    assert!(
        stdout.contains("first line: \"Would delete: .changeset/feat.md\""),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn bumpy_source_plan_unexpected_diff_is_hard_failure() {
    let root = temp_repo("bumpy-shim-mismatch");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    fs::write(root.join(".bumpy/feat.md"), "---\ncore: minor\n---\nnote\n").expect("bump");
    let shim_dir = bumpy_shim(&root, "minor", "0.1.9");
    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("before-plan from bumpy"), "{stdout}");
    assert!(
        stdout.contains("plan comparison: unexpected difference"),
        "{stdout}"
    );
    assert!(stderr.contains("migrated files were kept"), "{stderr}");
    assert!(
        !stderr.contains("unverified"),
        "Source unexpected diffs are hard failures: {stderr}"
    );
    assert!(config_path(&root).is_file());
}

#[cfg(unix)]
#[test]
fn bumpy_empty_releases_exit_one_is_verified() {
    let root = temp_repo("bumpy-shim-empty");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".bumpy")).expect("dir");
    fs::write(root.join(".bumpy/_config.json"), "{}").expect("config");
    let shim_dir = path_shim(
        &root,
        "bumpy",
        r#"#!/bin/sh
if [ "$1" = status ] && [ "$2" = --json ]; then
  printf '%s\n' '{"releases":[],"packageNames":["core"],"bumpFiles":[]}'
  exit 1
fi
exit 2
"#,
    );
    let output = migrate_with_path(&root, &shim_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("before-plan from bumpy"), "{stdout}");
    assert!(!stderr.contains("unverified"), "{stderr}");
}

#[test]
fn npm_workspace_template_provisions_pnpm_before_every_oakum_step() {
    let root = temp_repo("npm");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"demo\", \"version\": \"0.1.0\"}\n",
    )
    .expect("package.json");
    // Lockfile-free, the root is npm's unless this says pnpm.
    fs::write(root.join("pnpm-workspace.yaml"), "packages: []\n").expect("pnpm-workspace.yaml");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog", "access": "public"}"#,
    )
    .expect("config");
    let output = migrate_args(&root, &["--yes"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout
            .matches(&format!(
                "      - uses: pnpm/action-setup@{PNPM_SETUP_PIN}\n        with:\n          version: "
            ))
            .count(),
        4,
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains(&support::npm_version_pr_skip()), "{stdout}");
    assert_eq!(
        stdout.matches(support::NPM_INSTALL_STEP).count(),
        4,
        "{stdout}"
    );
    support::assert_pr_status_step(&stdout);
    assert!(config_path(&root).is_file());
}

/// The workflow's install path is what discovery found before the prompt, not
/// a second look after it, which read a `package.json` swapped for a directory
/// as no npm workspace and printed the Cargo workflow.
#[cfg(unix)]
#[test]
fn the_install_path_is_decided_before_the_prompt() {
    let root = temp_repo("npm-swap-at-prompt");
    let manifest = root.join("package.json");
    fs::write(
        &manifest,
        "{\"name\": \"demo\", \"version\": \"0.1.0\", \"packageManager\": \"pnpm@10.0.0\"}\n",
    )
    .expect("package.json");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"changelog": "@changesets/cli/changelog", "access": "public"}"#,
    )
    .expect("config");
    let server = mock_action_pins();
    let output = migrate_on_tty_touching(
        &root,
        &server.base_url(),
        &[],
        Some("y\n"),
        Some(Touch::Directory(&manifest)),
        false,
    );
    assert!(manifest.is_dir(), "the driver never swapped package.json");
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(support::NPM_INSTALL_STEP.trim()),
        "{stdout}"
    );
    assert!(!stdout.contains("taiki-e/install-action"), "{stdout}");
}

#[test]
fn an_existing_readme_is_kept_and_named() {
    let root = temp_repo("keep-readme");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/README.md"), "# changesets\n").expect("readme");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("is not a bump file: oakum and @changesets/cli v3 skip it"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "write .changeset/_config.toml and write .changeset/_schema.json (keeping the existing .changeset/README.md)"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("kept .changeset/README.md (oakum did not write it; left as is)"),
        "{stdout}"
    );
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
    assert_eq!(
        fs::read_to_string(root.join(".changeset/README.md")).expect("readme"),
        "# changesets\n"
    );
}

#[test]
fn a_rerun_restores_missing_owned_files() {
    let root = temp_repo("restore-owned");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let first = migrate(&root);
    assert_migrate_unverified_kept(&first, &root);
    fs::remove_file(root.join(".changeset/README.md")).expect("rm readme");
    fs::remove_file(root.join(".changeset/_schema.json")).expect("rm schema");
    let config_before = fs::read_to_string(config_path(&root)).expect("config");
    let output = migrate(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("pending:\n  write .changeset/_schema.json and .changeset/README.md"),
        "{stdout}"
    );
    assert!(
        stdout.contains("created .changeset/_schema.json"),
        "{stdout}"
    );
    assert!(stdout.contains("created .changeset/README.md"), "{stdout}");
    assert!(stdout.contains("already migrated"), "{stdout}");
    assert!(root.join(".changeset/README.md").is_file());
    assert!(root.join(".changeset/_schema.json").is_file());
    assert_eq!(
        fs::read_to_string(config_path(&root)).expect("config"),
        config_before
    );
}

/// A rerun's restored files are landed writes like a first run's: their
/// records are delivered, every write still happens when a record is refused,
/// and the run exits unverified naming what never arrived.
#[test]
fn a_restored_file_nobody_can_hear_of_is_not_success() {
    let root = temp_repo("restore-owned-dead-stdout");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    assert_migrate_unverified_kept(&migrate(&root), &root);
    fs::remove_file(root.join(".changeset/README.md")).expect("rm readme");
    fs::remove_file(root.join(".changeset/_schema.json")).expect("rm schema");
    let server = mock_action_pins();
    let writer = support::dead_stdout();
    let output = migrate_command(&root)
        .arg("--yes")
        .env("GITHUB_API_URL", server.base_url())
        .stdout(writer)
        .output()
        .expect("oakum migrate");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("the record `created .changeset/_schema.json` and, after it, the record `created .changeset/README.md` could not be delivered to stdout"),
        "{stderr}"
    );
    assert!(root.join(".changeset/README.md").is_file());
    assert!(root.join(".changeset/_schema.json").is_file());
}

#[test]
fn a_single_quoted_scoped_key_keeps_its_quotes() {
    let root = temp_repo("single-quoted");
    fs::write(
        root.join("package.json"),
        "{\"name\": \"@acme/core\", \"version\": \"0.1.0\"}\n",
    )
    .expect("package.json");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n'@acme/core': minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let body = fs::read_to_string(root.join(".changeset/feat.md")).expect("bump");
    assert_eq!(body, "---\n'@acme/core': minor\n---\nnote\n");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("rewrote"), "{stdout}");
}

#[test]
fn a_readme_that_is_a_directory_refuses_before_any_write() {
    let root = temp_repo("readme-dir");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir_all(root.join(".changeset/README.md")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let output = migrate(&root);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("`.changeset/README.md` exists and is not a regular file"),
        "{stderr}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("pending:"), "{stdout}");
    assert_eq!(
        fs::read_to_string(root.join(".changeset/feat.md")).expect("bump"),
        "---\n\"core\": minor\n---\nnote\n"
    );
    assert!(!root.join(".changeset/_schema.json").exists());
    assert!(!config_path(&root).exists());
}

#[test]
fn a_stale_schema_is_announced_as_replaced() {
    let root = temp_repo("stale-schema");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/_schema.json"), "{\"stale\": true}\n").expect("schema");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "write .changeset/_config.toml and .changeset/README.md, and replace the existing .changeset/_schema.json"
        ),
        "{stdout}"
    );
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
    assert!(
        !fs::read_to_string(root.join(".changeset/_schema.json"))
            .expect("schema")
            .contains("stale"),
        "schema not replaced"
    );
}

#[test]
fn oakums_own_readme_left_by_an_interrupted_run_counts_as_written() {
    let root = temp_repo("own-readme");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let first = migrate(&root);
    assert_migrate_unverified_kept(&first, &root);
    fs::remove_file(config_path(&root)).expect("rm config");
    fs::remove_file(root.join(".changeset/_schema.json")).expect("rm schema");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("kept .changeset/README.md"), "{stdout}");
    assert!(
        stdout.contains(
            "remove `.changeset/_schema.json`, `.changeset/README.md`, and `.changeset/_config.toml` to uninstall"
        ),
        "{stdout}"
    );
}

#[test]
fn a_changesets_changelog_title_is_a_remaining_step() {
    let root = temp_repo("changelog-title");
    cargo_package(&root, "core", "0.1.0");
    fs::write(
        root.join("CHANGELOG.md"),
        "# @scope/core\n\n## 0.1.0\n\n### Patch Changes\n\n- first\n",
    )
    .expect("changelog");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "- CHANGELOG.md does not start with `# Changelog`; oakum will not append without a recognized heading; change the first line to `# Changelog` (the old title can stay as a line under it)"
        ),
        "{stdout}"
    );
    assert_eq!(
        fs::read_to_string(root.join("CHANGELOG.md")).expect("changelog"),
        "# @scope/core\n\n## 0.1.0\n\n### Patch Changes\n\n- first\n",
        "migrate reports the title; it does not rewrite a file it did not create"
    );
}

#[cfg(unix)]
#[test]
fn a_dangling_changelog_symlink_is_a_remaining_step() {
    let root = temp_repo("changelog-dangling");
    cargo_package(&root, "core", "0.1.0");
    std::os::unix::fs::symlink("docs/CHANGELOG.md", root.join("CHANGELOG.md")).expect("link");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "- `CHANGELOG.md` is a symlink to `docs/CHANGELOG.md`, which does not exist; point it at a file, or remove it"
        ),
        "{stdout}"
    );
}

#[test]
fn a_private_packages_changelog_title_is_not_a_remaining_step() {
    let root = temp_repo("changelog-private");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"internal\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n",
    )
    .expect("Cargo.toml");
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(root.join("src/lib.rs"), "").expect("lib.rs");
    fs::write(root.join("CHANGELOG.md"), "# internal\n").expect("changelog");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("CHANGELOG.md does not start with"),
        "version never writes a private package's changelog by default: {stdout}"
    );
}

#[test]
fn a_stray_staging_file_is_named_before_the_plan() {
    let root = temp_repo("staging-file");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    fs::write(
        root.join(".changeset/.feat.md.oakum-write.4242.123456.0"),
        "partial",
    )
    .expect("staging file");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = "`.changeset/.feat.md.oakum-write.4242.123456.0` is an oakum staging file; if no oakum run is in progress, remove it";
    let named_at = stdout.find(line).unwrap_or_else(|| panic!("{stdout}"));
    let plan_at = stdout
        .find("pending:")
        .unwrap_or_else(|| panic!("{stdout}"));
    assert!(named_at < plan_at, "named before the plan: {stdout}");
    assert!(
        root.join(".changeset/.feat.md.oakum-write.4242.123456.0")
            .is_file(),
        "migrate names the file; it does not sweep it"
    );
}

#[test]
fn a_stray_staging_file_is_reported_when_already_migrated() {
    let root = temp_repo("staging-file-again");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let first = migrate(&root);
    assert_migrate_unverified_kept(&first, &root);
    fs::write(
        root.join(".changeset/.feat.md.oakum-write.4242.123456.0"),
        "partial",
    )
    .expect("staging file");
    let output = migrate(&root);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("`.changeset/.feat.md.oakum-write.4242.123456.0` is an oakum staging file"),
        "{stdout}"
    );
    assert!(stdout.contains("already migrated"), "{stdout}");
}

#[test]
fn a_current_schema_is_announced_as_unchanged() {
    let root = temp_repo("current-schema");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let first = migrate(&root);
    assert_migrate_unverified_kept(&first, &root);
    fs::remove_file(root.join(".changeset/_config.toml")).expect("drop config");
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("unchanged .changeset/_schema.json"),
        "a byte-identical schema is not a replacement: {stdout}"
    );
    assert!(
        !stdout.contains("replaced .changeset/_schema.json"),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn a_readme_that_appears_during_the_prompt_is_reported_and_kept() {
    let root = temp_repo("tty-readme-appears");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let server = mock_action_pins();
    let readme = root.join(".changeset/README.md");
    let output = migrate_on_tty_touching(
        &root,
        &server.base_url(),
        &[],
        Some("y\n"),
        Some(Touch::Write(&readme, "user readme\n")),
        false,
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains(
            "changed while waiting:\r\n  write .changeset/_config.toml and write .changeset/_schema.json (keeping the existing .changeset/README.md)"
        ) || combined.contains(
            "changed while waiting:\n  write .changeset/_config.toml and write .changeset/_schema.json (keeping the existing .changeset/README.md)"
        ),
        "the second look is reported: {combined}"
    );
    assert!(
        combined.contains("kept .changeset/README.md (oakum did not write it; left as is)"),
        "{combined}"
    );
    assert!(
        combined.contains(
            "remove `.changeset/_schema.json` and `.changeset/_config.toml` to uninstall"
        ),
        "a README that appeared as the user's is not listed: {combined}"
    );
    assert_eq!(
        fs::read_to_string(&readme).expect("readme"),
        "user readme\n",
        "left as is"
    );
}

#[cfg(unix)]
#[test]
fn a_readme_that_stops_being_oakums_during_the_prompt_is_reported_and_kept() {
    let root = temp_repo("tty-readme-edited");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let readme = root.join(".changeset/README.md");
    let bundled = include_str!("../../src/cli/changeset-readme.md");
    fs::write(&readme, bundled).expect("oakum's own readme");
    let edited = format!("{bundled}\nMy notes.\n");
    let server = mock_action_pins();
    let output = migrate_on_tty_touching(
        &root,
        &server.base_url(),
        &[],
        Some("y\n"),
        Some(Touch::Write(&readme, &edited)),
        false,
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains(".changeset/README.md changed; it is left as is"),
        "the same sentence with a different owner is named: {combined}"
    );
    assert!(
        combined.contains(
            "remove `.changeset/_schema.json` and `.changeset/_config.toml` to uninstall"
        ),
        "a README that stopped being oakum's is not listed: {combined}"
    );
    assert_eq!(
        fs::read_to_string(&readme).expect("readme"),
        edited,
        "left as is"
    );
}

#[test]
fn a_schema_that_is_a_directory_refuses_before_any_write() {
    let root = temp_repo("schema-dir");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir_all(root.join(".changeset/_schema.json")).expect("dir");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let output = migrate(&root);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("`.changeset/_schema.json` exists and is not a regular file"),
        "{stderr}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("pending:"), "{stdout}");
    assert_eq!(
        fs::read_to_string(root.join(".changeset/feat.md")).expect("bump"),
        "---\n\"core\": minor\n---\nnote\n",
        "refused before the bump files were rewritten"
    );
    assert!(!config_path(&root).exists());
}

#[cfg(unix)]
#[test]
fn a_schema_that_is_a_symlink_refuses_before_any_write() {
    let root = temp_repo("schema-symlink");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(root.join(".changeset/real-schema.json"), "{}\n").expect("target");
    std::os::unix::fs::symlink("real-schema.json", root.join(".changeset/_schema.json"))
        .expect("symlink");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let output = migrate(&root);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("`.changeset/_schema.json` is a symlink"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/feat.md")).expect("bump"),
        "---\n\"core\": minor\n---\nnote\n"
    );
    assert!(!config_path(&root).exists());
}

/// A schema `migrate` may not read is not stale: it is refused, unverified,
/// before anything is written.
#[cfg(unix)]
#[test]
fn an_unreadable_schema_is_refused_before_any_write() {
    use crate::support::fixture::Sealed;
    let root = temp_repo("schema-unreadable");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    let schema = root.join(".changeset/_schema.json");
    fs::write(&schema, "{}\n").expect("schema");
    fs::write(
        root.join(".changeset/feat.md"),
        "---\n\"core\": minor\n---\nnote\n",
    )
    .expect("bump");
    fs::write(root.join(".changeset/config.json"), "{}").expect("config");
    let output = {
        let _sealed = Sealed::set(&schema, 0o000);
        migrate(&root)
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains(".changeset/_schema.json"), "{stderr}");
    assert_eq!(
        fs::read_to_string(root.join(".changeset/feat.md")).expect("bump"),
        "---\n\"core\": minor\n---\nnote\n"
    );
    assert!(!config_path(&root).exists());
}

/// A three-member all-private workspace tagged the way a changesets or bumpy
/// monorepo tags: `<name>@<version>`.
fn tagged_monorepo(label: &str, tags: &[(&str, &str)]) -> Fixture {
    const MEMBERS: [(&str, &str); 3] = [
        ("pr-kit", "0.1.0"),
        ("prose", "0.1.0"),
        ("review-cycle", "0.17.0"),
    ];
    let root = git_repo("migrate", label);
    private_workspace(&root, &MEMBERS);
    fs::create_dir(root.join(".changeset")).expect("dir");
    // `privatePackages` on: the members are all unpublishable, so without it
    // none is tag-managed and the count a bare shape turns on is zero.
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public", "privatePackages": {"version": true, "tag": true}}"#,
    )
    .expect("config");
    commit(&root, "seed");
    tag_members_at_version(&root, tags);
    root
}

/// The tags were readable while `migrate` ran, so the config it writes renders
/// them. Without this the mismatch against oakum's default surfaces at the
/// first `release`, the last step of a cutover (`okm-404.19`).
#[test]
fn existing_tags_settle_the_written_tag_format() {
    let root = tagged_monorepo(
        "derived-tag-format",
        &[
            ("pr-kit", "0.1.0"),
            ("prose", "0.1.0"),
            ("review-cycle", "0.17.0"),
        ],
    );
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);

    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(
        config.contains("tag-format = \"{{ package }}@{{ version }}\"\n"),
        "{config}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "  carry the existing tag shape as `tag-format = \"{{ package }}@{{ version }}\"`"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "carried over: `tag-format = \"{{ package }}@{{ version }}\"` (derived from the existing tags)"
        ),
        "{stdout}"
    );
}

/// `okm-404.30`, measured on two fixtures identical but for one tag: a
/// `v1` or `latest` beside real release tags used to cancel the derivation
/// entirely. `v1` is the GitHub Actions convention, so `okm-404.19`'s feature
/// was off on the histories that most needed it.
#[test]
fn a_moving_tag_beside_release_tags_still_derives_the_shape() {
    for moving in ["v1", "latest"] {
        let root = tagged_monorepo(
            &format!("moving-tag-{moving}"),
            &[("pr-kit", "0.1.0"), ("prose", "0.1.0")],
        );
        support::fixture::git(&root, &["tag", "-a", moving, "-m", moving]);
        let output = migrate(&root);
        assert_migrate_unverified_kept(&output, &root);

        let config = fs::read_to_string(config_path(&root)).expect("config");
        assert!(
            config.contains("tag-format = \"{{ package }}@{{ version }}\"\n"),
            "`{moving}` cancelled the derivation: {config}"
        );
        // The tag was stepped over, not weighed. A derivation that names only
        // what it used would read as one that saw everything.
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains(&format!(
                "carried over: `tag-format = \"{{{{ package }}}}@{{{{ version }}}}\"` (derived from the existing tags; `{moving}` state no version and were not weighed)"
            )),
            "{stdout}"
        );
    }
}

/// The other half, and the regression this change had to not introduce: with
/// nothing but moving tags there is no shape to derive, and the run says so
/// rather than falling silent the way a repository with no tags does.
#[test]
fn a_history_of_only_moving_tags_asks_the_reader_rather_than_going_quiet() {
    let root = tagged_monorepo("only-moving-tags", &[]);
    support::fixture::git(&root, &["tag", "-a", "v1", "-m", "v1"]);
    support::fixture::git(&root, &["tag", "-a", "latest", "-m", "latest"]);
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);

    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(!config.contains("tag-format"), "{config}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "- set `tag-format` to match the existing tags (no tag here resolves to a package and a version oakum can read (`latest`, `v1`))"
        ),
        "{stdout}"
    );
}

/// Two shapes in one history derive nothing. The refusal `release` already
/// carries is the right outcome, and silence is not: the run says why the key
/// is unset.
#[test]
fn tags_that_disagree_leave_tag_format_unset() {
    let root = tagged_monorepo("undecided-tag-format", &[("pr-kit", "0.1.0")]);
    support::fixture::git(&root, &["tag", "-a", "prose/v0.1.0", "-m", "prose/v0.1.0"]);
    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);

    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(!config.contains("tag-format"), "{config}");
    // Tags oakum read and could not explain are an action the reader owes, so
    // the line sits among the remaining steps rather than in the summary.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "- set `tag-format` to match the existing tags (`pr-kit@0.1.0` and `prose/v0.1.0` are not the same shape)"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("`release` refuses at the first tag"),
        "and says what happens if they do not: {stdout}"
    );
    // Matched whole, newline to newline, so a menu that loses its line break or
    // changes length fails here. Bare is absent because the fixture has three
    // tag-managed packages, the rule that refused these tags in the first place.
    assert!(
        stdout.contains(
            "rather than writing a shape the repository does not use\n  oakum reads `{{ package }}@{{ version }}`, `{{ package }}/v{{ version }}`, `{{ package }}-v{{ version }}`\n"
        ),
        "names the shapes this repository could adopt, on its own line: {stdout}"
    );
}

/// The default for a repository with one tag-managed package is bare, and the
/// tags already render it. A config line that restates the default is noise.
#[test]
fn a_shape_that_matches_the_default_writes_no_config_line() {
    let root = git_repo("migrate", "default-tag-format");
    cargo_package(&root, "core", "0.1.0");
    fs::create_dir(root.join(".changeset")).expect("dir");
    fs::write(
        root.join(".changeset/config.json"),
        r#"{"access": "public"}"#,
    )
    .expect("config");
    commit(&root, "seed");
    support::fixture::git(&root, &["tag", "-a", "v0.1.0", "-m", "v0.1.0"]);

    let output = migrate(&root);
    assert_migrate_unverified_kept(&output, &root);
    let config = fs::read_to_string(config_path(&root)).expect("config");
    assert!(!config.contains("tag-format"), "{config}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("tag-format"), "{stdout}");
}
