//! `scripts/release-assets.sh` against assets the real release scripts pack:
//! the gate the release workflow runs before anything is uploaded.

use std::collections::BTreeSet;

use crate::support::workspace_root;

/// `release-assets.txt` pins an archive and its sum for exactly the targets
/// `release.yml` builds; a target added to one alone fails the release at the
/// asset check.
#[test]
fn the_pinned_archives_are_the_targets_the_release_builds() {
    let root = workspace_root();
    let read = |path: &str| {
        std::fs::read_to_string(root.join(path)).unwrap_or_else(|err| panic!("{path}: {err}"))
    };
    let workflow = read(".github/workflows/release.yml");
    let targets: BTreeSet<&str> = workflow
        .lines()
        .filter_map(|line| line.trim().strip_prefix("- target: "))
        .collect();
    assert!(!targets.is_empty(), "release.yml lists no target");
    let expected: BTreeSet<String> = targets
        .iter()
        .flat_map(|target| {
            let archive = if target.contains("-windows-") {
                format!("oakum-{target}.zip")
            } else {
                format!("oakum-{target}.tar.xz")
            };
            [format!("{archive}.sha256"), archive]
        })
        .collect();
    let list = read("scripts/release-assets.txt");
    let pinned: BTreeSet<String> = list
        .lines()
        .filter(|line| line.starts_with("oakum-"))
        .map(str::to_owned)
        .collect();
    assert_eq!(pinned, expected);
}

/// The verifier is bash, run where the release runs it; Windows has no `xz` or
/// executable scripts to drive it with.
#[cfg(unix)]
mod verifier {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    use crate::support;
    use support::fixture::{git, git_env, git_repo, Fixture};
    use support::workspace_root;

    /// The repository files the release scripts read, copied into a fixture: the
    /// scripts pack from the checkout they live in, and `release-source.sh`
    /// archives its `HEAD`.
    const SHIPPED: [&str; 10] = [
        "scripts/release-archive.sh",
        "scripts/release-assets.sh",
        "scripts/release-assets.txt",
        "scripts/release-sha256.sh",
        "scripts/release-source.sh",
        "crates/oakum/CHANGELOG.md",
        "crates/oakum/Cargo.toml",
        "crates/oakum/schema.json",
        "LICENSE",
        "README.md",
    ];

    const ZIP: &str = "oakum-x86_64-pc-windows-msvc.zip";
    const TAR: &str = "oakum-x86_64-unknown-linux-gnu.tar.xz";

    /// Every asset `release-assets.txt` pins, packed by the real scripts from a
    /// stand-in binary, in `dist/` of the returned fixture. `None` when a tool the
    /// scripts need is missing.
    fn packed(label: &str) -> Option<Fixture> {
        for tool in ["xz", "zip", "unzip"] {
            if !on_path(tool) {
                support::skip(&format!("{tool} is not on PATH"));
                return None;
            }
        }
        let root = git_repo("release-assets", label);
        let source = workspace_root();
        for file in SHIPPED {
            copy(&source.join(file), &root.join(file));
        }
        for entry in std::fs::read_dir(source.join("crates/oakum/schemas")).expect("schemas") {
            let path = entry.expect("schema").path();
            copy(
                &path,
                &root
                    .join("crates/oakum/schemas")
                    .join(path.file_name().unwrap()),
            );
        }
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "release"]);
        let list = std::fs::read_to_string(root.join("scripts/release-assets.txt")).expect("list");
        for archive in list.lines() {
            let (stem, exe) = if let Some(stem) = archive.strip_suffix(".zip") {
                (stem, "oakum.exe")
            } else if let Some(stem) = archive.strip_suffix(".tar.xz") {
                (stem, "oakum")
            } else {
                continue;
            };
            let target = stem.trim_start_matches("oakum-");
            let binary = root.join("target").join(target).join("release").join(exe);
            std::fs::create_dir_all(binary.parent().unwrap()).expect("release dir");
            std::fs::write(&binary, "stand-in").expect("binary");
            succeeds(&root, "scripts/release-archive.sh", &[target, "dist"]);
        }
        succeeds(&root, "scripts/release-source.sh", &["1.2.3", "dist"]);
        std::fs::write(root.join("dist/oakum.rb"), "class Oakum < Formula\nend\n")
            .expect("formula");
        Some(root)
    }

    fn on_path(tool: &str) -> bool {
        Command::new("sh")
            .args(["-c", &format!("command -v {tool}")])
            .output()
            .is_ok_and(|output| output.status.success())
    }

    fn copy(from: &Path, to: &PathBuf) {
        std::fs::create_dir_all(to.parent().unwrap()).expect("parent");
        std::fs::copy(from, to).unwrap_or_else(|err| panic!("{}: {err}", from.display()));
    }

    fn run(root: &Path, script: &str, args: &[&str]) -> Output {
        let mut command = Command::new(root.join(script));
        git_env(&mut command, root);
        command.args(args).current_dir(root).output().expect(script)
    }

    fn succeeds(root: &Path, script: &str, args: &[&str]) {
        let output = run(root, script, args);
        assert!(
            output.status.success(),
            "{script} {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The verifier's run over `dist/`: its exit, and stderr.
    fn verify(root: &Path) -> (bool, String) {
        let output = run(root, "scripts/release-assets.sh", &["dist"]);
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    /// A refusing run names `asset` and still reaches its summary, so every asset
    /// after it was checked too.
    fn assert_names(root: &Path, asset: &str, says: &str) {
        let (ok, stderr) = verify(root);
        assert!(!ok, "the verifier passed a broken {asset}");
        assert!(stderr.contains(&format!("{asset} {says}")), "{stderr}");
        assert!(
            stderr.contains("problem(s) in dist"),
            "no summary: {stderr}"
        );
    }

    #[test]
    fn every_asset_the_scripts_pack_passes() {
        let Some(root) = packed("good") else { return };
        let output = run(&root, "scripts/release-assets.sh", &["dist"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("holds every pinned asset"));
    }

    #[test]
    fn a_zip_missing_a_schema_is_named() {
        let Some(root) = packed("zip-no-schema") else {
            return;
        };
        let status = Command::new("zip")
            .args(["-q", "-d", ZIP, "schemas/check-report.v1.json"])
            .current_dir(root.join("dist"))
            .status()
            .expect("zip");
        assert!(status.success());
        assert_names(&root, ZIP, "holds");
    }

    #[test]
    fn a_tar_missing_a_schema_is_named() {
        let Some(root) = packed("tar-no-schema") else {
            return;
        };
        let stage = root.join("stage");
        std::fs::create_dir(&stage).expect("stage");
        let stem = TAR.trim_end_matches(".tar.xz");
        let tar = |args: &[&str]| {
            let status = Command::new("tar").args(args).status().expect("tar");
            assert!(status.success(), "tar {args:?}");
        };
        let archive = root.join("dist").join(TAR);
        tar(&[
            "-xJf",
            archive.to_str().unwrap(),
            "-C",
            stage.to_str().unwrap(),
        ]);
        std::fs::remove_file(stage.join(stem).join("schemas/release-state.v1.json")).expect("rm");
        tar(&[
            "-cJf",
            archive.to_str().unwrap(),
            "-C",
            stage.to_str().unwrap(),
            stem,
        ]);
        assert_names(&root, TAR, "holds");
    }

    #[test]
    fn an_unreadable_archive_is_named_and_the_run_still_ends_in_a_summary() {
        let Some(root) = packed("unreadable") else {
            return;
        };
        for asset in [TAR, ZIP, "source.tar.gz"] {
            std::fs::write(root.join("dist").join(asset), "not an archive").expect("archive");
        }
        let (ok, stderr) = verify(&root);
        assert!(!ok);
        for asset in [TAR, ZIP, "source.tar.gz"] {
            let (why, said) = listing_report(&stderr, asset);
            assert!(why.starts_with("exit "), "{stderr}");
            assert!(!said.is_empty(), "no reason for {asset}: {stderr}");
            assert!(
                !stderr.contains(&format!("{asset} holds")),
                "an archive that cannot be listed is not compared: {stderr}"
            );
        }
        assert!(
            stderr.contains("problem(s) in dist"),
            "no summary: {stderr}"
        );
    }

    /// What the verifier says about an archive it cannot list: the `(…)` after the
    /// name, and the indented lines the tool printed, which never hold unzip's
    /// `[<file>]` header.
    fn listing_report(stderr: &str, asset: &str) -> (String, Vec<String>) {
        let named = format!("{asset} cannot be listed (");
        let mut lines = stderr.lines().skip_while(|line| !line.contains(&named));
        let head = lines
            .next()
            .unwrap_or_else(|| panic!("{asset} is not named: {stderr}"));
        let why = head
            .rsplit_once('(')
            .map_or("", |(_, why)| why.trim_end_matches(')'))
            .to_owned();
        let said: Vec<String> = lines
            .take_while(|line| line.starts_with("  "))
            .map(str::to_owned)
            .collect();
        assert!(
            said.iter().all(|line| !line.trim_start().starts_with('[')),
            "{stderr}"
        );
        (why, said)
    }

    /// The verifier over `dist/` with `tool` replaced on `PATH` by a shell script
    /// whose body may run the real one as `"$REAL"`.
    fn verify_with(root: &Fixture, tool: &str, body: &str) -> (bool, String) {
        let real = String::from_utf8(
            Command::new("sh")
                .args(["-c", &format!("command -v {tool}")])
                .output()
                .expect("sh")
                .stdout,
        )
        .expect("path");
        let shim = root.container().join("shim");
        std::fs::create_dir_all(&shim).expect("shim dir");
        let script = shim.join(tool);
        std::fs::write(
            &script,
            format!("#!/bin/sh\nREAL='{}'\n{body}\n", real.trim()),
        )
        .expect("shim");
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("chmod");
        let path = format!(
            "{}:{}",
            shim.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new(root.join("scripts/release-assets.sh"));
        git_env(&mut command, root);
        let output = command
            .arg("dist")
            .env("PATH", path)
            .current_dir(root)
            .output()
            .expect("release-assets");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    /// A listing tool that warns on stderr and exits 0 (GNU tar on a pax header
    /// bsdtar wrote) has listed the archive; the warning is not a member.
    #[test]
    fn a_warning_from_the_listing_tool_is_not_a_member() {
        let Some(root) = packed("warning") else {
            return;
        };
        let (ok, stderr) = verify_with(
            &root,
            "unzip",
            "echo 'unzip: a warning' >&2\nexec \"$REAL\" \"$@\"",
        );
        assert!(ok, "{stderr}");
        assert!(
            stderr.contains("unzip: a warning"),
            "the warning is still shown: {stderr}"
        );
    }

    /// GNU tar warns before its error, so the error is reported beside the
    /// warnings rather than lost behind the first of them.
    #[test]
    fn a_failed_listing_reports_everything_the_tool_said() {
        let Some(root) = packed("warn-then-fail") else {
            return;
        };
        let (ok, stderr) = verify_with(
            &root,
            "tar",
            "echo 'tar: a warning' >&2\necho 'tar: the real error' >&2\nexit 2",
        );
        assert!(!ok);
        let (why, said) = listing_report(&stderr, TAR);
        assert_eq!(why, "exit 2", "{stderr}");
        assert!(
            said.iter().any(|line| line.contains("the real error")),
            "{stderr}"
        );
    }

    /// A tool killed partway has printed part of a listing; a member name is not
    /// the reason.
    #[test]
    fn a_killed_listing_names_the_signal() {
        let Some(root) = packed("killed") else {
            return;
        };
        let (ok, stderr) = verify_with(&root, "tar", "echo 'a-member/'\nkill -9 $$");
        assert!(!ok);
        let (why, said) = listing_report(&stderr, TAR);
        assert_eq!(why, "killed by signal 9", "{stderr}");
        assert!(
            said.iter().all(|line| !line.contains("a-member/")),
            "{stderr}"
        );
    }

    #[test]
    fn a_checksum_that_does_not_match_is_named() {
        let Some(root) = packed("bad-sum") else {
            return;
        };
        let sum = root.join("dist").join(format!("{TAR}.sha256"));
        let text = std::fs::read_to_string(&sum).expect("sum");
        let flipped = if text.starts_with('0') { "1" } else { "0" };
        std::fs::write(&sum, format!("{flipped}{}", &text[1..])).expect("sum");
        assert_names(
            &root,
            &format!("{TAR}.sha256:"),
            &format!("{TAR} does not match its sha256"),
        );
    }

    /// An end-of-central-directory record alone: a zip that `unzip -Z1` refuses
    /// as empty rather than listing nothing.
    #[test]
    fn a_zip_with_no_members_is_named() {
        let Some(root) = packed("empty-zip") else {
            return;
        };
        let mut empty = b"PK\x05\x06".to_vec();
        empty.extend([0; 18]);
        std::fs::write(root.join("dist").join(ZIP), empty).expect("zip");
        assert_names(&root, ZIP, "cannot be listed");
        let stderr = verify(&root).1;
        let (_, said) = listing_report(&stderr, ZIP);
        assert!(!said.is_empty(), "no reason: {stderr}");
    }

    /// An unreadable sum file or archive is named for what it is, not as a
    /// mismatch, and the run still reaches its summary. Root reads anything, so
    /// the case cannot be built there.
    #[test]
    fn an_unreadable_sum_file_or_archive_is_named() {
        let Some(root) = packed("unreadable-sums") else {
            return;
        };
        if Command::new("id")
            .arg("-u")
            .output()
            .is_ok_and(|out| out.stdout == b"0\n")
        {
            support::skip("root reads a mode-000 file");
            return;
        }
        let lock = |name: &str| {
            std::fs::set_permissions(
                root.join("dist").join(name),
                std::os::unix::fs::PermissionsExt::from_mode(0o000),
            )
            .expect("chmod");
        };
        lock("sha256.sum");
        lock(TAR);
        let (ok, stderr) = verify(&root);
        for name in ["sha256.sum", TAR] {
            std::fs::set_permissions(
                root.join("dist").join(name),
                std::os::unix::fs::PermissionsExt::from_mode(0o644),
            )
            .expect("chmod back");
        }
        assert!(!ok);
        assert!(stderr.contains("sha256.sum cannot be read"), "{stderr}");
        assert!(
            stderr.contains(&format!("{TAR}.sha256: {TAR} cannot be read to hash")),
            "{stderr}"
        );
        assert!(
            stderr.contains("problem(s) in dist"),
            "no summary: {stderr}"
        );
    }

    /// The verifier's temporary file goes with the run, whether it passes, refuses
    /// or is interrupted.
    #[test]
    fn a_run_leaves_no_temporary_file() {
        let Some(root) = packed("temp") else {
            return;
        };
        let tmp = root.container().join("tmp");
        std::fs::create_dir(&tmp).expect("tmp");
        let left = || std::fs::read_dir(&tmp).expect("tmp").count();
        let mut command = Command::new(root.join("scripts/release-assets.sh"));
        git_env(&mut command, &root);
        command.arg("dist").env("TMPDIR", &tmp).current_dir(&root);
        assert!(command.output().expect("run").status.success());
        assert_eq!(left(), 0, "a passing run left a file");
        std::fs::write(root.join("dist").join(ZIP), "not an archive").expect("zip");
        assert!(!command.output().expect("run").status.success());
        assert_eq!(left(), 0, "a refusing run left a file");
        // Interrupted while it lists an archive: an `unzip` shim marks its start,
        // then holds the run there.
        let shim = root.container().join("shim");
        std::fs::create_dir(&shim).expect("shim dir");
        let marker = root.container().join("listing");
        std::fs::write(
            shim.join("unzip"),
            format!("#!/bin/sh\n: > '{}'\nsleep 1\n", marker.display()),
        )
        .expect("shim");
        std::fs::set_permissions(
            shim.join("unzip"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .expect("chmod");
        let path = format!(
            "{}:{}",
            shim.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut child = command
            .env("PATH", path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn");
        while !marker.exists() && child.try_wait().expect("wait").is_none() {
            std::thread::yield_now();
        }
        assert_eq!(left(), 1, "the run is listing, so its file exists");
        let _ = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status();
        child.wait().expect("wait");
        assert_eq!(left(), 0, "an interrupted run left a file");
    }

    #[test]
    fn a_sum_file_with_no_sum_lines_is_named() {
        let Some(root) = packed("no-sums") else {
            return;
        };
        std::fs::write(root.join("dist/sha256.sum"), "not a sum\n\n").expect("sums");
        let (ok, stderr) = verify(&root);
        assert!(!ok);
        assert!(
            stderr.contains("sha256.sum: not a `<sha256> *<name>` line"),
            "{stderr}"
        );
        assert!(!stderr.contains("unbound variable"), "{stderr}");
        assert!(
            stderr.contains("problem(s) in dist"),
            "no summary: {stderr}"
        );
    }
}
