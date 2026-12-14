//! A manifest discovery reaches as a link it cannot follow is not an absent one.

use super::*;

use std::os::unix::fs::symlink;

fn pinned_repo(label: &str) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, "");
    fs::create_dir_all(root.join("sub")).expect("sub");
    fs::write(root.join("sub/.keep"), "").expect("keep");
    root
}

fn refused_naming(root: &Path, commands: &[&str], named: &str) {
    for dir in [root.to_path_buf(), root.join("sub")] {
        for command in commands {
            let (code, _stdout, stderr) = oakum_exit(&dir, &[command]);
            let at = dir.display();
            assert_eq!(code, Some(1), "{command} in {at}: {stderr}");
            assert!(stderr.contains(named), "{command} in {at}: {stderr}");
        }
    }
}

#[test]
fn a_dangling_root_manifest_is_refused_naming_its_chain() {
    for (label, name, link_to, then) in [
        ("cargo", "Cargo.toml", "nowhere.toml", None),
        (
            "cargo-chain",
            "Cargo.toml",
            "link2",
            Some(("link2", "nowhere.toml")),
        ),
        ("package-json", "package.json", "gone.json", None),
    ] {
        let root = pinned_repo(&format!("dangling-{label}"));
        symlink(link_to, root.join(name)).expect("dangling");
        let named = match then {
            Some((hop, end)) => {
                symlink(end, root.join(hop)).expect("hop");
                format!(
                    "`{name}` is a symlink to `{hop}`, a symlink to `{end}`, which does not exist"
                )
            }
            None => format!("`{name}` is a symlink to `{link_to}`, which does not exist"),
        };
        commit(&root, "init");
        refused_naming(&root, &["check", "status", "version"], &named);
    }
}

#[test]
fn a_dangling_pnpm_workspace_file_is_refused() {
    let root = pinned_repo("dangling-pnpm-workspace");
    private_npm_package(&root, "root", "0.1.0");
    symlink("gone.yaml", root.join("pnpm-workspace.yaml")).expect("dangling");
    commit(&root, "init");
    refused_naming(
        &root,
        &["check", "status", "version"],
        "`pnpm-workspace.yaml` is a symlink to `gone.yaml`, which does not exist",
    );
}

#[test]
fn an_unfollowable_manifest_link_is_unverified_not_absent() {
    let member_workspace = |root: &Path| {
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
        )
        .expect("workspace");
        fs::create_dir_all(root.join("crates/a")).expect("member dir");
    };
    for (label, named) in [
        ("loop", "unverified: failed to read `Cargo.toml`"),
        (
            "outside",
            "unverified: `Cargo.toml` is a symlink with an absolute target",
        ),
        (
            "member-loop",
            "unverified: failed to read `crates/a/Cargo.toml`",
        ),
    ] {
        let root = pinned_repo(&format!("unfollowable-{label}"));
        match label {
            "loop" => {
                symlink("loop-b", root.join("Cargo.toml")).expect("loop");
                symlink("Cargo.toml", root.join("loop-b")).expect("loop");
            }
            "outside" => {
                symlink(sibling(&root, "gone.toml"), root.join("Cargo.toml")).expect("outside");
            }
            _ => {
                member_workspace(&root);
                symlink("loop-b", root.join("crates/a/Cargo.toml")).expect("loop");
                symlink("Cargo.toml", root.join("crates/a/loop-b")).expect("loop");
            }
        }
        commit(&root, "init");
        for command in ["check", "status", "version"] {
            let (code, _stdout, stderr) = oakum_exit(&root, &[command]);
            assert_eq!(code, Some(2), "{label} {command}: {stderr}");
            assert!(stderr.contains(named), "{label} {command}: {stderr}");
            assert!(
                !stderr.contains("nothing to discover"),
                "{label} {command}: {stderr}"
            );
        }
    }
}

/// cargo follows an absolute link and one out of the repository, so when the
/// file it reaches is broken, cargo's own complaint is the finding.
#[test]
fn a_member_link_cargo_follows_keeps_cargos_error() {
    for label in ["absolute", "outside"] {
        let root = pinned_repo(&format!("followed-member-{label}"));
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
        )
        .expect("workspace");
        fs::create_dir_all(root.join("crates/a")).expect("member dir");
        let broken = "[package]\nversion = \"0.1.0\"\nedition = \"2021\"\n";
        let target = if label == "absolute" {
            fs::write(root.join("broken.toml"), broken).expect("broken");
            root.join("broken.toml")
        } else {
            let outside = sibling(&root, "broken.toml");
            fs::write(&outside, broken).expect("broken");
            outside
        };
        symlink(target, root.join("crates/a/Cargo.toml")).expect("link");
        commit(&root, "init");
        for command in ["check", "status"] {
            let (code, _stdout, stderr) = oakum_exit(&root, &[command]);
            assert_eq!(code, Some(1), "{label} {command}: {stderr}");
            assert!(
                stderr.contains("workspace discovery failed (cargo:"),
                "{label} {command}: {stderr}"
            );
            assert!(
                !stderr.contains("unverified"),
                "{label} {command}: {stderr}"
            );
        }
    }
}

#[test]
fn a_dangling_member_manifest_is_refused_naming_its_chain() {
    let root = pinned_repo("dangling-member");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    )
    .expect("workspace");
    fs::create_dir_all(root.join("crates/a")).expect("member dir");
    symlink("next.toml", root.join("crates/a/Cargo.toml")).expect("dangling");
    symlink("gone.toml", root.join("crates/a/next.toml")).expect("hop");
    commit(&root, "init");
    refused_naming(
        &root,
        &["check", "status", "version"],
        "`crates/a/Cargo.toml` is a symlink to `next.toml`, a symlink to `gone.toml`, which does not exist",
    );
}

#[test]
fn a_dangling_config_is_refused_naming_its_link() {
    let root = temp_git_repo("dangling-config");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    symlink("missing.toml", root.join(".changeset/_config.toml")).expect("dangling");
    commit(&root, "init");
    for command in ["check", "init"] {
        let (code, _stdout, stderr) = oakum_exit(&root, &[command]);
        assert_eq!(code, Some(1), "{command}: {stderr}");
        assert!(
            stderr.contains(
                "`.changeset/_config.toml` is a symlink to `missing.toml`, which does not exist"
            ),
            "{command}: {stderr}"
        );
    }
}
