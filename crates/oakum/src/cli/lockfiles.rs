//! `check`'s and `status`'s lockfiles look: the specifiers `pnpm-lock.yaml`
//! records for each workspace project and catalog entry, and the dependencies
//! a Yarn 2+ `yarn.lock` records for each project, against what the manifests
//! declare. Reads only; the installer's install is named, never run.

use std::path::Path;

use oakum::manifest::{
    npm_installed, npm_lock_agrees, pnpm_installed, pnpm_lock_drift, yarn_installed,
    yarn_lock_drift, Installed, PnpmLockDrift, PnpmManifest, YarnLockDrift, YarnManifest,
};
use oakum::plan::{JsLock, LockFile, PackageManager, Workspace};
use oakum::state::LockfileFindings;

use super::fs::{read_followed_text, repo_path_display};
use super::repository::Repository;
use super::verdict::{LookReport, Refusal};
use super::CliError;

/// The workspace's JavaScript lockfile, compared by its installer's rules;
/// says nothing without one, or for an installer it does not compare.
pub(super) fn evaluate_lockfiles(repo: &Repository, workspace: &Workspace) -> LookReport {
    let report = match workspace.js_lock() {
        Some((JsLock::Pnpm, _)) => pnpm_lock_report(repo, workspace),
        Some((JsLock::YarnBerry, lock)) => yarn_lock_report(repo, workspace, &lock),
        Some((JsLock::Npm | JsLock::YarnClassic, _)) | None => Ok(LookReport::default()),
    };
    report.unwrap_or_else(|refusal| LookReport::refusing(vec![Refusal::bare(refusal)]))
}

/// A lockfile oakum compares, as read: where it sits, how it is shown, and
/// its text.
struct ReadLock<'a> {
    dir: &'a str,
    shown: String,
    text: String,
}

/// `lock`'s text, `None` when the file is not there.
fn read_lock<'a>(repo: &Repository, lock: &LockFile<'a>) -> Result<Option<ReadLock<'a>>, CliError> {
    let path = Path::new(&lock.path()).to_path_buf();
    Ok(
        read_followed_text(repo.dir(), repo.path(), &path)?.map(|text| ReadLock {
            dir: lock.dir(),
            shown: repo_path_display(&path),
            text,
        }),
    )
}

/// Each compared project's `package.json`, keyed as `lock` files it.
fn project_manifests(
    repo: &Repository,
    workspace: &Workspace,
    lock: &ReadLock<'_>,
) -> Result<Vec<(String, String)>, CliError> {
    let shown = &lock.shown;
    let mut texts = Vec::new();
    for dir in compared_projects(workspace, lock.dir) {
        let manifest = Path::new(dir).join("package.json");
        let text = read_followed_text(repo.dir(), repo.path(), &manifest)?.ok_or_else(|| {
            CliError::unverified(format!(
                "unverified: `{shown}` not compared: `{}` is missing",
                repo_path_display(&manifest)
            ))
        })?;
        texts.push((PackageManager::Pnpm.importer_key(lock.dir, dir), text));
    }
    Ok(texts)
}

/// The Yarn 2+ lockfile against each project's manifest.
fn yarn_drift(
    repo: &Repository,
    workspace: &Workspace,
    lock: &ReadLock<'_>,
) -> Result<YarnLockDrift, CliError> {
    let shown = &lock.shown;
    let texts = project_manifests(repo, workspace, lock)?;
    let manifests: Vec<YarnManifest<'_>> = texts
        .iter()
        .map(|(dir, text)| YarnManifest { dir, text })
        .collect();
    yarn_lock_drift(&lock.text, &manifests)
        .map_err(|why| CliError::unverified(format!("unverified: `{shown}`: {why}")))
}

fn yarn_lock_report(
    repo: &Repository,
    workspace: &Workspace,
    lock: &LockFile<'_>,
) -> Result<LookReport, CliError> {
    let Some(lock) = read_lock(repo, lock)? else {
        return Ok(LookReport::default());
    };
    let shown = &lock.shown;
    let drift = yarn_drift(repo, workspace, &lock)?;
    let mut refusals = Vec::new();
    if !drift.drifted.is_empty() {
        refusals.push(Refusal {
            error: CliError::new(format!(
                "`{shown}` has drifted from {} manifest entr{}; {}",
                drift.drifted.len(),
                plural(drift.drifted.len()),
                install_fix(JsLock::YarnBerry, lock.dir)
            )),
            lines: drift.drifted,
        });
    }
    let mut lines = Vec::new();
    if drift.skipped > 0 {
        lines.push(format!(
            "lockfiles: `{shown}` compared workspace dependencies; {} entr{} under a protocol oakum has not measured skipped",
            drift.skipped,
            plural(drift.skipped)
        ));
    }
    Ok(LookReport {
        lines,
        ..LookReport::refusing(refusals)
    })
}

/// `None` without a pnpm workspace or without its lockfile.
fn read_pnpm_lock<'a>(
    repo: &Repository,
    workspace: &'a Workspace,
) -> Result<Option<ReadLock<'a>>, CliError> {
    match workspace.lock(PackageManager::Pnpm) {
        Some(lock) => read_lock(repo, &lock),
        None => Ok(None),
    }
}

/// The lockfile against the projects pnpm lists today, not every importer it
/// kept.
fn drift(
    repo: &Repository,
    workspace: &Workspace,
    lock: &ReadLock<'_>,
) -> Result<PnpmLockDrift, CliError> {
    let manifests: Vec<PnpmManifest> = compared_projects(workspace, lock.dir)
        .into_iter()
        .map(|dir| PnpmManifest {
            importer: PackageManager::Pnpm.importer_key(lock.dir, dir),
            text: read_followed_text(
                repo.dir(),
                repo.path(),
                &Path::new(dir).join("package.json"),
            )
            .map_err(|err| err.detail()),
        })
        .collect();
    let workspace_file = read_followed_text(
        repo.dir(),
        repo.path(),
        &Path::new(lock.dir).join("pnpm-workspace.yaml"),
    )?;
    pnpm_lock_drift(&lock.text, lock.dir, &manifests, workspace_file.as_deref())
        .map_err(|why| CliError::unverified(format!("unverified: `{}`: {why}", lock.shown)))
}

/// The lockfile's projects whose manifest oakum does not read: their importers
/// go uncompared, said rather than counted as drift, so `check`'s exit holds.
fn not_read(workspace: &Workspace, lock_dir: &str) -> Vec<String> {
    workspace
        .unread_manifests()
        .iter()
        .filter(|path| lock_dir.is_empty() || path.starts_with(&format!("{lock_dir}/")))
        .map(|path| {
            format!("`{path}`: oakum does not read it; a `package.json` in its place lets it")
        })
        .collect()
}

fn compared_projects<'a>(workspace: &'a Workspace, lock_dir: &'a str) -> Vec<&'a str> {
    let mut dirs: Vec<&str> = vec![lock_dir];
    for project in workspace.pnpm_projects() {
        if !dirs.contains(&project.as_str()) {
            dirs.push(project);
        }
    }
    dirs
}

pub(super) fn install_fix(lock: JsLock, lock_dir: &str) -> String {
    let install = lock.install();
    if lock_dir.is_empty() {
        format!("run `{install}` to update it")
    } else {
        format!("run `{install}` in `{lock_dir}` to update it")
    }
}

fn pnpm_lock_report(repo: &Repository, workspace: &Workspace) -> Result<LookReport, CliError> {
    let Some(lock) = read_pnpm_lock(repo, workspace)? else {
        return Ok(LookReport::default());
    };
    let shown = &lock.shown;
    let drift = drift(repo, workspace, &lock)?;
    let mut refusals = Vec::new();
    if !drift.drifted.is_empty() {
        refusals.push(Refusal {
            error: CliError::new(format!(
                "`{shown}` has drifted from {} manifest or catalog entr{}; {}",
                drift.drifted.len(),
                plural(drift.drifted.len()),
                install_fix(JsLock::Pnpm, lock.dir)
            )),
            lines: drift.drifted.iter().map(ToString::to_string).collect(),
        });
    }
    if !drift.unread.is_empty() {
        refusals.push(Refusal {
            error: CliError::unverified(format!(
                "unverified: {} `{shown}` entr{} could not be compared",
                drift.unread.len(),
                plural(drift.unread.len())
            )),
            lines: drift.unread,
        });
    }
    // A clean comparison stays silent; a skip is said, so it never reads as compared.
    let mut lines = Vec::new();
    if drift.skipped > 0 {
        lines.push(format!(
            "lockfiles: `{shown}` compared importer and catalog specifiers; {} entr{} under overrides, ignoredOptionalDependencies, packageExtensions or an undeclared `runtime:` entry skipped",
            drift.skipped,
            plural(drift.skipped)
        ));
    }
    for entry in not_read(workspace, lock.dir) {
        lines.push(format!("lockfiles: `{shown}` not compared for {entry}"));
    }
    Ok(LookReport {
        lines,
        ..LookReport::refusing(refusals)
    })
}

/// What the lockfiles look found, in its words, for whichever lockfile it
/// compares; empty for one it does not compare (npm's, Yarn 1's) or none.
///
/// # Errors
///
/// The comparison could not run, as the lockfiles look says it, with the
/// lockfile when it was found.
pub(super) fn js_findings(
    repo: &Repository,
    workspace: &Workspace,
) -> Result<LockFindings, (Option<String>, CliError)> {
    let none = |kind: JsLock| LockFindings {
        fix: install_fix(kind, ""),
        entries: "manifest",
        found: LockfileFindings::default(),
    };
    let (kind, lock) = match workspace.js_lock() {
        Some((kind @ (JsLock::Pnpm | JsLock::YarnBerry), lock)) => (kind, lock),
        Some((kind, _)) => return Ok(none(kind)),
        None => return Ok(none(JsLock::Pnpm)),
    };
    let shown = repo_path_display(Path::new(&lock.path()));
    let Some(read) = read_lock(repo, &lock).map_err(|err| (Some(shown), err))? else {
        return Ok(none(kind));
    };
    let failed = |err| (Some(read.shown.clone()), err);
    let (entries, unread, drifted) = if kind == JsLock::Pnpm {
        let drift = drift(repo, workspace, &read).map_err(failed)?;
        let mut unread = drift.unread;
        unread.extend(not_read(workspace, read.dir));
        let drifted = drift.drifted.iter().map(ToString::to_string).collect();
        ("manifest or catalog", unread, drifted)
    } else {
        let drift = yarn_drift(repo, workspace, &read).map_err(failed)?;
        ("manifest", Vec::new(), drift.drifted)
    };
    Ok(LockFindings {
        fix: install_fix(kind, read.dir),
        entries,
        found: LockfileFindings {
            lockfile: Some(read.shown),
            unread,
            drifted,
        },
    })
}

/// `check`'s fix for the lockfile's drift, what its entries are compared
/// with, and what it found.
pub(super) struct LockFindings {
    pub(super) fix: String,
    pub(super) entries: &'static str,
    pub(super) found: LockfileFindings,
}

/// How the workspace's lockfile resolves each `(manifest dir, key)`, read only
/// from a lockfile that agrees with the manifests; `Err` says why it was not
/// read.
pub(super) fn js_installs(
    repo: &Repository,
    workspace: &Workspace,
    wanted: &[(&str, &str)],
) -> Result<Vec<Installed>, String> {
    let Some((kind, lock)) = workspace.js_lock() else {
        return Err(String::from("there is no JavaScript workspace root"));
    };
    if kind == JsLock::YarnClassic {
        return Err(String::from(
            "a Yarn 1 `yarn.lock` records no workspace project, so oakum cannot tell a linked dependency from a fetched one",
        ));
    }
    let read = match kind {
        JsLock::Npm => kind.written().iter().find_map(|name| {
            let path = Path::new(lock.dir()).join(name);
            read_followed_text(repo.dir(), repo.path(), &path)
                .transpose()
                .map(|text| {
                    text.map(|text| ReadLock {
                        dir: lock.dir(),
                        shown: repo_path_display(&path),
                        text,
                    })
                })
        }),
        _ => read_lock(repo, &lock).transpose(),
    };
    let lock = read
        .transpose()
        .map_err(|err| err.detail())?
        .ok_or_else(|| {
            format!(
                "there is no `{}`; run `{}` to write one",
                kind.name(),
                kind.install()
            )
        })?;
    let shown = &lock.shown;
    let disagrees = || {
        format!(
            "`{shown}` does not agree with the manifests; {}",
            install_fix(kind, lock.dir)
        )
    };
    match kind {
        JsLock::Pnpm => {
            let drift = drift(repo, workspace, &lock).map_err(|err| err.detail())?;
            if !drift.drifted.is_empty() || !drift.unread.is_empty() {
                return Err(disagrees());
            }
        }
        JsLock::YarnBerry => {
            if !yarn_drift(repo, workspace, &lock)
                .map_err(|err| err.detail())?
                .drifted
                .is_empty()
            {
                return Err(disagrees());
            }
        }
        JsLock::Npm => {
            let manifests =
                project_manifests(repo, workspace, &lock).map_err(|err| err.detail())?;
            let projects: Vec<(&str, &str)> = manifests
                .iter()
                .map(|(dir, text)| (dir.as_str(), text.as_str()))
                .collect();
            if !npm_lock_agrees(&lock.text, &projects).map_err(|why| format!("`{shown}`: {why}"))? {
                return Err(disagrees());
            }
        }
        JsLock::YarnClassic => {}
    }
    let wanted: Vec<(String, &str)> = wanted
        .iter()
        .map(|&(dir, key)| (PackageManager::Pnpm.importer_key(lock.dir, dir), key))
        .collect();
    let wanted: Vec<(&str, &str)> = wanted
        .iter()
        .map(|(importer, key)| (importer.as_str(), *key))
        .collect();
    match kind {
        JsLock::Pnpm => pnpm_installed(&lock.text, &wanted),
        JsLock::YarnBerry => yarn_installed(&lock.text, &wanted),
        JsLock::Npm | JsLock::YarnClassic => npm_installed(&lock.text, &wanted),
    }
    .map_err(|why| format!("`{shown}`: {why}"))
}

fn plural(count: usize) -> &'static str {
    if count == 1 {
        "y"
    } else {
        "ies"
    }
}
