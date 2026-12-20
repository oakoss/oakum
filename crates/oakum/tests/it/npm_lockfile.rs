//! `npm ci` accepts a lockfile a bump left stale, but the next `npm install`
//! rewrites it, so `version` writes the lockfile npm itself would. The
//! lockfiles are what npm 11.19.1 wrote before and after the same bump.

use crate::support;

use std::fs;
use std::path::Path;

use support::fixture::{commit, git, git_repo, oakum, Fixture};
use support::repo_files::pin_oakum;

const BEFORE: &str = include_str!("../../src/manifest/fixtures/npm-lock/basic.before.json");
const AFTER: &str = include_str!("../../src/manifest/fixtures/npm-lock/basic.after.json");

const MEMBERS: [(&str, &str, &str); 3] = [
    ("core", "@x/core", ""),
    (
        "app",
        "@x/app",
        r#", "dependencies": {"@x/core": "^1.0.0"}"#,
    ),
    (
        "tool",
        "@x/tool",
        r#", "devDependencies": {"@x/core": "1.0.0", "@x/app": "*"}"#,
    ),
];

/// The tagged npm workspace the fixture lockfiles were measured on, with
/// `lockfile` holding them and a major bump of `@x/core` pending.
fn workspace(label: &str, lockfile: &str) -> Fixture {
    let root = git_repo("npm-lock", label);
    fs::create_dir_all(root.join(".changeset")).expect("changeset dir");
    fs::write(root.join(".changeset/_config.toml"), "").expect("config");
    pin_oakum(&root);
    fs::write(
        root.join("package.json"),
        r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#,
    )
    .expect("root manifest");
    for (dir, name, deps) in MEMBERS {
        let member = root.join("packages").join(dir);
        fs::create_dir_all(&member).expect("member dir");
        fs::write(
            member.join("package.json"),
            format!(r#"{{"name":"{name}","version":"1.0.0"{deps}}}"#),
        )
        .expect("member manifest");
    }
    fs::write(root.join(lockfile), BEFORE).expect("lockfile");
    commit(&root, "seed");
    for (_, name, _) in MEMBERS {
        let tag = format!("{name}/v1.0.0");
        git(&root, &["tag", "-a", &tag, "-m", &tag]);
    }
    fs::write(
        root.join(".changeset/one.md"),
        "---\n\"@x/core\": major\n---\n\nbreak core\n",
    )
    .expect("bump file");
    commit(&root, "feat: break core");
    root
}

fn version(root: &Path) -> String {
    let run = oakum(root).arg("version").output().expect("oakum version");
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    assert!(run.status.success(), "{stderr}");
    stderr
}

#[test]
fn version_writes_the_lockfile_npm_writes() {
    let root = workspace("version", "package-lock.json");
    let stderr = version(&root);
    assert!(!stderr.contains("left"), "{stderr}");
    assert_eq!(
        fs::read_to_string(root.join("package-lock.json")).expect("lock"),
        AFTER
    );
}

#[test]
fn version_writes_the_shrinkwrap_npm_installs_from() {
    let root = workspace("shrinkwrap", "npm-shrinkwrap.json");
    fs::write(root.join("package-lock.json"), BEFORE).expect("ignored lock");
    commit(&root, "chore: an ignored package-lock.json");
    version(&root);
    assert_eq!(
        fs::read_to_string(root.join("npm-shrinkwrap.json")).expect("shrinkwrap"),
        AFTER
    );
    assert_eq!(
        fs::read_to_string(root.join("package-lock.json")).expect("lock"),
        BEFORE
    );
}

/// npm installs from a shrinkwrap it cannot read rather than from
/// `package-lock.json`, so `version` stops instead of writing the one npm
/// ignores.
#[cfg(unix)]
#[test]
fn version_stops_at_a_shrinkwrap_it_cannot_read() {
    let root = workspace("dangling-shrinkwrap", "package-lock.json");
    std::os::unix::fs::symlink("nowhere.json", root.join("npm-shrinkwrap.json")).expect("link");
    commit(&root, "chore: a shrinkwrap that leads nowhere");
    let run = oakum(&root).arg("version").output().expect("oakum version");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("`npm-shrinkwrap.json`"), "{stderr}");
    assert_eq!(
        fs::read_to_string(root.join("package-lock.json")).expect("lock"),
        BEFORE
    );
}

/// A sibling named `is-number` at 99.0.0 that `@x/app`'s `^7.0.0` passes over
/// for the registry, in the lockfile npm 11.19.1 wrote for it.
#[test]
fn status_names_a_member_dependency_npm_fetched() {
    let root = git_repo("npm-lock", "unlinked");
    pin_oakum(&root);
    fs::create_dir_all(root.join(".changeset")).expect("changeset dir");
    fs::write(root.join(".changeset/_config.toml"), "").expect("config");
    fs::write(
        root.join("package.json"),
        r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#,
    )
    .expect("root");
    for (dir, manifest) in [
        ("is-number", r#"{"name":"is-number","version":"99.0.0"}"#),
        (
            "app",
            r#"{"name":"@x/app","version":"1.0.0","dependencies":{"is-number":"^7.0.0"}}"#,
        ),
        (
            "tool",
            r#"{"name":"@x/tool","version":"1.0.0","devDependencies":{"is-number":"^99.0.0"}}"#,
        ),
    ] {
        fs::create_dir_all(root.join("packages").join(dir)).expect("member dir");
        fs::write(
            root.join("packages").join(dir).join("package.json"),
            manifest,
        )
        .expect("member manifest");
    }
    fs::write(
        root.join("package-lock.json"),
        include_str!("../../src/manifest/fixtures/npm-lock/linkage.json"),
    )
    .expect("lockfile");
    commit(&root, "seed");
    let run = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("oakum status");
    let report: serde_json::Value = serde_json::from_slice(&run.stdout).expect("status json");
    assert_eq!(report["unlinked_look"], "ran", "{report}");
    let unlinked = report["unlinked"].as_array().expect("unlinked");
    assert_eq!(unlinked.len(), 1, "{report}");
    assert_eq!(
        (&unlinked[0]["name"], &unlinked[0]["declared_as"]),
        (
            &serde_json::json!("@x/app"),
            &serde_json::json!("is-number")
        )
    );

    fs::write(
        root.join("packages/app/package.json"),
        r#"{"name":"@x/app","version":"1.0.0","dependencies":{"is-number":"^8.0.0"}}"#,
    )
    .expect("app manifest");
    commit(&root, "chore: a range the lockfile does not record");
    let run = oakum(&root)
        .args(["status", "--json"])
        .output()
        .expect("oakum status");
    let report: serde_json::Value = serde_json::from_slice(&run.stdout).expect("status json");
    assert_eq!(
        (&report["unlinked_look"], &report["unlinked_failure"]),
        (
            &serde_json::json!("failed"),
            &serde_json::json!(
                "`package-lock.json` does not agree with the manifests; run `npm install` to update it"
            )
        ),
        "{report}"
    );
}

#[test]
fn version_names_a_lockfile_it_leaves_with_npm_install() {
    let root = workspace("left", "package-lock.json");
    fs::write(
        root.join("package-lock.json"),
        BEFORE.replace("\"lockfileVersion\": 3", "\"lockfileVersion\": 9"),
    )
    .expect("lockfile");
    commit(&root, "chore: a lockfile from the future");
    let stderr = version(&root);
    assert!(
        stderr.contains(
            "package-lock.json: left the whole lockfile: its `lockfileVersion` is 9, a format oakum has not measured; run `npm install` to update it"
        ),
        "{stderr}"
    );
}
