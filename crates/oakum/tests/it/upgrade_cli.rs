//! `oakum upgrade`: gated on the install pin, but runs with none (ADR-0038).
//! Owns `_config.toml`, which it migrates, `_schema.json`, and a README an
//! earlier release wrote; writes nothing on validation failure.

use crate::support;

use std::fs;
use support::fixture::{git_repo, oakum, Fixture};
use support::repo_files::{write_config, write_install_pin, BINARY_VERSION};

fn temp_repo(label: &str) -> Fixture {
    git_repo("upgrade", label)
}

fn run_upgrade(root: &std::path::Path) -> (bool, String, String) {
    let out = oakum(root).arg("upgrade").output().expect("oakum upgrade");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn upgrade_removes_tool_version_and_creates_the_schema() {
    let root = temp_repo("remove");
    write_config(
        &root,
        "# pinned by upgrade\ntool-version = \"999.0.0\" # note\nversioning = \"semver\"\n",
    );

    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert_eq!(
        stdout,
        "migrations: removed tool-version\nschema: .changeset/_schema.json regenerated\n"
    );
    let config = fs::read_to_string(root.join(".changeset/_config.toml")).expect("config");
    assert_eq!(
        config, "# pinned by upgrade\nversioning = \"semver\"\n",
        "the key's line goes, trailing comment included; the comment above it stays"
    );
    let schema = fs::read_to_string(root.join(".changeset/_schema.json")).expect("schema");
    assert_eq!(schema, oakum::config::schema_json());
}

/// A `#:schema` line pointing into `node_modules` opts out of the committed
/// file (ADR-0038): `upgrade` writes none, says so, and a rerun says the same.
#[test]
fn upgrade_writes_no_schema_a_node_modules_directive_opted_out_of() {
    let root = temp_repo("node-modules-schema");
    write_config(
        &root,
        "#:schema ../node_modules/@oakoss/oakum/schema.json\nversioning = \"semver\"\n",
    );
    for _ in 0..2 {
        let (ok, stdout, stderr) = run_upgrade(&root);
        assert!(ok, "{stderr}");
        assert_eq!(
            stdout,
            "`.changeset/_config.toml` is current; its `#:schema` line names another schema, so no `.changeset/_schema.json` was written\n"
        );
        assert!(!root.join(".changeset/_schema.json").exists());
    }
    // A file kept anyway is still the one `upgrade` regenerates.
    fs::write(root.join(".changeset/_schema.json"), "{}").expect("stale schema");
    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert!(
        stdout.contains("schema: .changeset/_schema.json regenerated"),
        "{stdout}"
    );
}

/// The config `init` used to write: a `#:schema` directive directly above the
/// key, which `toml_edit` files as the key's own decor.
#[test]
fn upgrade_keeps_the_schema_directive_init_wrote_above_tool_version() {
    let root = temp_repo("init-shape");
    write_install_pin(&root, BINARY_VERSION);
    write_config(
        &root,
        "#:schema ./_schema.json\ntool-version = \"0.5.1\"\nchange-files = true\nconventional-commits = false\nversioning = \"zero-major\"\n",
    );

    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert!(
        stdout.contains("migrations: removed tool-version"),
        "{stdout}"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        "#:schema ./_schema.json\nchange-files = true\nconventional-commits = false\nversioning = \"zero-major\"\n"
    );
}

/// `upgrade` is the fix the warning names, so it reports the key on stdout
/// rather than warning about it.
#[test]
fn upgrade_does_not_warn_about_tool_version() {
    let root = temp_repo("no-warning");
    write_install_pin(&root, BINARY_VERSION);
    write_config(&root, "tool-version = \"0.0.1\"\n");

    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert!(
        stdout.contains("migrations: removed tool-version"),
        "{stdout}"
    );
    assert!(!stdout.contains("tool-version:"), "{stdout}");
    assert!(stderr.is_empty(), "{stderr}");
}

/// Every shape the key can take is removed, not just a string.
#[test]
fn upgrade_removes_tool_version_in_any_shape() {
    for (label, body, expected) in [
        (
            "integer",
            "versioning = \"semver\"\ntool-version = 1\n",
            "versioning = \"semver\"\n",
        ),
        (
            "table",
            "versioning = \"semver\"\n\n[tool-version]\na = 1\n",
            "versioning = \"semver\"\n\n",
        ),
        (
            "dotted",
            "tool-version.a = 1\nversioning = \"semver\"\n",
            "versioning = \"semver\"\n",
        ),
        (
            "array-of-tables",
            "versioning = \"semver\"\n[[tool-version]]\na = 1\n",
            "versioning = \"semver\"\n",
        ),
    ] {
        let root = temp_repo(label);
        write_install_pin(&root, BINARY_VERSION);
        write_config(&root, body);

        let (ok, stdout, stderr) = run_upgrade(&root);
        assert!(ok, "{label}: {stderr}");
        assert!(stderr.is_empty(), "{label}: {stderr}");
        assert!(
            stdout.contains("migrations: removed tool-version"),
            "{label}: {stdout}"
        );
        let config = fs::read_to_string(root.join(".changeset/_config.toml")).expect("config");
        assert_eq!(config, expected, "{label}");
    }
}

/// A table between `[tool-version]` and its headed descendant is not part of
/// the key, so it survives the removal.
#[test]
fn upgrade_keeps_a_table_between_tool_version_and_its_descendant() {
    let root = temp_repo("split-table");
    write_install_pin(&root, BINARY_VERSION);
    write_config(
        &root,
        "#:schema ./_schema.json\n[tool-version]\nsub.a = 1\n\n[packages.x]\npublish-command = \"true\"\n\n[tool-version.sub.deeper]\nb = 1\n",
    );

    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert!(
        stdout.contains("migrations: removed tool-version"),
        "{stdout}"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        "#:schema ./_schema.json\n\n[packages.x]\npublish-command = \"true\"\n\n"
    );
}

/// Without `tool-version` there is nothing to migrate: the config is not
/// written and only the schema moves.
#[test]
fn upgrade_without_tool_version_writes_no_config() {
    let root = temp_repo("no-tool-version");
    write_install_pin(&root, BINARY_VERSION);
    let body = "# no version here\nversioning = \"semver\"\n";
    write_config(&root, body);

    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(
        stdout,
        "migrations: none required\nschema: .changeset/_schema.json regenerated\n"
    );
    let config = fs::read_to_string(root.join(".changeset/_config.toml")).expect("config");
    assert_eq!(config, body);
    let schema = fs::read_to_string(root.join(".changeset/_schema.json")).expect("schema");
    assert_eq!(schema, oakum::config::schema_json());
}

/// The summary is the one account of what `upgrade` rewrote. With nobody to
/// receive it the config is already rewritten, so the run must not read as ok:
/// exit 2, and stderr says the config landed and the summary did not.
#[test]
fn a_summary_nobody_can_receive_is_not_success() {
    let root = temp_repo("dead-stdout");
    write_config(
        &root,
        "tool-version = \"999.0.0\"\nversioning = \"semver\"\n",
    );
    let writer = support::dead_stdout();
    let out = oakum(&root)
        .arg("upgrade")
        .stdout(writer)
        .output()
        .expect("oakum upgrade");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains(
            "the record `migrations: removed tool-version` and, after it, the record `schema: .changeset/_schema.json regenerated` could not be delivered to stdout"
        ),
        "{stderr}"
    );
    let config = fs::read_to_string(root.join(".changeset/_config.toml")).expect("config");
    assert_eq!(
        config, "versioning = \"semver\"\n",
        "the rewrite landed before the summary was refused"
    );
}

/// The schema is written before the config so a crash between them leaves
/// the gate refusing, not a stale schema; a config write that then fails must
/// say the schema already changed. The schema lives behind a symlink so its
/// rename lands while the locked directory refuses the config's staging file.
#[cfg(unix)]
#[test]
fn a_config_write_that_fails_names_the_schema_already_regenerated() {
    let root = temp_repo("config-write-fails");
    write_config(
        &root,
        "tool-version = \"999.0.0\"\nversioning = \"semver\"\n",
    );
    let elsewhere = root.join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("elsewhere");
    fs::write(elsewhere.join("_schema.json"), "{}").expect("stale schema");
    std::os::unix::fs::symlink(
        elsewhere.join("_schema.json"),
        root.join(".changeset/_schema.json"),
    )
    .expect("symlink");
    let changeset = root.join(".changeset");
    let (ok, _stdout, stderr) = {
        let _sealed = support::fixture::Sealed::set(&changeset, 0o555);
        run_upgrade(&root)
    };
    assert!(!ok, "{stderr}");
    assert!(
        stderr.contains("`.changeset/_schema.json` was regenerated first"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        "tool-version = \"999.0.0\"\nversioning = \"semver\"\n",
        "the config is untouched"
    );
    assert_eq!(
        fs::read_to_string(elsewhere.join("_schema.json")).expect("schema"),
        oakum::config::schema_json()
    );
}

fn cli_file(name: &str) -> String {
    fs::read_to_string(
        support::workspace_root()
            .join("crates/oakum/src/cli")
            .join(name),
    )
    .expect("bundled file")
}

/// A README an earlier release wrote is oakum's, so a corrected one reaches
/// the repositories that upgrade; a README of the user's own is left as is.
#[test]
fn upgrade_refreshes_an_earlier_releases_readme_and_keeps_a_users_own() {
    let current = cli_file("changeset-readme.md");
    let v0_9_2 = cli_file("changeset-readme-shipped/v0.9.2.txt");
    for (label, before, refreshed) in [
        ("shipped", v0_9_2.clone().into_bytes(), true),
        (
            "shipped-0.10",
            cli_file("changeset-readme-shipped/v0.10.0.txt").into_bytes(),
            true,
        ),
        (
            "inline-0.1",
            cli_file("changeset-readme-shipped/v0.1.0.txt").into_bytes(),
            true,
        ),
        ("crlf", v0_9_2.replace('\n', "\r\n").into_bytes(), true),
        ("own", b"# Our changeset notes\n".to_vec(), false),
        ("not-utf8", b"# Notes caf\xe9\n".to_vec(), false),
    ] {
        let root = temp_repo(&format!("readme-{label}"));
        write_install_pin(&root, BINARY_VERSION);
        write_config(&root, "versioning = \"semver\"\n");
        fs::write(root.join(".changeset/README.md"), &before).expect("readme");
        let (ok, stdout, stderr) = run_upgrade(&root);
        assert!(ok, "{label}: {stderr}");
        assert_eq!(
            stdout.contains("readme: .changeset/README.md refreshed\n"),
            refreshed,
            "{label}: {stdout}"
        );
        let after = fs::read(root.join(".changeset/README.md")).expect("readme");
        assert_eq!(
            after,
            if refreshed {
                current.as_bytes()
            } else {
                &before
            },
            "{label}"
        );
        let (ok, stdout, stderr) = run_upgrade(&root);
        assert!(ok, "{label}: {stderr}");
        assert_eq!(
            stdout, "`.changeset/_config.toml` and `.changeset/_schema.json` are current\n",
            "{label}: a second run finds nothing to refresh"
        );
    }
}

/// A README that is a directory is not one oakum can claim, so it never
/// stands in the way of the config migration `upgrade` exists for.
#[test]
fn a_readme_that_is_a_directory_does_not_block_the_migration() {
    let root = temp_repo("readme-dir");
    write_install_pin(&root, BINARY_VERSION);
    write_config(&root, "tool-version = \"0.1.0\"\nversioning = \"semver\"\n");
    fs::create_dir_all(root.join(".changeset/README.md")).expect("readme as a directory");
    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert!(
        stdout.contains("migrations: removed tool-version"),
        "{stdout}"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        "versioning = \"semver\"\n"
    );
}

/// A README oakum may not read is unverified: refreshing it is `upgrade`'s own
/// job, so it cannot say the README is current (ADR-0038). Linked into a
/// directory oakum may not search, or a file of its own oakum may not read,
/// the refusal names the README and the schema it regenerated first.
#[cfg(unix)]
#[test]
fn an_unreadable_readme_is_unverified() {
    use crate::support::fixture::Sealed;
    for shape in ["linked", "own"] {
        let root = temp_repo(&format!("readme-unreadable-{shape}"));
        write_install_pin(&root, BINARY_VERSION);
        write_config(&root, "versioning = \"semver\"\n");
        let readme = root.join(".changeset/README.md");
        let sealed = if shape == "linked" {
            let locked = root.join("locked");
            fs::create_dir_all(&locked).expect("locked dir");
            fs::write(locked.join("README.md"), "x\n").expect("readme");
            std::os::unix::fs::symlink(locked.join("README.md"), &readme).expect("symlink");
            locked
        } else {
            fs::write(&readme, "x\n").expect("readme");
            readme
        };
        let output = {
            let _sealed = Sealed::set(&sealed, 0o000);
            oakum(&root).arg("upgrade").output().expect("run")
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{shape}: {stderr}");
        assert!(
            stderr.contains(".changeset/README.md")
                && stderr.contains("`.changeset/_schema.json` was regenerated first"),
            "{shape}: {stderr}"
        );
    }
}

/// A schema `upgrade` may not read is not stale: it is refused, unverified,
/// and neither it nor the config is written.
#[cfg(unix)]
#[test]
fn an_unreadable_schema_is_not_regenerated() {
    use crate::support::fixture::Sealed;
    let root = temp_repo("schema-unreadable");
    write_install_pin(&root, BINARY_VERSION);
    write_config(
        &root,
        "tool-version = \"999.0.0\"\nversioning = \"semver\"\n",
    );
    let config = fs::read_to_string(root.join(".changeset/_config.toml")).expect("config");
    let schema = root.join(".changeset/_schema.json");
    fs::write(&schema, oakum::config::schema_json()).expect("schema");
    let output = {
        let _sealed = Sealed::set(&schema, 0o000);
        oakum(&root).arg("upgrade").output().expect("run")
    };
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(2), "{said}");
    assert!(said.contains(".changeset/_schema.json"), "{said}");
    assert!(!said.contains("regenerated"), "{said}");
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        config
    );
}

#[test]
fn upgrade_is_idempotent() {
    let root = temp_repo("idempotent");
    write_config(
        &root,
        "tool-version = \"999.0.0\"\nversioning = \"semver\"\n",
    );
    let (ok, _, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    let config_before = fs::read_to_string(root.join(".changeset/_config.toml")).expect("config");
    assert_eq!(config_before, "versioning = \"semver\"\n");
    let schema_before = fs::read_to_string(root.join(".changeset/_schema.json")).expect("schema");

    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert_eq!(
        stdout,
        "`.changeset/_config.toml` and `.changeset/_schema.json` are current\n"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        config_before
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_schema.json")).expect("schema"),
        schema_before
    );
}

#[test]
fn invalid_config_writes_nothing() {
    let root = temp_repo("invalid");
    let body = "tool-version = \"999.0.0\"\ngit-user = \"nope\"\n";
    write_config(&root, body);

    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(!ok, "unknown key must fail validation: {stdout}");
    assert!(stderr.contains("nothing was written"), "{stderr}");
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        body,
        "a failed upgrade must not touch the config"
    );
    assert!(
        !root.join(".changeset/_schema.json").exists(),
        "a failed upgrade must not write the schema"
    );
}

#[test]
fn missing_template_file_writes_nothing() {
    let root = temp_repo("missing-tpl");
    let body = "tool-version = \"999.0.0\"\ntag-format = { file = \"notes.md\" }\n";
    write_config(&root, body);

    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(!ok, "missing template file must fail: {stdout}");
    assert!(stderr.contains("nothing was written"), "{stderr}");
    assert!(stderr.contains("failed to resolve template"), "{stderr}");
    assert!(stderr.contains("tag-format"), "{stderr}");
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        body,
        "a failed upgrade must not touch the config"
    );
    assert!(
        !root.join(".changeset/_schema.json").exists(),
        "a failed upgrade must not write the schema"
    );
}

/// A template file `upgrade` could not read stops it as a look that did not
/// finish, not as a refusal.
#[cfg(unix)]
#[test]
fn an_unreadable_template_file_writes_nothing_and_is_unverified() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_repo("unreadable-tpl");
    let body = "tool-version = \"999.0.0\"\ntag-format = { file = \"notes.md\" }\n";
    write_config(&root, body);
    let notes = root.join("notes.md");
    fs::write(&notes, "v{{ version }}\n").expect("notes");
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o000)).expect("chmod");
    let (code, stdout, stderr) = support::fixture::oakum_exit(&root, &["upgrade"]);
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o644)).expect("restore");
    assert_eq!(code, Some(2), "{stdout}{stderr}");
    assert!(
        stderr.contains("\nunverified: `.changeset/_config.toml` failed validation"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        body,
        "a failed upgrade must not touch the config"
    );
}

#[test]
fn missing_config_names_init() {
    let root = temp_repo("missing");
    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(!ok, "{stdout}");
    assert!(stderr.contains("oakum init"), "{stderr}");
}

/// Ungated, a binary newer than the pin regenerates a schema the pinned binary
/// then reports as stale.
#[test]
fn a_mismatched_pin_stops_upgrade() {
    let root = temp_repo("pin-mismatch");
    let config = "tool-version = \"0.0.1\"\n";
    write_config(&root, config);
    write_install_pin(&root, "0.0.1");
    let out = oakum(&root).arg("upgrade").output().expect("oakum upgrade");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "raise the pin in .github/workflows/release.yml to `{BINARY_VERSION}`"
        )),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        config
    );
    assert!(!root.join(".changeset/_schema.json").exists());
}

#[test]
fn unsettled_pins_stop_upgrade_as_unverified() {
    let root = temp_repo("pins-disagree");
    write_config(&root, "tool-version = \"0.0.1\"\n");
    write_install_pin(&root, BINARY_VERSION);
    fs::write(
        root.join(".mise.toml"),
        "[tools]\n\"github:oakoss/oakum\" = \"0.0.1\"\n",
    )
    .expect("mise pin");
    let out = oakum(&root).arg("upgrade").output().expect("oakum upgrade");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("install pins disagree"), "{stderr}");
    assert!(!root.join(".changeset/_schema.json").exists());
}

/// This repository's own shape: the Cargo member named `oakum` is the pin, so
/// upgrade owes no pin advice, and discovering it leaves no `Cargo.lock`.
#[test]
fn a_self_host_member_is_the_pin_upgrade_reads() {
    for (label, version, code) in [
        ("self-host", BINARY_VERSION, 0),
        ("self-host-older", "0.0.1", 1),
    ] {
        let root = temp_repo(label);
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n",
        )
        .expect("workspace");
        fs::create_dir_all(root.join("crates/oakum/src")).expect("member");
        fs::write(
            root.join("crates/oakum/Cargo.toml"),
            format!("[package]\nname = \"oakum\"\nversion = \"{version}\"\nedition = \"2021\"\n"),
        )
        .expect("member manifest");
        fs::write(root.join("crates/oakum/src/lib.rs"), "").expect("lib.rs");
        write_config(&root, "");

        let out = oakum(&root).arg("upgrade").output().expect("oakum upgrade");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{label}: {stderr}");
        assert!(
            !stderr.contains("no oakum install pin"),
            "{label}: {stderr}"
        );
        assert!(
            !root.join("Cargo.lock").exists(),
            "{label}: discovery wrote a lockfile"
        );
    }
}

/// The exit stays 0, but the run says it was not checked against a pin.
#[test]
fn no_pin_lets_upgrade_proceed_and_says_so() {
    let root = temp_repo("no-pin");
    write_config(&root, "tool-version = \"0.0.1\"\n");
    let out = oakum(&root).arg("upgrade").output().expect("oakum upgrade");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(
        stdout.contains("migrations: removed tool-version"),
        "{stdout}"
    );
    assert!(
        stderr.contains(&format!(
            "unverified: no oakum install pin in `.github/workflows`, `.github/actions`, \
             `package.json`, `.mise.toml`, `mise.toml`, or a Cargo workspace member named \
             `oakum`; pin this binary's version: add \
             `\"github:oakoss/oakum\" = \"{BINARY_VERSION}\"` under `[tools]` in `.mise.toml`"
        )),
        "{stderr}"
    );
}

/// A link to nothing could hide a pin, so upgrade stops; read as absent, it
/// would upgrade with exit 0.
#[cfg(unix)]
#[test]
fn a_dangling_pin_source_stops_upgrade_as_refused() {
    let root = temp_repo("pin-dangling");
    write_config(&root, "tool-version = \"0.0.1\"\n");
    std::os::unix::fs::symlink("nowhere", root.join("package.json")).expect("dangling");
    let out = oakum(&root).arg("upgrade").output().expect("oakum upgrade");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("`package.json` is a symlink to `nowhere`, which does not exist"),
        "{stderr}"
    );
    assert!(!root.join(".changeset/_schema.json").exists());
}

#[cfg(unix)]
#[test]
fn symlinked_config_is_rewritten_through_the_link() {
    let root = temp_repo("symlink");
    fs::create_dir_all(root.join(".changeset")).expect("changeset dir");
    fs::write(
        root.join(".changeset/real-config.toml"),
        "tool-version = \"999.0.0\"\nversioning = \"semver\"\n",
    )
    .expect("real config");
    std::os::unix::fs::symlink("real-config.toml", root.join(".changeset/_config.toml"))
        .expect("symlink");

    let (ok, _, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert!(
        root.join(".changeset/_config.toml")
            .symlink_metadata()
            .expect("metadata")
            .file_type()
            .is_symlink(),
        "upgrade must rewrite the target, not replace the link"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/real-config.toml")).expect("target"),
        "versioning = \"semver\"\n"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_schema.json")).expect("schema"),
        oakum::config::schema_json()
    );
}

#[cfg(unix)]
#[test]
fn stale_staging_symlink_cannot_redirect_the_write() {
    let root = temp_repo("staging-hijack");
    let body = "versioning = \"semver\"\n";
    write_config(&root, body);
    // A committed symlink at the predictable staging path must not let the
    // schema bytes land in the config. Nothing to migrate, so no config write
    // could paper over them.
    std::os::unix::fs::symlink(
        "_config.toml",
        root.join(".changeset/._schema.json.oakum-upgrade"),
    )
    .expect("hostile staging symlink");

    let (ok, _, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        body,
        "the config must not receive the staged schema bytes"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_schema.json")).expect("schema"),
        oakum::config::schema_json()
    );
    // The pid-suffixed staging name never matches a committed path; the
    // hostile link is not ours to remove and must survive untouched.
    assert!(root
        .join(".changeset/._schema.json.oakum-upgrade")
        .symlink_metadata()
        .expect("hostile symlink still present")
        .file_type()
        .is_symlink(),);
}

fn staging_leftovers(root: &std::path::Path) -> Vec<String> {
    fs::read_dir(root.join(".changeset"))
        .expect("read changeset")
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".oakum-upgrade"))
        .collect()
}

#[test]
fn a_directory_at_the_schema_path_is_refused_before_any_write() {
    let root = temp_repo("schema-dir");
    let body = "tool-version = \"999.0.0\"\n";
    write_config(&root, body);
    fs::create_dir_all(root.join(".changeset/_schema.json")).expect("blocking dir");

    let output = oakum(&root).arg("upgrade").output().expect("run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("`.changeset/_schema.json` is not a regular file"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        body
    );
    assert_eq!(staging_leftovers(&root), Vec::<String>::new());
}

#[test]
fn stale_schema_is_regenerated_without_touching_the_config() {
    let root = temp_repo("stale-schema");
    let body = "versioning = \"semver\"\n";
    write_config(&root, body);
    fs::write(root.join(".changeset/_schema.json"), "{}\n").expect("stale schema");

    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert_eq!(
        stdout,
        "migrations: none required\nschema: .changeset/_schema.json regenerated\n"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        body
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_schema.json")).expect("schema"),
        oakum::config::schema_json()
    );
}

#[test]
fn a_current_schema_is_reported_unchanged_beside_a_rewritten_config() {
    let root = temp_repo("current-schema-stale-config");
    write_config(&root, "tool-version = \"999.0.0\"\n");
    fs::write(
        root.join(".changeset/_schema.json"),
        oakum::config::schema_json(),
    )
    .expect("current schema");
    let before = fs::metadata(root.join(".changeset/_schema.json"))
        .and_then(|meta| meta.modified())
        .expect("mtime");

    let (ok, stdout, stderr) = run_upgrade(&root);
    assert!(ok, "{stderr}");
    assert_eq!(
        stdout, "migrations: removed tool-version\nschema: .changeset/_schema.json unchanged\n",
        "a file that was not touched is not reported regenerated"
    );
    assert_eq!(
        fs::read_to_string(root.join(".changeset/_config.toml")).expect("config"),
        ""
    );
    let after = fs::metadata(root.join(".changeset/_schema.json"))
        .and_then(|meta| meta.modified())
        .expect("mtime");
    assert_eq!(before, after, "no needless write");
}
