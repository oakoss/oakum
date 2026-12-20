use super::{retarget_npm_lock, NpmProjectChange};

/// Each pair is what npm wrote before and after `@x/core`'s major bump, with
/// the manifests `version` wrote; see `fixtures/npm-lock`.
macro_rules! fixture {
    ($name:literal) => {
        (
            include_str!(concat!("../fixtures/npm-lock/", $name, ".before.json")),
            include_str!(concat!("../fixtures/npm-lock/", $name, ".after.json")),
        )
    };
}

const CORE: (&str, &str, &str) = (
    "packages/core",
    r#"{"name":"@x/core","version":"1.0.0"}"#,
    r#"{"name":"@x/core","version":"2.0.0"}"#,
);
const APP: (&str, &str, &str) = (
    "packages/app",
    r#"{"name":"@x/app","version":"1.0.0","dependencies":{"@x/core":"^1.0.0"}}"#,
    r#"{"name":"@x/app","version":"1.0.1","dependencies":{"@x/core":"^2.0.0"}}"#,
);
const TOOL: (&str, &str, &str) = (
    "packages/tool",
    r#"{"name":"@x/tool","version":"1.0.0","devDependencies":{"@x/core":"1.0.0","@x/app":"*"}}"#,
    r#"{"name":"@x/tool","version":"1.0.0","devDependencies":{"@x/core":"2.0.0","@x/app":"*"}}"#,
);

fn changes<'a>(projects: &'a [(&'a str, &'a str, &'a str)]) -> Vec<NpmProjectChange<'a>> {
    projects
        .iter()
        .map(|&(dir, original, next)| NpmProjectChange {
            dir,
            original,
            next,
        })
        .collect()
}

fn rewrites(before: &str, after: &str, projects: &[(&str, &str, &str)]) {
    let retarget = retarget_npm_lock(before, &changes(projects));
    assert_eq!(retarget.left, Vec::<String>::new());
    assert_eq!(retarget.text, after);
}

#[test]
fn writes_what_npm_writes() {
    for (before, after) in [fixture!("basic"), fixture!("v2"), fixture!("v1")] {
        rewrites(before, after, &[CORE, APP, TOOL]);
    }
}

#[test]
fn peer_and_optional_ranges_are_copied_and_peers_never_required() {
    let app = (
        "packages/app",
        r#"{"name":"@x/app","version":"1.0.0","peerDependencies":{"@x/core":"^1.0.0"},"optionalDependencies":{"@x/tool":"^1.0.0"}}"#,
        r#"{"name":"@x/app","version":"1.0.1","peerDependencies":{"@x/core":"^2.0.0"},"optionalDependencies":{"@x/tool":"^1.0.1"}}"#,
    );
    let tool = (
        "packages/tool",
        r#"{"name":"@x/tool","version":"1.0.0","dependencies":{"@x/core":"~1.0.0"}}"#,
        r#"{"name":"@x/tool","version":"1.0.1","dependencies":{"@x/core":"~2.0.0"}}"#,
    );
    for (before, after) in [fixture!("blocks"), fixture!("blocks-v2")] {
        rewrites(before, after, &[CORE, app, tool]);
    }
}

#[test]
fn a_registry_dependency_stays_put() {
    let (before, after) = fixture!("registry");
    let app = (
        "packages/app",
        r#"{"name":"@x/app","version":"1.0.0","dependencies":{"@x/core":"^1.0.0","is-number":"^7.0.0"}}"#,
        r#"{"name":"@x/app","version":"1.0.1","dependencies":{"@x/core":"^2.0.0","is-number":"^7.0.0"}}"#,
    );
    rewrites(before, after, &[CORE, app, TOOL]);
}

#[test]
fn the_root_project_moves_the_top_level_version_too() {
    let (before, after) = fixture!("versioned-root");
    let root = (
        ".",
        r#"{"name":"root","version":"1.0.0","workspaces":["packages/*"],"dependencies":{"@x/core":"^1.0.0"}}"#,
        r#"{"name":"root","version":"1.0.1","workspaces":["packages/*"],"dependencies":{"@x/core":"^2.0.0"}}"#,
    );
    rewrites(before, after, &[root, CORE, APP, TOOL]);

    let (before, after) = fixture!("lone");
    let lone = (
        ".",
        r#"{"name":"@x/core","version":"1.0.0","dependencies":{"is-number":"^7.0.0"}}"#,
        r#"{"name":"@x/core","version":"2.0.0","dependencies":{"is-number":"^7.0.0"}}"#,
    );
    rewrites(before, after, &[lone]);
}

#[test]
fn keeps_the_files_layout() {
    let (before, _) = fixture!("basic");
    let crlf = before.replace('\n', "\r\n");
    let retarget = retarget_npm_lock(&crlf, &changes(&[CORE]));
    assert_eq!(retarget.left, Vec::<String>::new());
    assert_eq!(
        retarget.text,
        crlf.replace(
            "\"packages/core\": {\r\n      \"name\": \"@x/core\",\r\n      \"version\": \"1.0.0\"",
            "\"packages/core\": {\r\n      \"name\": \"@x/core\",\r\n      \"version\": \"2.0.0\""
        )
    );
    assert_ne!(retarget.text, crlf);
}

#[test]
fn an_entry_that_had_drifted_is_named_and_left() {
    let (before, _) = fixture!("basic");
    let drifted = before.replacen("\"@x/core\": \"^1.0.0\"", "\"@x/core\": \"^0.9.0\"", 1);
    let retarget = retarget_npm_lock(&drifted, &changes(&[CORE, APP]));
    assert_eq!(
        retarget.left,
        [
            r#"`packages["packages/app"].dependencies["@x/core"]`, which records `^0.9.0` where `package.json` declared `^1.0.0`"#
        ]
    );
    assert!(retarget.text.contains("\"@x/core\": \"^0.9.0\""));
    assert!(retarget.text.contains("\"version\": \"2.0.0\""));
}

#[test]
fn a_project_it_does_not_record_is_named() {
    let (before, _) = fixture!("basic");
    let new = (
        "packages/new",
        r#"{"name":"@x/new","version":"1.0.0"}"#,
        r#"{"name":"@x/new","version":"1.1.0"}"#,
    );
    let retarget = retarget_npm_lock(before, &changes(&[new]));
    assert_eq!(
        retarget.left,
        [r#"`packages["packages/new"].version`, which it does not record"#]
    );
    assert_eq!(retarget.text, before);
}

#[test]
fn a_lockfile_it_cannot_read_is_left_whole() {
    let (before, _) = fixture!("basic");
    for (text, why) in [
        (
            before.replace("\"lockfileVersion\": 3", "\"lockfileVersion\": 4"),
            "its `lockfileVersion` is 4, a format oakum has not measured",
        ),
        (
            before.replace("\"lockfileVersion\": 3,", ""),
            "it has no `lockfileVersion`",
        ),
        (format!("{before}}}"), "it is not JSON"),
    ] {
        let retarget = retarget_npm_lock(&text, &changes(&[CORE]));
        assert_eq!(retarget.left, [format!("the whole lockfile: {why}")]);
        assert_eq!(retarget.text, text);
    }
}

#[test]
fn a_manifest_that_is_not_json_is_named() {
    let (before, _) = fixture!("basic");
    let broken = (
        "packages/core",
        "{",
        r#"{"name":"@x/core","version":"2.0.0"}"#,
    );
    let retarget = retarget_npm_lock(before, &changes(&[broken]));
    assert_eq!(
        retarget.left,
        ["the project at `packages/core`, whose `package.json` is not JSON"]
    );
    assert_eq!(retarget.text, before);
}

#[test]
fn nothing_to_change_leaves_it_alone() {
    let (before, _) = fixture!("basic");
    let retarget = retarget_npm_lock(before, &[]);
    assert_eq!(retarget.left, Vec::<String>::new());
    assert_eq!(retarget.text, before);
}
