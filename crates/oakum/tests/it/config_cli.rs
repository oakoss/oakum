//! `_config.toml` at the CLI: schema refusals and missing-file defaults.

use crate::support;

use std::fs;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::Command;

use support::fixture::{
    cargo_package, commit, git, git_repo, head_sha, oakum, oakum_exit, Fixture,
};
#[cfg(unix)]
use support::fixture::{output_within, sibling};
use support::repo_files::{pin_oakum, write_config, TOOL_VERSION_WARNING};

#[cfg(unix)]
use std::time::Duration;

const REFERENCE_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../docs/guide/configuration.md"
);

#[test]
fn the_configuration_reference_is_rendered_from_the_schema() {
    let committed = fs::read_to_string(REFERENCE_PATH).expect("the reference");
    assert!(
        committed == oakum::config::reference(),
        "docs/guide/configuration.md is not what the schema renders; run \
         `cargo test -p oakum --test it -- --ignored write_the_configuration_reference`"
    );
}

#[test]
#[ignore = "writes docs/guide/configuration.md"]
fn write_the_configuration_reference() {
    fs::write(REFERENCE_PATH, oakum::config::reference()).expect("written");
}

/// The schema the npm package ships at its root (`include` in the crate's
/// `[package.metadata.dist]`), which a `#:schema` line in an npm workspace can
/// name through `node_modules` (ADR-0038).
const SHIPPED_SCHEMA_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/schema.json");

#[test]
fn the_shipped_schema_is_this_binarys() {
    let committed = fs::read_to_string(SHIPPED_SCHEMA_PATH).expect("the shipped schema");
    assert!(
        committed == oakum::config::schema_json(),
        "crates/oakum/schema.json is not what the binary generates; run \
         `cargo test -p oakum --test it -- --ignored write_the_shipped_schema`"
    );
}

#[test]
#[ignore = "writes crates/oakum/schema.json"]
fn write_the_shipped_schema() {
    fs::write(SHIPPED_SCHEMA_PATH, oakum::config::schema_json()).expect("written");
}

fn temp_repo(label: &str) -> Fixture {
    let root = support::fixture::fake_git_dir_repo("config", label);
    pin_oakum(&root);
    root
}

/// Sibling paths must stay in the container so Drop reclaims them.
#[cfg(unix)]
fn assert_sibling_in_container(root: &Fixture, path: &Path) {
    assert!(
        path.starts_with(root.container()),
        "{} must stay under the fixture container {}",
        path.display(),
        root.container().display()
    );
}

fn add_demo_command(root: &Path) -> Command {
    let mut command = oakum(root);
    command.args([
        "add",
        "--packages",
        "demo:patch",
        "--message",
        "x",
        "--name",
        "cfg",
    ]);
    command
}

fn add_demo(root: &Path) -> std::process::Output {
    add_demo_command(root).output().expect("oakum add")
}

#[cfg(unix)]
fn add_demo_with_deadline(root: &Path) -> (std::process::ExitStatus, String) {
    let output = output_within(&mut add_demo_command(root), Duration::from_secs(2))
        .expect("oakum blocked while opening config");
    (
        output.status,
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn unknown_config_key_refuses() {
    let root = temp_repo("unknown");
    cargo_package(&root, "demo", "0.1.0");
    write_config(&root, "git-user = \"bot\"\n");

    let output = add_demo(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("unknown configuration key `git-user`")
            && err.contains("not a valid oakum config"),
        "stderr: {err}"
    );
    assert!(!err.contains("bot"), "the value stays redacted: {err}");
}

#[test]
fn snake_case_key_refuses() {
    let root = temp_repo("snake");
    cargo_package(&root, "demo", "0.1.0");
    write_config(&root, "change_files = false\n");

    let output = add_demo(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("unknown configuration key `change_files`"),
        "stderr: {err}"
    );
}

#[test]
fn known_preference_keys_load() {
    let root = temp_repo("known");
    cargo_package(&root, "demo", "0.1.0");
    write_config(
        &root,
        r#"versioning = "zero-major"
pr-status = "both"
tag-format = "v{{version}}"
commit-message = "chore: release {{version}}"
title = "Release"
template = "keep"

[packages.demo]
versioning = "semver"
resolves-dependencies-at = "build"
"#,
    );

    let output = add_demo(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join(".changeset/cfg.md").is_file());
}

#[test]
fn preference_template_files_must_exist_inside_the_repo() {
    for key in ["template", "tag-format", "commit-message", "title"] {
        let slug = key.replace('-', "");
        let root = temp_repo(&format!("tpl-file-{slug}"));
        cargo_package(&root, "demo", "0.1.0");
        fs::write(root.join("notes.md"), "hello\n").expect("notes");
        write_config(&root, &format!("{key} = {{ file = \"notes.md\" }}\n"));
        let output = add_demo(&root);
        assert!(
            output.status.success(),
            "{key} existing file: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let missing = temp_repo(&format!("tpl-missing-{slug}"));
        cargo_package(&missing, "demo", "0.1.0");
        write_config(&missing, &format!("{key} = {{ file = \"notes.md\" }}\n"));
        let output = add_demo(&missing);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{key} missing file should refuse"
        );
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(
            err.contains("failed to resolve template"),
            "{key} missing: {err}"
        );
        assert!(
            !err.contains("outside the repository"),
            "{key} missing: {err}"
        );

        let escape = temp_repo(&format!("tpl-escape-{slug}"));
        cargo_package(&escape, "demo", "0.1.0");
        write_config(&escape, &format!("{key} = {{ file = \"../secret.md\" }}\n"));
        let output = add_demo(&escape);
        assert_eq!(output.status.code(), Some(1), "{key} escape should refuse");
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(
            err.contains("outside the repository"),
            "{key} escape: {err}"
        );
    }
}

/// A template oakum could not read is a look that did not finish, not a
/// refusal, through the config gate as through `--notes-file`.
#[cfg(unix)]
#[test]
fn an_unreadable_template_file_is_unverified() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_repo("tpl-unreadable");
    cargo_package(&root, "demo", "0.1.0");
    fs::write(root.join("notes.md"), "hello\n").expect("notes");
    write_config(&root, "template = { file = \"notes.md\" }\n");
    let notes = root.join("notes.md");
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o000)).expect("chmod");
    let output = add_demo(&root);
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o644)).expect("restore");
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{err}");
    assert!(err.starts_with("unverified: template: "), "{err}");
}

/// The gate reads only the install pin [`temp_repo`] writes (ADR-0038).
#[test]
fn add_without_tool_version_passes_on_the_pin() {
    let root = temp_repo("no-tool-version");
    cargo_package(&root, "demo", "0.1.0");
    write_config(&root, "change-files = true\n");

    let output = add_demo(&root);
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr: {err}");
    assert!(root.join(".changeset/cfg.md").is_file(), "stderr: {err}");
}

#[test]
fn invalid_enum_value_refuses() {
    let root = temp_repo("bad-enum");
    cargo_package(&root, "demo", "0.1.0");
    write_config(
        &root,
        "versioning = \"zero-major\"\npr-status = \"checks\"\n",
    );

    let output = add_demo(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("not a valid oakum config")
            && err.contains("invalid configuration value")
            && err.contains("line 2, column 13")
            && !err.contains("checks"),
        "stderr: {err}"
    );
}

#[test]
fn unknown_package_key_refuses() {
    let root = temp_repo("pkg-unknown");
    cargo_package(&root, "demo", "0.1.0");
    write_config(&root, "[packages.demo]\npublish = true\n");

    let output = add_demo(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("unknown configuration key `packages.demo.publish`")
            && err.contains("not a valid oakum config"),
        "stderr: {err}"
    );
}

#[test]
fn a_range_in_tool_version_does_not_stop_add() {
    let root = temp_repo("version-range");
    cargo_package(&root, "demo", "0.1.0");
    write_config(&root, "tool-version = \"^0.0.0\"\n");

    let output = add_demo(&root);
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr: {err}");
    assert!(root.join(".changeset/cfg.md").is_file(), "stderr: {err}");
}

/// The commands below, in order, against one repository: readers, writers, and
/// the adopters that find a config already there. `version` consumes what
/// `add` wrote, so the sequence is the fixture.
const CONFIG_LOADERS: [&[&str]; 14] = [
    &["status"],
    &["status", "--json"],
    &["check"],
    &["check", "--json"],
    &["tag-drift"],
    &["plan-intent"],
    &["generate", "--dry-run"],
    &["ci", "pr-status"],
    &["ci", "version-pr"],
    &[
        "add",
        "--packages",
        "demo:patch",
        "--message",
        "x",
        "--name",
        "cfg",
    ],
    &["version"],
    &["release"],
    &["init"],
    &["migrate", "--yes"],
];

/// Each command's exit code and streams, run in order over a repository whose
/// config is `body`. The tagged commit's id differs with the config, so it is
/// masked for the comparison.
fn run_config_loaders(label: &str, body: &str) -> Vec<(Option<i32>, String, String)> {
    let root = git_repo("config", label);
    cargo_package(&root, "demo", "0.1.0");
    pin_oakum(&root);
    write_config(&root, body);
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    let tagged = head_sha(&root);
    let tagged = tagged.trim();
    CONFIG_LOADERS
        .iter()
        .map(|args| {
            let (code, stdout, stderr) = oakum_exit(&root, args);
            (
                code,
                stdout.replace(tagged, "<tagged>"),
                stderr.replace(tagged, "<tagged>"),
            )
        })
        .collect()
}

/// ADR-0038: the key is read only to say it is no longer read. Every command
/// that loads the config says so once, and nothing else about the run moves.
#[test]
fn deprecated_tool_version_warns_once_and_keeps_the_exit_code() {
    let base = "change-files = true\n";
    let with_key = run_config_loaders(
        "warn-tool-version",
        &format!("tool-version = \"9.9.9\"\n{base}"),
    );
    let without_key = run_config_loaders("no-warn-tool-version", base);
    for ((args, warned), quiet) in CONFIG_LOADERS.iter().zip(&with_key).zip(&without_key) {
        let (code, stdout, stderr) = warned;
        let (quiet_code, quiet_stdout, quiet_stderr) = quiet;
        assert_eq!(code, quiet_code, "{args:?}: {stderr}\n---\n{quiet_stderr}");
        assert_eq!(stdout, quiet_stdout, "{args:?}");
        assert_eq!(
            stderr
                .lines()
                .filter(|line| *line == TOOL_VERSION_WARNING)
                .count(),
            1,
            "{args:?}: {stderr}"
        );
        assert_eq!(
            stderr.replacen(&format!("{TOOL_VERSION_WARNING}\n"), "", 1),
            *quiet_stderr,
            "{args:?}: the warning is the only addition"
        );
        assert!(
            !quiet_stderr.contains("tool-version"),
            "{args:?}: {quiet_stderr}"
        );
    }
}

/// A config that fails to load says only why; the warning is for one that loaded.
#[test]
fn a_config_that_fails_to_load_does_not_warn() {
    let root = temp_repo("warn-not-loaded");
    cargo_package(&root, "demo", "0.1.0");
    write_config(
        &root,
        "tool-version = \"9.9.9\"\ntemplate = { file = \"../secret.md\" }\n",
    );
    let output = add_demo(&root);
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{err}");
    assert!(err.contains("outside the repository"), "{err}");
    assert!(!err.contains(TOOL_VERSION_WARNING), "{err}");
}

#[test]
fn unknown_config_key_does_not_echo_source_lines() {
    let root = temp_repo("redacted-parse-error");
    cargo_package(&root, "demo", "0.1.0");
    write_config(
        &root,
        "versioning = \"zero-major\"\nsecret = \"do-not-print-this-value\"\n",
    );

    let output = add_demo(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("_config.toml"), "stderr: {err}");
    assert!(err.contains("line 2, column 1"), "stderr: {err}");
    assert!(
        err.contains("unknown configuration key `secret`"),
        "stderr: {err}"
    );
    // The key is what the reader has to go and find; the value is theirs and
    // has no place on oakum's stderr. Naming the key is `okm-404.12`; keeping
    // the value and the raw source line out is why this test exists.
    assert!(!err.contains("do-not-print-this-value"), "stderr: {err}");
    assert!(!err.contains(" = "), "no source line is echoed: {err}");
}

#[test]
fn malformed_toml_does_not_echo_source_lines() {
    let root = temp_repo("redacted-syntax-error");
    cargo_package(&root, "demo", "0.1.0");
    write_config(
        &root,
        "versioning = \"zero-major\"\ntitle = \"do-not-print-this-value\n",
    );

    let output = add_demo(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("line 2, column 33"), "stderr: {err}");
    assert!(err.contains("invalid TOML syntax"), "stderr: {err}");
    assert!(!err.contains("do-not-print-this-value"), "stderr: {err}");
}

#[test]
fn invalid_config_value_is_redacted() {
    let root = temp_repo("redacted-value");
    cargo_package(&root, "demo", "0.1.0");
    write_config(
        &root,
        "versioning = \"zero-major\"\npr-status = \"do-not-print-this-value\"\n",
    );

    let output = add_demo(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("invalid configuration value"), "stderr: {err}");
    assert!(err.contains("line 2, column 13"), "stderr: {err}");
    assert!(!err.contains("do-not-print-this-value"), "stderr: {err}");
}

#[test]
fn invalid_config_type_is_redacted() {
    let root = temp_repo("redacted-type");
    cargo_package(&root, "demo", "0.1.0");
    write_config(
        &root,
        "versioning = \"zero-major\"\nchange-files = \"type-value-must-not-print\"\n",
    );

    let output = add_demo(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("invalid configuration value"), "stderr: {err}");
    assert!(err.contains("line 2, column 16"), "stderr: {err}");
    assert!(!err.contains("type-value-must-not-print"), "stderr: {err}");
}

#[cfg(unix)]
#[test]
fn config_symlink_outside_repository_refuses_without_reading_source() {
    use std::os::unix::fs::symlink;

    let root = temp_repo("external-symlink");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    let external = sibling(&root, "external-config.toml");
    assert_sibling_in_container(&root, &external);
    fs::write(
        &external,
        "secret = \"external-source-must-not-be-printed\"\n",
    )
    .expect("external config");
    symlink(&external, root.join(".changeset/_config.toml")).expect("config symlink");

    let output = add_demo(&root);
    fs::remove_file(&external).expect("remove external config");
    assert_eq!(output.status.code(), Some(1));
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("an absolute path, which oakum does not follow"),
        "stderr: {err}"
    );
    assert!(
        !err.contains("external-source-must-not-be-printed"),
        "stderr: {err}"
    );
}

#[cfg(unix)]
#[test]
fn relative_config_symlink_outside_repository_refuses_without_reading_source() {
    use std::os::unix::fs::symlink;

    let root = temp_repo("relative-external-symlink");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    let external = sibling(&root, "relative-external-config.toml");
    assert_sibling_in_container(&root, &external);
    fs::write(
        &external,
        "secret = \"relative-external-source-must-not-be-printed\"\n",
    )
    .expect("external config");
    let target = PathBuf::from("../..").join(external.file_name().expect("external file name"));
    symlink(target, root.join(".changeset/_config.toml")).expect("config symlink");

    let output = add_demo(&root);
    fs::remove_file(&external).expect("remove external config");
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("repository"), "stderr: {err}");
    assert!(
        !err.contains("relative-external-source-must-not-be-printed"),
        "stderr: {err}"
    );
}

#[cfg(unix)]
#[test]
fn changeset_symlink_outside_repository_refuses() {
    use std::os::unix::fs::symlink;

    let root = temp_repo("external-changeset");
    cargo_package(&root, "demo", "0.1.0");
    let external = sibling(&root, "outside-changeset");
    assert_sibling_in_container(&root, &external);
    let _ = fs::remove_dir_all(&external);
    fs::create_dir(&external).expect("external changeset");
    fs::write(
        external.join("_config.toml"),
        "secret = \"ancestor-source-must-not-be-printed\"\n",
    )
    .expect("external config");
    symlink(&external, root.join(".changeset")).expect("changeset symlink");

    let output = add_demo(&root);
    fs::remove_dir_all(&external).expect("remove external changeset");
    assert_eq!(output.status.code(), Some(1));
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("an absolute path, which oakum does not follow"),
        "stderr: {err}"
    );
    assert!(
        !err.contains("ancestor-source-must-not-be-printed"),
        "stderr: {err}"
    );
}

#[cfg(unix)]
#[test]
fn relative_changeset_symlink_outside_repository_refuses() {
    use std::os::unix::fs::symlink;

    let root = temp_repo("relative-external-changeset");
    cargo_package(&root, "demo", "0.1.0");
    let external = sibling(&root, "outside-relative-changeset");
    assert_sibling_in_container(&root, &external);
    let _ = fs::remove_dir_all(&external);
    fs::create_dir(&external).expect("external changeset");
    fs::write(
        external.join("_config.toml"),
        "secret = \"relative-ancestor-source-must-not-be-printed\"\n",
    )
    .expect("external config");
    let target = PathBuf::from("..").join(external.file_name().expect("external directory name"));
    symlink(target, root.join(".changeset")).expect("changeset symlink");

    let output = add_demo(&root);
    fs::remove_dir_all(&external).expect("remove external changeset");
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("repository"), "stderr: {err}");
    assert!(
        !err.contains("relative-ancestor-source-must-not-be-printed"),
        "stderr: {err}"
    );
}

#[cfg(unix)]
#[test]
fn external_directory_is_rejected_before_file_validation() {
    use std::os::unix::fs::symlink;

    let root = temp_repo("external-directory");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    let external = sibling(&root, "external-config-directory");
    assert_sibling_in_container(&root, &external);
    let _ = fs::remove_dir_all(&external);
    fs::create_dir(&external).expect("external directory");
    symlink(&external, root.join(".changeset/_config.toml")).expect("config symlink");

    let output = add_demo(&root);
    fs::remove_dir(&external).expect("remove external directory");
    assert_eq!(output.status.code(), Some(1));
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("an absolute path, which oakum does not follow"),
        "stderr: {err}"
    );
    assert!(!err.contains("regular file"), "stderr: {err}");
}

#[cfg(unix)]
#[test]
fn config_symlink_to_regular_file_inside_repository_loads() {
    use std::os::unix::fs::symlink;

    let root = temp_repo("internal-symlink");
    cargo_package(&root, "demo", "0.1.0");
    let config_dir = root.join(".changeset/config");
    fs::create_dir_all(&config_dir).expect("config directory");
    fs::write(config_dir.join("oakum.toml"), "").expect("config");
    symlink("config/oakum.toml", root.join(".changeset/_config.toml")).expect("config symlink");

    let output = add_demo(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join(".changeset/cfg.md").is_file());
}

#[cfg(unix)]
#[test]
fn changeset_symlink_to_directory_inside_repository_loads() {
    use std::os::unix::fs::symlink;

    let root = temp_repo("internal-changeset-symlink");
    cargo_package(&root, "demo", "0.1.0");
    let changeset = root.join("config/changeset");
    fs::create_dir_all(&changeset).expect("changeset target");
    fs::write(changeset.join("_config.toml"), "").expect("config");
    symlink("config/changeset", root.join(".changeset")).expect("changeset symlink");

    let output = add_demo(&root);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(changeset.join("cfg.md").is_file());
}

#[cfg(unix)]
#[test]
fn dangling_config_symlink_is_not_missing_config() {
    use std::os::unix::fs::symlink;

    let root = temp_repo("dangling-symlink");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    symlink("missing-config.toml", root.join(".changeset/_config.toml")).expect("config symlink");

    let output = add_demo(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains(
            "`.changeset/_config.toml` is a symlink to `missing-config.toml`, which does not exist"
        ),
        "stderr: {err}"
    );
}

#[cfg(unix)]
#[test]
fn config_symlink_to_directory_inside_repository_refuses() {
    use std::os::unix::fs::symlink;

    let root = temp_repo("internal-directory-symlink");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset/config")).expect("config directory");
    symlink("config", root.join(".changeset/_config.toml")).expect("config symlink");

    let output = add_demo(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("regular file"), "stderr: {err}");
}

#[cfg(unix)]
#[test]
fn config_fifo_is_rejected_without_blocking() {
    let root = temp_repo("config-fifo");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    let config = root.join(".changeset/_config.toml");
    let mkfifo = Command::new("mkfifo")
        .arg(&config)
        .status()
        .expect("mkfifo");
    assert!(mkfifo.success(), "mkfifo: {mkfifo}");

    let (status, err) = add_demo_with_deadline(&root);

    assert!(!status.success());
    assert!(err.contains("regular file"), "stderr: {err}");
}

#[cfg(unix)]
#[test]
fn external_config_fifo_is_rejected_without_reading() {
    use std::os::unix::fs::symlink;

    let root = temp_repo("external-config-fifo");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    let external = sibling(&root, "outside-config-fifo");
    assert_sibling_in_container(&root, &external);
    let _ = fs::remove_file(&external);
    let mkfifo = Command::new("mkfifo")
        .arg(&external)
        .status()
        .expect("mkfifo");
    assert!(mkfifo.success(), "mkfifo: {mkfifo}");
    symlink(&external, root.join(".changeset/_config.toml")).expect("config symlink");

    let (status, err) = add_demo_with_deadline(&root);
    fs::remove_file(&external).expect("remove external FIFO");

    assert_eq!(status.code(), Some(1));
    assert!(
        err.contains("an absolute path, which oakum does not follow"),
        "stderr: {err}"
    );
}

#[test]
fn config_path_must_resolve_to_regular_file() {
    let root = temp_repo("config-directory");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset/_config.toml")).expect("config directory");

    let output = add_demo(&root);
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("regular file"), "stderr: {err}");
}

#[test]
fn missing_config_file_refuses_add() {
    let root = temp_repo("no-config");
    cargo_package(&root, "demo", "0.1.0");
    let output = add_demo(&root);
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
    assert!(!root.join(".changeset").exists(), "nothing written");
}
