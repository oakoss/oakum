//! Workspace discovery for every command, and the one way to get a workspace
//! checked against the config's package selection.

use std::path::{Component, Path, PathBuf};

use oakum::discover::{
    discover_cargo, discover_npm, discover_pnpm, select_package_manager, DiscoverError, JsManager,
};
use oakum::plan::{CargoRoot, Package, PnpmRoot, Reading, Workspace};

use super::config::LoadedConfig;
use super::fs::{
    ambient_dangling, dangling_at, link_fault, read_resolved, resolve_capability_path,
    walked_fault, Absolute, LinkFault, UnfollowedLink,
};
use super::repository::Repository;
use super::CliError;

const NOTHING_TO_DISCOVER: &str = "no Cargo.toml or package.json found; nothing to discover";

/// What a Bun workspace's user needs beside a pnpm discovery error, which
/// otherwise points at pnpm files Bun never writes (okm-ef86 is Bun support).
fn bun_note(start: &Path, err: &DiscoverError) -> Option<String> {
    let lock = ["bun.lock", "bun.lockb"]
        .into_iter()
        .find(|name| start.join(name).is_file())?;
    let what = match err {
        DiscoverError::UnresolvedCatalog { .. } => {
            "oakum reads catalogs only from `pnpm-workspace.yaml`, not the `package.json` catalogs Bun uses"
        }
        DiscoverError::PnpmNotRunnable { .. } => {
            "oakum finds a Bun workspace's packages by running pnpm, so pnpm must be on PATH"
        }
        _ => return None,
    };
    Some(format!("; this is a Bun workspace (`{lock}`): {what}"))
}

/// The JavaScript workspace at `start`, read by the manager the repository
/// declares, with the label its errors carry; `Err` is a link npm or Yarn
/// would read outside the repository.
pub(super) fn discover_js(
    repo: &Repository,
    start: &Path,
    path: &Path,
) -> Result<(&'static str, Result<Workspace, DiscoverError>), CliError> {
    discover_js_by(repo, start, path).map(|(label, _, found)| (label, found))
}

/// What [`discover_js_by`] found: the label, the manager it chose (`None`
/// where it could not), and the workspace.
type JsDiscovery = (
    &'static str,
    Option<JsManager>,
    Result<Workspace, DiscoverError>,
);

/// [`discover_js`] with the manager it chose.
pub(super) fn discover_js_by(
    repo: &Repository,
    start: &Path,
    path: &Path,
) -> Result<JsDiscovery, CliError> {
    let manager = match select_js(repo, start, path)? {
        Ok(manager) => manager,
        Err(err) => return Ok(("package manager", None, Err(err))),
    };
    let (label, found) = discover_with(repo, start, path, manager)?;
    Ok((label, Some(manager), found))
}

fn discover_with(
    repo: &Repository,
    start: &Path,
    path: &Path,
    manager: JsManager,
) -> Result<(&'static str, Result<Workspace, DiscoverError>), CliError> {
    let (label, dialect) = match (manager, manager.dialect()) {
        (_, None) => return Ok(("pnpm", discover_pnpm(start, path))),
        (JsManager::Npm, Some(dialect)) => ("npm", dialect),
        (_, Some(dialect)) => ("yarn", dialect),
    };
    let reads = if label == "npm" {
        "npm reads the workspace's packages"
    } else {
        "Yarn reads the workspace's packages"
    };
    match discover_npm(start, path, dialect, &mut link_judge(repo, path, reads)) {
        Ok(workspace) => Ok((label, Ok(workspace))),
        Err(JsFault::Discover(err)) => Ok((label, Err(err))),
        Err(JsFault::Refused(refusal)) => Err(refusal),
    }
}

/// The manager that reads the JavaScript package at `start`, as discovery
/// chooses it; `Err` is a link out of the repository.
pub(super) fn select_js(
    repo: &Repository,
    start: &Path,
    path: &Path,
) -> Result<Result<JsManager, DiscoverError>, CliError> {
    let mut judge = link_judge(repo, path, "oakum reads it to choose the package manager");
    match select_package_manager(start, path, &mut judge) {
        Ok(manager) => Ok(Ok(manager)),
        Err(JsFault::Discover(err)) => Ok(Err(err)),
        Err(JsFault::Refused(refusal)) => Err(refusal),
    }
}

/// Refuses only a link out of the repository: the walk skips one to nothing,
/// as npm and Yarn skip it.
fn link_judge<'a>(
    repo: &'a Repository,
    path: &Path,
    reads: &'a str,
) -> impl FnMut(&Path) -> Result<(), JsFault> + 'a {
    let root = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    move |link: &Path| {
        let fault = link.strip_prefix(&root).ok().and_then(|relative| {
            walked_fault(repo.dir(), relative, Absolute::FollowedInside(repo.path()))
        });
        match fault {
            Some(fault @ LinkFault::Unfollowed(_)) => Err(JsFault::Refused(fault.refuse(reads))),
            _ => Ok(()),
        }
    }
}

/// What a JavaScript discovery stopped on: its own error, or a link the CLI
/// refused before it was read.
enum JsFault {
    Discover(DiscoverError),
    Refused(CliError),
}

impl From<DiscoverError> for JsFault {
    fn from(err: DiscoverError) -> Self {
        Self::Discover(err)
    }
}

/// The workspace with the config's `resolves-dependencies-at` applied,
/// refused when the config's `include` or `exclude` names a package it does
/// not have: a planner that skipped the check would plan over a selection the
/// config did not mean.
///
/// # Errors
///
/// Discovery, nothing to discover, or a selection the workspace cannot meet.
pub(super) fn discover_validated(
    repo: &Repository,
    config: &LoadedConfig,
) -> Result<Workspace, CliError> {
    let workspace = discover_workspace(repo)?;
    config.validate_workspace_selection(&workspace)?;
    super::release_state::apply_package_overrides(&workspace, config)
        .map_err(|err| CliError::new(err.to_string()))
}

/// Empty discovery is a typed miss (`Ok(None)`), not a string-matched error.
/// Hard failures (adapter errors, invalid workspace) remain `Err`. Unvalidated:
/// `migrate` reads it before any config exists.
pub(super) fn try_discover_workspace(
    repo: &Repository,
) -> Result<Option<Workspace>, Box<dyn std::error::Error>> {
    let path = repo.ambient_path()?;
    let mut packages = Vec::new();
    let mut errors = Vec::new();
    // Unverified only when no tool gave a real answer: a finding outranks a
    // look that did not happen.
    let mut unanswered = true;
    let cwd = super::repository::working_directory()?;
    refuse_unreadable_markers(repo, &cwd)?;

    let mut cargo_root = None;
    let mut pnpm_root = PnpmRoot::default();

    let cargo_dir = find_manifest_dir(&cwd, path, "Cargo.toml");
    if cargo_dir.is_some() || path.join("Cargo.toml").is_file() {
        let path = repo.ambient_path()?;
        let start = cargo_dir.as_deref().unwrap_or(path);
        match discover_cargo(start, path) {
            Ok(ws) => {
                if let Some(root) = ws.cargo_root() {
                    refuse_dangling_members(repo, &root.manifest(Reading::InPlace))?;
                }
                cargo_root = ws.cargo_root().cloned();
                packages.extend(ws.packages().cloned());
            }
            Err(err) => {
                if let Some(refusal) = unreadable_member_manifest(repo, start, &err) {
                    return Err(Box::new(refusal));
                }
                unanswered &= err.is_unverified();
                errors.push(format!("cargo: {err}"));
            }
        }
    }

    let pnpm_marker = js_marker(path) || find_manifest_dir(&cwd, path, "package.json").is_some();
    if pnpm_marker {
        let path = repo.ambient_path()?;
        let start = find_manifest_dir(&cwd, path, "package.json")
            .or_else(|| find_manifest_dir(&cwd, path, "pnpm-workspace.yaml"))
            .unwrap_or_else(|| path.to_path_buf());
        match discover_js(repo, &start, path)? {
            (_, Ok(ws)) => {
                pnpm_root = ws.pnpm_root().clone();
                packages.extend(ws.packages().cloned());
            }
            (label, Err(err)) if label != "pnpm" => {
                unanswered &= err.is_unverified();
                errors.push(format!("{label}: {err}"));
            }
            (_, Err(err)) => {
                if let Some(refusal) = unreadable_pnpm_manifest(repo, &start, &err) {
                    return Err(Box::new(refusal));
                }
                unanswered &= err.is_unverified();
                // From a member's directory, `start` is that member; the lockfile is above it.
                let bun_dir = find_manifest_dir(&start, path, "bun.lock")
                    .or_else(|| find_manifest_dir(&start, path, "bun.lockb"))
                    .unwrap_or_else(|| start.clone());
                let bun = bun_note(&bun_dir, &err).unwrap_or_default();
                errors.push(format!("pnpm: {err}{bun}"));
            }
        }
    }

    if !errors.is_empty() {
        let detail = format!("workspace discovery failed ({})", errors.join("; "));
        return Err(Box::new(if unanswered {
            CliError::unverified(format!("unverified: {detail}"))
        } else {
            CliError::new(detail)
        }));
    }

    let _ = repo.ambient_path()?;
    if packages.is_empty() {
        return Ok(None);
    }
    Ok(Some(workspace_from_discovered(
        packages, cargo_root, pnpm_root,
    )?))
}

fn workspace_from_discovered(
    packages: Vec<Package>,
    cargo_root: Option<CargoRoot>,
    pnpm_root: PnpmRoot,
) -> Result<Workspace, CliError> {
    let workspace = Workspace::new(packages)
        .and_then(|workspace| workspace.with_pnpm_root(pnpm_root))
        .map_err(|err| CliError::new(err.to_string()))?;
    Ok(match cargo_root {
        Some(root) => workspace.with_cargo_root(root),
        None => workspace,
    })
}

fn discover_workspace(repo: &Repository) -> Result<Workspace, CliError> {
    match try_discover_workspace(repo)? {
        Some(workspace) => Ok(workspace),
        None => Err(CliError::new(NOTHING_TO_DISCOVER)),
    }
}

/// Where [`try_discover_workspace`] runs cargo from, relative to `root` with
/// `/` separators; empty for the repository root.
pub(super) fn cargo_start(root: &Path) -> Result<String, CliError> {
    let cwd = super::repository::working_directory()?;
    let Some(dir) = find_manifest_dir(&cwd, root, "Cargo.toml") else {
        return Ok(String::new());
    };
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    Ok(dir.strip_prefix(&root).map_or_default(|relative| {
        relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    }))
}

/// A manifest the walk up from `cwd` reaches as a link it cannot follow is
/// not an absent one: refused when it links to nothing, unverified otherwise.
pub(super) fn refuse_unreadable_markers(repo: &Repository, cwd: &Path) -> Result<(), CliError> {
    let root = std::fs::canonicalize(repo.path()).unwrap_or_else(|_| repo.path().to_path_buf());
    let root_listed = root.join("pnpm-workspace.yaml").is_file();
    // Under a pnpm workspace file a `package.json` is one package, not the
    // marker, and a released one is the tags look's to refuse (ADR-0043).
    // Discovery reads that file at the root only, so a nested one lists the
    // packages below it, not the `package.json` beside it.
    let listed = |dir: &Path| {
        let mut above = dir.to_path_buf();
        root_listed
            || std::iter::from_fn(|| {
                (!same_walk_stop(&above, &root) && above.pop()).then(|| above.clone())
            })
            .any(|ancestor| ancestor.join("pnpm-workspace.yaml").is_file())
    };
    for name in ["Cargo.toml", "package.json", "pnpm-workspace.yaml"] {
        let mut dir = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let mut climbing_past_a_member = false;
        loop {
            let candidate = dir.join(name);
            let needed = std::fs::symlink_metadata(&candidate).is_ok_and(|meta| meta.is_symlink())
                && !(name == "package.json" && listed(&dir));
            let relative = candidate.strip_prefix(&root).ok().filter(|_| needed);
            // Before the file is taken: cargo and pnpm read one outside the
            // repository, which `version` then cannot write through.
            if let Some(relative) = relative {
                let fault = dangling_at(repo.dir(), relative).or_else(|| {
                    walked_fault(repo.dir(), relative, Absolute::FollowedInside(repo.path()))
                });
                // cargo skips a manifest that names nothing and reads the
                // next one, so only a link with nothing past it hides the
                // workspace.
                let names_nothing = matches!(
                    fault,
                    Some(
                        LinkFault::Dangling { .. }
                            | LinkFault::Unfollowed(UnfollowedLink::Loop { .. })
                    )
                ) || std::fs::metadata(&candidate).is_err_and(|err| {
                    matches!(
                        err.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    )
                });
                let skipped = name == "Cargo.toml"
                    && names_nothing
                    && (climbing_past_a_member || manifest_above(&dir, &root));
                if let Some(fault) = fault.filter(|_| !skipped) {
                    return Err(fault.refuse("oakum looks for the workspace"));
                }
                // A walk that stopped short is a look that did not finish.
                match resolve_capability_path(repo.dir(), repo.path(), relative) {
                    Err(err) if err.is_unverified() && !skipped => return Err(err),
                    _ => {}
                }
            }
            if candidate.is_file() {
                // cargo climbs past a member's manifest to its workspace root.
                if name != "Cargo.toml" || names_its_workspace(&candidate) {
                    break;
                }
                climbing_past_a_member = true;
            }
            if same_walk_stop(&dir, &root) || !dir.pop() {
                break;
            }
        }
    }
    Ok(())
}

/// pnpm's complaint about a `package.json` it could not read names none when
/// it lists projects, so after that failure the workspace's own manifests are
/// judged: the first loop, link to nothing or link out of the repository is
/// refused; else the first manifest or directory that cannot be read is a look
/// that did not finish; with neither, pnpm's text stands.
fn unreadable_pnpm_manifest(
    repo: &Repository,
    start: &Path,
    err: &DiscoverError,
) -> Option<CliError> {
    let (DiscoverError::PnpmRoot { message, .. } | DiscoverError::PnpmList { message, .. }) = err
    else {
        return None;
    };
    if !message.contains("ERR_PNPM_CLI_PREFIX_IO_ERROR")
        && !message.contains("ERR_PNPM_PACKAGE_MANIFEST_IO_ERROR")
    {
        return None;
    }
    let ambient = repo.ambient_path().ok()?;
    let workspace = find_manifest_dir(start, ambient, "pnpm-workspace.yaml")
        .unwrap_or_else(|| start.to_path_buf());
    let root = std::fs::canonicalize(ambient).ok()?;
    let workspace = std::fs::canonicalize(workspace).ok()?;
    let shown = |path: &Path| path.strip_prefix(&root).ok().map(Path::to_path_buf);
    let scan = workspace_manifests(&workspace);
    let refused = scan.links.iter().find_map(|link| {
        let relative = shown(link)?;
        let fault = dangling_at(repo.dir(), &relative).or_else(|| {
            walked_fault(repo.dir(), &relative, Absolute::FollowedInside(repo.path()))
        })?;
        Some(fault.refuse("pnpm reads the workspace's projects"))
    });
    // pnpm names none and oakum does not match its globs, so every candidate
    // is named, manifests first: the one pnpm stopped on is among them. A
    // link is opened only once it is known to stay inside the repository.
    refused.or_else(|| {
        let unread: Vec<String> = scan
            .manifests
            .into_iter()
            .filter(|path| shown(path).is_some())
            .filter_map(|path| unopened(&path).map(|err| (path, err)))
            .chain(scan.unread_dirs)
            .filter_map(|(path, err)| Some(format!("`{}`: {err}", shown(&path)?.display())))
            .collect();
        (!unread.is_empty()).then(|| {
            CliError::unverified(format!("unverified: failed to read {}", unread.join("; ")))
        })
    })
}

/// Below a workspace directory, in name order: each `package.json`, those
/// that are links, and each directory that could not be listed.
struct WorkspaceManifests {
    manifests: Vec<PathBuf>,
    links: Vec<PathBuf>,
    unread_dirs: Vec<(PathBuf, std::io::Error)>,
}

/// Why `manifest` does not open; `None` when it does, or names nothing,
/// which the link refusal covers. Only a regular file is opened: a FIFO
/// would block.
fn unopened(manifest: &Path) -> Option<std::io::Error> {
    match std::fs::metadata(manifest) {
        Ok(meta) if meta.is_file() => std::fs::File::open(manifest).err(),
        Ok(_) => None,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => Some(err),
    }
}

/// Folder links are not followed, and `node_modules` and `.git` are not
/// entered.
fn workspace_manifests(dir: &Path) -> WorkspaceManifests {
    let mut scan = WorkspaceManifests {
        links: Vec::new(),
        manifests: Vec::new(),
        unread_dirs: Vec::new(),
    };
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                scan.unread_dirs.push((dir, err));
                continue;
            }
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries.into_iter().rev() {
            let name = entry.file_name();
            // A type that cannot be told, where a directory may be listed but
            // not entered, leaves the manifest for `unopened` to judge.
            let kind = entry.file_type().ok();
            if name == "package.json" && !kind.is_some_and(|kind| kind.is_dir()) {
                if kind.is_some_and(|kind| kind.is_symlink()) {
                    scan.links.push(entry.path());
                }
                scan.manifests.push(entry.path());
            } else if kind.is_some_and(|kind| kind.is_dir())
                && name != "node_modules"
                && name != ".git"
            {
                pending.push(entry.path());
            }
        }
    }
    scan.links.sort();
    scan.manifests.sort();
    scan.unread_dirs.sort_by(|(a, _), (b, _)| a.cmp(b));
    scan
}

/// Whether a `Cargo.toml` cargo would read stands above `dir`, up to `root`.
fn manifest_above(dir: &Path, root: &Path) -> bool {
    let mut up = dir.to_path_buf();
    while !same_walk_stop(&up, root) && up.pop() {
        if up.join("Cargo.toml").is_file() {
            return true;
        }
    }
    false
}

/// Whether the manifest at `path` is a workspace root, or names one with
/// `package.workspace`; one oakum cannot read or parse ends the climb too, as
/// cargo stops on it.
fn names_its_workspace(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .is_none_or(|table| {
            table.contains_key("workspace")
                || table
                    .get("package")
                    .is_some_and(|package| package.get("workspace").is_some())
        })
}

/// cargo leaves out a `members` entry that names no directory and exits 0, so
/// a literal entry is checked here, through the filesystem as cargo reads it.
/// A glob entry is not: oakum does not expand cargo's globs.
fn refuse_dangling_members(repo: &Repository, manifest: &str) -> Result<(), CliError> {
    let unread = |err: &dyn std::fmt::Display| {
        CliError::unverified(format!(
            "unverified: failed to read the workspace's members in `{manifest}`: {err}"
        ))
    };
    let ambient = repo.ambient_path()?;
    let text = std::fs::read_to_string(ambient.join(manifest)).map_err(|err| unread(&err))?;
    let table = text.parse::<toml::Table>().map_err(|err| unread(&err))?;
    let base = Path::new(manifest)
        .parent()
        .map_or_default(Path::to_path_buf);
    let members = table
        .get("workspace")
        .and_then(|workspace| workspace.get("members"))
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .filter(|member| !member.contains(['*', '?', '[']));
    for member in members {
        let relative = folded(&base.join(member));
        let shown = relative.display();
        match std::fs::metadata(ambient.join(&relative)) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(CliError::new(format!(
                    "`{shown}` is not a directory, where cargo reads the workspace's members: name the member's directory, or remove the entry"
                )));
            }
            Err(err) => {
                let fault = dangling_at(repo.dir(), &relative)
                    .or_else(|| ambient_dangling(&ambient.join(&relative), &relative))
                    .or_else(|| {
                        link_fault(
                            repo.dir(),
                            &relative,
                            Absolute::FollowedInside(repo.path()),
                            &err,
                        )
                        .filter(|fault| matches!(fault, LinkFault::Unfollowed(_)))
                    });
                return Err(match fault {
                    Some(fault) => fault.refuse(&reader(&fault, "the workspace's members")),
                    None => CliError::unverified(format!(
                        "unverified: failed to read the workspace member `{shown}`: {err}"
                    )),
                });
            }
        }
    }
    Ok(())
}

/// Who reads `what` where `fault` stands: cargo met a link to nothing there,
/// and oakum will not follow the other kind.
fn reader(fault: &LinkFault, what: &str) -> String {
    match fault {
        LinkFault::Dangling { .. } => format!("cargo reads {what}"),
        LinkFault::Unfollowed(_) => format!("oakum reads {what}"),
    }
}

/// A literal `[workspace] members` entry of `manifest` that runs through a
/// link cargo follows out of the repository or fails on.
fn unfollowed_member(repo: &Repository, manifest: &Path) -> Option<CliError> {
    let text = read_resolved(repo.dir(), manifest).ok()?.text()?;
    let table = text.parse::<toml::Table>().ok()?;
    let members = table.get("workspace")?.get("members")?.as_array()?;
    let base = manifest.parent().map_or_default(Path::to_path_buf);
    members
        .iter()
        .filter_map(toml::Value::as_str)
        .filter(|member| !member.contains(['*', '?', '[']))
        .find_map(|member| {
            let fault = walked_fault(
                repo.dir(),
                &folded(&base.join(member)),
                Absolute::FollowedInside(repo.path()),
            )
            .filter(|fault| matches!(fault, LinkFault::Unfollowed(_)))?;
            Some(fault.refuse("oakum reads the workspace's members"))
        })
}

/// The manifest of the cargo workspace `start` is in, relative to the
/// repository: the nearest above it with a `[workspace]` table, as cargo looks.
/// `None` past a manifest that is not a file oakum can read and parse: which
/// workspace cargo was in is then unknown.
fn workspace_manifest(repo: &Repository, start: &Path) -> Option<PathBuf> {
    let root = std::fs::canonicalize(repo.ambient_path().ok()?).ok()?;
    let mut dir = std::fs::canonicalize(start).ok()?;
    loop {
        let manifest = dir.join("Cargo.toml");
        match std::fs::metadata(&manifest) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            // A FIFO would block the read.
            Ok(meta) if meta.is_file() => {
                let text = std::fs::read_to_string(&manifest).ok()?;
                let table = text.parse::<toml::Table>().ok()?;
                if table.contains_key("workspace") {
                    return manifest.strip_prefix(&root).ok().map(Path::to_path_buf);
                }
                // `package.workspace` names the root, and oakum does not follow it.
                if table
                    .get("package")
                    .is_some_and(|package| package.get("workspace").is_some())
                {
                    return None;
                }
            }
            _ => return None,
        }
        if same_walk_stop(&dir, &root) || !dir.pop() {
            return None;
        }
    }
}

/// cargo folds `.` and `..` in a member path as text, before following links;
/// a `..` with no name left to cancel stays.
fn folded(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// cargo's complaint names the manifest it could not read, but not why.
/// Judged as cargo sees it: a path that opens, or a plain file that is
/// absent, leaves cargo's text standing; a link to nothing is refused, and
/// anything else that does not open is unverified.
pub(super) fn unreadable_member_manifest(
    repo: &Repository,
    start: &Path,
    err: &DiscoverError,
) -> Option<CliError> {
    if let Some(manifest) = workspace_manifest(repo, start) {
        // cargo lists no members when its only one links to nothing.
        match refuse_dangling_members(repo, &manifest.to_string_lossy()) {
            Err(refusal) if !refusal.is_unverified() => return Some(refusal),
            _ => {}
        }
        if let Some(refusal) = unfollowed_member(repo, &manifest) {
            return Some(refusal);
        }
    }
    let DiscoverError::CargoMetadata { message, .. } = err else {
        return None;
    };
    let root = std::fs::canonicalize(repo.path()).ok()?;
    message.split('`').skip(1).step_by(2).find_map(|quoted| {
        let path = Path::new(quoted);
        if !path.is_absolute() || path.file_name()? != "Cargo.toml" {
            return None;
        }
        let unopened = std::fs::File::open(path).err()?;
        let is_link = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink());
        if !is_link && unopened.kind() == std::io::ErrorKind::NotFound {
            return None;
        }
        let parent = std::fs::canonicalize(path.parent()?).ok()?;
        let Ok(inside) = parent.strip_prefix(&root) else {
            // Outside the repository, so named as cargo quoted it.
            return Some(CliError::unverified(format!(
                "unverified: failed to read `{}`: {unopened}",
                path.display()
            )));
        };
        let relative = inside.join("Cargo.toml");
        if let Some(fault) = link_fault(
            repo.dir(),
            &relative,
            Absolute::FollowedInside(repo.path()),
            &unopened,
        ) {
            return Some(fault.refuse(&reader(&fault, "a workspace member's manifest")));
        }
        Some(CliError::unverified(format!(
            "unverified: failed to read `{}`: {unopened}",
            relative.display()
        )))
    })
}

/// Whether `root` holds a JavaScript workspace's marker. A `package.json`
/// that is a directory counts, so discovery refuses it as npm does rather
/// than finding nothing to read; a FIFO is left to the install-pin look.
fn js_marker(root: &Path) -> bool {
    let manifest = root.join("package.json");
    root.join("pnpm-workspace.yaml").is_file() || manifest.is_file() || manifest.is_dir()
}

fn find_manifest_dir(start: &Path, stop: &Path, file_name: &str) -> Option<PathBuf> {
    let mut dir = std::fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    let stop = std::fs::canonicalize(stop).unwrap_or_else(|_| stop.to_path_buf());
    loop {
        if dir.join(file_name).is_file() {
            return Some(dir);
        }
        if same_walk_stop(&dir, &stop) || !dir.pop() {
            return None;
        }
    }
}

/// `Path` equality is structural: `C:\repo` and `\\?\C:\repo` are not equal,
/// so a walk that stops only on `==` continues into an ancestor cargo
/// workspace. Canonicalize when the path exists; also treat Windows
/// drive/UNC spellings as one identity.
fn same_walk_stop(dir: &Path, stop: &Path) -> bool {
    dir == stop || same_windows_spelling(dir, stop)
}

#[cfg(any(windows, test))]
fn same_windows_spelling(dir: &Path, stop: &Path) -> bool {
    let a = super::fs::normalized_windows_path(dir);
    let b = super::fs::normalized_windows_path(stop);
    windows_abs(&a) && a.eq_ignore_ascii_case(&b)
}

#[cfg(not(any(windows, test)))]
fn same_windows_spelling(_: &Path, _: &Path) -> bool {
    false
}

#[cfg(any(windows, test))]
fn windows_abs(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || path.starts_with(r"\\")
}

#[cfg(test)]
mod tests {
    use oakum::plan::{
        CargoRoot, Ecosystem, Package, PackageId, PackageManager, PnpmRoot, ResolvesDependenciesAt,
        Workspace,
    };
    use semver::Version;

    use super::{bun_note, workspace_from_discovered};
    use crate::test_fixture::Fixture;
    use oakum::discover::DiscoverError;

    /// Above a member cargo skips a manifest that names nothing and takes the
    /// member as its own root, so the link is no refusal; without a member
    /// below, that link was the workspace. Run without cargo, whose climb on
    /// CI would leave the fixture for oakum's own checkout.
    #[cfg(unix)]
    #[test]
    fn a_manifest_link_to_nothing_above_a_member_is_skipped() {
        for target in ["nowhere.toml", "../nowhere-outside.toml"] {
            let root = Fixture::new("workspace", "skip-above-member");
            std::fs::create_dir(root.join(".git")).expect("git marker");
            std::fs::create_dir_all(root.join("crates/a")).expect("member");
            std::fs::write(
                root.join("crates/a/Cargo.toml"),
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\n",
            )
            .expect("plain member");
            std::os::unix::fs::symlink(target, root.join("Cargo.toml")).expect("link");
            let repo = super::super::repository::discover_from(&root).expect("repository");

            let from_member = super::refuse_unreadable_markers(&repo, &root.join("crates/a"));
            let from_root = super::refuse_unreadable_markers(&repo, &root);

            assert!(from_member.is_ok(), "{target}: {:?}", from_member.err());
            let refused = from_root.expect_err("nothing below the link");
            assert!(
                refused.to_string().contains("`Cargo.toml`"),
                "{target}: {refused}"
            );
        }
    }

    fn catalog_miss() -> DiscoverError {
        DiscoverError::UnresolvedCatalog {
            package: String::from("@x/core"),
            dependency: String::from("zod"),
            catalog_name: None,
            path: None,
        }
    }

    fn no_pnpm() -> DiscoverError {
        DiscoverError::PnpmNotRunnable {
            source: std::io::Error::from(std::io::ErrorKind::NotFound),
        }
    }

    #[test]
    fn a_bun_lockfile_explains_the_errors_a_bun_workspace_meets() {
        let dir = Fixture::new("workspace", "bun-note");
        assert_eq!(bun_note(&dir, &catalog_miss()), None, "no Bun lockfile");
        std::fs::write(dir.join("bun.lock"), "{}").expect("bun.lock");
        let catalog = bun_note(&dir, &catalog_miss()).expect("a catalog note");
        assert!(catalog.contains("Bun workspace (`bun.lock`)"), "{catalog}");
        assert!(catalog.contains("pnpm-workspace.yaml"), "{catalog}");
        let pnpm = bun_note(&dir, &no_pnpm()).expect("a missing-pnpm note");
        assert!(pnpm.contains("pnpm must be on PATH"), "{pnpm}");
        let other = DiscoverError::PnpmList {
            status: None,
            message: String::from("boom"),
        };
        assert_eq!(bun_note(&dir, &other), None, "other errors stand alone");
    }

    fn pkg(ecosystem: Ecosystem, name: &str) -> Package {
        Package::new(
            PackageId::new(ecosystem, name),
            Version::new(0, 1, 0),
            ResolvesDependenciesAt::Install,
            true,
            vec![],
        )
    }

    #[test]
    fn cargo_and_pnpm_merge_keeps_both_discovery_paths() {
        let pnpm = Workspace::new([pkg(Ecosystem::Npm, "app")])
            .expect("pnpm")
            .with_catalog_file("js/pnpm-workspace.yaml")
            .with_pnpm_lock_dir("js");
        let workspace = workspace_from_discovered(
            vec![pkg(Ecosystem::Cargo, "core"), pkg(Ecosystem::Npm, "app")],
            Some(
                CargoRoot::new("rust")
                    .with_linked("rust/Cargo.toml".into(), "locks/Cargo.lock".into()),
            ),
            pnpm.pnpm_root().clone(),
        )
        .expect("merge");
        assert_eq!(
            workspace.lock(PackageManager::Cargo).map(|lock| lock.dir()),
            Some("rust")
        );
        assert_eq!(
            workspace
                .lock(PackageManager::Cargo)
                .map(|lock| lock.read_path()),
            Some("locks/Cargo.lock".into())
        );
        assert_eq!(workspace.catalog_file(), Some("js/pnpm-workspace.yaml"));
        assert_eq!(
            workspace.lock(PackageManager::Pnpm).map(|lock| lock.dir()),
            Some("js")
        );
    }

    #[test]
    fn merge_without_paths_leaves_them_none() {
        let workspace = workspace_from_discovered(
            vec![pkg(Ecosystem::Cargo, "core")],
            None,
            PnpmRoot::default(),
        )
        .expect("merge");
        assert_eq!(
            workspace.lock(PackageManager::Cargo).map(|lock| lock.dir()),
            None
        );
        assert_eq!(workspace.catalog_file(), None);
        assert_eq!(
            workspace.lock(PackageManager::Pnpm).map(|lock| lock.dir()),
            None
        );
    }

    #[test]
    fn a_member_path_folds_only_the_dot_dots_a_name_cancels() {
        use std::path::Path;
        for (path, want) in [
            ("crates/l/../c", "crates/c"),
            ("ws/./crates/c", "ws/crates/c"),
            ("../../x", "../../x"),
            ("ws/../../../x", "../../x"),
            ("../../top/r/crates/c", "../../top/r/crates/c"),
        ] {
            assert_eq!(super::folded(Path::new(path)), Path::new(want), "{path}");
        }
    }

    #[test]
    fn verbatim_and_plain_windows_paths_are_the_same_walk_stop() {
        use std::path::Path;
        assert!(super::same_walk_stop(
            Path::new(r"C:\a\oakum\oakum\target\tmp\pin-npm"),
            Path::new(r"\\?\C:\a\oakum\oakum\target\tmp\pin-npm"),
        ));
        assert!(super::same_walk_stop(
            Path::new(r"C:\Repo"),
            Path::new(r"\\?\c:\repo"),
        ));
        assert!(!super::same_walk_stop(
            Path::new("/Repo"),
            Path::new("/repo")
        ));
        assert!(!super::same_walk_stop(
            Path::new(r"C:\a\oakum\oakum"),
            Path::new(r"\\?\C:\a\oakum\oakum\target\tmp\pin-npm"),
        ));
    }

    #[test]
    fn find_manifest_dir_does_not_walk_past_a_verbatim_stop() {
        use std::path::Path;
        let start = Path::new(r"C:\a\oakum\oakum\target\tmp\pin-npm");
        let stop = Path::new(r"\\?\C:\a\oakum\oakum\target\tmp\pin-npm");
        assert_eq!(super::find_manifest_dir(start, stop, "Cargo.toml"), None);
    }

    #[test]
    fn find_manifest_dir_stops_at_the_root_below_a_parent_workspace() {
        let repo = crate::test_fixture::Fixture::new("workspace", "nested-repo");
        std::fs::write(repo.container().join("Cargo.toml"), "[workspace]\n").unwrap();
        let start = repo.join("sub");
        std::fs::create_dir(&start).unwrap();
        assert_eq!(super::find_manifest_dir(&start, &repo, "Cargo.toml"), None);
    }
}
