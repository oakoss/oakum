//! `check`'s lockfiles look: the specifiers `pnpm-lock.yaml` records for each
//! workspace project and catalog entry, and the dependencies a Yarn 2+
//! `yarn.lock` records for each project, against what the manifests declare.
//! Reads only; `pnpm install` or `yarn install` is named, never run.

use std::path::Path;

use oakum::manifest::{
    pnpm_installed, pnpm_lock_drift, yarn_lock_drift, PnpmInstalled, PnpmLockDrift, PnpmManifest,
    YarnManifest,
};
use oakum::plan::{JsLock, LockFile, PackageManager, Workspace};
use oakum::state::LockfileFindings;

use super::fs::{read_followed_text, repo_path_display};
use super::repository::Repository;
use super::verdict::{LookReport, Refusal};
use super::CliError;

const PNPM_LOCK: &str = PackageManager::Pnpm.lock_name();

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

fn yarn_lock_report(
    repo: &Repository,
    workspace: &Workspace,
    lock: &LockFile<'_>,
) -> Result<LookReport, CliError> {
    let path = Path::new(&lock.path()).to_path_buf();
    let Some(text) = read_followed_text(repo.dir(), repo.path(), &path)? else {
        return Ok(LookReport::default());
    };
    let shown = repo_path_display(&path);
    let lock_dir = lock.dir();
    let mut texts = Vec::new();
    for dir in compared_projects(workspace, lock_dir) {
        let manifest = Path::new(dir).join("package.json");
        let text = read_followed_text(repo.dir(), repo.path(), &manifest)?.ok_or_else(|| {
            CliError::unverified(format!(
                "unverified: `{shown}` not compared: `{}` is missing",
                repo_path_display(&manifest)
            ))
        })?;
        texts.push((lock.importer(dir), text));
    }
    let manifests: Vec<YarnManifest<'_>> = texts
        .iter()
        .map(|(dir, text)| YarnManifest { dir, text })
        .collect();
    let drift = yarn_lock_drift(&text, &manifests)
        .map_err(|why| CliError::unverified(format!("unverified: `{shown}`: {why}")))?;
    let mut refusals = Vec::new();
    if !drift.drifted.is_empty() {
        refusals.push(Refusal {
            error: CliError::new(format!(
                "`{shown}` has drifted from {} manifest entr{}; {}",
                drift.drifted.len(),
                plural(drift.drifted.len()),
                install_fix(JsLock::YarnBerry, lock_dir)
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

struct PnpmLock<'a> {
    dir: &'a str,
    shown: String,
    text: String,
}

/// `None` without a pnpm workspace or without its lockfile.
fn read_pnpm_lock<'a>(
    repo: &Repository,
    workspace: &'a Workspace,
) -> Result<Option<PnpmLock<'a>>, CliError> {
    let Some(lock) = workspace.lock(PackageManager::Pnpm) else {
        return Ok(None);
    };
    let path = Path::new(&lock.path()).to_path_buf();
    Ok(
        read_followed_text(repo.dir(), repo.path(), &path)?.map(|text| PnpmLock {
            dir: lock.dir(),
            shown: repo_path_display(&path),
            text,
        }),
    )
}

/// The lockfile against the projects pnpm lists today, not every importer it
/// kept.
fn drift(
    repo: &Repository,
    workspace: &Workspace,
    lock: &PnpmLock<'_>,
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

/// The lock's directory first, then each project the installer lists.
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

/// What the lockfiles look found, in its words; empty without a pnpm
/// workspace or its lockfile.
///
/// # Errors
///
/// The comparison could not run, as the lockfiles look says it, with the
/// lockfile when it was found.
pub(super) fn pnpm_findings(
    repo: &Repository,
    workspace: &Workspace,
) -> Result<PnpmFindings, (Option<String>, CliError)> {
    let Some(lock) = read_pnpm_lock(repo, workspace).map_err(|err| (None, err))? else {
        return Ok(PnpmFindings {
            fix: install_fix(JsLock::Pnpm, ""),
            found: LockfileFindings::default(),
        });
    };
    let drift = drift(repo, workspace, &lock).map_err(|err| (Some(lock.shown.clone()), err))?;
    let mut unread = drift.unread;
    unread.extend(not_read(workspace, lock.dir));
    Ok(PnpmFindings {
        fix: install_fix(JsLock::Pnpm, lock.dir),
        found: LockfileFindings {
            lockfile: Some(lock.shown),
            unread,
            drifted: drift.drifted.iter().map(ToString::to_string).collect(),
        },
    })
}

/// `check`'s fix for the lockfile's drift, and what it found.
pub(super) struct PnpmFindings {
    pub(super) fix: String,
    pub(super) found: LockfileFindings,
}

/// What pnpm installed for each `(manifest dir, key)`, read only from a
/// lockfile that agrees with the manifests; `Err` says why it was not read.
pub(super) fn pnpm_installs(
    repo: &Repository,
    workspace: &Workspace,
    wanted: &[(&str, &str)],
) -> Result<Vec<PnpmInstalled>, String> {
    let lock = read_pnpm_lock(repo, workspace)
        .map_err(|err| err.detail())?
        .ok_or_else(|| format!("there is no `{PNPM_LOCK}`; run `pnpm install` to write one"))?;
    let shown = &lock.shown;
    let drift = drift(repo, workspace, &lock).map_err(|err| err.detail())?;
    if !drift.drifted.is_empty() || !drift.unread.is_empty() {
        return Err(format!(
            "`{shown}` does not agree with the manifests; {}",
            install_fix(JsLock::Pnpm, lock.dir)
        ));
    }
    let wanted: Vec<(String, &str)> = wanted
        .iter()
        .map(|&(dir, key)| (PackageManager::Pnpm.importer_key(lock.dir, dir), key))
        .collect();
    let wanted: Vec<(&str, &str)> = wanted
        .iter()
        .map(|(importer, key)| (importer.as_str(), *key))
        .collect();
    pnpm_installed(&lock.text, &wanted).map_err(|why| format!("`{shown}`: {why}"))
}

fn plural(count: usize) -> &'static str {
    if count == 1 {
        "y"
    } else {
        "ies"
    }
}
