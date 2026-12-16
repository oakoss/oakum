//! How every command answers a link fault at every file oakum reads: one row
//! per site, fault and command, with the exit code and the first line that
//! names the problem. It asserts nothing; a change to how readers classify a
//! path diffs two runs of it, one per binary:
//!
//! ```text
//! OAKUM_MATRIX_BIN=<old binary> OAKUM_MATRIX_OUT=before.tsv \
//!   cargo test --test it link_matrix -- --ignored
//! OAKUM_MATRIX_OUT=after.tsv cargo test --test it link_matrix -- --ignored
//! diff before.tsv after.tsv
//! ```
//!
//! Without `OAKUM_MATRIX_BIN` it runs the binary under test.
//! `OAKUM_MATRIX_FAULTS=none,loop` keeps only those faults.

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{symlink, PermissionsExt};
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;

#[cfg(unix)]
use crate::support::fixture::{commit, git, git_env, git_repo, Fixture};
#[cfg(unix)]
use crate::support::repo_files::{pin_oakum, write_config};

#[derive(Clone, Copy)]
enum Kind {
    Cargo,
    Pnpm,
}

/// Each path oakum reads, with the fixture it lives in.
const SITES: &[(Kind, &str)] = &[
    (Kind::Cargo, ".changeset"),
    (Kind::Cargo, ".changeset/_config.toml"),
    (Kind::Cargo, ".changeset/fix.md"),
    (Kind::Cargo, ".github"),
    (Kind::Cargo, ".github/workflows"),
    (Kind::Cargo, ".github/workflows/release.yml"),
    (Kind::Cargo, "Cargo.toml"),
    (Kind::Cargo, "a/Cargo.toml"),
    (Kind::Cargo, "a"),
    (Kind::Cargo, "Cargo.lock"),
    (Kind::Cargo, "a/CHANGELOG.md"),
    (Kind::Cargo, "b/CHANGELOG.md"),
    (Kind::Cargo, "notes.md"),
    (Kind::Cargo, "a/extra.json"),
    (Kind::Cargo, ".github/actions/setup/action.yml"),
    (Kind::Cargo, ".mise.toml"),
    (Kind::Cargo, ".changeset/_schema.json"),
    (Kind::Cargo, "release-notes.md"),
    (Kind::Pnpm, "pnpm-workspace.yaml"),
    (Kind::Pnpm, "package.json"),
    (Kind::Pnpm, "packages/a/package.json"),
];

const FAULTS: &[&str] = &[
    "relative-in",
    "dangling",
    "through-file",
    "loop",
    "escape",
    "absolute-in",
    "absolute-out",
    "absolute-gone",
    "unreadable",
    // A working link to the site's directory, then the fault behind it.
    "via-rel:loop",
    "via-rel:dangling",
    "via-rel:unreadable",
    "via-abs:loop",
    "via-abs:dangling",
    "via-abs:unreadable",
    // A target whose `..` climbs out as text but stays inside once a
    // directory link on the way is followed.
    "updown",
    "updown-unreadable",
];

const COMMANDS: &[&[&str]] = &[
    &["check"],
    &["status"],
    &["version"],
    &["add", "--packages", "a:patch", "--message", "matrix"],
    &["init"],
    &["migrate", "--yes"],
    &["upgrade"],
    &["version", "--notes-file", "release-notes.md"],
];

#[cfg(unix)]
const WORKERS: usize = 8;

/// A name listed twice would print its rows twice, and a diff of two runs
/// would read the repeat as a change.
#[test]
fn every_site_fault_and_command_is_listed_once() {
    let sites: Vec<&str> = SITES.iter().map(|&(_, site)| site).collect();
    for (name, listed) in [("site", sites.as_slice()), ("fault", FAULTS)] {
        let unique: std::collections::BTreeSet<_> = listed.iter().collect();
        assert_eq!(unique.len(), listed.len(), "a {name} is listed twice");
    }
    let commands: std::collections::BTreeSet<_> = COMMANDS.iter().collect();
    assert_eq!(commands.len(), COMMANDS.len(), "a command is listed twice");
}

#[cfg(unix)]
#[test]
#[ignore = "a measurement: run with --ignored and diff two binaries' output"]
fn link_matrix() {
    let only = std::env::var("OAKUM_MATRIX_FAULTS").ok();
    let mut jobs = Vec::new();
    for &(kind, site) in SITES {
        for &fault in std::iter::once(&"none").chain(FAULTS).filter(|fault| {
            only.as_deref()
                .is_none_or(|only| only.split(',').any(|kept| kept == **fault))
        }) {
            if fault.starts_with("via-") && !site.contains('/') {
                continue;
            }
            for &command in COMMANDS {
                jobs.push((kind, site, fault, command));
            }
        }
    }
    let rows = std::sync::Mutex::new(Vec::new());
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(&(kind, site, fault, command)) = jobs.get(at) else {
                    break;
                };
                let row = run(at, kind, site, fault, command);
                rows.lock().unwrap().push((at, row));
            });
        }
    });
    let mut rows = rows.into_inner().unwrap();
    rows.sort_by_key(|(at, _)| *at);
    let table = rows
        .into_iter()
        .map(|(_, row)| row + "\n")
        .collect::<String>();
    match std::env::var_os("OAKUM_MATRIX_OUT") {
        Some(out) => fs::write(out, table).expect("matrix out"),
        None => print!("{table}"),
    }
}

#[cfg(unix)]
fn run(at: usize, kind: Kind, site: &str, fault: &str, command: &[&str]) -> String {
    let root = git_repo("link-matrix", &format!("m{at}"));
    match kind {
        Kind::Cargo => cargo_fixture(&root),
        Kind::Pnpm => pnpm_fixture(&root),
    }
    let (via, inner) = fault
        .split_once(':')
        .map_or((None, fault), |(via, inner)| (Some(via), inner));
    if let Some(via) = via {
        reroute_parent(&root, site, via);
    }
    match inner {
        "none" | "unreadable" => {}
        "updown" | "updown-unreadable" => updown(&root, site),
        other => plant(&root, site, other),
    }
    commit(&root, "init");
    for tag in ["a@0.1.0", "b@0.1.0"] {
        git(&root, &["tag", "-a", tag, "-m", tag]);
    }
    let restore =
        matches!(inner, "unreadable" | "updown-unreadable").then(|| unreadable(&root.join(site)));
    let bin = std::env::var_os("OAKUM_MATRIX_BIN")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_oakum")), PathBuf::from);
    let mut child = Command::new(bin);
    git_env(&mut child, &root)
        .env("GITHUB_API_URL", "http://127.0.0.1:1")
        .current_dir(&*root)
        .args(command);
    let out = child.output().expect("oakum");
    if let Some((path, mode)) = restore {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("restore mode");
    }
    let code = out
        .status
        .code()
        .map_or_else(|| String::from("signal"), |code| code.to_string());
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let blocked = if stdout.contains("Blocked") {
        " blocked"
    } else {
        ""
    };
    let said = stderr
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .replace(&root.container().display().to_string(), "<C>");
    format!(
        "{}\t{site}\t{fault}\t{}\t{code}{blocked}\t{said}",
        match kind {
            Kind::Cargo => "cargo",
            Kind::Pnpm => "pnpm",
        },
        command[0],
    )
}

/// Two released members `a` and `b`, a bump file for `a`, a template file,
/// an extra file and an install pin.
#[cfg(unix)]
fn cargo_fixture(root: &Fixture) {
    write(
        root,
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\"]\n",
    );
    write(
        root,
        "Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"b\"\nversion = \"0.1.0\"\n",
    );
    for name in ["a", "b"] {
        write(
            root,
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        );
        write(root, &format!("{name}/src/lib.rs"), "");
        write(
            root,
            &format!("{name}/CHANGELOG.md"),
            "# Changelog\n\n## 0.1.0\n\n- first\n",
        );
    }
    write(root, "a/extra.json", "{\n  \"version\": \"0.1.0\"\n}\n");
    write(root, "notes.md", "## {{ version }}\n\n{{ notes }}\n");
    write(root, "README", "a regular file\n");
    write_config(
        root,
        "template = { file = \"notes.md\" }\n\n[[packages.a.extra-files]]\npath = \"extra.json\"\nformat = \"json\"\nkey = \"version\"\n",
    );
    write(root, ".changeset/fix.md", "---\na: patch\n---\n\nfix\n");
    write(
        root,
        ".changeset/_schema.json",
        &oakum::config::schema_json(),
    );
    write(
        root,
        ".github/actions/setup/action.yml",
        "runs:\n  using: composite\n  steps: []\n",
    );
    write(root, ".mise.toml", "[tools]\n");
    write(root, "release-notes.md", "notes\n");
    pin_oakum(root);
}

/// The same shape as a pnpm workspace.
#[cfg(unix)]
fn pnpm_fixture(root: &Fixture) {
    write(
        root,
        "package.json",
        "{\n  \"name\": \"root\",\n  \"private\": true\n}\n",
    );
    write(root, "pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    for name in ["a", "b"] {
        write(
            root,
            &format!("packages/{name}/package.json"),
            &format!("{{\n  \"name\": \"{name}\",\n  \"version\": \"0.1.0\"\n}}\n"),
        );
        write(
            root,
            &format!("packages/{name}/CHANGELOG.md"),
            "# Changelog\n\n## 0.1.0\n\n- first\n",
        );
    }
    write(root, "README", "a regular file\n");
    write(root, "release-notes.md", "notes\n");
    write_config(root, "");
    write(root, ".changeset/fix.md", "---\na: patch\n---\n\nfix\n");
    pin_oakum(root);
}

#[cfg(unix)]
fn write(root: &Path, path: &str, body: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    fs::write(path, body).expect("write");
}

/// Moves what stands at `site` aside and puts a link of kind `fault` there.
#[cfg(unix)]
fn plant(root: &Fixture, site: &str, fault: &str) {
    let at = root.join(site);
    let flat = site.replace('/', "_");
    let inside = root.join("real").join(&flat);
    let outside = root.container().join("outside").join(&flat);
    fs::create_dir_all(inside.parent().expect("real")).expect("real dir");
    fs::create_dir_all(outside.parent().expect("outside")).expect("outside dir");
    copy(&at, &outside);
    fs::rename(&at, &inside).expect("move aside");
    let up = "../".repeat(Path::new(site).components().count() - 1);
    let target = match fault {
        "relative-in" => PathBuf::from(format!("{up}real/{flat}")),
        "dangling" => PathBuf::from("gone"),
        "through-file" => PathBuf::from(format!("{up}README/x")),
        "loop" => PathBuf::from(Path::new(site).file_name().expect("name")),
        "escape" => PathBuf::from(format!("{up}../outside/{flat}")),
        "absolute-in" => inside,
        "absolute-out" => outside,
        "absolute-gone" => PathBuf::from(format!("/nonexistent-oakum-matrix/{flat}")),
        other => panic!("unknown fault {other}"),
    };
    symlink(target, at).expect("link");
}

/// Moves the site's directory aside and links it back, relative or absolute.
#[cfg(unix)]
fn reroute_parent(root: &Fixture, site: &str, via: &str) {
    let parent = Path::new(site).parent().expect("a site with a directory");
    let flat = parent.to_string_lossy().replace('/', "_");
    let moved = root.join("real-dirs").join(&flat);
    fs::create_dir_all(root.join("real-dirs")).expect("real-dirs");
    fs::rename(root.join(parent), &moved).expect("move the directory aside");
    let target = match via {
        "via-rel" => PathBuf::from(format!(
            "{}real-dirs/{flat}",
            "../".repeat(parent.components().count() - 1)
        )),
        "via-abs" => moved,
        other => panic!("unknown route {other}"),
    };
    symlink(target, root.join(parent)).expect("directory link");
}

/// Links the site through `ud-deep`, a link to `ud/a/b`, then three `..`
/// back to the root: out of the repository as text, inside once followed.
#[cfg(unix)]
fn updown(root: &Fixture, site: &str) {
    fs::create_dir_all(root.join("ud/a/b")).expect("ud");
    symlink("ud/a/b", root.join("ud-deep")).expect("ud-deep");
    let at = root.join(site);
    let flat = site.replace('/', "_");
    fs::create_dir_all(root.join("real")).expect("real dir");
    fs::rename(&at, root.join("real").join(&flat)).expect("move aside");
    let up = "../".repeat(Path::new(site).components().count() - 1);
    symlink(format!("{up}ud-deep/../../../real/{flat}"), at).expect("link");
}

#[cfg(unix)]
fn copy(from: &Path, to: &Path) {
    if from.is_dir() {
        fs::create_dir_all(to).expect("copy dir");
        for entry in fs::read_dir(from).expect("read dir") {
            let entry = entry.expect("entry");
            copy(&entry.path(), &to.join(entry.file_name()));
        }
    } else {
        fs::copy(from, to).expect("copy file");
    }
}

/// Removes every permission from `path`, returning its mode to restore.
#[cfg(unix)]
fn unreadable(path: &Path) -> (PathBuf, u32) {
    let mode = fs::metadata(path).expect("mode").permissions().mode();
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).expect("chmod");
    (path.to_path_buf(), mode)
}
