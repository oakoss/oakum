use super::{npm_installed, npm_lock_agrees, retarget_npm_lock, NpmProjectChange};
use crate::manifest::Installed;

/// A sibling named `is-number` at 99.0.0: `@x/app` asks `^7.0.0`, which npm
/// nests from the registry, and `@x/tool` asks `^99.0.0`, linked to the
/// sibling.
#[test]
fn a_dependency_resolves_to_the_workspace_or_the_registry_as_recorded() {
    let lock = include_str!("../fixtures/npm-lock/linkage.json");
    assert_eq!(
        npm_installed(
            lock,
            &[
                ("packages/app", "is-number"),
                ("packages/tool", "is-number"),
                ("packages/app", "left-pad"),
            ]
        ),
        Ok(vec![
            Installed::Fetched,
            Installed::Local,
            Installed::Nothing
        ])
    );
    assert_eq!(
        npm_installed(lock, &[("packages/gone", "is-number")]),
        Err(String::from("it records no project at `packages/gone`"))
    );
    let v1 = include_str!("../fixtures/npm-lock/v1.before.json");
    assert_eq!(
        npm_installed(v1, &[("packages/app", "@x/core")]),
        Err(String::from(
            "its `lockfileVersion` is 1, which records no `packages`"
        ))
    );
}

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

/// A project's directory, then its `package.json` before and after.
type Project<'a> = (&'a str, &'a str, &'a str);

/// Each project's directory and `package.json`.
type Manifests<'a> = Vec<(&'a str, &'a str)>;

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

/// Every lockfile npm wrote agrees with the manifests it wrote it from, and
/// none agrees with the manifests from before or after it, or with one
/// declaration dropped, a version moved, or one range changed in any block.
#[test]
fn a_lockfile_agrees_only_with_the_manifests_npm_wrote_it_from() {
    const ROOT: &str = r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#;
    let app = |deps: &str| format!(r#"{{"name":"@x/app","version":"1.0.1",{deps}}}"#);
    let three = app(
        r#""dependencies":{"@x/core":"^2.0.0"},"optionalDependencies":{"@x/core":"~2.0.0"},"devDependencies":{"@x/core":"2.0.0"}"#,
    );
    let optional =
        app(r#""dependencies":{"@x/core":"^2.0.0"},"optionalDependencies":{"@x/core":"~2.0.0"}"#);
    let peers = app(
        r#""peerDependencies":{"@x/core":"^2.0.0"},"optionalDependencies":{"@x/tool":"^1.0.1"}"#,
    );
    let tool = r#"{"name":"@x/tool","version":"1.0.1","dependencies":{"@x/core":"~2.0.0"}}"#;
    let versioned = r#"{"name":"root","version":"1.0.1","workspaces":["packages/*"],"dependencies":{"@x/core":"^2.0.0"}}"#;
    let lone = r#"{"name":"@x/core","version":"2.0.0","dependencies":{"is-number":"^7.0.0"}}"#;
    let cases: [(&str, (&str, &str), Manifests<'_>); 7] = [
        (
            "basic",
            fixture!("basic"),
            vec![
                (".", ROOT),
                (CORE.0, CORE.2),
                (APP.0, APP.2),
                (TOOL.0, TOOL.2),
            ],
        ),
        (
            "blocks",
            fixture!("blocks"),
            vec![
                (".", ROOT),
                (CORE.0, CORE.2),
                (APP.0, &peers),
                (TOOL.0, tool),
            ],
        ),
        (
            "folded",
            fixture!("folded"),
            vec![(".", ROOT), (CORE.0, CORE.2), (APP.0, &three)],
        ),
        (
            "folded-v3",
            fixture!("folded-v3"),
            vec![(".", ROOT), (CORE.0, CORE.2), (APP.0, &three)],
        ),
        (
            "folded-optional",
            fixture!("folded-optional"),
            vec![(".", ROOT), (CORE.0, CORE.2), (APP.0, &optional)],
        ),
        (
            "versioned-root",
            fixture!("versioned-root"),
            vec![
                (".", versioned),
                (CORE.0, CORE.2),
                (APP.0, APP.2),
                (TOOL.0, TOOL.2),
            ],
        ),
        ("lone", fixture!("lone"), vec![(".", lone)]),
    ];
    for (case, (before, after), projects) in cases {
        assert_eq!(npm_lock_agrees(after, &projects), Ok(true), "{case}");
        assert_eq!(
            npm_lock_agrees(before, &projects),
            Ok(false),
            "{case} before"
        );
    }

    let (_, after) = fixture!("basic");
    let agrees = |tool: &str| {
        npm_lock_agrees(
            after,
            &[
                (".", ROOT),
                (CORE.0, CORE.2),
                (APP.0, APP.2),
                (TOOL.0, tool),
            ],
        )
    };
    for (case, tool) in [
        (
            "a declaration dropped",
            r#"{"name":"@x/tool","version":"1.0.0","devDependencies":{"@x/core":"2.0.0"}}"#,
        ),
        (
            "a version moved",
            r#"{"name":"@x/tool","version":"1.0.1","devDependencies":{"@x/core":"2.0.0","@x/app":"*"}}"#,
        ),
        (
            "a range changed",
            r#"{"name":"@x/tool","version":"1.0.0","devDependencies":{"@x/core":"2.0.1","@x/app":"*"}}"#,
        ),
        (
            "a block moved",
            r#"{"name":"@x/tool","version":"1.0.0","dependencies":{"@x/core":"2.0.0"},"devDependencies":{"@x/app":"*"}}"#,
        ),
        (
            "a name changed",
            r#"{"name":"@x/tool2","version":"1.0.0","devDependencies":{"@x/core":"2.0.0","@x/app":"*"}}"#,
        ),
    ] {
        assert_eq!(agrees(tool), Ok(false), "{case}");
    }
    assert_eq!(agrees(TOOL.2), Ok(true));
    assert_eq!(
        npm_lock_agrees(after, &[("packages/gone", CORE.2)]),
        Ok(false),
        "a project it does not record"
    );

    // `packages/is-number` records no `name`: it is the directory's own.
    let linkage = include_str!("../fixtures/npm-lock/linkage.json");
    let named = |name: &str| format!(r#"{{"name":"{name}","version":"99.0.0"}}"#);
    let projects = |sibling: &str| {
        npm_lock_agrees(
            linkage,
            &[
                (".", ROOT),
                ("packages/is-number", sibling),
                (
                    "packages/app",
                    r#"{"name":"@x/app","version":"1.0.0","dependencies":{"is-number":"^7.0.0"}}"#,
                ),
                (
                    "packages/tool",
                    r#"{"name":"@x/tool","version":"1.0.0","devDependencies":{"is-number":"^99.0.0"}}"#,
                ),
            ],
        )
    };
    assert_eq!(projects(&named("is-number")), Ok(true));
    assert_eq!(
        projects(&named("is-odd")),
        Ok(false),
        "a name taken from the directory"
    );

    let unversioned =
        r#"{"name":"root","version":null,"private":true,"workspaces":["packages/*"]}"#;
    assert_eq!(
        npm_lock_agrees(after, &[(".", unversioned)]),
        Ok(true),
        "a root whose `version` is null"
    );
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
fn a_dependency_in_several_blocks_is_written_as_npm_folds_it() {
    let three = (
        "packages/app",
        r#"{"name":"@x/app","version":"1.0.0","dependencies":{"@x/core":"^1.0.0"},"optionalDependencies":{"@x/core":"~1.0.0"},"devDependencies":{"@x/core":"1.0.0"}}"#,
        r#"{"name":"@x/app","version":"1.0.1","dependencies":{"@x/core":"^2.0.0"},"optionalDependencies":{"@x/core":"~2.0.0"},"devDependencies":{"@x/core":"2.0.0"}}"#,
    );
    let optional = (
        "packages/app",
        r#"{"name":"@x/app","version":"1.0.0","dependencies":{"@x/core":"^1.0.0"},"optionalDependencies":{"@x/core":"~1.0.0"}}"#,
        r#"{"name":"@x/app","version":"1.0.1","dependencies":{"@x/core":"^2.0.0"},"optionalDependencies":{"@x/core":"~2.0.0"}}"#,
    );
    for ((before, after), app) in [
        (fixture!("folded"), three),
        (fixture!("folded-v3"), three),
        (fixture!("folded-optional"), optional),
    ] {
        rewrites(before, after, &[CORE, app]);
    }
}

/// npm does not write a `dependencies` copy of an optional key, but one a
/// lockfile does record is rewritten like any other.
#[test]
fn a_recorded_dependencies_copy_of_an_optional_key_is_rewritten() {
    let (before, after) = fixture!("folded-v3");
    let recorded = |text: &str, range: &str| {
        text.replacen(
            "\"devDependencies\": {",
            &format!("\"dependencies\": {{\n        \"@x/core\": \"{range}\"\n      }},\n      \"devDependencies\": {{"),
            1,
        )
    };
    let (before, after) = (recorded(before, "^1.0.0"), recorded(after, "^2.0.0"));
    assert_ne!(before, fixture!("folded-v3").0);
    let three = (
        "packages/app",
        r#"{"name":"@x/app","version":"1.0.0","dependencies":{"@x/core":"^1.0.0"},"optionalDependencies":{"@x/core":"~1.0.0"},"devDependencies":{"@x/core":"1.0.0"}}"#,
        r#"{"name":"@x/app","version":"1.0.1","dependencies":{"@x/core":"^2.0.0"},"optionalDependencies":{"@x/core":"~2.0.0"},"devDependencies":{"@x/core":"2.0.0"}}"#,
    );
    rewrites(&before, &after, &[CORE, three]);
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
fn only_the_legacy_entry_linking_the_member_is_rewritten() {
    const NOT_LINKED: &str = r#"`dependencies["@x/app"]`, which does not link `packages/app`"#;
    let (before, _) = fixture!("v1");
    let linked = "\"version\": \"file:packages/app\"";
    let nameless = (
        "packages/app",
        r#"{"version":"1.0.0","dependencies":{"@x/core":"^1.0.0"}}"#,
        r#"{"version":"1.0.1","dependencies":{"@x/core":"^2.0.0"}}"#,
    );
    let cases: [(&str, String, Project<'_>, Option<&str>); 6] = [
        ("linked", before.to_owned(), APP, None),
        (
            "a registry package",
            before.replacen(linked, "\"version\": \"0.5.0\"", 1),
            APP,
            Some(NOT_LINKED),
        ),
        (
            "another directory",
            before.replacen(linked, "\"version\": \"file:../packages/app\"", 1),
            APP,
            Some(NOT_LINKED),
        ),
        (
            "a sibling directory",
            before.replacen(linked, "\"version\": \"file:packages/app2\"", 1),
            APP,
            Some(NOT_LINKED),
        ),
        (
            "missing",
            before.replacen("\"@x/app\": {", "\"@x/other\": {", 1),
            APP,
            Some(r#"`dependencies["@x/app"]`, which it does not record"#),
        ),
        (
            "nameless",
            before.to_owned(),
            nameless,
            Some("the project at `packages/app`, whose `package.json` has no `name`"),
        ),
    ];
    for (case, lock, change, left) in cases {
        let retarget = retarget_npm_lock(&lock, &changes(&[change]));
        assert_eq!(
            retarget.left,
            left.into_iter().collect::<Vec<_>>(),
            "{case}"
        );
        assert_eq!(retarget.text == lock, left.is_some(), "{case}");
    }

    let root = (
        ".",
        r#"{"name":"root","workspaces":["packages/*"],"dependencies":{"@x/core":"^1.0.0"}}"#,
        r#"{"name":"root","workspaces":["packages/*"],"dependencies":{"@x/core":"^2.0.0"}}"#,
    );
    for (before, _) in [fixture!("v1"), fixture!("v2")] {
        let retarget = retarget_npm_lock(before, &changes(&[root]));
        assert!(
            !retarget
                .left
                .iter()
                .any(|line| line.starts_with("`dependencies")),
            "{:?}",
            retarget.left
        );
    }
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
fn a_value_it_cannot_rewrite_says_why() {
    let (before, _) = fixture!("basic");
    let duplicated = before.replacen(
        "\"version\": \"1.0.0\"\n    }",
        "\"version\": \"1.0.0\",\n      \"version\": \"1.0.0\"\n    }",
        1,
    );
    assert_ne!(duplicated, before);
    let retarget = retarget_npm_lock(&duplicated, &changes(&[CORE]));
    let [line] = retarget.left.as_slice() else {
        panic!("{:?}", retarget.left);
    };
    assert!(
        line.starts_with(r#"`packages["packages/core"].version`, which oakum could not rewrite: "#),
        "{line}"
    );
    assert_eq!(retarget.text, duplicated);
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
