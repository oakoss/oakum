use super::{retarget_yarn_lock, yarn_installed, yarn_lock_drift, YarnManifest, YarnProjectChange};
use crate::manifest::Installed;

/// A sibling named `is-number` at 99.0.0: `@x/app` asks `^7.0.0`, which only
/// the registry has, and `@x/tool` asks `^99.0.0`, which the sibling meets.
#[test]
fn a_dependency_resolves_to_the_workspace_or_the_registry_as_recorded() {
    let lock = include_str!("../fixtures/yarn-lock/linkage.lock");
    assert_eq!(
        yarn_installed(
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
        yarn_installed(lock, &[("packages/gone", "is-number")]),
        Err(String::from("it records no project at `packages/gone`"))
    );
}

macro_rules! fixture {
    ($name:literal) => {
        (
            include_str!(concat!("../fixtures/yarn-lock/", $name, ".before.lock")),
            include_str!(concat!("../fixtures/yarn-lock/", $name, ".after.lock")),
        )
    };
}

/// A project's manifest, with its dependency sections as JSON object bodies.
fn manifest(name: &str, version: &str, sections: &[(&str, &str)]) -> String {
    use std::fmt::Write as _;
    let mut text = format!("{{\"name\": \"{name}\", \"version\": \"{version}\"");
    for (section, body) in sections {
        write!(text, ", \"{section}\": {{{body}}}").expect("write to a String");
    }
    text.push('}');
    text
}

struct Project {
    dir: &'static str,
    before: String,
    after: String,
}

fn project(
    dir: &'static str,
    name: &str,
    (from, to): (&str, &str),
    before: &[(&str, &str)],
    after: &[(&str, &str)],
) -> Project {
    Project {
        dir,
        before: manifest(name, from, before),
        after: manifest(name, to, after),
    }
}

fn retarget(lock: &str, projects: &[Project]) -> super::YarnRetarget {
    let changes: Vec<YarnProjectChange<'_>> = projects
        .iter()
        .map(|project| YarnProjectChange {
            dir: project.dir,
            original: &project.before,
            next: &project.after,
        })
        .collect();
    retarget_yarn_lock(lock, &changes)
}

fn drift(lock: &str, projects: &[Project]) -> Result<super::YarnLockDrift, String> {
    let manifests: Vec<YarnManifest<'_>> = projects
        .iter()
        .map(|project| YarnManifest {
            dir: project.dir,
            text: &project.after,
        })
        .collect();
    yarn_lock_drift(lock, &manifests)
}

fn basic() -> Vec<Project> {
    vec![
        project("packages/core", "@x/core", ("1.0.0", "2.0.0"), &[], &[]),
        project(
            "packages/app",
            "@x/app",
            ("1.0.0", "1.0.1"),
            &[("dependencies", r#""@x/core": "^1.0.0""#)],
            &[("dependencies", r#""@x/core": "^2.0.0""#)],
        ),
        project(
            "packages/tool",
            "@x/tool",
            ("1.0.0", "1.0.1"),
            &[(
                "devDependencies",
                r#""@x/core": "workspace:^", "@x/app": "1.0.0""#,
            )],
            &[(
                "devDependencies",
                r#""@x/core": "workspace:^", "@x/app": "1.0.1""#,
            )],
        ),
    ]
}

fn merge() -> Vec<Project> {
    vec![
        project("packages/core", "@x/core", ("9.0.0", "10.0.0"), &[], &[]),
        project(
            "packages/a",
            "@x/a",
            ("1.0.0", "1.0.1"),
            &[("dependencies", r#""@x/core": "^9.0.0""#)],
            &[("dependencies", r#""@x/core": "^10.0.0""#)],
        ),
        project(
            "packages/b",
            "@x/b",
            ("1.0.0", "1.0.1"),
            &[("dependencies", r#""@x/core": "~9.0.0""#)],
            &[("dependencies", r#""@x/core": "^10.0.0""#)],
        ),
    ]
}

fn forms() -> Vec<Project> {
    vec![
        project("packages/core", "@x/core", ("1.0.0", "2.0.0"), &[], &[]),
        project(
            "packages/a",
            "@x/a",
            ("1.0.0", "1.0.1"),
            &[
                ("peerDependencies", r#""@x/core": "^1.0.0""#),
                ("devDependencies", r#""@x/core": "workspace:^1.0.0""#),
            ],
            &[
                ("peerDependencies", r#""@x/core": "^2.0.0""#),
                ("devDependencies", r#""@x/core": "workspace:^2.0.0""#),
            ],
        ),
        project(
            "packages/b",
            "@x/b",
            ("1.0.0", "1.0.1"),
            &[("optionalDependencies", r#""@x/core": "^1.0.0""#)],
            &[("optionalDependencies", r#""@x/core": "^2.0.0""#)],
        ),
        project(
            "packages/c",
            "@x/c",
            ("1.0.0", "1.0.1"),
            &[("dependencies", r#""core-alias": "npm:@x/core@^1.0.0""#)],
            &[("dependencies", r#""core-alias": "npm:@x/core@^2.0.0""#)],
        ),
    ]
}

fn app_on_core() -> Vec<Project> {
    vec![
        project("packages/core", "@x/core", ("1.0.0", "2.0.0"), &[], &[]),
        project(
            "packages/app",
            "@x/app",
            ("1.0.0", "1.0.1"),
            &[("dependencies", r#""@x/core": "^1.0.0""#)],
            &[("dependencies", r#""@x/core": "^2.0.0""#)],
        ),
    ]
}

/// Each pair is what Yarn itself wrote: `yarn install` before and after the
/// manifests moved (Yarn 4.5.0, and 3.8.7 for `y3`).
#[test]
fn the_rewrite_matches_what_yarn_writes() {
    for (label, (before, after), projects) in [
        ("basic", fixture!("basic"), basic()),
        ("merge", fixture!("merge"), merge()),
        ("forms", fixture!("forms"), forms()),
        ("pnp", fixture!("pnp"), app_on_core()),
        ("y3", fixture!("y3"), app_on_core()),
    ] {
        let rewritten = retarget(before, &projects);
        assert_eq!(rewritten.left, Vec::<String>::new(), "{label}");
        assert_eq!(rewritten.text, after, "{label}");
    }
}

#[test]
fn a_lockfile_yarn_rewrote_has_no_drift_and_the_old_one_does() {
    for (label, (before, after), projects) in [
        ("basic", fixture!("basic"), basic()),
        ("merge", fixture!("merge"), merge()),
        ("forms", fixture!("forms"), forms()),
        ("y3", fixture!("y3"), app_on_core()),
    ] {
        let clean = drift(after, &projects).expect("readable");
        assert_eq!(clean.drifted, Vec::<String>::new(), "{label}");
        let stale = drift(before, &projects).expect("readable");
        assert!(!stale.drifted.is_empty(), "{label}");
    }
}

#[test]
fn a_descriptor_another_project_still_declares_is_left() {
    let (before, _) = fixture!("basic");
    let stale = before.replace(
        "\"root@workspace:.\":\n",
        "\"stale@workspace:packages/stale\":\n  version: 0.0.0-use.local\n  resolution: \"stale@workspace:packages/stale\"\n  dependencies:\n    \"@x/core\": \"npm:^1.0.0\"\n  languageName: unknown\n  linkType: soft\n\n\"root@workspace:.\":\n",
    );
    let rewritten = retarget(&stale, &basic());
    assert!(
        rewritten
            .text
            .contains("\"@x/core@npm:^1.0.0, @x/core@npm:^2.0.0, @x/core@workspace:^, @x/core@workspace:packages/core\":"),
        "{}",
        rewritten.text
    );
    assert_eq!(
        rewritten.left,
        vec![String::from(
            "`@x/core@npm:^1.0.0`, which a project still declares; `yarn install` resolves it"
        )]
    );
}

#[test]
fn a_format_nobody_measured_is_left_whole_and_unread() {
    let (before, _) = fixture!("basic");
    let other = before.replace("  version: 8\n", "  version: 9\n");
    let rewritten = retarget(&other, &basic());
    assert_eq!(rewritten.text, other);
    assert_eq!(
        rewritten.left,
        vec![String::from(
            "the whole lockfile: its `__metadata.version` is 9, a format oakum has not measured"
        )]
    );
    assert!(drift(&other, &basic()).is_err());
}

#[test]
fn a_lockfile_oakum_cannot_read_is_never_clean() {
    let (before, _) = fixture!("basic");
    let crlf = before.replace('\n', "\r\n");
    let classic = "# THIS IS AN AUTOGENERATED FILE. DO NOT EDIT THIS FILE DIRECTLY.\n# yarn lockfile v1\n\n\n";
    for (label, text, why) in [
        (
            "crlf",
            crlf.as_str(),
            "it has CRLF line endings, a layout oakum has not measured",
        ),
        (
            "classic",
            classic,
            "it is a Yarn 1 lockfile, where the workspace declares Yarn 2 or later",
        ),
    ] {
        let rewritten = retarget(text, &basic());
        assert_eq!(rewritten.text, text, "{label}");
        assert_eq!(
            rewritten.left,
            vec![format!("the whole lockfile: {why}")],
            "{label}"
        );
        assert_eq!(drift(text, &basic()), Err(String::from(why)), "{label}");
    }
}

/// Yarn writes the comment header, but `__metadata` on the first line is the
/// same lockfile.
#[test]
fn a_lockfile_without_its_header_is_still_read() {
    let (before, after) = fixture!("basic");
    let strip = |text: &str| text.split_once("\n\n").expect("header").1.to_owned();
    let rewritten = retarget(&strip(before), &basic());
    assert_eq!(rewritten.text, strip(after));
    assert_eq!(
        drift(&strip(before), &basic())
            .expect("readable")
            .drifted
            .len(),
        2
    );
}

#[test]
fn a_range_two_projects_move_together_is_moved_once() {
    let (before, _) = fixture!("basic");
    let both = before.replace(
        "    \"@x/app\": \"npm:1.0.0\"\n",
        "    \"@x/app\": \"npm:1.0.0\"\n    \"@x/core\": \"npm:^1.0.0\"\n",
    );
    let mut projects = basic();
    projects[2] = project(
        "packages/tool",
        "@x/tool",
        ("1.0.0", "1.0.1"),
        &[(
            "devDependencies",
            r#""@x/core": "^1.0.0", "@x/app": "1.0.0""#,
        )],
        &[(
            "devDependencies",
            r#""@x/core": "^2.0.0", "@x/app": "1.0.1""#,
        )],
    );
    let rewritten = retarget(&both, &projects);
    assert_eq!(rewritten.left, Vec::<String>::new());
    assert!(
        rewritten.text.contains(
            "\"@x/core@npm:^2.0.0, @x/core@workspace:^, @x/core@workspace:packages/core\":"
        ),
        "{}",
        rewritten.text
    );
}

#[test]
fn a_registry_entry_keeps_its_key() {
    let (before, _) = fixture!("basic");
    let registry = before.replace(
        "\"@x/core@npm:^1.0.0, @x/core@workspace:^, @x/core@workspace:packages/core\":\n  version: 0.0.0-use.local\n  resolution: \"@x/core@workspace:packages/core\"\n",
        "\"@x/core@npm:^1.0.0\":\n  version: 1.0.0\n  resolution: \"@x/core@npm:1.0.0\"\n  checksum: 10c0/abc\n  languageName: node\n  linkType: hard\n\n\"@x/core@workspace:^, @x/core@workspace:packages/core\":\n  version: 0.0.0-use.local\n  resolution: \"@x/core@workspace:packages/core\"\n",
    );
    let rewritten = retarget(&registry, &basic());
    assert!(
        rewritten
            .text
            .contains("\"@x/core@npm:^1.0.0\":\n  version: 1.0.0\n"),
        "{}",
        rewritten.text
    );
    assert_eq!(
        rewritten.left,
        vec![String::from(
            "`@x/core@npm:^1.0.0`, which resolves from the registry; `yarn install` resolves it anew"
        )]
    );
}

#[test]
fn a_dev_range_wins_over_an_optional_one() {
    let (_, after) = fixture!("pnp");
    let mut projects = app_on_core();
    projects[1].after = manifest(
        "@x/app",
        "1.0.1",
        &[
            ("optionalDependencies", r#""@x/core": "^9.0.0""#),
            ("devDependencies", r#""@x/core": "^2.0.0""#),
        ],
    );
    assert_eq!(
        drift(after, &projects).expect("readable").drifted,
        Vec::<String>::new()
    );
}

/// A workspace entry keyed by a range no project declares is a lockfile
/// `yarn install --immutable` refuses, even where every dependency line
/// agrees with its manifest.
#[test]
fn a_workspace_key_no_project_declares_is_drift() {
    let (_, after) = fixture!("pnp");
    let unkeyed = after.replace(
        "\"@x/core@npm:^2.0.0, @x/core@workspace:packages/core\":",
        "\"@x/core@npm:^1.0.0, @x/core@workspace:packages/core\":",
    );
    assert_eq!(
        drift(&unkeyed, &app_on_core()).expect("readable").drifted,
        vec![String::from(
            "`@x/core`'s key names `@x/core@npm:^1.0.0`, which no project or entry declares"
        )]
    );
}

/// Yarn 3 records a registry range bare and keys it with `npm:`; the
/// lockfile Yarn 3.8.7 wrote reads clean.
#[test]
fn a_yarn_3_lockfile_with_registry_dependencies_reads_clean() {
    let lock = include_str!("../fixtures/yarn-lock/y3-registry.lock");
    let projects = vec![
        project("packages/core", "@x/core", ("1.0.0", "1.0.0"), &[], &[]),
        project(
            "packages/app",
            "@x/app",
            ("1.0.0", "1.0.0"),
            &[],
            &[(
                "dependencies",
                r#""@x/core": "^1.0.0", "is-number": "^7.0.0""#,
            )],
        ),
    ];
    assert_eq!(drift(lock, &projects), Ok(super::YarnLockDrift::default()));
}

#[test]
fn a_blank_line_inside_an_entry_leaves_the_lockfile_unread() {
    let (before, _) = fixture!("basic");
    let split = before.replace(
        "  resolution: \"@x/app@workspace:packages/app\"\n",
        "  resolution: \"@x/app@workspace:packages/app\"\n\n",
    );
    let rewritten = retarget(&split, &basic());
    assert_eq!(rewritten.text, split);
    assert_eq!(
        rewritten.left,
        vec![String::from(
            "the whole lockfile: it is in a layout oakum has not measured"
        )]
    );
    assert!(drift(&split, &basic()).is_err());
}

#[test]
fn a_change_that_is_not_json_is_named() {
    let (before, _) = fixture!("basic");
    let mut projects = basic();
    projects[1].after = String::from("{");
    assert!(
        retarget(before, &projects).left.contains(&String::from(
            "the project at `packages/app`, whose `package.json` is not JSON"
        )),
        "{:?}",
        retarget(before, &projects).left
    );
}

#[test]
fn github_shorthand_is_skipped_not_given_npm() {
    let (_, after) = fixture!("pnp");
    let mut projects = app_on_core();
    projects[1].after = manifest(
        "@x/app",
        "1.0.1",
        &[(
            "dependencies",
            r#""@x/core": "^2.0.0", "left-pad": "owner/left-pad""#,
        )],
    );
    let found = drift(after, &projects).expect("readable");
    assert_eq!(found.skipped, 1);
    assert_eq!(found.drifted, Vec::<String>::new());
}

#[test]
fn a_protocol_oakum_has_not_measured_is_skipped_not_compared() {
    let (_, after) = fixture!("pnp");
    let mut projects = app_on_core();
    projects[1].after = manifest(
        "@x/app",
        "1.0.1",
        &[(
            "dependencies",
            r#""@x/core": "^2.0.0", "left-pad": "github:left-pad/left-pad""#,
        )],
    );
    let found = drift(after, &projects).expect("readable");
    assert_eq!(found.skipped, 1);
    assert!(found.drifted.is_empty(), "{:?}", found.drifted);
}

#[test]
fn entries_out_of_key_order_keep_their_order() {
    let (before, after) = fixture!("basic");
    let swap = |text: &str| {
        let (head, rest) = text.split_once("\n\n\"@x/app").expect("app entry");
        let (app, rest) = rest.split_once("\n\n\"@x/core").expect("core entry");
        let (core, rest) = rest.split_once("\n\n\"@x/tool").expect("tool entry");
        format!("{head}\n\n\"@x/core{core}\n\n\"@x/app{app}\n\n\"@x/tool{rest}")
    };
    assert_eq!(retarget(&swap(before), &basic()).text, swap(after));
}

/// Registry entries are Yarn's to key: a descriptor no project names there is
/// not drift oakum reports.
#[test]
fn a_registry_key_is_not_compared() {
    let lock = include_str!("../fixtures/yarn-lock/y3-registry.lock").replace(
        "\"is-number@npm:^7.0.0\":",
        "\"is-number@npm:^6.0.0, is-number@npm:^7.0.0\":",
    );
    let projects = vec![
        project("packages/core", "@x/core", ("1.0.0", "1.0.0"), &[], &[]),
        project(
            "packages/app",
            "@x/app",
            ("1.0.0", "1.0.0"),
            &[],
            &[(
                "dependencies",
                r#""@x/core": "^1.0.0", "is-number": "^7.0.0""#,
            )],
        ),
    ];
    assert_eq!(drift(&lock, &projects), Ok(super::YarnLockDrift::default()));
}

/// Only the entry's own resolution is exempt: a stale exact `workspace:`
/// range in its key is drift (Yarn 4.5.0 refused it with YN0028, measured).
#[test]
fn a_stale_exact_workspace_range_in_a_key_is_drift() {
    let (_, after) = fixture!("pnp");
    let stale = after.replace(
        "\"@x/core@npm:^2.0.0, @x/core@workspace:packages/core\":",
        "\"@x/core@npm:^2.0.0, @x/core@workspace:1.0.0, @x/core@workspace:packages/core\":",
    );
    assert_eq!(
        drift(&stale, &app_on_core()).expect("readable").drifted,
        vec![String::from(
            "`@x/core`'s key names `@x/core@workspace:1.0.0`, which no project or entry declares"
        )]
    );
}
