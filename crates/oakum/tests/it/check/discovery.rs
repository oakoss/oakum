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
fn an_unfollowable_manifest_link_is_refused_not_absent() {
    let member_workspace = |root: &Path| {
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
        )
        .expect("workspace");
        fs::create_dir_all(root.join("crates/a")).expect("member dir");
    };
    for (label, named) in [
        ("loop", "`Cargo.toml` is a symlink loop"),
        // `version`'s cap-std read meets it first and names it its own way.
        ("outside", "`Cargo.toml` is a symlink to `"),
        ("member-loop", "`crates/a/Cargo.toml` is a symlink loop"),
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
            assert_eq!(code, Some(1), "{label} {command}: {stderr}");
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
fn a_literal_member_directory_that_links_to_nothing_is_refused() {
    for (label, named) in [
        (
            "missing",
            "`crates/c` is a symlink to `../missing`, which does not exist",
        ),
        (
            "through-file",
            "`crates/c` is a symlink to `../README.md/x`, which does not exist",
        ),
        (
            "chain",
            "`crates/c` is a symlink to `c2`, a symlink to `missing`, which does not exist",
        ),
        ("file", "`crates/c` is not a directory"),
    ] {
        let root = pinned_repo(&format!("dangling-member-dir-{label}"));
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/a\", \"crates/c\"]\nresolver = \"2\"\n",
        )
        .expect("workspace");
        fs::write(root.join("README.md"), "readme\n").expect("readme");
        cargo_member(&root, "crates/a", "a");
        match label {
            "missing" => symlink("../missing", root.join("crates/c")).expect("link"),
            "through-file" => symlink("../README.md/x", root.join("crates/c")).expect("link"),
            "chain" => {
                symlink("c2", root.join("crates/c")).expect("link");
                symlink("missing", root.join("crates/c2")).expect("hop");
            }
            _ => fs::write(root.join("crates/c"), "").expect("file"),
        }
        commit(&root, "init");
        refused_naming(
            &root,
            &["check", "status", "version"],
            &format!("{named}, where cargo reads the workspace's members"),
        );
    }
}

/// A member cargo dropped through a link oakum does not follow is fixed by
/// changing the link, so it is refused naming it.
#[cfg(unix)]
#[test]
fn a_literal_member_directory_oakum_cannot_follow_is_refused() {
    for label in ["loop", "absolute", "written-up", "written-absolute"] {
        let root = pinned_repo(&format!("unfollowed-member-dir-{label}"));
        let outside = sibling(&root, &format!("member-{label}"));
        let entry = match label {
            "written-up" => format!("../member-{label}"),
            "written-absolute" => outside.display().to_string(),
            _ => String::from("crates/c"),
        };
        fs::write(
            root.join("Cargo.toml"),
            format!("[workspace]\nmembers = [\"crates/a\", \"{entry}\"]\nresolver = \"2\"\n"),
        )
        .expect("workspace");
        cargo_member(&root, "crates/a", "a");
        let named = match label {
            "loop" => {
                symlink("c", root.join("crates/c")).expect("loop");
                String::from(
                    "`crates/c` is a symlink loop, or a chain of more than 40 links, where oakum reads the workspace's members: point the link at what it should name, or remove it",
                )
            }
            "absolute" => {
                symlink(root.join("gone"), root.join("crates/c")).expect("absolute");
                format!(
                    "`crates/c` is a symlink to `{}`, which does not exist, where cargo reads the workspace's members: point the link at what it should name, or remove it",
                    root.join("gone").display()
                )
            }
            _ => {
                symlink("gone", &outside).expect("outside link");
                String::from(
                    "is a symlink to `gone`, which does not exist, where cargo reads the workspace's members: point the link at what it should name, or remove it",
                )
            }
        };
        commit(&root, "init");
        for command in ["check", "status"] {
            let (code, stdout, stderr) = oakum_exit(&root, &[command]);
            assert_eq!(code, Some(1), "{label} {command}: {stdout}{stderr}");
            assert!(stderr.contains(&named), "{label} {command}: {stderr}");
        }
    }
}

/// Each reader family refuses each kind of link it does not follow, naming
/// it, rather than reading the look as unverified.
#[cfg(unix)]
#[test]
fn every_reader_family_refuses_a_link_it_does_not_follow() {
    let families: [(&str, &str, &[&str]); 5] = [
        ("action", ".github/actions/setup/action.yml", &["check"]),
        ("bump", ".changeset/other.md", &["check"]),
        (
            "notes",
            "release-notes.md",
            &["version", "--notes-file", "release-notes.md"],
        ),
        ("tool-look", "knope.toml", &["init"]),
        ("staging", ".changeset", &["init"]),
    ];
    for (family, site, args) in families {
        for class in ["loop", "escape", "absolute"] {
            let label = format!("family-{family}-{class}");
            let root = temp_git_repo(&label);
            cargo_package(&root, "demo", "0.1.0");
            if family != "tool-look" && family != "staging" {
                write_pinned_config(&root, BINARY_VERSION, "");
                fs::write(
                    root.join(".changeset/fix.md"),
                    "---\ndemo: patch\n---\n\nfix\n",
                )
                .expect("bump file");
            }
            let at = root.join(site);
            fs::create_dir_all(at.parent().expect("parent")).expect("parent dir");
            let real = root.join(format!("real-{family}"));
            fs::write(&real, "content\n").expect("real");
            let outside = sibling(&root, &format!("outside-{label}"));
            fs::write(&outside, "content\n").expect("outside");
            let up = "../".repeat(Path::new(site).components().count());
            let target = match class {
                "loop" => PathBuf::from(at.file_name().expect("name")),
                "escape" => PathBuf::from(format!(
                    "{up}{}",
                    outside.file_name().expect("name").to_string_lossy()
                )),
                _ => real,
            };
            symlink(&target, &at).expect("link");
            commit(&root, "init");
            let (code, stdout, stderr) = oakum_exit(&root, args);
            // The resolver follows an absolute link into the repository.
            if family == "notes" && class == "absolute" {
                assert_eq!(code, Some(0), "{label}: {stdout}{stderr}");
                continue;
            }
            let named = match class {
                "loop" => "is a symlink loop",
                "escape" => "which leaves the repository",
                _ => "an absolute path, which oakum does not follow",
            };
            assert_eq!(code, Some(1), "{label}: {stdout}{stderr}");
            assert!(stderr.contains(named), "{label}: {stderr}");
            assert!(!stderr.contains("unverified"), "{label}: {stderr}");
        }
    }
}

/// cargo follows an absolute link into the repository, so a loop past one
/// at a member manifest names the loop, not the absolute link.
#[cfg(unix)]
#[test]
fn a_loop_past_an_absolute_member_manifest_link_names_the_loop() {
    let root = pinned_repo("member-manifest-past-absolute");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/a\", \"crates/c\"]\nresolver = \"2\"\n",
    )
    .expect("workspace");
    cargo_member(&root, "crates/a", "a");
    fs::create_dir_all(root.join("crates/c/src")).expect("member dir");
    fs::write(root.join("crates/c/src/lib.rs"), "").expect("lib");
    symlink("loop.toml", root.join("loop.toml")).expect("loop");
    symlink(root.join("loop.toml"), root.join("crates/c/Cargo.toml")).expect("absolute");
    commit(&root, "init");
    let (code, stdout, stderr) = oakum_exit(&root, &["status"]);
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stderr.contains(
            "`loop.toml` is a symlink loop, or a chain of more than 40 links, where oakum reads a workspace member's manifest: point the link at what it should name, or remove it"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("absolute path"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn an_absolute_member_manifest_link_to_nothing_is_named() {
    let root = pinned_repo("member-manifest-absolute-gone");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/a\", \"crates/c\"]\nresolver = \"2\"\n",
    )
    .expect("workspace");
    cargo_member(&root, "crates/a", "a");
    fs::create_dir_all(root.join("crates/c/src")).expect("member dir");
    fs::write(root.join("crates/c/src/lib.rs"), "").expect("lib");
    symlink(root.join("gone.toml"), root.join("crates/c/Cargo.toml")).expect("absolute");
    commit(&root, "init");
    let (code, stdout, stderr) = oakum_exit(&root, &["status"]);
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stderr.contains(&format!(
            "`crates/c/Cargo.toml` is a symlink to `{}`, which does not exist, where cargo reads a workspace member's manifest: point the link at what it should name, or remove it",
            root.join("gone.toml").display()
        )),
        "{stderr}"
    );
}

/// cargo follows an absolute member link into the repository, so it is no
/// link oakum refuses.
#[cfg(unix)]
#[test]
fn an_absolute_member_link_into_the_repository_is_read() {
    use std::os::unix::fs::PermissionsExt;

    let root = pinned_repo("absolute-member-inside");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/a\", \"crates/c\"]\nresolver = \"2\"\n",
    )
    .expect("workspace");
    cargo_member(&root, "crates/a", "a");
    cargo_member(&root, "real-c", "c");
    symlink(root.join("real-c"), root.join("crates/c")).expect("absolute");
    commit(&root, "init");
    let (code, stdout, stderr) = oakum_exit(&root, &["status"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(!stderr.contains("symlink"), "{stderr}");

    // A manifest behind it that cannot be read is that, not the link.
    let manifest = root.join("real-c/Cargo.toml");
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o000)).expect("chmod");
    let (code, stdout, stderr) = oakum_exit(&root, &["status"]);
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o644)).expect("restore");
    assert_eq!(code, Some(2), "{stdout}{stderr}");
    assert!(!stderr.contains("absolute path"), "{stderr}");
}

/// Members resolve beside the workspace's own `Cargo.toml`, not the
/// repository root.
#[cfg(unix)]
#[test]
fn a_nested_workspace_reads_its_members_beside_its_manifest() {
    for (label, dangling_at_ws) in [("refused", true), ("read", false)] {
        let root = pinned_repo(&format!("nested-member-dir-{label}"));
        fs::create_dir_all(root.join("ws")).expect("ws");
        fs::write(
            root.join("ws/Cargo.toml"),
            "[workspace]\nmembers = [\"crates/a\", \"crates/c\"]\nresolver = \"2\"\n",
        )
        .expect("workspace");
        cargo_member(&root, "ws/crates/a", "a");
        if dangling_at_ws {
            symlink("../missing", root.join("ws/crates/c")).expect("link");
        } else {
            cargo_member(&root, "ws/crates/c", "c");
            fs::create_dir_all(root.join("crates")).expect("crates");
            symlink("../missing", root.join("crates/c")).expect("decoy");
        }
        commit(&root, "init");
        let (code, stdout, stderr) = oakum_exit(&root.join("ws"), &["check"]);
        if dangling_at_ws {
            assert_eq!(code, Some(1), "{stdout}{stderr}");
            assert!(
                stderr.contains("`ws/crates/c` is a symlink to `../missing`"),
                "{stderr}"
            );
        } else {
            assert_eq!(code, Some(0), "{stdout}{stderr}");
        }
    }
}

/// cargo lists no members when its only one links to nothing, so discovery
/// fails before the members check runs on its answer.
#[cfg(unix)]
#[test]
fn a_sole_member_that_links_to_nothing_is_named() {
    for (label, entry) in [("relative", "crates/c"), ("written-up", "../sole-gone")] {
        let root = pinned_repo(&format!("sole-member-{label}"));
        fs::write(
            root.join("Cargo.toml"),
            format!("[workspace]\nmembers = [\"{entry}\"]\nresolver = \"2\"\n"),
        )
        .expect("workspace");
        let at = if label == "relative" {
            fs::create_dir_all(root.join("crates")).expect("crates");
            root.join(entry)
        } else {
            sibling(&root, "sole-gone")
        };
        symlink("gone", &at).expect("dangling");
        commit(&root, "init");
        let (code, stdout, stderr) = oakum_exit(&root, &["status"]);
        assert_eq!(code, Some(1), "{label}: {stdout}{stderr}");
        assert!(
            stderr.contains("is a symlink to `gone`, which does not exist, where cargo reads the workspace's members"),
            "{label}: {stderr}"
        );
    }
}

/// From a nested workspace, a broken member of the root's workspace is not
/// what stopped cargo.
#[cfg(unix)]
#[test]
fn a_nested_workspace_is_judged_by_its_own_members() {
    use std::os::unix::fs::PermissionsExt;

    let root = pinned_repo("nested-own-members");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n",
    )
    .expect("root workspace");
    symlink("a", root.join("a")).expect("loop");
    fs::write(
        root.join("sub/Cargo.toml"),
        "[workspace]\nmembers = [\"b\"]\nresolver = \"2\"\n",
    )
    .expect("nested workspace");
    cargo_member(&root, "sub/b", "b");
    commit(&root, "init");
    let manifest = root.join("sub/b/Cargo.toml");
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o000)).expect("lock");
    let (code, stdout, stderr) = oakum_exit(&root.join("sub"), &["check"]);
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o644)).expect("unlock");
    assert!(!stderr.contains("symlink loop"), "{stdout}{stderr}");
    assert_eq!(code, Some(2), "{stdout}{stderr}");

    // A nested manifest oakum cannot parse says nothing about which workspace
    // cargo was in, so the root's members are not blamed either.
    fs::write(root.join("sub/Cargo.toml"), "[workspace\n").expect("malformed");
    let (_, stdout, stderr) = oakum_exit(&root.join("sub"), &["check"]);
    assert!(!stderr.contains("symlink loop"), "{stdout}{stderr}");
}

/// cargo and pnpm read a workspace marker linked out of the repository, but
/// `version` cannot write through it, so discovery refuses it for every
/// command alike.
#[cfg(unix)]
#[test]
fn a_workspace_marker_linked_out_of_the_repository_is_refused() {
    for (name, body) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/a\"]\nresolver = \"2\"\n",
        ),
        ("pnpm-workspace.yaml", "packages:\n  - packages/*\n"),
    ] {
        let root = pinned_repo(&format!("external-marker-{name}"));
        cargo_member(&root, "crates/a", "a");
        let outside = sibling(&root, &format!("external-{name}"));
        fs::write(&outside, body).expect("outside marker");
        let outside_name = outside.file_name().expect("name").to_string_lossy();
        for (form, target) in [
            ("absolute", outside.display().to_string()),
            ("relative", format!("../{outside_name}")),
        ] {
            let _ = fs::remove_file(root.join(name));
            symlink(&target, root.join(name)).expect("link");
            commit(&root, form);
            // A cap-std read in `version` meets the absolute form first and
            // names it as one it does not follow; the link and fix agree.
            for named in [
                format!("`{name}` is a symlink to `{target}`, "),
                String::from("point the link at a path inside the repository"),
            ] {
                refused_naming(&root, &["check", "status", "version"], &named);
            }
            // From a member, cargo climbs past its manifest to the root's.
            let (code, stdout, stderr) = oakum_exit(&root.join("crates/a"), &["status"]);
            assert_eq!(code, Some(1), "{name} {form} member: {stdout}{stderr}");
        }
    }
}

/// cargo stops at the workspace root it uses and skips an ancestor manifest
/// that links to nothing, so neither is refused.
#[cfg(unix)]
#[test]
fn a_broken_manifest_above_the_workspace_cargo_uses_is_skipped() {
    for (label, root_target, member_manifest) in [
        ("nested", "nowhere.toml", None),
        ("loop", "Cargo.toml", None),
        (
            "explicit",
            "nowhere.toml",
            Some("[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\nworkspace = \"../sub\"\n"),
        ),
    ] {
        let root = pinned_repo(&format!("above-used-{label}"));
        symlink(root_target, root.join("Cargo.toml")).expect("broken root");
        let member = match member_manifest {
            None => {
                fs::write(
                    root.join("sub/Cargo.toml"),
                    "[workspace]\nmembers = [\"crates/a\"]\nresolver = \"2\"\n",
                )
                .expect("nested workspace");
                cargo_member(&root, "sub/crates/a", "a");
                root.join("sub/crates/a")
            }
            Some(manifest) => {
                fs::write(
                    root.join("sub/Cargo.toml"),
                    "[workspace]\nmembers = [\"../a\"]\nresolver = \"2\"\n",
                )
                .expect("workspace");
                fs::create_dir_all(root.join("a/src")).expect("member");
                fs::write(root.join("a/src/lib.rs"), "").expect("lib");
                fs::write(root.join("a/Cargo.toml"), manifest).expect("member manifest");
                root.join("a")
            }
        };
        commit(&root, "init");
        for dir in [root.join("sub"), member] {
            let (code, stdout, stderr) = oakum_exit(&dir, &["status"]);
            assert_eq!(code, Some(0), "{label} {}: {stdout}{stderr}", dir.display());
        }
    }
}

/// cargo skips a `Cargo.toml` link that names nothing, outside the repository
/// or not, wherever a manifest it reads stands below or above it.
#[cfg(unix)]
#[test]
fn a_manifest_link_to_nothing_cargo_climbs_past_is_skipped() {
    let workspace = "[workspace]\nmembers = [\"crates/a\"]\nresolver = \"2\"\n";
    for label in ["outside-above-member", "partway-without-manifest"] {
        let root = pinned_repo(&format!("skipped-{label}"));
        let from = if label == "outside-above-member" {
            symlink("../nowhere-outside.toml", root.join("Cargo.toml")).expect("dangling out");
            fs::create_dir_all(root.join("crates/a/src")).expect("member dir");
            fs::write(root.join("crates/a/src/lib.rs"), "").expect("lib");
            fs::write(
                root.join("crates/a/Cargo.toml"),
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            )
            .expect("plain member");
            root.join("crates/a")
        } else {
            fs::write(root.join("Cargo.toml"), workspace).expect("workspace");
            cargo_member(&root, "crates/a", "a");
            fs::create_dir_all(root.join("docs/x/y")).expect("docs");
            symlink("nowhere.toml", root.join("docs/x/Cargo.toml")).expect("dangling");
            root.join("docs/x/y")
        };
        commit(&root, "init");
        let (code, stdout, stderr) = oakum_exit(&from, &["status"]);
        assert_eq!(code, Some(0), "{label}: {stdout}{stderr}");
    }
}

/// A permission error behind an absolute marker link is a look that did not
/// finish, as it is behind a relative one.
#[cfg(unix)]
#[test]
fn a_locked_marker_behind_an_absolute_link_is_unverified() {
    use std::os::unix::fs::PermissionsExt;

    let root = pinned_repo("absolute-marker-locked");
    fs::create_dir(root.join("locked")).expect("locked");
    fs::write(
        root.join("locked/Cargo.toml"),
        "[workspace]\nmembers = []\nresolver = \"2\"\n",
    )
    .expect("manifest");
    symlink(root.join("locked/Cargo.toml"), root.join("Cargo.toml")).expect("absolute");
    commit(&root, "init");
    let locked = root.join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("lock");
    let (code, stdout, stderr) = oakum_exit(&root, &["status"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("unlock");
    assert_eq!(code, Some(2), "{stdout}{stderr}");
    assert!(!stderr.contains("absolute path"), "{stderr}");
}

/// A member that names its workspace with `package.workspace` is not judged
/// by an unrelated workspace above it.
#[cfg(unix)]
#[test]
fn an_explicit_workspace_is_not_judged_by_an_ancestor() {
    use std::os::unix::fs::PermissionsExt;

    let root = pinned_repo("explicit-workspace");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n",
    )
    .expect("root workspace");
    symlink("a", root.join("a")).expect("loop");
    fs::create_dir_all(root.join("project/src")).expect("project");
    fs::write(root.join("project/src/lib.rs"), "").expect("lib");
    fs::write(
        root.join("project/Cargo.toml"),
        "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\nworkspace = \"../actual\"\n",
    )
    .expect("project");
    fs::create_dir(root.join("actual")).expect("actual");
    fs::write(
        root.join("actual/Cargo.toml"),
        "[workspace]\nmembers = [\"../project\"]\nresolver = \"2\"\n",
    )
    .expect("actual");
    commit(&root, "init");
    let manifest = root.join("actual/Cargo.toml");
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o000)).expect("lock");
    let (_, stdout, stderr) = oakum_exit(&root.join("project"), &["status"]);
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o644)).expect("unlock");
    assert!(!stderr.contains("symlink loop"), "{stdout}{stderr}");
}

/// cargo folds `..` in a member path as text, so a link earlier in the entry
/// does not move where it looks.
#[cfg(unix)]
#[test]
fn a_member_path_folds_dot_dot_before_links() {
    let root = pinned_repo("dotdot-member");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/a\", \"crates/l/../c\"]\nresolver = \"2\"\n",
    )
    .expect("workspace");
    cargo_member(&root, "crates/a", "a");
    cargo_member(&root, "crates/c", "c");
    fs::create_dir_all(root.join("deep/x")).expect("deep");
    symlink("../deep/x", root.join("crates/l")).expect("link");
    commit(&root, "init");
    let (code, stdout, stderr) = oakum_exit(&root, &["check"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
}

/// The control: a member directory reached through a link that resolves is
/// read as cargo reads it.
#[cfg(unix)]
#[test]
fn a_literal_member_directory_through_a_resolving_link_is_read() {
    let root = pinned_repo("linked-member-dir");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/a\", \"crates/c\"]\nresolver = \"2\"\n",
    )
    .expect("workspace");
    cargo_member(&root, "crates/a", "a");
    cargo_member(&root, "real/c", "c");
    symlink("../real/c", root.join("crates/c")).expect("link");
    commit(&root, "init");
    let (code, stdout, stderr) = oakum_exit(&root, &["check"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let out = format!("{stdout}{stderr}");
    assert!(out.contains("2 of 2 package(s) selected"), "{out}");
}

#[cfg(unix)]
fn cargo_member(root: &Path, dir: &str, name: &str) {
    fs::create_dir_all(root.join(dir).join("src")).expect("member dir");
    fs::write(root.join(dir).join("src/lib.rs"), "").expect("lib");
    fs::write(
        root.join(dir).join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    )
    .expect("member manifest");
}

/// cargo follows a member directory out of the repository and discovery then
/// refuses the package it finds there; every command names the link, the
/// install-pin look that reads the workspace first included.
#[cfg(unix)]
#[test]
fn a_member_directory_linked_out_of_the_repository_is_refused() {
    let root = pinned_repo("member-dir-outside");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/a\", \"crates/c\"]\nresolver = \"2\"\n",
    )
    .expect("workspace");
    cargo_member(&root, "crates/a", "a");
    let outside = sibling(&root, "outside-c");
    cargo_member(&outside, "", "c");
    symlink("../../outside-c", root.join("crates/c")).expect("link");
    commit(&root, "init");
    let named = "`crates/c` is a symlink to `../../outside-c`, which leaves the repository";
    for command in ["check", "status", "version"] {
        let (code, stdout, stderr) = oakum_exit(&root, &[command]);
        assert_eq!(code, Some(1), "{command}: {stdout}{stderr}");
        assert!(stderr.contains(named), "{command}: {stderr}");
    }
}

/// `status` plans through the bump files, and a `.changeset` reached through
/// an absolute link is refused there as everywhere, not read as unverified.
#[cfg(unix)]
#[test]
fn status_refuses_an_absolute_changeset_link() {
    let root = temp_git_repo("status-absolute-changeset");
    cargo_package(&root, "demo", "0.1.0");
    write_pinned_config(&root, BINARY_VERSION, "");
    fs::write(
        root.join(".changeset/fix.md"),
        "---\ndemo: patch\n---\n\nfix\n",
    )
    .expect("bump file");
    fs::rename(root.join(".changeset"), root.join("real-changeset")).expect("move");
    symlink(root.join("real-changeset"), root.join(".changeset")).expect("link");
    commit(&root, "init");
    let named = format!(
        "`.changeset` is a symlink to `{}`, an absolute path, which oakum does not follow",
        root.join("real-changeset").display()
    );
    for command in ["status", "check"] {
        let (code, stdout, stderr) = oakum_exit(&root, &[command]);
        assert_eq!(code, Some(1), "{command}: {stdout}{stderr}");
        assert!(stderr.contains(&named), "{command}: {stderr}");
        assert!(!stderr.contains("unverified"), "{command}: {stderr}");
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
        (
            "back-through-file",
            ".changeset/_config.toml",
            "../README.md/../real.toml",
        ),
        (
            "changeset-back-through-file",
            ".changeset",
            "README.md/../cs",
        ),
    ] {
        let root = temp_git_repo(&format!("dangling-{label}"));
        cargo_package(&root, "demo", "0.1.0");
        fs::write(root.join("README.md"), "readme\n").expect("readme");
        if !label.starts_with("changeset") {
            fs::create_dir_all(root.join(".changeset")).expect("changeset");
        }
        if label == "through-file" {
            fs::write(root.join(".changeset/file.toml"), "").expect("file");
        }
        if label == "back-through-file" {
            fs::write(root.join("real.toml"), "").expect("real config");
        }
        if label == "changeset-back-through-file" {
            fs::create_dir_all(root.join("cs")).expect("cs");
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
fn a_config_link_oakum_does_not_follow_is_refused() {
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
            assert_eq!(code, Some(1), "{label} {command}: {stderr}");
            assert!(
                stderr.contains("`.changeset/_config.toml` is a symlink"),
                "{label} {command}: {stderr}"
            );
            assert!(
                !stderr.contains("unverified"),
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

/// A `.changeset` or config oakum cannot read is a look that did not finish,
/// not a refusal.
#[cfg(unix)]
#[test]
fn an_unreadable_config_is_unverified() {
    use std::os::unix::fs::PermissionsExt;

    for (label, target, restore) in [
        ("changeset", ".changeset", 0o755),
        ("config", ".changeset/_config.toml", 0o644),
    ] {
        let root = temp_git_repo(&format!("unreadable-{label}"));
        cargo_package(&root, "demo", "0.1.0");
        write_pinned_config(&root, BINARY_VERSION, "");
        commit(&root, "init");
        let path = root.join(target);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("chmod");
        let runs: Vec<_> = ["check", "status"]
            .iter()
            .map(|command| (command, oakum_exit(&root, &[command])))
            .collect();
        fs::set_permissions(&path, fs::Permissions::from_mode(restore)).expect("restore");
        for (command, (code, _stdout, stderr)) in runs {
            assert_eq!(code, Some(2), "{label} {command}: {stderr}");
            assert!(
                stderr.contains("unverified:"),
                "{label} {command}: {stderr}"
            );
            // No closing backtick: on Linux the first failure may be the config
            // inside a directory oakum can still open.
            assert!(
                stderr.contains(&format!("`{target}")),
                "{label} {command}: {stderr}"
            );
        }
    }
}

/// The kernel cannot step back out of a directory it cannot search, so a link
/// whose `..` follows one names nothing oakum may read instead.
#[cfg(unix)]
#[test]
fn a_config_link_back_through_an_unsearchable_directory_is_unverified() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_git_repo("config-back-through-locked");
    cargo_package(&root, "demo", "0.1.0");
    fs::create_dir_all(root.join(".changeset")).expect("changeset");
    fs::create_dir_all(root.join("locked")).expect("locked");
    fs::write(root.join("decoy.toml"), "decoy_key = 1\n").expect("decoy");
    symlink(
        "../locked/../decoy.toml",
        root.join(".changeset/_config.toml"),
    )
    .expect("link");
    commit(&root, "init");
    let locked = root.join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");
    let (code, _stdout, stderr) = oakum_exit(&root, &["status"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("restore");
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("unverified: failed to resolve `.changeset/_config.toml`"),
        "{stderr}"
    );
    assert!(!stderr.contains("decoy_key"), "{stderr}");
}

/// An absolute target and a trailing `/` are walked as the kernel walks them,
/// not folded as text.
#[cfg(unix)]
#[test]
fn a_config_link_the_kernel_cannot_walk_is_not_read() {
    use std::os::unix::fs::PermissionsExt;

    for (label, code, named) in [
        (
            "absolute-through-file",
            1,
            "/README.md/../cs`, which does not exist",
        ),
        ("absolute-through-locked", 2, "Permission denied"),
        (
            "trailing-slash",
            1,
            "`.changeset/_config.toml` is a symlink to",
        ),
    ] {
        let root = temp_git_repo(&format!("kernel-walk-{label}"));
        cargo_package(&root, "demo", "0.1.0");
        fs::write(root.join("README.md"), "readme\n").expect("readme");
        fs::create_dir_all(root.join("locked")).expect("locked");
        fs::create_dir_all(root.join("cs")).expect("cs");
        fs::write(root.join("cs/_config.toml"), "decoy_key = 1\n").expect("decoy");
        fs::write(root.join("real.toml"), "decoy_key = 1\n").expect("decoy");
        match label {
            "absolute-through-file" => {
                symlink(root.join("README.md/../cs"), root.join(".changeset")).expect("link");
            }
            "absolute-through-locked" => {
                symlink(root.join("locked/../cs"), root.join(".changeset")).expect("link");
            }
            _ => {
                fs::create_dir_all(root.join(".changeset")).expect("changeset");
                symlink("../real.toml/", root.join(".changeset/_config.toml")).expect("link");
            }
        }
        commit(&root, "init");
        let locked = root.join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");
        let (exit, _stdout, stderr) = oakum_exit(&root, &["status"]);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("restore");
        assert_eq!(exit, Some(code), "{label}: {stderr}");
        assert!(stderr.contains(named), "{label}: {stderr}");
        assert!(!stderr.contains("decoy_key"), "{label}: {stderr}");
        assert!(
            !stderr.contains("resolves outside the repository"),
            "{label}: {stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn upgrade_names_a_schema_link_to_nothing() {
    let root = temp_git_repo("upgrade-dangling-schema");
    cargo_package(&root, "demo", "0.1.0");
    write_config(&root, "");
    symlink("missing-target", root.join(".changeset/_schema.json")).expect("link");
    commit(&root, "init");
    let (code, _stdout, stderr) = oakum_exit(&root, &["upgrade"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "`.changeset/_schema.json` is a symlink to `missing-target`, which does not exist"
        ),
        "{stderr}"
    );
}

/// `init` looks in `.changeset` for unfinished writes before it reads the
/// config, and refuses a loop there as the config reader does.
#[cfg(unix)]
#[test]
fn init_refuses_a_changeset_loop() {
    for args in [&["init"][..], &["migrate", "--yes"]] {
        let command = args[0];
        let root = temp_git_repo(&format!("{command}-changeset-loop"));
        cargo_package(&root, "demo", "0.1.0");
        symlink(".changeset", root.join(".changeset")).expect("loop");
        commit(&root, "init");
        let (code, _stdout, stderr) = oakum_exit(&root, args);
        assert_eq!(code, Some(1), "{command}: {stderr}");
        assert!(
            stderr.contains("`.changeset` is a symlink loop"),
            "{command}: {stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_pin_directory_link_through_a_file_is_refused() {
    for (label, link, to) in [
        ("github", ".github", "README.md/x"),
        ("workflows", ".github/workflows", "../README.md/x"),
    ] {
        let root = temp_git_repo(&format!("pin-dir-through-file-{label}"));
        write_config(&root, "");
        cargo_package(&root, "demo", "0.1.0");
        fs::write(root.join("README.md"), "readme\n").expect("readme");
        if label == "workflows" {
            fs::create_dir_all(root.join(".github")).expect(".github");
        }
        symlink(to, root.join(link)).expect("link");
        commit(&root, "init");
        let (code, _stdout, stderr) = oakum_exit(&root, &["check"]);
        assert_eq!(code, Some(1), "{label}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "`{link}` is a symlink to `{to}`, which does not exist"
            )),
            "{label}: {stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_bump_file_link_through_a_file_names_the_link() {
    let root = pinned_repo("bump-through-file");
    cargo_package(&root, "demo", "0.1.0");
    fs::write(root.join("README.md"), "readme\n").expect("readme");
    symlink("../README.md/x", root.join(".changeset/fix.md")).expect("link");
    commit(&root, "init");
    let (code, _stdout, stderr) = oakum_exit(&root, &["check"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr
            .contains("`.changeset/fix.md` is a symlink to `../README.md/x`, which does not exist"),
        "{stderr}"
    );
}

/// A released package's changelog that links through a file names nothing,
/// as a dangling one does.
#[cfg(unix)]
#[test]
fn a_changelog_link_through_a_file_is_refused() {
    let root = pinned_repo("changelog-through-file");
    cargo_package(&root, "demo", "0.1.0");
    fs::write(root.join("README.md"), "readme\n").expect("readme");
    symlink("README.md/x", root.join("CHANGELOG.md")).expect("link");
    support::repo_files::write_changeset(&root, "demo", "patch");
    commit(&root, "init");
    let named = "`CHANGELOG.md` is a symlink to `README.md/x`, which does not exist";
    let (code, _stdout, stderr) = oakum_exit(&root, &["version"]);
    assert_eq!(code, Some(1), "version: {stderr}");
    assert!(stderr.contains(named), "version: {stderr}");
    let (code, stdout, stderr) = oakum_exit(&root, &["status"]);
    assert_eq!(code, Some(0), "status: {stderr}");
    let blocked = stdout
        .split_once("Blocked;")
        .map_or_default(|(_, rest)| rest);
    assert!(blocked.contains(named), "status: {stdout}{stderr}");
}

#[cfg(unix)]
#[test]
fn an_absolute_link_to_nothing_is_named_as_one() {
    for (label, link, to) in [
        ("changeset", ".changeset", "gone"),
        ("config", ".changeset/_config.toml", "gone.toml"),
        ("through-file", ".changeset", "README.md/x"),
    ] {
        let root = temp_git_repo(&format!("absolute-{label}"));
        cargo_package(&root, "demo", "0.1.0");
        fs::write(root.join("README.md"), "readme\n").expect("readme");
        if label == "config" {
            fs::create_dir_all(root.join(".changeset")).expect("changeset");
        }
        symlink(root.join(to), root.join(link)).expect("link");
        commit(&root, "init");
        let (code, _stdout, stderr) = oakum_exit(&root, &["check"]);
        assert_eq!(code, Some(1), "{label}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "`{link}` is a symlink to `{}`, which does not exist",
                root.join(to).display()
            )),
            "{label}: {stderr}"
        );
        assert!(
            !stderr.contains("resolves outside the repository"),
            "{label}: {stderr}"
        );
    }
}

/// cargo reads a path dependency outside the repository too; one it could not
/// open is a look that did not finish, named by the path cargo gave.
#[cfg(unix)]
#[test]
fn an_unopenable_path_dependency_outside_the_repository_is_unverified() {
    use std::os::unix::fs::PermissionsExt;

    let root = pinned_repo("outside-path-dependency");
    let outside = sibling(&root, "outside-dep");
    fs::create_dir_all(outside.join("src")).expect("outside dir");
    fs::write(outside.join("src/lib.rs"), "").expect("lib");
    fs::write(
        outside.join("Cargo.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("outside manifest");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    )
    .expect("workspace");
    fs::create_dir_all(root.join("crates/a/src")).expect("member dir");
    fs::write(root.join("crates/a/src/lib.rs"), "").expect("lib");
    fs::write(
        root.join("crates/a/Cargo.toml"),
        format!(
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ndep = {{ path = \"{}\" }}\n",
            outside.display()
        ),
    )
    .expect("member");
    commit(&root, "init");
    let manifest = outside.join("Cargo.toml");
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o000)).expect("chmod");
    let (code, _stdout, stderr) = oakum_exit(&root, &["status"]);
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o644)).expect("restore");
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stderr.contains("unverified: failed to read `"), "{stderr}");
    assert!(stderr.contains("outside-dep/Cargo.toml"), "{stderr}");
}

/// A local action whose link runs through a regular file names nothing, as a
/// dangling one does.
#[cfg(unix)]
#[test]
fn an_action_link_through_a_file_is_refused() {
    let root = pinned_repo("action-through-file");
    cargo_package(&root, "demo", "0.1.0");
    fs::write(root.join("README.md"), "readme\n").expect("readme");
    fs::create_dir_all(root.join(".github/actions")).expect("actions");
    symlink("../../README.md/x", root.join(".github/actions/setup")).expect("link");
    commit(&root, "init");
    let (code, _stdout, stderr) = oakum_exit(&root, &["check"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "`.github/actions/setup` is a symlink to `../../README.md/x`, which does not exist"
        ),
        "{stderr}"
    );
}

/// `init` looks for other release tools before anything else reads the
/// workspace, and a manifest linked through a file names nothing there too.
#[cfg(unix)]
#[test]
fn init_refuses_a_manifest_link_through_a_file() {
    for args in [&["init"][..], &["migrate", "--yes"]] {
        let command = args[0];
        let root = temp_git_repo(&format!("{command}-through-file"));
        fs::write(root.join("README.md"), "readme\n").expect("readme");
        symlink("README.md/x", root.join("Cargo.toml")).expect("link");
        commit(&root, "init");
        let (code, _stdout, stderr) = oakum_exit(&root, args);
        assert_eq!(code, Some(1), "{command}: {stderr}");
        assert!(
            stderr.contains("`Cargo.toml` is a symlink to `README.md/x`, which does not exist"),
            "{command}: {stderr}"
        );
        assert!(
            !root.join(".changeset").exists(),
            "{command} wrote .changeset"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_pin_file_link_through_a_file_is_refused() {
    for (label, link, to) in [
        ("dot-mise", ".mise.toml", "README.md/x"),
        ("mise", "mise.toml", "README.md/x"),
        (
            "action",
            ".github/actions/setup/action.yml",
            "../../../README.md/x",
        ),
    ] {
        let root = temp_git_repo(&format!("pin-file-through-file-{label}"));
        write_config(&root, "");
        cargo_package(&root, "demo", "0.1.0");
        fs::write(root.join("README.md"), "readme\n").expect("readme");
        fs::create_dir_all(root.join(".github/actions/setup")).expect("action dir");
        symlink(to, root.join(link)).expect("link");
        commit(&root, "init");
        let (code, _stdout, stderr) = oakum_exit(&root, &["check"]);
        assert_eq!(code, Some(1), "{label}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "`{link}` is a symlink to `{to}`, which does not exist"
            )),
            "{label}: {stderr}"
        );
    }
}
