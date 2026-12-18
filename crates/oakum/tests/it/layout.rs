// The workspace layout ADR-0002 records, asserted rather than assumed. Splitting
// one manifest into a virtual root plus members put the lint levels in a
// different file from the members that opt into them, and both halves fail
// silently: a root that stops declaring `unsafe_code = "forbid"` and a member
// that stops forwarding to it both compile green. The two line-anchored greps
// that read the root manifest fail the same way, handing their callers a value
// the build does not use.

use crate::support;

use std::path::{Path, PathBuf};

fn root_manifest() -> (PathBuf, toml::Value) {
    let path = support::workspace_root().join("Cargo.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    // `expect` would render the error with `Debug`, which embeds the whole file.
    let manifest =
        toml::from_str(&text).unwrap_or_else(|e| panic!("{} should parse: {e}", path.display()));
    (path, manifest)
}

/// A `[package]` here would make the root a member of its own workspace, which
/// changes what `cargo` selects by default and so what every task in
/// `.mise.toml` builds.
#[test]
fn the_root_manifest_is_virtual() {
    let (path, manifest) = root_manifest();

    assert!(
        manifest.get("package").is_none(),
        "{} declares a [package], so the root is no longer a virtual manifest",
        path.display()
    );
}

/// Cargo accepts a bare string or a table carrying `priority`; the root manifest
/// already uses both spellings, so reading only the string form would report a
/// strengthening as a disarm.
fn lint_level(value: &toml::Value) -> Option<&str> {
    value.as_str().or_else(|| value.get("level")?.as_str())
}

/// Half of the wiring. `deny` reads as the obvious value to weaken and `allow`
/// is the spelling that disarms rather than relaxes: deleting the line leaves
/// `clippy::all`'s warn-by-default plus `-D warnings` as a backstop, while
/// `allow` silences the lint outright.
#[test]
fn the_root_declares_the_lint_levels_members_forward_to() {
    let (path, manifest) = root_manifest();

    for (group, lint, level) in [
        ("rust", "unsafe_code", "forbid"),
        ("clippy", "disallowed_methods", "deny"),
    ] {
        // Indexed with `get` rather than `[]`, whose panic on a missing
        // intermediate key reads `index not found` and names neither the file nor
        // the lint — and a deleted `[workspace.lints.clippy]` is a manifest cargo
        // accepts.
        let declared = manifest
            .get("workspace")
            .and_then(|w| w.get("lints"))
            .and_then(|lints| lints.get(group))
            .and_then(|group| group.get(lint))
            .and_then(lint_level);

        assert_eq!(
            declared,
            Some(level),
            "{} no longer sets {group}.{lint} to {level}, so every member forwards \
             to a level that does not enforce it",
            path.display()
        );
    }
}

/// Priority decides the order cargo emits the flags in, and the last one wins.
/// `all = { level = "allow", priority = 1 }` leaves `disallowed_methods = "deny"`
/// sitting untouched in the manifest while a trailing `-A clippy::all` overrides
/// it, so asserting the entry's own level is not enough.
#[test]
fn no_clippy_lint_group_outranks_the_deny_it_would_override() {
    let (path, manifest) = root_manifest();

    let groups = manifest["workspace"]["lints"]["clippy"]
        .as_table()
        .unwrap_or_else(|| {
            panic!(
                "{}'s [workspace.lints.clippy] is not a table",
                path.display()
            )
        });

    for (name, entry) in groups {
        if name == "disallowed_methods" {
            continue;
        }
        // A bare string carries priority 0, which ties with the deny and leaves
        // the order unspecified.
        let priority = entry.get("priority").and_then(toml::Value::as_integer);
        assert!(
            priority.is_some_and(|p| p < 0),
            "{}'s [workspace.lints.clippy] entry `{name}` does not carry a negative \
             priority, so cargo may emit it after disallowed_methods and override it",
            path.display()
        );
    }
}

/// The other half. Deleting a member's opt-in leaves the build green:
/// `unsafe_code = "forbid"` stops applying outright, and `disallowed_methods`
/// drops from `deny` to warn, surviving only because `mise run check` passes
/// `-D warnings`.
///
/// Iterated over the manifest's own member list rather than a list restated
/// here, so a member added later is covered the day it lands.
#[test]
fn every_member_forwards_to_the_workspace_lint_levels() {
    let (_, members) = support::workspace();
    assert!(!members.is_empty(), "the workspace has no members to check");

    for member in members {
        let path = member.join("Cargo.toml");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
        let manifest: toml::Value = toml::from_str(&text)
            .unwrap_or_else(|e| panic!("{} should parse: {e}", path.display()));

        assert_eq!(
            manifest
                .get("lints")
                .and_then(|lints| lints.get("workspace"))
                .and_then(toml::Value::as_bool),
            Some(true),
            "{} does not forward to [workspace.lints], so unsafe_code = forbid \
             and disallowed_methods = deny do not apply to it",
            path.display()
        );
    }
}

/// `lefthook.yml` reads the edition because rustfmt does not read a manifest.
/// The pattern is line-anchored against this file, so moving the key into a
/// member — where `edition.workspace = true` is the natural spelling — hands it
/// an empty capture, and rustfmt then formats staged files under the wrong
/// edition.
///
/// The grepped value is compared against the one cargo resolves rather than
/// merely required to be non-empty. `grep -m1` takes the first matching line in
/// the whole file, so an unrelated table above `[workspace.package]` carrying
/// the same key silently wins, and the hook guards only against empty.
#[test]
fn the_grep_that_reads_the_root_manifest_finds_the_value_cargo_resolves() {
    let (path, manifest) = root_manifest();
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));

    // The hook's own pattern, not a tightened version of it: a stricter prefix
    // here would skip a first match the hook would take.
    let prefix = "edition = \"";
    let grepped = text
        .lines()
        .find(|line| line.starts_with(prefix))
        .and_then(|line| line.split('"').nth(1))
        .unwrap_or_else(|| {
            panic!(
                "the first line in {} starting `{prefix}` yields no quoted value, so \
                 lefthook's rustfmt hook acts on an empty string",
                path.display()
            )
        });

    assert_eq!(
        Some(grepped),
        manifest["workspace"]["package"]["edition"].as_str(),
        "the first `{prefix}` line in {} is not the edition cargo resolves, so \
         lefthook's rustfmt hook formats staged files under another one",
        path.display()
    );
}

/// Two `use_stdin` pre-push commands cannot both see git's ref list (lefthook
/// 2.1.12). The signed-commits command is the one that reads it.
#[test]
fn signed_commits_is_the_only_pre_push_stdin_consumer() {
    let path = support::workspace_root().join("lefthook.yml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    let stdin_lines = text
        .lines()
        .filter(|line| line.trim() == "use_stdin: true")
        .count();
    assert_eq!(
        stdin_lines,
        1,
        "{} must have exactly one use_stdin: true (signed-commits); a second \
         consumer would see an empty ref list",
        path.display()
    );
    let Some((_, pre_push)) = text.split_once("pre-push:") else {
        panic!(
            "{} has no pre-push: key, so signed-commits is not a pre-push command",
            path.display()
        )
    };
    let command = indented_block(pre_push, "    signed-commits:");
    assert!(
        command.contains("use_stdin: true"),
        "{} pre-push signed-commits must set use_stdin: true (moving it onto \
         another pre-push command still satisfies a file-wide count): {command}",
        path.display()
    );
    assert!(
        command.contains("run: scripts/require-signed-commits.sh {1}"),
        "{} signed-commits must pass the destination remote so new branches \
         exclude only that remote's refs: {command}",
        path.display()
    );
}

fn indented_block(text: &str, header: &str) -> String {
    let mut out = String::new();
    let mut in_block = false;
    for line in text.lines() {
        if line == header {
            in_block = true;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if in_block {
            if line.starts_with("      ") || line.is_empty() {
                out.push_str(line);
                out.push('\n');
            } else {
                break;
            }
        }
    }
    assert!(
        !out.is_empty(),
        "lefthook.yml has no `{header}` block under the scanned section"
    );
    out
}

/// ADR-0025's whole content: `rust-version` and `.mise.toml`'s pin are one
/// number. Nothing else enforces it, and the drift Renovate can produce is the
/// silent direction — a pin bump edits `.mise.toml` alone (`rust-version` is not
/// a dependency its cargo manager sees), leaving a floor *below* the toolchain,
/// which every check passes.
#[test]
fn the_declared_floor_equals_the_pinned_toolchain() {
    let (manifest_path, manifest) = root_manifest();
    let root = support::workspace_root();
    let mise_path = root.join(".mise.toml");
    let text = std::fs::read_to_string(&mise_path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", mise_path.display()));
    let mise: toml::Value = toml::from_str(&text)
        .unwrap_or_else(|e| panic!("{} should parse: {e}", mise_path.display()));

    // `rust = "1.97.1"` and `rust = { version = "1.97.1", ... }` are both valid,
    // and Renovate may rewrite one into the other.
    let tool = mise
        .get("tools")
        .and_then(|tools| tools.get("rust"))
        .unwrap_or_else(|| panic!("{} declares no [tools] rust", mise_path.display()));
    let pinned = tool
        .as_str()
        .or_else(|| tool.get("version")?.as_str())
        .unwrap_or_else(|| panic!("{}'s rust pin carries no version", mise_path.display()));

    assert_eq!(
        manifest["workspace"]["package"]["rust-version"].as_str(),
        Some(pinned),
        "{} declares a floor that is not {}'s pin of {pinned}. A floor below the \
         pin passes every check while oakum tests a compiler it does not claim \
         to support — the split ADR-0025 removed",
        manifest_path.display(),
        mise_path.display()
    );

    // The third copy: `rust-toolchain.toml` is what CI release runners honor.
    // A Renovate bump that edits the other two alone leaves releases building
    // a different compiler than every local check, silently.
    let toolchain_path = root.join("rust-toolchain.toml");
    let text = std::fs::read_to_string(&toolchain_path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", toolchain_path.display()));
    let toolchain: toml::Value = toml::from_str(&text)
        .unwrap_or_else(|e| panic!("{} should parse: {e}", toolchain_path.display()));
    let channel = toolchain
        .get("toolchain")
        .and_then(|t| t.get("channel"))
        .and_then(|c| c.as_str())
        .unwrap_or_else(|| {
            panic!(
                "{} declares no [toolchain] channel",
                toolchain_path.display()
            )
        });
    assert_eq!(
        channel,
        pinned,
        "{} pins {channel}, not {}'s {pinned}; CI release builds would use a \
         different compiler than every local check",
        toolchain_path.display(),
        mise_path.display()
    );
}

/// `ci-summary` gates on the jobs in its `needs`, so a job missing from that list
/// runs and is ignored. The loud direction is covered — naming a deleted job in
/// `needs` is a GitHub config error arbitre catches — but adding a job and
/// forgetting to gate it fails nowhere.
#[test]
fn the_ci_summary_gates_on_every_other_job() {
    let root = support::workspace_root();
    let path = root.join(".github/workflows/ci.yml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));

    // Parsed by indentation rather than with a YAML crate: a job is the only
    // two-space key under `jobs:`, and adding a dependency to read one file is a
    // worse trade than this shape.
    // Split rather than stripped: a trailing comment on the key would make
    // `strip_suffix(':')` drop that job from the list entirely, and a job this
    // test never sees is a job it reports as gated.
    let jobs: Vec<&str> = text
        .lines()
        .skip_while(|line| *line != "jobs:")
        .filter_map(|line| {
            let (name, rest) = line.strip_prefix("  ")?.split_once(':')?;
            let bare = !name.is_empty()
                && !name.starts_with('#')
                && !name.contains(char::is_whitespace)
                && (rest.trim().is_empty() || rest.trim_start().starts_with('#'));
            bare.then_some(name)
        })
        .collect();
    assert!(
        jobs.len() > 2,
        "found {} jobs in {}, so this parse is reading the wrong thing",
        jobs.len(),
        path.display()
    );

    // Anchored to the summary's own block: the first `needs:` in the file belongs
    // to whichever job declares one, and reading another job's list would report
    // gated jobs as ungated.
    let needs = text
        .lines()
        .skip_while(|line| *line != "  ci-summary:")
        .find_map(|line| line.trim().strip_prefix("needs: ["))
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or_else(|| {
            panic!(
                "{} gives ci-summary no single-line needs list",
                path.display()
            )
        });
    let gated: Vec<&str> = needs.split(',').map(str::trim).collect();

    for job in &jobs {
        if *job == "ci-summary" {
            continue;
        }
        assert!(
            gated.contains(job),
            "{} runs `{job}` but CI Summary does not gate on it, so it can fail \
             while the required check stays green",
            path.display()
        );
    }
}

/// The Windows runners are the only jobs that compile `cfg(windows)`, so
/// between them they must run the same three gates as Ubuntu.
#[test]
fn ci_runs_check_audit_and_test_on_windows() {
    let root = support::workspace_root();
    let path = root.join(".github/workflows/ci.yml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    for (job, next, tasks) in [
        (
            "windows-check",
            Some("windows"),
            &["mise run check", "mise run audit"][..],
        ),
        ("windows", Some("ci-summary"), &["mise run test"][..]),
    ] {
        let section = workflow_job_section(&text, job, next);
        windows_job_runs(section, job, tasks, &path);
    }

    let mise_path = root.join(".mise.toml");
    let mise_text = std::fs::read_to_string(&mise_path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", mise_path.display()));
    assert!(
        mise_text.contains("shell = \"bash -c\""),
        "{} must run toml tasks under bash; mise defaults to cmd /c on Windows",
        mise_path.display()
    );
}

fn windows_job_runs(section: &str, job: &str, tasks: &[&str], path: &Path) {
    assert!(
        section.contains("runs-on: windows-latest"),
        "{} {job} must use windows-latest",
        path.display()
    );
    assert!(
        section.contains("shell: bash"),
        "{} windows steps must invoke mise under bash",
        path.display()
    );
    assert!(
        !section.contains("git config --global") && !section.contains("git config --system"),
        "{} windows must not persist git config; use GIT_CONFIG_* env instead",
        path.display()
    );
    assert!(
        section.contains("GIT_CONFIG_COUNT: 1"),
        "{} windows must set GIT_CONFIG_COUNT so GIT_CONFIG_KEY_0 is honored",
        path.display()
    );
    assert!(
        section.contains("GIT_CONFIG_KEY_0: core.longpaths"),
        "{} windows must enable longpaths via GIT_CONFIG_* rather than writing a config file",
        path.display()
    );
    assert!(
        section.contains("GIT_CONFIG_VALUE_0: 'true'"),
        "{} windows must set GIT_CONFIG_VALUE_0 to true",
        path.display()
    );
    for task in tasks {
        assert!(
            section.contains(task),
            "{} {job} must run `{task}`",
            path.display()
        );
    }
    assert!(
        section.contains("MISE_WINDOWS_DEFAULT_INLINE_SHELL_ARGS: bash -c"),
        "{} {job} must set MISE_WINDOWS_DEFAULT_INLINE_SHELL_ARGS so a runner without [task_config] still uses bash",
        path.display()
    );
}

/// `edition` is read from the root by lefthook, and `rust-version` is the number
/// ADR-0025 keeps equal to `.mise.toml`'s pin. A member that sets either itself
/// leaves both claims true of the root while that package builds with something
/// else.
#[test]
fn every_member_inherits_the_shared_toolchain_keys() {
    let (_, members) = support::workspace();

    for member in members {
        let path = member.join("Cargo.toml");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
        let manifest: toml::Value = toml::from_str(&text)
            .unwrap_or_else(|e| panic!("{} should parse: {e}", path.display()));

        for key in ["edition", "rust-version"] {
            assert_eq!(
                manifest
                    .get("package")
                    .and_then(|package| package.get(key))
                    .and_then(|value| value.get("workspace"))
                    .and_then(toml::Value::as_bool),
                Some(true),
                "{} does not inherit {key} from the workspace, so the root declares \
                 one value while this package builds with another",
                path.display()
            );
        }
    }
}

/// `_schema.json` is generated, and no ordinary command regenerates it:
/// `write_schema` is reached from `init`, `migrate` and `upgrade` only, so a
/// description edited in `config/mod.rs` ships a file that contradicts the
/// binary and misleads every editor reading the `#:schema` directive. Measured
/// before this test existed: a corrupted `_schema.json` passed all five gates.
/// `check`, `oakum check --strict`, `audit` and `scan-secrets` still pass one;
/// this is what makes `test` refuse. Compared with `assert!` rather than
/// `assert_eq!` so a failure names the fix instead of printing two schemas.
#[test]
fn the_checked_in_schema_is_what_the_generator_emits() {
    let path = support::workspace_root().join(".changeset/_schema.json");
    let on_disk = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    assert!(
        on_disk == oakum::config::schema_json(),
        "{} is stale; regenerate it with `oakum upgrade`",
        path.display()
    );
}

/// dprint's toml plugin forces a space after `#` (`#:schema` → `# :schema`),
/// which breaks the taplo pragma `oakum init` writes. Under `.changeset/**`,
/// turn that off so `mise run check` / lefthook can still format the directory.
#[test]
fn dprint_keeps_changeset_schema_pragma_without_leading_space() {
    let path = support::workspace_root().join("dprint.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    let config: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} should parse: {e}", path.display()));

    let excludes = config
        .get("excludes")
        .and_then(|v| v.as_array())
        .unwrap_or_else(|| panic!("{} has no excludes array", path.display()));
    assert!(
        !excludes
            .iter()
            .filter_map(|v| v.as_str())
            .any(|entry| entry == ".changeset/**"),
        "{} must not exclude \".changeset/**\"; formatting stays on with a \
         comment.forceLeadingSpace override",
        path.display()
    );

    let overrides = config
        .pointer("/toml/overrides")
        .unwrap_or_else(|| panic!("{} missing toml.overrides", path.display()));
    let files = overrides
        .get("files")
        .and_then(|v| v.as_array())
        .unwrap_or_else(|| panic!("{} toml.overrides has no files array", path.display()));
    assert!(
        files
            .iter()
            .filter_map(|v| v.as_str())
            .any(|entry| entry == ".changeset/**"),
        "{} toml.overrides.files must include \".changeset/**\"",
        path.display()
    );
    assert_eq!(
        overrides
            .get("comment.forceLeadingSpace")
            .and_then(serde_json::Value::as_bool),
        Some(false),
        "{} must set comment.forceLeadingSpace = false under .changeset/** so \
         #:schema is not rewritten to # :schema",
        path.display()
    );

    // Config alone is not enough: a rewritten pragma stays green if the override
    // is restored later. Assert the `#:schema` spelling the override protects.
    let config_toml = support::workspace_root().join(".changeset/_config.toml");
    let config_text = std::fs::read_to_string(&config_toml)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", config_toml.display()));
    assert!(
        config_text.starts_with("#:schema"),
        "{} must begin with #:schema (no space after #); dprint's default \
         comment.forceLeadingSpace rewrites that to # :schema",
        config_toml.display()
    );
}

/// Self-host: `[tasks.oakum]` runs the workspace binary, not a `[tools]` pin (ADR-0007).
#[test]
fn mise_oakum_task_runs_the_workspace_binary() {
    let path = support::workspace_root().join(".mise.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    let mise: toml::Value =
        toml::from_str(&text).unwrap_or_else(|e| panic!("{} should parse: {e}", path.display()));

    let tools = mise.get("tools").and_then(toml::Value::as_table);
    if let Some(tools) = tools {
        assert!(
            !tools.contains_key("oakum") && !tools.contains_key("cargo:oakum"),
            "{} must not pin oakum under [tools]; self-host uses [tasks.oakum]",
            path.display()
        );
    }

    let runs = support::task_commands(&mise, "oakum");
    assert!(
        runs.iter().any(|command| {
            command.contains("cargo run")
                && selects_cargo_package(command, "oakum")
                && command.trim_end().ends_with("--")
        }),
        "[tasks.oakum] must run `cargo run … -p oakum --` so args pass through; got {runs:?}"
    );
}

/// `-p oakum` as a cargo package selector, not a prefix of `-p oakum-core`.
fn selects_cargo_package(command: &str, package: &str) -> bool {
    let needle = format!("-p {package}");
    let Some(idx) = command.find(&needle) else {
        return false;
    };
    !matches!(
        command[idx + needle.len()..].chars().next(),
        Some(c) if c.is_ascii_alphanumeric() || c == '_' || c == '-'
    )
}

/// `.github/workflows/oakum.yml`: main-push version-pr and release only; PR check is in ci.yml.
#[test]
fn oakum_workflow_dogfoods_the_workspace_binary() {
    let root = support::workspace_root();
    let path = root.join(".github/workflows/oakum.yml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));

    assert!(
        !text.contains("pull_request:"),
        "{} must not run on pull requests; oakum check lives in ci.yml",
        path.display()
    );
    assert!(
        !text.contains("cargo binstall") && !text.contains("cargo install oakum"),
        "{} must not install oakum from a registry; self-host uses mise run oakum",
        path.display()
    );
    assert!(
        text.contains("mise run oakum -- ci version-pr")
            && text.contains("mise run oakum -- release"),
        "{} must invoke version-pr and release via [tasks.oakum]",
        path.display()
    );
    assert!(
        !text.contains("mise run oakum -- check") && !text.contains("ci pr-status"),
        "{} must not run check or pr-status; those live in ci.yml",
        path.display()
    );
    let before_release = text.split("  release:").next().unwrap_or("");
    assert!(
        before_release.contains("$/.github/actions/app-token")
            && before_release.contains("GITHUB_TOKEN: ${{ steps.app-token.outputs.token }}")
            && before_release.contains("secrets.BOT_CLIENT_ID")
            && before_release.contains("secrets.BOT_PRIVATE_KEY")
            && !before_release.contains("secrets.GITHUB_TOKEN"),
        "{} version job must use the App token so the version PR runs CI (not github-actions[bot])",
        path.display()
    );
    assert!(
        text.contains("$/.github/actions/app-token")
            && text.contains("resolve-identity: true")
            && text.contains("steps.app-token.outputs.token"),
        "{} release job must use the App token so tag pushes start the release workflow",
        path.display()
    );
    let release_section = text.split("  release:").nth(1).unwrap_or("");
    assert!(
        release_section.contains("token: ${{ steps.app-token.outputs.token }}")
            && release_section.contains("GITHUB_TOKEN: ${{ steps.app-token.outputs.token }}")
            && release_section.contains("persist-credentials: true")
            && !release_section.contains("secrets.GITHUB_TOKEN"),
        "{} release checkout and env must wire the App token through, not GITHUB_TOKEN",
        path.display()
    );
    let harden_checkout_path = root.join(".github/actions/harden-checkout/action.yml");
    let harden_checkout = std::fs::read_to_string(&harden_checkout_path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", harden_checkout_path.display()));
    assert!(
        harden_checkout.contains("fetch-depth: 0"),
        "{} must check out full history (fetch-depth: 0) for oakum jobs",
        harden_checkout_path.display()
    );
    let composite_checkout_sha =
        full_sha_pin(&harden_checkout, "actions/checkout").unwrap_or_else(|| {
            panic!(
                "{} must pin actions/checkout to a full SHA",
                harden_checkout_path.display()
            )
        });
    assert!(
        release_section.contains(&format!("actions/checkout@{composite_checkout_sha}")),
        "{} release re-checkout must pin the same checkout SHA as harden-checkout",
        path.display()
    );
    assert_eq!(
        text.matches("$/.github/actions/harden-checkout").count(),
        2,
        "{} version and release jobs must use harden-checkout",
        path.display()
    );
    assert!(
        text.matches("fetch-depth: 0").count() >= 1,
        "{} release push checkout must fetch full history",
        path.display()
    );
}

/// `.github/actions/app-token`: one SHA pin for create-github-app-token org-wide.
#[test]
fn app_token_action_pins_create_github_app_token() {
    let path = support::workspace_root().join(".github/actions/app-token/action.yml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    assert_eq!(
        text.matches("actions/create-github-app-token@").count(),
        1,
        "{} must pin create-github-app-token exactly once",
        path.display()
    );
    assert!(
        text.contains("owner: oakoss")
            && text.contains("client-id: ${{ inputs.client-id }}")
            && text.contains("private-key: ${{ inputs.private-key }}"),
        "{} must take App credentials as inputs (composites cannot read secrets)",
        path.display()
    );
    assert!(
        !text.contains("${{ secrets."),
        "{} must not reference secrets context (pass credentials via inputs)",
        path.display()
    );
}

/// PR dogfood: workspace binary check and pr-status in ci.yml, gated by CI Summary.
#[test]
fn ci_workflow_dogfoods_oakum_check_on_pull_requests() {
    let path = support::workspace_root().join(".github/workflows/ci.yml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));

    let static_analysis = text
        .split("  static-analysis:")
        .nth(1)
        .and_then(|tail| tail.split("  tests:").next())
        .unwrap_or("");
    assert!(
        static_analysis.contains("mise run oakum -- check --strict"),
        "{} static-analysis must run oakum check",
        path.display()
    );
    assert!(
        static_analysis.contains("mise run oakum -- ci pr-status"),
        "{} static-analysis must run ci pr-status",
        path.display()
    );
    assert_eq!(
        folded_expression(&text, "- name: oakum check", "if: >-", &path),
        OAKUM_CHECK_IF,
        "{} oakum check must skip only the bot-authored version pull request",
        path.display()
    );
    assert!(
        static_analysis.contains(
            "if: github.event_name == 'pull_request' && (success() || failure())\n        continue-on-error: true\n        run: mise run oakum -- ci pr-status"
        ),
        "{} pr-status must run after check on pull requests (ADR-0015)",
        path.display()
    );
    // `continue-on-error` keeps an outage from failing the check; without this
    // it also keeps a report that never posted from being noticed.
    assert!(
        static_analysis
            .contains("if: (success() || failure()) && steps.pr-status.outcome == 'failure'"),
        "{} a pr-status that did not post must surface as a warning (okm-mr0)",
        path.display()
    );
    assert!(
        static_analysis.contains("pull-requests: write"),
        "{} static-analysis needs pull-requests: write for pr-status (ADR-0015)",
        path.display()
    );
    assert!(
        static_analysis.contains("$/.github/actions/app-token")
            && static_analysis.contains("secrets.BOT_CLIENT_ID")
            && static_analysis.contains("secrets.BOT_PRIVATE_KEY"),
        "{} static-analysis must mint an App token for pr-status (ADR-0015)",
        path.display()
    );
    let pr_status_block = static_analysis
        .split("mise run oakum -- ci pr-status")
        .nth(1)
        .unwrap_or("");
    assert!(
        pr_status_block.contains("steps.app-token.outputs.token")
            && !pr_status_block.contains("secrets.GITHUB_TOKEN"),
        "{} pr-status must use the App token, not github.token",
        path.display()
    );
}

/// The condition every job carries to run anyway unless this is the
/// bot-authored version pull request. A branch name alone does not identify
/// that pull request: `github.head_ref` carries no owner, and no ruleset
/// protects `oakum/version-packages`, so anyone with write access could
/// otherwise claim an exemption that drops secret scanning, the Windows check
/// and `CodeQL` from a pull request behind the only required check.
const VERSION_PR_RUNS_ANYWAY: &str = "github.head_ref != 'oakum/version-packages' \
     || github.event.pull_request.head.repo.full_name != github.repository \
     || github.event.pull_request.user.login != 'oakoss[bot]' \
     || github.event.sender.login != 'oakoss[bot]'";

/// The same identity test, negated, wrapped in the step's pull-request guard.
const OAKUM_CHECK_IF: &str = "github.event_name == 'pull_request' \
     && (github.head_ref != 'oakum/version-packages' \
     || github.event.pull_request.head.repo.full_name != github.repository \
     || github.event.pull_request.user.login != 'oakoss[bot]' \
     || github.event.sender.login != 'oakoss[bot]')";

/// The gate's allowlist, which must be the exact boolean negation of
/// `VERSION_PR_RUNS_ANYWAY` and must never name `audit` — a `uses:` job whose
/// skipped `needs` result is undocumented.
const SKIPPABLE_EXPR: &str = "${{ (github.head_ref == 'oakum/version-packages' \
     && github.event.pull_request.head.repo.full_name == github.repository \
     && github.event.pull_request.user.login == 'oakoss[bot]' \
     && github.event.sender.login == 'oakoss[bot]') \
     && 'secret-scan windows-check windows' || '' }}";

/// The folded block scalar introduced by `key` after `marker`, collapsed to one
/// line. Comment lines are excluded and terminate the block: the comments above
/// these conditions name the same identifiers the conditions do, so matching
/// against the surrounding text lets a doc edit satisfy an assertion the
/// expression no longer does.
fn folded_expression(text: &str, marker: &str, key: &str, path: &Path) -> String {
    fn indent_of(line: &str) -> usize {
        line.len() - line.trim_start().len()
    }

    let tail = text
        .split(marker)
        .nth(1)
        .unwrap_or_else(|| panic!("{}: `{marker}` not found", path.display()));
    let body_indent = tail
        .lines()
        .find(|line| !line.trim().is_empty())
        .map_or_else(
            || panic!("{}: `{marker}` has no body", path.display()),
            indent_of,
        );
    // Bounded at the next key indented less than this block's body, so a job or
    // step missing `key` cannot borrow the following one's.
    let block: Vec<&str> = tail
        .lines()
        .take_while(|line| line.trim().is_empty() || indent_of(line) >= body_indent)
        .collect();
    let key_line = block
        .iter()
        .position(|line| line.trim_start() == key)
        .unwrap_or_else(|| panic!("{}: `{marker}` has no `{key}`", path.display()));
    let key_indent = indent_of(block[key_line]);
    block[key_line + 1..]
        .iter()
        .take_while(|line| {
            let body = line.trim_start();
            !body.is_empty() && !body.starts_with('#') && indent_of(line) > key_indent
        })
        .map(|line| line.trim())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every site that exempts the version pull request carries the whole identity
/// test, and the gate's allowlist is its exact negation over exactly those jobs.
/// `arbitre` and `dprint` accept a condition with a clause deleted, an
/// operator inverted, or a branch literal renamed, so this is the only thing
/// standing between a reworded guard and a green `CI Summary` over jobs that
/// never ran.
#[test]
fn version_pr_exemptions_check_identity_not_just_the_branch_name() {
    for (file, jobs) in [
        (
            ".github/workflows/ci.yml",
            &["secret-scan", "windows-check", "windows"][..],
        ),
        (".github/workflows/codeql.yml", &["analyze"][..]),
    ] {
        let path = support::workspace_root().join(file);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
        for job in jobs {
            assert_eq!(
                folded_expression(&text, &format!("\n  {job}:\n"), "if: >-", &path),
                VERSION_PR_RUNS_ANYWAY,
                "{} job `{job}` must carry the whole identity test",
                path.display()
            );
        }
    }

    let path = support::workspace_root().join(".github/workflows/ci.yml");
    let text = std::fs::read_to_string(&path).expect("ci.yml");
    assert_eq!(
        folded_expression(
            &text,
            "- name: Gate on all required jobs",
            "SKIPPABLE: >-",
            &path
        ),
        SKIPPABLE_EXPR,
        "{} SKIPPABLE must be the exact negation of the job conditions, over \
         exactly the exempt jobs",
        path.display()
    );
}

/// Dogfood lock: change files and conventional commits both on, no
/// tool-version, zero-major.
#[test]
fn dogfood_changeset_config_matches_its_lock() {
    let root = support::workspace_root();
    let path = root.join(".changeset/_config.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    let config: toml::Value =
        toml::from_str(&text).unwrap_or_else(|e| panic!("{} should parse: {e}", path.display()));

    assert_eq!(
        config
            .get("conventional-commits")
            .and_then(toml::Value::as_bool),
        Some(true),
        "{} must keep conventional-commits = true",
        path.display()
    );
    assert_eq!(
        config.get("change-files").and_then(toml::Value::as_bool),
        Some(true),
        "{} must keep change-files = true",
        path.display()
    );
    assert_eq!(
        config.get("versioning").and_then(toml::Value::as_str),
        Some("zero-major"),
        "{} must keep versioning = \"zero-major\"",
        path.display()
    );
    assert!(
        config.get("tag-format").is_none(),
        "{} must omit tag-format (dogfood leaves the default)",
        path.display()
    );
    assert!(
        config.get("private-packages").is_none(),
        "{} must omit private-packages (dogfood leaves the default)",
        path.display()
    );
    assert!(
        config.get("tool-version").is_none(),
        "{} must omit tool-version (the crates/oakum member is the pin, ADR-0038)",
        path.display()
    );
}

/// Drop blank lines and `#` comment lines so layout needles cannot hide in comments.
fn executable_shell_lines(script: &str) -> String {
    script
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            !trimmed.is_empty() && !trimmed.starts_with('#')
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn first_executable_line_containing<'a>(script: &'a str, needle: &str) -> Option<&'a str> {
    script.lines().find(|line| {
        let trimmed = line.trim_start();
        !trimmed.starts_with('#') && line.contains(needle)
    })
}

/// release.yml uploads into the GitHub Release oakum already created.
#[test]
fn release_workflow_uploads_into_existing_github_release() {
    let path = support::workspace_root().join(".github/workflows/release.yml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));

    let host = text
        .split("\n  host:")
        .nth(1)
        .and_then(|tail| tail.split("\n  publish-").next())
        .unwrap_or("");
    let upload_step = host
        .split("- name: Upload artifacts to release")
        .nth(1)
        .unwrap_or("");
    let code = executable_shell_lines(upload_step);

    assert!(
        upload_step.contains("\n          TAG:"),
        "{} upload step env must set TAG",
        path.display()
    );
    let empty_tag_at = code
        .find("[[ -z \"${TAG}\" ]]")
        .unwrap_or_else(|| panic!("{} missing empty-TAG guard", path.display()));
    let view_at = code
        .find("if view_err=$(gh release view")
        .unwrap_or_else(|| panic!("{} missing gh release view probe", path.display()));
    assert!(
        empty_tag_at < view_at,
        "{} empty-TAG guard must precede the release view probe",
        path.display()
    );
    assert!(
        first_executable_line_containing(
            upload_step,
            "gh release upload \"$TAG\" artifacts/* --clobber"
        )
        .is_some(),
        "{} host job must upload with --clobber on an executable line",
        path.display()
    );

    let edit_lines: Vec<&str> = upload_step
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with('#') && line.contains("gh release edit")
        })
        .collect();
    assert!(
        !edit_lines.is_empty(),
        "{} missing executable gh release edit",
        path.display()
    );
    for edit_line in &edit_lines {
        assert!(
            !edit_line.contains("$LATEST_FLAG")
                && !edit_line.contains("${LATEST_FLAG}")
                && !edit_line.contains("--latest"),
            "{} edit line must not pass --latest / $LATEST_FLAG: {edit_line}",
            path.display()
        );
    }

    let create_line = first_executable_line_containing(upload_step, "gh release create")
        .unwrap_or_else(|| panic!("{} missing executable gh release create", path.display()));
    assert!(
        create_line.contains("$LATEST_FLAG") || create_line.contains("${LATEST_FLAG}"),
        "{} create line must pass $LATEST_FLAG: {create_line}",
        path.display()
    );

    assert!(
        first_executable_line_containing(
            upload_step,
            "elif [[ \"$view_err\" == *\"release not found\"* ]]"
        )
        .is_some(),
        "{} must gate create on an executable release-not-found elif",
        path.display()
    );
    assert!(
        first_executable_line_containing(upload_step, "::error::gh release view failed").is_some(),
        "{} must fail the probe on an executable error line",
        path.display()
    );
    assert!(
        code.contains("set -euo pipefail") && code.contains("inherit_errexit"),
        "{} host upload step must fail-fast",
        path.display()
    );

    let verify_def = upload_step
        .split("verify_assets_present()")
        .nth(1)
        .and_then(|tail| tail.split("\n          }").next())
        .unwrap_or("");
    let verify_code = executable_shell_lines(verify_def);
    assert!(
        verify_code.contains("grep -qxF")
            && verify_code.contains("basename")
            && verify_code.contains(".assets[].name"),
        "{} verify_assets_present must keep name-based asset checks",
        path.display()
    );

    let upload_arm = code
        .split("elif [[ \"$view_err\" == *\"release not found\"* ]]")
        .next()
        .and_then(|head| head.split("if view_err=").nth(1))
        .unwrap_or("");
    let create_arm = code
        .split("elif [[ \"$view_err\" == *\"release not found\"* ]]")
        .nth(1)
        .and_then(|tail| tail.split("else").next())
        .unwrap_or("");
    assert_eq!(
        upload_arm.matches("verify_assets_present \"$TAG\"").count(),
        1,
        "{} upload arm must call verify_assets_present once",
        path.display()
    );
    assert_eq!(
        create_arm.matches("verify_assets_present \"$TAG\"").count(),
        1,
        "{} create arm must call verify_assets_present once",
        path.display()
    );
}

/// Tap checkout must not replace the oakum tree — app-token lives there and
/// composite actions need it for post-step cleanup.
#[test]
fn release_workflow_checks_out_homebrew_tap_in_subdirectory() {
    let path = support::workspace_root().join(".github/workflows/release.yml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));

    let homebrew = text
        .split("\n  publish-homebrew-formula:")
        .nth(1)
        .and_then(|tail| tail.split("\n  publish-npm:").next())
        .unwrap_or("");
    let tap_checkout = homebrew
        .split("repository: 'oakoss/homebrew-tap'")
        .nth(1)
        .and_then(|tail| tail.split("# So we have access to the formula").next())
        .unwrap_or("");
    assert!(
        tap_checkout
            .lines()
            .any(|line| line.trim() == "path: homebrew-tap"),
        "{} publish-homebrew-formula must checkout the tap beside oakum, not over it",
        path.display()
    );
    assert!(
        homebrew.contains("path: homebrew-tap/Formula/") && homebrew.contains("cd homebrew-tap"),
        "{} publish-homebrew-formula must stage and commit from the tap subdirectory",
        path.display()
    );
}

/// The ref after `action@` on its first `uses:` line, when that ref is a full
/// commit SHA. Renovate moves the SHA, so tests check its shape, not its value.
fn full_sha_pin<'a>(text: &'a str, action: &str) -> Option<&'a str> {
    let needle = format!("{action}@");
    let reference = text
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            line.starts_with("uses:") || line.starts_with("- uses:")
        })
        .find_map(|line| line.split(needle.as_str()).nth(1))?
        .split_whitespace()
        .next()?;
    let is_sha = reference.len() == 40
        && reference
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    is_sha.then_some(reference)
}

/// Harden-runner and checkout SHA pins live in harden-checkout; mise setup stays
/// in $/.github/actions/setup at each call site.
#[test]
fn harden_checkout_composite_pins_shared_workflow_actions() {
    let root = support::workspace_root();
    let path = root.join(".github/actions/harden-checkout/action.yml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    assert_eq!(
        text.matches("step-security/harden-runner@").count(),
        1,
        "{} must pin harden-runner exactly once",
        path.display()
    );
    assert_eq!(
        text.matches("actions/checkout@").count(),
        1,
        "{} must pin checkout exactly once",
        path.display()
    );
    assert!(
        text.contains("egress-policy: audit"),
        "{} must keep harden-runner on audit egress policy",
        path.display()
    );
    assert!(
        text.contains("if: runner.os == 'Linux'"),
        "{} must skip harden-runner off Linux, where it logs nothing useful",
        path.display()
    );
    assert!(
        full_sha_pin(&text, "step-security/harden-runner").is_some()
            && full_sha_pin(&text, "actions/checkout").is_some(),
        "{} must pin harden-runner and checkout to full SHAs",
        path.display()
    );
    assert!(
        !text.contains("uses: $/.github/actions/setup"),
        "{} must not bundle mise setup",
        path.display()
    );
}

fn workflow_job_section<'a>(text: &'a str, job: &str, next_job: Option<&str>) -> &'a str {
    let marker = format!("\n  {job}:");
    let start = text
        .find(&marker)
        .unwrap_or_else(|| panic!("workflow must define job {job}"));
    let tail = &text[start + marker.len()..];
    match next_job {
        Some(next) => {
            let end_marker = format!("\n  {next}:");
            tail.find(&end_marker).map_or(tail, |end| &tail[..end])
        }
        None => tail,
    }
}

fn assert_step_order(section: &str, workflow: &str, job: &str, steps: &[&str]) {
    let mut last = 0usize;
    for step in steps {
        let needle = format!("uses: {step}");
        let pos = section.find(&needle).unwrap_or_else(|| {
            panic!("{workflow} {job} must call {step}");
        });
        assert!(
            pos >= last,
            "{workflow} {job} must run steps in order: {}",
            steps.join(", ")
        );
        last = pos;
    }
}

#[test]
fn hand_owned_workflows_use_harden_checkout() {
    let root = support::workspace_root();
    for name in ["ci.yml", "audit.yml", "oakum.yml", "codeql.yml"] {
        let path = root.join(".github/workflows").join(name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
        assert!(
            text.contains("$/.github/actions/harden-checkout"),
            "{} must call harden-checkout",
            path.display()
        );
        if name == "ci.yml" {
            assert_eq!(
                text.matches("step-security/harden-runner@").count(),
                1,
                "{} keeps harden-runner only on ci-summary",
                path.display()
            );
            for (job, next) in [
                ("static-analysis", Some("tests")),
                ("tests", Some("secret-scan")),
                ("secret-scan", Some("audit")),
                ("windows-check", Some("windows")),
                ("windows", Some("ci-summary")),
            ] {
                let section = workflow_job_section(&text, job, next);
                assert!(
                    section.contains("uses: $/.github/actions/harden-checkout"),
                    "{} {job} must call harden-checkout",
                    path.display()
                );
                assert!(
                    section.contains("uses: $/.github/actions/setup"),
                    "{} {job} must call setup separately from harden-checkout",
                    path.display()
                );
            }
            let static_analysis = workflow_job_section(&text, "static-analysis", Some("tests"));
            assert_step_order(
                static_analysis,
                path.to_str().unwrap(),
                "static-analysis",
                &[
                    "$/.github/actions/harden-checkout",
                    "$/.github/actions/app-token",
                    "$/.github/actions/setup",
                ],
            );
        } else if name == "oakum.yml" {
            assert!(
                !text.contains("step-security/harden-runner@"),
                "{} must not pin harden-runner outside harden-checkout",
                path.display()
            );
            for (job, next) in [("version", Some("release")), ("release", None)] {
                let section = workflow_job_section(&text, job, next);
                assert!(
                    section.contains("uses: $/.github/actions/harden-checkout"),
                    "{} {job} must call harden-checkout",
                    path.display()
                );
                assert!(
                    section.contains("uses: $/.github/actions/setup"),
                    "{} {job} must call setup separately from harden-checkout",
                    path.display()
                );
            }
        } else {
            assert!(
                !text.contains("step-security/harden-runner@"),
                "{} must not pin harden-runner outside harden-checkout",
                path.display()
            );
            if name != "codeql.yml" {
                assert!(
                    text.contains("uses: $/.github/actions/setup"),
                    "{} must call setup separately from harden-checkout",
                    path.display()
                );
            }
        }
    }
}

// One disarm this file cannot guard: `autotests = false` in the member manifest,
// or an explicit `[[test]]` list, drops every file in `tests/` from the build.
// `mise run test` then runs the unit tests alone and exits 0 — measured
// 2026-08-20, 2 targets built instead of 6. An assertion here goes with them, so
// it reports nothing. Catching it needs something outside `tests/`, and the one
// place that survives is a `#[cfg(test)]` module under `src/`, which would have
// to read a file and so opt out of `clippy.toml`'s I/O denylist.

/// `init` recognizes a repository's `.changeset/README.md` as its own by
/// byte equality with the bundled template (`okm-6vf.24`), so this
/// repository's own copy must stay byte-identical, table padding included.
#[test]
fn the_dogfooded_changeset_readme_is_the_bundled_one() {
    let root = support::workspace_root();
    let repo_copy = std::fs::read_to_string(root.join(".changeset/README.md")).expect("repo copy");
    let bundled = std::fs::read_to_string(root.join("crates/oakum/src/cli/changeset-readme.md"))
        .expect("bundled");
    assert_eq!(
        repo_copy, bundled,
        "sync one from the other before committing"
    );
}

/// The skip as `workflow.rs` writes it: the constant the CLI tests match, with the
/// branch name and login put back as format arguments. Derived rather than
/// copied — three copies is the floor here (the source, this crate, and `ci.yml`).
fn scaffolded_skip_template() -> String {
    support::SCAFFOLDED_VERSION_PR_SKIP
        .replace("run: oakum ", "run: {oakum} ")
        .replace("oakum-comment", "{COMMENT_DIR}")
        .replace("oakum/version-packages", "{VERSION_BRANCH}")
        .replace("'github-actions[bot]'", "'{VERSION_PR_AUTHOR}'")
}

/// The scaffolded guard and the one this repository runs test the same four
/// things, and neither is reachable from the other's crate — `workflow.rs` builds a
/// string the CLI tests read from stdout, and the workflows are files. They
/// drifted for a release: the scaffold kept a branch-name-only guard after
/// `ci.yml` had abandoned it, and nothing failed. This ties the template to the
/// constant the CLI tests match, and asserts the shape against
/// `VERSION_PR_RUNS_ANYWAY` without demanding the same login — a scaffolded
/// repository names `secrets.GITHUB_TOKEN`'s account, this one its App's.
#[test]
fn the_scaffolded_skip_tests_the_same_four_identities_as_this_repository() {
    let root = support::workspace_root();
    let source = std::fs::read_to_string(root.join("crates/oakum/src/cli/workflow.rs"))
        .expect("workflow.rs should be readable");
    let template = scaffolded_skip_template();
    // The anchor step follows the skip in the printed output, not in the
    // source, where the skip is its own string.
    let (skip, _anchor) = template
        .trim_end_matches('\n')
        .rsplit_once('\n')
        .expect("the skip and its anchor line");
    assert!(
        source.contains(skip),
        "workflow.rs no longer prints the pinned skip; update SCAFFOLDED_VERSION_PR_SKIP with it"
    );
    let guide = std::fs::read_to_string(root.join("docs/guide/github-actions.md"))
        .expect("the GitHub Actions guide should be readable");
    assert!(
        guide.contains(support::SCAFFOLDED_VERSION_PR_SKIP),
        "docs/guide/github-actions.md no longer shows the skip `init` prints"
    );
    let rendered = template.replace("{VERSION_BRANCH}", "oakum/version-packages");
    // Read from `ci.yml` rather than from `VERSION_PR_RUNS_ANYWAY`, so this
    // observes the workflow itself the way its sibling test does — comparing
    // two constants in this file could only fail when this file is edited.
    let path = support::workspace_root().join(".github/workflows/ci.yml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    let ours = folded_expression(&text, "\n  secret-scan:\n", "if: >-", &path);
    for context in [
        "github.head_ref",
        "github.event.pull_request.head.repo.full_name",
        "github.event.pull_request.user",
        "github.event.sender",
    ] {
        assert!(
            rendered.contains(context) && ours.contains(context),
            "both guards must test {context}"
        );
    }
    assert_eq!(
        rendered.matches("||").count(),
        ours.matches("||").count(),
        "the scaffolded guard and this repository's no longer carry the same number of terms"
    );
    // `ci version-pr`'s author note states what this guard tests. Nothing else
    // relates the two, so a fifth term would leave that prose quietly wrong.
    let ci_rs =
        std::fs::read_to_string(support::workspace_root().join("crates/oakum/src/cli/ci.rs"))
            .expect("ci.rs should be readable");
    let note = ci_rs
        .split_once("fn author_note(")
        .expect("ci.rs should define author_note")
        .1;
    for claim in ["event sender", "does not apply"] {
        assert!(
            note.contains(claim),
            "the author note no longer explains the guard's `{claim}` term"
        );
    }
    assert_eq!(
        template.matches("login != '{VERSION_PR_AUTHOR}'").count(),
        2,
        "the note explains exactly two login terms, both the trusted login; another would leave it wrong"
    );
}

/// Lines of one `cli/` source file that print through a macro that panics on
/// a refused write, as `(line number, trimmed line)`. A test module may print
/// for a reader, so it is skipped from `#[cfg(test)]` + `mod name {` to the
/// first column-0 `}`: rustfmt's shape for a top-level item, and `cargo fmt
/// --check` is gated. Not a brace walk, which `r#"{..}"#` fixtures unbalance
/// to EOF and `#[cfg(test)] mod fake;` starts at an unrelated `{`, masking
/// production lines either way. A column-0 `}` inside a raw string cuts early
/// and over-reports a test line, which names itself.
fn panicking_prints(text: &str) -> Vec<(usize, String)> {
    const MACROS: [&str; 5] = ["println!", "eprintln!", "print!", "eprint!", "dbg!"];
    // `name!(`, `name!{` and `name![` are all invocations rustfmt leaves alone.
    fn invokes(body: &str, name: &str) -> bool {
        body.match_indices(name).any(|(at, _)| {
            body[at + name.len()..]
                .trim_start()
                .starts_with(['(', '{', '['])
        })
    }
    let lines: Vec<&str> = text.lines().collect();
    let opens_test_module = |index: usize| {
        lines[index].trim() == "#[cfg(test)]"
            && lines
                .get(index + 1)
                .is_some_and(|next| next.starts_with("mod ") && next.ends_with('{'))
    };
    let mut in_test_module = false;
    let mut offenders = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if in_test_module {
            if *line == "}" {
                in_test_module = false;
            }
            continue;
        }
        if opens_test_module(index) {
            in_test_module = true;
            continue;
        }
        let body = line.trim_start();
        if body.starts_with("//") {
            continue;
        }
        // Anywhere on the line: the macro usually follows `{` or `=>`, and a
        // start-of-line match misses `fn f() { println!("x"); }`.
        if MACROS.iter().any(|m| invokes(body, m)) {
            offenders.push((index + 1, body.to_owned()));
        }
    }
    offenders
}

/// Every line a command prints goes through `say_out`, `say_err`, `deliver_out`,
/// `deliver_block`, `deliver_report` or `ask` in `cli/mod.rs`, none of which
/// panics on a refused write — the first two discard it, the rest return it.
///
/// The macros abort: `oakum version` with no reader on stdout exited 101 with
/// its files already written and no account of them (`okm-hgx`). A hand
/// conversion does not stay converted — 0.3.0 said both channels were safe
/// when only `check` was — so this pins it. `clippy.toml` records why the
/// lint-level denylist is not used here.
#[test]
fn no_command_module_prints_through_a_macro_that_panics() {
    let root = support::workspace_root().join("crates/oakum/src/cli");
    let files = support::rust_files_below(&root, &["mod.rs", "release/mod.rs", "version.rs"]);
    let mut offenders = Vec::new();
    for path in &files {
        let text = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
        let rel = path.strip_prefix(&root).unwrap_or(path).display();
        for (line, body) in panicking_prints(&text) {
            offenders.push(format!("  cli/{rel}:{line}: {body}"));
        }
    }
    assert!(
        offenders.is_empty(),
        "print through cli::say_out or say_err for a message, deliver_report for a report that must arrive, deliver_out or deliver_block for a result, ask for a prompt — none panics on a refused write, and all but deliver_out and deliver_block escape:\n{}",
        offenders.join("\n")
    );
}

/// The guard is only exercised by a tree with no offender, so each shape it
/// was measured to miss is planted here: an item after the test module, the
/// brace form, a `mod fake;` declaration that is not a body, and a raw-string
/// fixture whose braces unbalanced the old walk.
#[test]
fn the_print_guard_names_each_shape_it_was_measured_to_miss() {
    let named = |text: &str| -> Vec<usize> {
        panicking_prints(text)
            .into_iter()
            .map(|(line, _)| line)
            .collect()
    };
    assert_eq!(
        named("fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() { println!(\"t\"); }\n}\nfn b() { println!(\"b\"); }\n"),
        vec![6],
        "an item after the test module is production code"
    );
    assert_eq!(
        named("fn a() {\n    println! {\"a\"}\n    eprint![\"b\"];\n    dbg!(1);\n}\n"),
        vec![2, 3, 4],
        "every invocation delimiter"
    );
    assert_eq!(
        named("#[cfg(test)]\nmod fake;\nfn a() { println!(\"a\"); }\n"),
        vec![3],
        "a declaration has no body to skip"
    );
    assert_eq!(
        named("#[cfg(test)]\nmod tests {\n    const J: &str = r#\"{\"a\": {\"b\": 1}}\"#;\n    fn t() { println!(\"{J}\"); }\n}\nfn b() { println!(\"b\"); }\n"),
        vec![6],
        "braces inside a fixture string do not extend the module"
    );
    assert_eq!(
        named("fn a() {\n    // println!(\"gone\")\n    let printed = true;\n}\n"),
        Vec::<usize>::new(),
        "a comment and a word are not invocations"
    );
}

/// Renovate bumps a pin its regex manager reads only while the manager's
/// patterns still find it: a moved file, a requoted key or a second copy of
/// the pin stops or splits the bumps without a word. Each manager's own
/// patterns run here, as Renovate runs them, over every tracked file they
/// select that `config:recommended` does not ignore. They must find one pin,
/// in the file its row names, equal to that file's own declaration of it
/// where the row parses one, with a commit when the row pins one and a
/// release-tag filter when the row needs one.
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

/// A Renovate regex manager the layout test expects, by the dep it bumps.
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
