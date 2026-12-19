//! npm and Yarn workspaces read from their `workspaces` globs, without pnpm.

use std::fs;
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
use serde_json::Value;

use crate::support;
use support::fixture::{commit, oakum_exit};
#[cfg(unix)]
use support::fixture::{oakum, Fixture};

#[cfg(unix)]
fn manifest(dir: &Path, body: &str) {
    fs::create_dir_all(dir).expect("mkdir");
    fs::write(dir.join("package.json"), body).expect("package.json");
}

/// A bump file naming each of `names`, which `status --json` then lists as
/// planned: a name discovery did not find is refused.
#[cfg(unix)]
fn bump(root: &Path, file: &str, names: &[&str]) {
    let entries = names.join(": patch\n") + ": patch\n";
    fs::create_dir_all(root.join(".changeset")).expect("changeset dir");
    fs::write(
        root.join(".changeset").join(file),
        format!("---\n{entries}---\n\nfix\n"),
    )
    .expect("bump file");
}

/// Two members under `packages/`, the second depending on the first, with
/// `extra` added to the root's `package.json`, and a bump file naming both.
#[cfg(unix)]
fn workspace(label: &str, extra: &str) -> Fixture {
    let root = support::fixture::git_repo("js-discovery", label);
    manifest(
        &root,
        &format!(r#"{{ "name": "root", "private": true, "workspaces": ["packages/*"]{extra} }}"#),
    );
    manifest(
        &root.join("packages/a"),
        r#"{ "name": "pa", "version": "1.0.0" }"#,
    );
    manifest(
        &root.join("packages/b"),
        r#"{ "name": "pb", "version": "1.0.0", "dependencies": { "pa": "^1.0.0" } }"#,
    );
    bump(&root, "both.md", &["pa", "pb"]);
    root
}

#[cfg(unix)]
fn package_names(stdout: &str) -> Vec<String> {
    let status: Value = serde_json::from_str(stdout).expect("status --json");
    let mut names: Vec<String> = status["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .filter_map(|package| package["name"].as_str().map(str::to_owned))
        .collect();
    names.sort();
    names
}

/// A pnpm on PATH that records being run and fails: an npm or Yarn
/// workspace is read without it, while a pnpm one still reaches it, so the
/// tripwire is known to fire.
#[cfg(unix)]
#[test]
fn npm_and_yarn_workspaces_are_read_without_running_pnpm() {
    for (label, extra, lockfile, runs_pnpm) in [
        ("npm", "", None, false),
        ("npm-lock", "", Some(("package-lock.json", "{}\n")), false),
        ("berry", r#", "packageManager": "yarn@4.5.0""#, None, false),
        (
            "classic",
            r#", "packageManager": "yarn@1.22.22""#,
            None,
            false,
        ),
        (
            "classic-lock",
            "",
            Some(("yarn.lock", "# yarn lockfile v1\n")),
            false,
        ),
        ("pnpm", r#", "packageManager": "pnpm@10.0.0""#, None, true),
        (
            "pnpm-workspace",
            "",
            Some(("pnpm-workspace.yaml", "packages:\n  - packages/*\n")),
            true,
        ),
    ] {
        let root = workspace(label, extra);
        if let Some((name, body)) = lockfile {
            fs::write(root.join(name), body).expect("lockfile");
        }
        commit(&root, "init");
        let ran = root.with_file_name(format!("{label}-pnpm-ran"));
        let shims = support::tools::path_shim(
            &root,
            "pnpm",
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", ran.display()),
        );
        let out = oakum(&root)
            .args(["status", "--json"])
            .env("PATH", support::tools::path_prefixed_by(&shims))
            .output()
            .expect("oakum");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(ran.exists(), runs_pnpm, "{label}: {stderr}");
        if !runs_pnpm {
            assert_eq!(out.status.code(), Some(0), "{label}: {stderr}");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert_eq!(package_names(&stdout), ["pa", "pb"], "{label}");
        }
    }
}

/// A member linked out of the repository is refused before it is read; one
/// linked to nothing is passed over, as npm and Yarn pass it; an absolute
/// link that stays inside is followed.
#[cfg(unix)]
#[test]
fn member_links_are_judged_as_npm_and_yarn_would_read_them() {
    use std::os::unix::fs::symlink;

    let outside = support::fixture::git_repo("js-discovery", "elsewhere");
    manifest(
        &outside.join("pkg"),
        r#"{ "name": "away", "version": "1.0.0" }"#,
    );
    for (label, extra, reader) in [
        ("npm-links", "", "where npm reads the workspace's packages"),
        (
            "yarn-links",
            r#", "packageManager": "yarn@4.5.0""#,
            "where Yarn reads the workspace's packages",
        ),
    ] {
        let root = workspace(label, extra);
        symlink("../nowhere", root.join("packages/gone")).expect("dangling link");
        manifest(
            &root.join("vendor/c"),
            r#"{ "name": "pc", "version": "1.0.0" }"#,
        );
        symlink(root.join("vendor/c"), root.join("packages/c")).expect("absolute link");
        bump(&root, "c.md", &["pc"]);
        commit(&root, "init");
        let (code, stdout, stderr) = oakum_exit(&root, &["status", "--json"]);
        assert_eq!(code, Some(0), "{label}: {stderr}");
        assert_eq!(package_names(&stdout), ["pa", "pb", "pc"], "{label}");

        symlink(outside.join("pkg"), root.join("packages/out")).expect("outside link");
        commit(&root, "link out");
        let (code, _, stderr) = oakum_exit(&root, &["status"]);
        assert_eq!(code, Some(1), "{label}: {stderr}");
        assert!(
            stderr.contains("`packages/out` is a symlink") && stderr.contains(reader),
            "{label}: {stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_declaration_linked_out_of_the_repository_is_refused() {
    use std::os::unix::fs::symlink;

    let outside = support::fixture::git_repo("js-discovery", "declarations-away");
    manifest(&outside, r#"{ "packageManager": "deno@2.0.0" }"#);
    fs::write(outside.join("yarn.lock"), "__metadata:\n  version: 8\n").expect("lock");
    for name in ["package.json", "yarn.lock", "package-lock.json"] {
        let root = workspace(&format!("declared-away-{name}"), "");
        let at = if name == "package.json" {
            fs::rename(root.join(name), root.join("root.json")).expect("move");
            outside.join("package.json")
        } else {
            outside.join("yarn.lock")
        };
        symlink(&at, root.join(name)).expect("link");
        commit(&root, "link out");
        let (code, _, stderr) = oakum_exit(&root.join("packages/a"), &["status"]);
        assert_eq!(code, Some(1), "{name}: {stderr}");
        assert!(
            stderr.contains(&format!("`{name}` is a symlink"))
                && stderr.contains("where oakum reads it to choose the package manager")
                && !stderr.contains("deno"),
            "{name}: {stderr}"
        );
    }
}

/// Selection's refusals exit 1, read by no package manager.
#[cfg(unix)]
#[test]
fn selection_refusals_exit_1_without_running_pnpm() {
    for (label, extra, files, says) in [
        (
            "several-lockfiles",
            "",
            &[
                ("package-lock.json", "{}\n"),
                ("yarn.lock", "# yarn lockfile v1\n"),
            ][..],
            "holds the lockfiles of more than one package manager",
        ),
        (
            "unknown-yarn",
            "",
            &[("yarn.lock", "\n")][..],
            "is neither a Yarn Berry lockfile",
        ),
        (
            "undecided-yarn",
            r#", "packageManager": "yarn""#,
            &[][..],
            "declares `packageManager` as `yarn`, which names no Yarn major version, and no lockfile was found",
        ),
    ] {
        let root = workspace(label, extra);
        for (name, body) in files {
            fs::write(root.join(name), body).expect("lockfile");
        }
        commit(&root, "init");
        let ran = root.with_file_name(format!("{label}-pnpm-ran"));
        let shims = support::tools::path_shim(
            &root,
            "pnpm",
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", ran.display()),
        );
        let out = oakum(&root)
            .args(["status"])
            .env("PATH", support::tools::path_prefixed_by(&shims))
            .output()
            .expect("oakum");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{label}: {stderr}");
        assert!(stderr.contains(says), "{label}: {stderr}");
        assert!(!ran.exists(), "{label}: ran pnpm");
    }
}

/// The directory above the working one made unsearchable after entering
/// it: the repository cannot be found, which is a look that did not finish.
#[cfg(unix)]
#[test]
fn a_working_directory_under_an_unsearchable_one_is_unverified() {
    use std::os::unix::fs::PermissionsExt;

    let root = workspace("unsearchable-parent", "");
    commit(&root, "init");
    let template = oakum(&root);
    let mut command = std::process::Command::new("sh");
    command
        .args(["-c", r#"chmod 000 .. && exec "$0" status"#])
        .arg(template.get_program())
        .current_dir(root.join("packages/a"));
    for (key, value) in template.get_envs() {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
    let out = command.output().expect("oakum");
    let packages = root.join("packages");
    let searchable = fs::read_dir(&packages).is_ok();
    fs::set_permissions(&packages, fs::Permissions::from_mode(0o755)).expect("unlock");
    if searchable {
        eprintln!("skipped: permissions do not bind this user");
        return;
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("unverified"), "{stderr}");
}

/// A root `package.json` that is a directory is refused, as npm fails on
/// it, beside a Cargo crate too rather than leaving only the crate read.
#[test]
fn a_root_package_json_that_is_a_directory_is_refused() {
    let root = support::fixture::git_repo("js-discovery", "package-json-dir");
    support::fixture::cargo_package(&root, "crate-a", "0.1.0");
    fs::create_dir_all(root.join("package.json")).expect("dir");
    commit(&root, "init");
    let (code, _, stderr) = oakum_exit(&root, &["status"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("package.json is not a regular file"),
        "{stderr}"
    );
}

/// Measured: Bun 1.5.0 hangs on a `bun.lock` that is a FIFO, so it is
/// refused rather than passed over as a directory one is.
#[cfg(unix)]
#[test]
fn a_bun_lockfile_that_is_a_fifo_is_refused() {
    let root = workspace("bun-lock-fifo", "");
    commit(&root, "init");
    let made = std::process::Command::new("mkfifo")
        .arg(root.join("bun.lock"))
        .status()
        .expect("mkfifo");
    assert!(made.success(), "mkfifo: {made}");
    let (code, _, stderr) = oakum_exit(&root, &["status"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("bun.lock is not a regular file"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn a_removed_working_directory_is_unverified() {
    let root = workspace("removed-cwd", "");
    commit(&root, "init");
    fs::create_dir_all(root.join("gone")).expect("dir");
    let template = oakum(&root);
    let mut command = std::process::Command::new("sh");
    command
        .args(["-c", r#"rmdir ../gone && exec "$0" status"#])
        .arg(template.get_program())
        .current_dir(root.join("gone"));
    for (key, value) in template.get_envs() {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
    let out = command.output().expect("oakum");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("unverified: could not read the working directory")
            && stderr.contains("change to the checkout and rerun"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn an_unreadable_member_is_unverified() {
    use std::os::unix::fs::PermissionsExt;

    let root = workspace("unreadable", "");
    commit(&root, "init");
    let locked = root.join("packages/b");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("lock");
    if fs::read_dir(&locked).is_ok() {
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("unlock");
        eprintln!("skipped: permissions do not bind this user");
        return;
    }
    let (code, _, stderr) = oakum_exit(&root, &["status"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("unlock");
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("unverified") && stderr.contains("packages/b"),
        "{stderr}"
    );
}
