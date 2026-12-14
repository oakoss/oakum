//! A manifest discovery reaches as a link it cannot follow is not an absent one.

use super::*;

#[cfg(unix)]
use std::os::unix::fs::symlink;

/// The control for every refusal below: a manifest that is not there at all
/// still reads as nothing to discover, not as a link.
#[test]
fn an_absent_root_manifest_reads_as_nothing_to_discover() {
    let root = temp_git_repo("absent-manifest");
    write_pinned_config(&root, BINARY_VERSION, "");
    commit(&root, "init");
    let (code, _stdout, stderr) = oakum_exit(&root, &["status"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("nothing to discover"), "{stderr}");
    assert!(!stderr.contains("symlink"), "{stderr}");
}

#[cfg(unix)]
fn pinned_repo(label: &str) -> Fixture {
    let root = temp_git_repo(label);
    write_pinned_config(&root, BINARY_VERSION, "");
    fs::create_dir_all(root.join("sub")).expect("sub");
    fs::write(root.join("sub/.keep"), "").expect("keep");
    root
}

#[cfg(unix)]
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

#[cfg(unix)]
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
        ("cargo-through-file", "Cargo.toml", "sub/.keep/x", None),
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

/// `init` counts packages before it writes, so a dangling marker stops it
/// with nothing written.
#[cfg(unix)]
#[test]
fn init_refuses_a_dangling_workspace_marker_before_writing() {
    for name in ["Cargo.toml", "pnpm-workspace.yaml"] {
        let root = temp_git_repo(&format!("init-dangling-{name}"));
        symlink("gone", root.join(name)).expect("dangling");
        commit(&root, "init");
        let (code, _stdout, stderr) = oakum_exit(&root, &["init"]);
        assert_eq!(code, Some(1), "{name}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "`{name}` is a symlink to `gone`, which does not exist"
            )),
            "{name}: {stderr}"
        );
        assert!(
            !root.join(".changeset").exists(),
            "{name}: wrote .changeset"
        );
    }
}

#[cfg(unix)]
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

#[cfg(unix)]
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
#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
#[test]
fn a_dangling_config_is_refused_naming_its_link() {
    for (label, link, to) in [
        ("config", ".changeset/_config.toml", "missing.toml"),
        ("changeset", ".changeset", "missing-changeset"),
        (
            "through-file",
            ".changeset/_config.toml",
            "file.toml/x.toml",
        ),
    ] {
        let root = temp_git_repo(&format!("dangling-{label}"));
        cargo_package(&root, "demo", "0.1.0");
        if label != "changeset" {
            fs::create_dir_all(root.join(".changeset")).expect("changeset");
        }
        if label == "through-file" {
            fs::write(root.join(".changeset/file.toml"), "").expect("file");
        }
        symlink(to, root.join(link)).expect("dangling");
        commit(&root, "init");
        for command in ["check", "init"] {
            let (code, _stdout, stderr) = oakum_exit(&root, &[command]);
            assert_eq!(code, Some(1), "{label} {command}: {stderr}");
            assert!(
                stderr.contains(&format!(
                    "`{link}` is a symlink to `{to}`, which does not exist"
                )),
                "{label} {command}: {stderr}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn a_config_link_oakum_does_not_follow_is_unverified() {
    for label in ["loop", "outside"] {
        let root = temp_git_repo(&format!("unfollowed-config-{label}"));
        cargo_package(&root, "demo", "0.1.0");
        fs::create_dir_all(root.join(".changeset")).expect("changeset");
        if label == "loop" {
            symlink("loop-b.toml", root.join(".changeset/_config.toml")).expect("loop");
            symlink("_config.toml", root.join(".changeset/loop-b.toml")).expect("loop");
        } else {
            let outside = sibling(&root, "config.toml");
            fs::write(&outside, "").expect("outside config");
            symlink(outside, root.join(".changeset/_config.toml")).expect("outside");
        }
        commit(&root, "init");
        for command in ["check", "status"] {
            let (code, _stdout, stderr) = oakum_exit(&root, &[command]);
            assert_eq!(code, Some(2), "{label} {command}: {stderr}");
            assert!(
                stderr.contains("unverified: `.changeset/_config.toml`"),
                "{label} {command}: {stderr}"
            );
        }
    }
}

/// A manifest cargo could not open is a look that did not finish, wherever it is.
#[cfg(unix)]
#[test]
fn a_manifest_cargo_cannot_open_is_unverified() {
    use std::os::unix::fs::PermissionsExt;

    for (label, manifest) in [("root", "Cargo.toml"), ("member", "crates/a/Cargo.toml")] {
        let root = pinned_repo(&format!("unopenable-{label}"));
        if label == "root" {
            cargo_package(&root, "demo", "0.1.0");
        } else {
            fs::write(
                root.join("Cargo.toml"),
                "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
            )
            .expect("workspace");
            fs::create_dir_all(root.join("crates/a/src")).expect("member dir");
            fs::write(root.join("crates/a/src/lib.rs"), "").expect("lib");
            fs::write(
                root.join("crates/a/Cargo.toml"),
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            )
            .expect("member");
        }
        commit(&root, "init");
        let path = root.join(manifest);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("chmod");
        let runs: Vec<_> = ["check", "status"]
            .iter()
            .map(|command| (command, oakum_exit(&root, &[command])))
            .collect();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("restore");
        for (command, (code, _stdout, stderr)) in runs {
            assert_eq!(code, Some(2), "{label} {command}: {stderr}");
            assert!(
                stderr.contains(&format!("unverified: failed to read `{manifest}`")),
                "{label} {command}: {stderr}"
            );
        }
    }
}

/// Discovery reads a `pnpm-workspace.yaml` only at the root: a nested one
/// lists the packages below it, not the `package.json` beside it.
#[cfg(unix)]
#[test]
fn a_nested_pnpm_workspace_skips_only_the_packages_below_it() {
    let root = pinned_repo("nested-pnpm");
    fs::create_dir_all(root.join("web/packages/a")).expect("web");
    fs::create_dir_all(root.join("web/packages/b")).expect("web");
    fs::write(
        root.join("web/pnpm-workspace.yaml"),
        "packages:\n  - 'packages/*'\n",
    )
    .expect("workspace");
    fs::write(
        root.join("web/packages/b/package.json"),
        "{\"name\":\"b\",\"version\":\"1.0.0\"}\n",
    )
    .expect("b");
    symlink("missing.json", root.join("web/packages/a/package.json")).expect("member link");
    symlink("gone.json", root.join("web/package.json")).expect("marker link");
    commit(&root, "init");
    let (code, _stdout, stderr) = oakum_exit(&root.join("web"), &["status"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("`web/package.json` is a symlink to `gone.json`, which does not exist"),
        "{stderr}"
    );

    fs::remove_file(root.join("web/package.json")).expect("unlink");
    fs::write(
        root.join("web/package.json"),
        "{\"name\":\"web\",\"private\":true}\n",
    )
    .expect("web manifest");
    commit(&root, "real marker");
    let (code, _stdout, stderr) = oakum_exit(&root.join("web/packages/a"), &["status"]);
    assert_eq!(code, Some(0), "{stderr}");
}
