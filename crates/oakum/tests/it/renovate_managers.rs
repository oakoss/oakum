//! Renovate bumps a pin its regex manager reads only while the manager's
//! patterns still find it: a moved file, a requoted key or a second copy of
//! the pin stops or splits the bumps without a word. Each manager's own
//! patterns run here, as Renovate runs them, over every tracked file they
//! select that `config:recommended` does not ignore. They must find one pin,
//! in the file its row names, equal to that file's own declaration of it
//! where the row parses one, with a commit when the row pins one and a
//! release-tag filter when the row needs one.

use crate::support;

use std::path::Path;

#[test]
fn renovate_regex_managers_each_find_their_one_pin() {
    let rows = renovate_rows();
    let root = support::workspace_root();
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root.join(".github/renovate.json")).expect("renovate.json"),
    )
    .expect("renovate.json is JSON");
    let managers = config["customManagers"].as_array().expect("customManagers");
    let mut deps = managers
        .iter()
        .map(|manager| {
            manager["depNameTemplate"]
                .as_str()
                .expect("a depNameTemplate")
        })
        .collect::<Vec<_>>();
    deps.sort_unstable();
    let mut listed = rows.iter().map(|row| row.dep).collect::<Vec<_>>();
    listed.sort_unstable();
    assert_eq!(
        deps, listed,
        "each regex manager needs one row here, and each dep one manager"
    );
    let tracked = tracked_files(&root);
    for manager in managers {
        let dep = manager["depNameTemplate"]
            .as_str()
            .expect("a depNameTemplate");
        let row = rows
            .iter()
            .find(|row| row.dep == dep)
            .expect("a row for every manager");
        let home = row.home;
        let found = renovate_reads(&root, &tracked, dep, manager);
        let [(path, value, digest)] = found.as_slice() else {
            panic!(
                "{dep}: Renovate reads {} pins, not 1: {found:?}",
                found.len()
            );
        };
        assert_eq!(path, home, "{dep}: Renovate reads its pin from {path}");
        let bare = value
            .strip_prefix(row.prefix)
            .unwrap_or_else(|| panic!("{dep}: `{value}` lacks the `{}` prefix", row.prefix));
        semver::Version::parse(bare)
            .unwrap_or_else(|err| panic!("{dep}: `{value}` is not a release version: {err}"));
        assert_eq!(
            digest.is_some(),
            row.digest,
            "{dep}: the manager captures a commit only where its row pins one"
        );
        if let Some(digest) = digest {
            assert!(
                digest.len() == 40
                    && digest
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "{dep}: `{digest}` is not a full commit SHA"
            );
        }
        if let Some(declared) = row.declared {
            let source = std::fs::read_to_string(root.join(home)).expect(home);
            assert_eq!(
                declared(&source),
                std::slice::from_ref(value),
                "{dep}: the pin Renovate reads is not the one {home} declares"
            );
        }
        assert_eq!(
            manager.get("extractVersionTemplate").is_some(),
            row.template,
            "{dep}: the manager filters release tags only where its row needs one"
        );
        if let Some(template) = manager.get("extractVersionTemplate") {
            assert_release_tags(dep, template.as_str(), bare);
        }
    }
}

/// A Renovate regex manager the test expects, by the dep it bumps.
struct RenovateRow {
    dep: &'static str,
    /// The one tracked file its pin lives in.
    home: &'static str,
    /// The pin as the file itself declares it, where a parser can read one.
    declared: Option<fn(&str) -> Vec<String>>,
    /// What the pin carries before its semver version.
    prefix: &'static str,
    /// Whether the pin carries a commit beside its tag.
    digest: bool,
    /// Whether the manager must filter upstream tags down to releases.
    template: bool,
}

fn renovate_rows() -> [RenovateRow; 4] {
    [
        RenovateRow {
            dep: "rust",
            home: "Cargo.toml",
            declared: Some(workspace_rust_version),
            prefix: "",
            digest: false,
            template: false,
        },
        RenovateRow {
            dep: "taiki-e/install-action",
            home: "crates/oakum/src/cli/workflow.rs",
            declared: Some(install_action_tag),
            prefix: "v",
            digest: true,
            template: false,
        },
        RenovateRow {
            dep: "cargo-auditable",
            home: ".github/workflows/release.yml",
            declared: None,
            prefix: "",
            digest: false,
            template: false,
        },
        // Upstream tags its crates `arbitre-<crate>-v<version>` beside the
        // binary's `v<version>` releases.
        RenovateRow {
            dep: "jdx/arbitre",
            home: ".mise.toml",
            declared: Some(mise_arbitre_pin),
            prefix: "",
            digest: false,
            template: true,
        },
    ]
}

/// The manager's `extractVersionTemplate` reads the pin's own tag, bare or
/// `v`-prefixed, and rejects a crate tag and a prerelease.
fn assert_release_tags(dep: &str, template: Option<&str>, bare: &str) {
    let tags = renovate_regex(dep, template);
    for tag in [format!("v{bare}"), bare.to_owned()] {
        assert_eq!(
            tags.captures(&tag)
                .and_then(|capture| capture.name("version"))
                .map(|version| version.as_str()),
            Some(bare),
            "{dep}: extractVersionTemplate does not read `{tag}`"
        );
    }
    let name = dep.rsplit('/').next().unwrap_or(dep);
    for tag in [format!("{name}-core-v0.0.1"), format!("v{bare}-rc.1")] {
        assert!(
            !tags.is_match(&tag),
            "{dep}: extractVersionTemplate reads `{tag}` as a release"
        );
    }
}

fn workspace_rust_version(source: &str) -> Vec<String> {
    let manifest: toml::Table = toml::from_str(source).expect("Cargo.toml is TOML");
    manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("package"))
        .and_then(|package| package.get("rust-version"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .into_iter()
        .collect()
}

fn install_action_tag(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("const INSTALL_ACTION_PIN: &str = \"")
        })
        .filter_map(|pin| pin.strip_suffix("\";")?.split_once(" # "))
        .map(|(_, tag)| tag.to_owned())
        .collect()
}

fn mise_arbitre_pin(source: &str) -> Vec<String> {
    let mise: toml::Table = toml::from_str(source).expect(".mise.toml is TOML");
    mise.get("tools")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter(|(key, _)| key.ends_with("/jdx/arbitre"))
        .map(|(_, value)| value.as_str().unwrap_or_default().to_owned())
        .collect()
}

fn tracked_files(root: &Path) -> Vec<String> {
    let output = std::process::Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .expect("git ls-files");
    assert!(
        output.status.success(),
        "git ls-files: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("UTF-8 paths")
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect()
}

fn renovate_regex(dep: &str, pattern: Option<&str>) -> regex::Regex {
    let pattern = pattern.unwrap_or_else(|| panic!("{dep}: a pattern that is not a string"));
    regex::Regex::new(pattern).unwrap_or_else(|err| panic!("{dep}: `{pattern}`: {err}"))
}

/// Every `(path, currentValue, currentDigest)` the manager reads, running its
/// match strings over each tracked file its file patterns select.
fn renovate_reads(
    root: &Path,
    tracked: &[String],
    dep: &str,
    manager: &serde_json::Value,
) -> Vec<(String, String, Option<String>)> {
    // Renovate writes file patterns as `/…/` regex literals.
    let files = manager["managerFilePatterns"]
        .as_array()
        .expect("managerFilePatterns")
        .iter()
        .map(|pattern| {
            renovate_regex(
                dep,
                pattern
                    .as_str()
                    .and_then(|literal| literal.strip_prefix('/')?.strip_suffix('/')),
            )
        })
        .collect::<Vec<_>>();
    let matches = manager["matchStrings"]
        .as_array()
        .expect("matchStrings")
        .iter()
        .map(|pattern| renovate_regex(dep, pattern.as_str()))
        .collect::<Vec<_>>();
    // `config:recommended`'s `:ignoreModulesAndTests` keeps Renovate out of
    // these directories.
    let ignored = |path: &str| {
        path.split('/').rev().skip(1).any(|dir| {
            matches!(
                dir,
                "node_modules"
                    | "bower_components"
                    | "vendor"
                    | "examples"
                    | "__tests__"
                    | "test"
                    | "tests"
                    | "__fixtures__"
            )
        })
    };
    let mut found = Vec::new();
    for path in tracked
        .iter()
        .filter(|path| !ignored(path) && files.iter().any(|file| file.is_match(path)))
    {
        let source =
            std::fs::read_to_string(root.join(path)).unwrap_or_else(|err| panic!("{path}: {err}"));
        // Renovate runs every match string over every file.
        for capture in matches
            .iter()
            .flat_map(|pattern| pattern.captures_iter(&source))
        {
            let value = capture
                .name("currentValue")
                .unwrap_or_else(|| panic!("{dep}: a match string without (?<currentValue>…)"));
            let digest = capture
                .name("currentDigest")
                .map(|digest| digest.as_str().to_owned());
            found.push((path.clone(), value.as_str().to_owned(), digest));
        }
    }
    found
}
