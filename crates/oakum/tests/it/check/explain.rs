use super::*;

use support::repo_files::{write_changeset, write_patch_changeset};

/// `core` is patched; `lib`'s `^0.1.0` still admits the patch, so the library
/// stays put, while `cli` is a binary and takes the cascade whatever its range.
fn library_and_binary_on_core(label: &str, config: &str, bump: Option<(&str, &str)>) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, config);
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"core\", \"lib\", \"cli\"]\n",
    )
    .expect("workspace");
    for (member, entry) in [("core", "lib.rs"), ("lib", "lib.rs"), ("cli", "main.rs")] {
        let dir = root.join(member);
        fs::create_dir_all(dir.join("src")).expect("member src");
        let on_core = if member == "core" {
            ""
        } else {
            "\n[dependencies]\ncore = { path = \"../core\", version = \"0.1.0\" }\n"
        };
        fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{member}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{on_core}"
            ),
        )
        .expect("member manifest");
        fs::write(dir.join("src").join(entry), "").expect("member source");
    }
    if let Some((name, level)) = bump {
        write_changeset(&root, name, level);
    }
    commit(&root, "init");
    root
}

fn core_patched(label: &str, config: &str) -> Fixture {
    let root = library_and_binary_on_core(label, config, None);
    write_patch_changeset(&root, "core");
    commit(&root, "bump core");
    root
}

#[test]
fn explain_states_each_cascade_and_each_skip_with_its_range() {
    let root = core_patched("explain-skip", "");

    let (plain_code, plain, _) = oakum_exit(&root, &["check"]);
    assert!(
        !plain.contains("explain:"),
        "off unless asked: a library that correctly skips is not reported: {plain}"
    );

    let (code, out, err) = oakum_exit(&root, &["check", "--explain"]);
    assert_eq!(
        code, plain_code,
        "the trace does not move the verdict: {err}"
    );
    assert!(
        out.contains("bump core (cargo): 0.1.0 → 0.1.1 (patch); intent"),
        "{out}\n{err}"
    );
    assert!(
        out.contains(
            "edge core (cargo) → lib (cargo) (normal as core): if-range-unsatisfied; \
             declared ^0.1.0 → skip (range still satisfied)"
        ),
        "the skip names its range and its reason: {out}\n{err}"
    );
    assert!(
        out.contains("edge core (cargo) → cli (cargo) (normal as core): always → cascade patch"),
        "{out}\n{err}"
    );
}

#[test]
fn a_cascade_onto_an_unversioned_dependent_reads_as_carried() {
    let root = core_patched("explain-unmanaged", "exclude = [\"cli\"]\n");
    let (_, out, err) = oakum_exit(&root, &["check", "--explain"]);
    assert!(
        out.contains(
            "→ cli (cargo) (normal as core): always → carry on (not version-managed); the plan took no path past it"
        ),
        "nothing versioned takes `cli`: {out}\n{err}"
    );
    assert!(!out.contains("bump cli"), "{out}\n{err}");
}

/// No `include`/`exclude`: a private package is unversioned by default.
#[test]
fn a_cascade_onto_a_private_dependent_reads_as_unversioned() {
    let root = core_patched("explain-private", "");
    let manifest = root.join("cli/Cargo.toml");
    let text = fs::read_to_string(&manifest).expect("cli manifest");
    fs::write(
        &manifest,
        text.replace(
            "edition = \"2021\"\n",
            "edition = \"2021\"\npublish = false\n",
        ),
    )
    .expect("private cli");
    commit(&root, "private cli");
    let (_, out, err) = oakum_exit(&root, &["check", "--explain"]);
    assert!(
        out.contains("→ cli (cargo) (normal as core): always → carry on (not version-managed)"),
        "{out}\n{err}"
    );
}

/// A library `core`, patched, under binaries that each depend on the members
/// named beside them; `a` is excluded.
fn binaries_over_core(label: &str, members: &[(&str, &[&str])]) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, "exclude = [\"a\"]\n");
    let names: Vec<String> = std::iter::once("core")
        .chain(members.iter().map(|(name, _)| *name))
        .map(|name| format!("\"{name}\""))
        .collect();
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[workspace]\nresolver = \"2\"\nmembers = [{}]\n",
            names.join(", ")
        ),
    )
    .expect("workspace");
    let core: &[&str] = &[];
    for (member, deps) in std::iter::once(("core", core)).chain(members.iter().copied()) {
        let dir = root.join(member);
        fs::create_dir_all(dir.join("src")).expect("member src");
        let deps = deps
            .iter()
            .map(|dep| format!("{dep} = {{ path = \"../{dep}\", version = \"0.1.0\" }}\n"))
            .collect::<Vec<_>>()
            .concat();
        fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{member}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{deps}"
            ),
        )
        .expect("member manifest");
        let entry = if member == "core" {
            "lib.rs"
        } else {
            "main.rs"
        };
        fs::write(dir.join("src").join(entry), "").expect("member source");
    }
    write_patch_changeset(&root, "core");
    commit(&root, "init");
    root
}

/// `a` is excluded and sorts before `z`; both reach `leaf` in two steps, and
/// the path through no unversioned package names its trigger.
#[test]
fn a_managed_dependent_another_trigger_reaches_survives_an_excluded_one() {
    let root = binaries_over_core(
        "explain-diamond",
        &[("a", &["core"]), ("z", &["core"]), ("leaf", &["a", "z"])],
    );
    let (_, out, err) = oakum_exit(&root, &["check", "--explain"]);
    assert!(
        out.contains("bump leaf (cargo): 0.1.0 → 0.1.1 (patch); cascade from z (cargo)")
            && out.contains("edge z (cargo) → leaf (cargo) (normal as z): always → cascade patch"),
        "{out}\n{err}"
    );
    assert!(
        out.contains(
            "edge core (cargo) → a (cargo) (normal as core): always → carry on (not version-managed)"
        ) && !out.contains("edge a (cargo) → leaf"),
        "the plan took the path through `z`, so the trace shows that one: {out}\n{err}"
    );

    let (code, status, err) = oakum_exit(&root, &["status"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        status.contains("| leaf (`cargo`) | 0.1.0 | 0.1.1 | patch | cascade from z (cargo) |"),
        "{status}"
    );
    let (code, _, err) = oakum_exit(&root, &["version"]);
    assert_eq!(code, Some(0), "{err}");
    let leaf = fs::read_to_string(root.join("leaf/Cargo.toml")).expect("leaf manifest");
    assert!(leaf.contains("version = \"0.1.1\""), "{leaf}");
}

/// `m` is managed and reachable only through the excluded `a`, so it releases
/// from `core`; `leaf` is three steps from `core` through `m` and through `y`,
/// and releases through `y`, whose path holds no unversioned package.
#[test]
fn a_cascade_carries_through_an_excluded_package_down_a_chain() {
    let root = binaries_over_core(
        "explain-chain",
        &[
            ("a", &["core"]),
            ("m", &["a"]),
            ("z", &["core"]),
            ("y", &["z"]),
            ("leaf", &["m", "y"]),
        ],
    );
    let (_, out, err) = oakum_exit(&root, &["check", "--explain"]);
    assert!(
        out.contains("bump leaf (cargo): 0.1.0 → 0.1.1 (patch); cascade from y (cargo)"),
        "{out}\n{err}"
    );
    assert!(
        out.contains("bump m (cargo): 0.1.0 → 0.1.1 (patch); cascade from core (cargo)"),
        "{out}\n{err}"
    );
}

/// A pnpm project with no version is known by its edges' names only, so its
/// hops say so rather than name a section and a range.
#[test]
fn a_cascade_through_a_project_with_no_version_names_each_hop() {
    let root = temp_git_repo("explain-project");
    write_pinned_config(&root, BINARY_VERSION, "");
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
        (
            "cli",
            r#"{"name":"cli","version":"1.0.0","bin":{"cli":"index.js"},"dependencies":{"glue":"workspace:*"}}"#,
        ),
        (
            "glue",
            r#"{"name":"glue","private":true,"dependencies":{"mid":"workspace:*"}}"#,
        ),
        ("mid", r#"{"name":"mid","version":"1.0.0"}"#),
    ] {
        fs::create_dir_all(root.join("packages").join(name)).expect("project");
        fs::write(
            root.join("packages").join(name).join("package.json"),
            format!("{manifest}\n"),
        )
        .expect("manifest");
    }
    write_patch_changeset(&root, "mid");
    commit(&root, "init");
    let (_, out, err) = oakum_exit(&root, &["check", "--explain"]);
    for line in [
        "bump cli (npm): 1.0.0 → 1.0.1 (patch); cascade from mid (npm)",
        "edge mid (npm) → glue (npm) (carried) → carry on (not version-managed)",
        "edge glue (npm) → cli (npm) (carried) → cascade patch",
    ] {
        assert!(
            out.lines().any(|printed| printed.trim() == line),
            "{line}\n{out}\n{err}"
        );
    }
}

#[test]
fn an_empty_plan_says_so() {
    let root = library_and_binary_on_core("explain-empty", "", None);
    let (_, out, err) = oakum_exit(&root, &["check", "--explain"]);
    assert!(
        out.contains("explain: no package is planned to bump"),
        "{out}\n{err}"
    );
}

/// An install pin is no input to the plan, so its absence refuses the run and
/// still traces it.
#[test]
fn a_refusal_the_plan_does_not_read_still_traces() {
    let root = core_patched("explain-unpinned", "");
    fs::remove_dir_all(root.join(".github")).expect("drop the pin");
    commit(&root, "unpin");
    let (code, out, err) = oakum_exit(&root, &["check", "--explain"]);
    assert_eq!(code, Some(2), "{out}\n{err}");
    assert!(
        out.contains("bump core (cargo): 0.1.0 → 0.1.1 (patch); intent"),
        "{out}\n{err}"
    );
}

/// The bump file names a package the plan cannot version, so there is no plan
/// to trace: that must not read as an empty one.
#[test]
fn a_refused_check_says_it_traced_nothing() {
    let root = library_and_binary_on_core(
        "explain-refused",
        "exclude = [\"cli\"]\n",
        Some(("cli", "patch")),
    );
    let (plain_code, _, plain_err) = oakum_exit(&root, &["check"]);
    let (code, out, err) = oakum_exit(&root, &["check", "--explain"]);
    assert_eq!(code, Some(1), "{out}\n{err}");
    assert_eq!(code, plain_code, "{err}");
    assert_eq!(
        err, plain_err,
        "the refusal is said as plain `check` says it"
    );
    assert!(
        out.contains("explain: not traced, check refused above"),
        "{out}\n{err}"
    );
    assert!(!out.contains("no package is planned"), "{out}\n{err}");
}

/// `--explain` traces the plan the changelogs look already composed, so under
/// commits-only intent it asks git nothing plain `check` does not.
#[cfg(unix)]
#[test]
fn explain_asks_git_nothing_beyond_check() {
    let root = temp_git_repo("explain-reads");
    write_pinned_config(
        &root,
        BINARY_VERSION,
        "change-files = false\nconventional-commits = true\n",
    );
    cargo_package(&root, "demo", "0.1.0");
    commit(&root, "init");
    git(&root, &["tag", "v0.1.0"]);
    fs::write(root.join("src/lib.rs"), "// changed\n").expect("edit");
    commit(&root, "fix: touch demo");
    let shim = git_shim(&root, "*", "echo \"$*\" >> \"$(dirname \"$0\")/calls.log\"");
    let log = shim.join("calls.log");
    let log_calls = |args: &[&str]| {
        let _ = fs::remove_file(&log);
        let out = oakum(&root)
            .args(args)
            .env("PATH", path_prefixed_by(&shim))
            .output()
            .expect("oakum");
        let calls = fs::read_to_string(&log).unwrap_or_default();
        (
            calls.lines().count(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (plain, _, plain_err) = log_calls(&["check"]);
    let (explained, explain_out, explain_err) = log_calls(&["check", "--explain"]);
    assert!(plain > 0, "the shim saw no git call: {plain_err}");
    assert!(
        explain_out.contains("bump demo (cargo): 0.1.0 → 0.1.1"),
        "{explain_out}\n{explain_err}"
    );
    assert_eq!(explained, plain, "{explain_err}");
}

#[test]
fn explain_is_text_only() {
    let root = core_patched("explain-json", "");
    let (code, out, err) = oakum_exit(&root, &["check", "--explain", "--json"]);
    assert_eq!(code, Some(2), "{out}\n{err}");
    assert!(err.contains("cannot be used with"), "{err}");
}
