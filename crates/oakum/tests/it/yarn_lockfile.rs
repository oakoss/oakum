//! A range rewrite that leaves a Yarn 2+ `yarn.lock` behind fails
//! `yarn install --immutable` (YN0028). `version` must write the lockfile Yarn
//! itself would, and `check` must name one that drifted. The lockfiles are what
//! Yarn 4.5.0 wrote before and after the same bump.

use crate::support;

use std::fs;
use std::path::Path;

use support::fixture::{commit, git, git_repo, oakum, oakum_exit, Fixture};
use support::repo_files::pin_oakum;

const BEFORE: &str = include_str!("../../src/manifest/fixtures/yarn-lock/basic.before.lock");
const AFTER: &str = include_str!("../../src/manifest/fixtures/yarn-lock/basic.after.lock");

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
        r#", "devDependencies": {"@x/core": "workspace:^", "@x/app": "1.0.0"}"#,
    ),
];

/// The tagged Yarn 4 workspace the fixture lockfiles were measured on.
fn workspace(label: &str) -> Fixture {
    let root = git_repo("yarn-lock", label);
    fs::create_dir_all(root.join(".changeset")).expect("changeset dir");
    fs::write(root.join(".changeset/_config.toml"), "").expect("config");
    pin_oakum(&root);
    fs::write(
        root.join("package.json"),
        r#"{"name":"root","private":true,"packageManager":"yarn@4.5.0","workspaces":["packages/*"]}"#,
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
    fs::write(root.join("yarn.lock"), BEFORE).expect("yarn.lock");
    commit(&root, "seed");
    for (_, name, _) in MEMBERS {
        let tag = format!("{name}/v1.0.0");
        git(&root, &["tag", "-a", &tag, "-m", &tag]);
    }
    root
}

fn lockfiles_outcome(root: &Path) -> (String, String) {
    let (code, out, err) = oakum_exit(root, &["check", "--json"]);
    let report = crate::support::output_schema::check_report(&out);
    let look = report["looks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|look| look["look"] == "lockfiles")
        .unwrap_or_else(|| panic!("{code:?}: no lockfiles look: {out}\n{err}"))
        .clone();
    (look["outcome"].as_str().unwrap_or_default().to_owned(), err)
}

/// Tags the versions `version` wrote, so `check` reads only what the lockfile
/// look finds.
fn release(root: &Path) {
    commit(root, "chore: version");
    for tag in ["@x/core/v2.0.0", "@x/app/v1.0.1"] {
        git(root, &["tag", "-a", tag, "-m", tag]);
    }
}

#[test]
fn version_writes_the_lockfile_yarn_writes() {
    let root = workspace("version");
    fs::write(
        root.join(".changeset/one.md"),
        "---\n\"@x/core\": major\n---\n\nbreak core\n",
    )
    .expect("bump file");
    commit(&root, "feat: break core");
    let run = oakum(&root).arg("version").output().expect("oakum version");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{stderr}");
    assert!(!stderr.contains("left"), "{stderr}");
    assert_eq!(
        fs::read_to_string(root.join("yarn.lock")).expect("lock"),
        AFTER
    );

    release(&root);
    assert_eq!(lockfiles_outcome(&root).0, "ok");
}

#[test]
fn version_names_a_yarn_lock_it_leaves_with_yarn_install() {
    let root = workspace("left");
    fs::write(root.join("yarn.lock"), BEFORE.replace('\n', "\r\n")).expect("yarn.lock");
    fs::write(
        root.join(".changeset/one.md"),
        "---\n\"@x/core\": major\n---\n\nbreak core\n",
    )
    .expect("bump file");
    commit(&root, "feat: break core");
    let run = oakum(&root).arg("version").output().expect("oakum version");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "yarn.lock: left the whole lockfile: it has CRLF line endings, a layout oakum has not measured; run `yarn install` to update it"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("pnpm install"), "{stderr}");
}

#[test]
fn check_names_a_yarn_lock_that_drifted_and_one_it_cannot_read() {
    let root = workspace("check");
    for (dir, name, deps) in [
        ("core", "@x/core", "2.0.0", ""),
        (
            "app",
            "@x/app",
            "1.0.1",
            r#", "dependencies": {"@x/core": "^2.0.0"}"#,
        ),
        (
            "tool",
            "@x/tool",
            "1.0.0",
            r#", "devDependencies": {"@x/core": "workspace:^", "@x/app": "1.0.1"}"#,
        ),
    ]
    .map(|(dir, name, version, deps)| (dir, name, format!(r#""version":"{version}"{deps}"#)))
    {
        fs::write(
            root.join("packages").join(dir).join("package.json"),
            format!(r#"{{"name":"{name}",{deps}}}"#),
        )
        .expect("member manifest");
    }
    fs::write(root.join("yarn.lock"), AFTER).expect("yarn.lock");
    release(&root);
    assert_eq!(lockfiles_outcome(&root).0, "ok");

    fs::write(root.join("yarn.lock"), BEFORE).expect("yarn.lock");
    commit(&root, "chore: stale lock");
    let (outcome, err) = lockfiles_outcome(&root);
    assert_eq!(outcome, "error", "{err}");
    assert!(
        err.contains(
            "`yarn.lock` has drifted from 2 manifest entries; run `yarn install` to update it"
        ),
        "{err}"
    );
    assert!(
        err.contains("`@x/app`'s `dependencies` records `@x/core` as `npm:^1.0.0`, where `packages/app/package.json` declares `^2.0.0`"),
        "{err}"
    );

    fs::write(
        root.join("yarn.lock"),
        AFTER.replace("  version: 8\n", "  version: 99\n"),
    )
    .expect("yarn.lock");
    commit(&root, "chore: unknown format");
    let (outcome, err) = lockfiles_outcome(&root);
    assert_eq!(outcome, "unverified", "{err}");
    assert!(
        err.contains(
            "`yarn.lock`: its `__metadata.version` is 99, a format oakum has not measured"
        ),
        "{err}"
    );
}
