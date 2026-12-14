//! A pnpm workspace's root files compared: its catalogs and its
//! `pnpm-lock.yaml`.

use std::collections::{BTreeMap, BTreeSet};

use oakum::manifest::{changed_catalog_entries, runtime_catalog_uses, PnpmLockSides};
use oakum::plan::{Bounds, Ecosystem, PackageId, PackageManager, Workspace};
use oakum::state::Through;

use super::super::dependency_updates::manifest_path;
use super::super::git::{Commit, Git};
use super::super::CliError;
use super::LockedEntry;

pub(super) fn lock_reach(
    git: &Git,
    workspace: &Workspace,
    base: &Commit,
    changed: &[String],
    head: impl Fn(&[&str]) -> Result<Vec<Option<String>>, CliError>,
) -> Result<BTreeMap<PackageId, BTreeSet<LockedEntry>>, CliError> {
    let Some(lock) = workspace.lock(PackageManager::Pnpm) else {
        return Ok(BTreeMap::new());
    };
    let (dir, path) = (lock.dir(), lock.read_path());
    if !changed.contains(&path) {
        return Ok(BTreeMap::new());
    }
    let base_text = git.blobs_or_absent(base, &[&path])?.pop().flatten();
    let head_text = head(&[&path])?.pop().flatten();
    let unparsed = |side: &str, err: String| {
        CliError::unverified(format!(
            "unverified: `{path}` does not parse at the {side} of the comparison, so which entries it changed is unknown: {err}"
        ))
    };
    let sides = PnpmLockSides::parse(base_text.as_deref(), head_text.as_deref())
        .map_err(|(side, err)| unparsed(side, err))?;
    let members: BTreeMap<String, &PackageId> = workspace
        .packages()
        .filter(|package| package.manager() == lock.manager())
        .map(|package| (lock.importer(package.manifest_dir()), package.id()))
        .collect();
    let projects: BTreeMap<String, &str> = workspace
        .pass_through()
        .iter()
        .map(|project| (lock.importer(&project.dir), project.id.name.as_str()))
        .collect();
    let links = sides.links(dir);
    let mut out: BTreeMap<PackageId, BTreeSet<LockedEntry>> = BTreeMap::new();
    for (importer, names) in sides.reach() {
        let project = projects.get(&importer).map(|name| (*name).to_owned());
        for (member, via) in links.reaching(&importer, &members) {
            out.entry(member.clone())
                .or_default()
                .extend(names.iter().map(|name| LockedEntry {
                    file: path.clone(),
                    importer: importer.clone(),
                    via: via.clone(),
                    project: project.clone(),
                    name: name.clone(),
                }));
        }
    }
    Ok(out)
}

/// The npm members whose runtime dependencies take a catalog entry that moved.
/// An entry that installs one workspace package on both sides, by its key or
/// an `npm:` alias, and whose new range is its old one retargeted at that
/// package's version, is the pin `version` writes, so it reaches nothing.
pub(super) fn catalog_reach(
    git: &Git,
    workspace: &Workspace,
    base: &Commit,
    changed: &[String],
    head: impl Fn(&[&str]) -> Result<Vec<Option<String>>, CliError>,
) -> Result<BTreeMap<PackageId, BTreeSet<Through>>, CliError> {
    let Some(path) = workspace
        .catalog_file()
        .filter(|path| changed.iter().any(|changed| changed == path))
    else {
        return Ok(BTreeMap::new());
    };
    let base_text = git.blobs_or_absent(base, &[path])?.pop().flatten();
    // A project with no version takes catalog entries as a package does.
    let (members, manifests): (Vec<&PackageId>, Vec<String>) = workspace
        .packages()
        .filter(|package| package.id().ecosystem == Ecosystem::Npm)
        .map(|package| (package.id(), package.manifest_path()))
        .chain(
            workspace
                .pass_through()
                .iter()
                .filter_map(|project| Some((&project.id, manifest_path(workspace, &project.id)?))),
        )
        .unzip();
    let wanted: Vec<&str> = std::iter::once(path)
        .chain(manifests.iter().map(String::as_str))
        .collect();
    let texts = head(&wanted)?;
    let (head_text, manifest_texts) = texts.split_first().unwrap_or((&None, &[]));
    let mut moved = changed_catalog_entries(base_text.as_deref(), head_text.as_deref())
        .map_err(|(side, err)| {
            CliError::unverified(format!(
                "unverified: `{path}` does not parse at the {side} of the comparison, so which catalog entries it changed is unknown: {err}"
            ))
        })?;
    moved.retain(|_, repinned| {
        !repinned.as_ref().is_some_and(|pin| {
            workspace
                .get(&PackageId::new(Ecosystem::Npm, pin.package.clone()))
                .is_some_and(|member| {
                    Bounds::from_npm_text(&pin.from).is_ok_and(|bounds| {
                        bounds.retargeted(member.version()).as_deref() == Some(pin.to.as_str())
                    })
                })
        })
    });
    let mut out: BTreeMap<PackageId, BTreeSet<Through>> = BTreeMap::new();
    if moved.is_empty() {
        return Ok(out);
    }
    for ((id, manifest), text) in members.iter().zip(&manifests).zip(manifest_texts) {
        let Some(text) = text else {
            continue;
        };
        let uses = runtime_catalog_uses(text).map_err(|err| {
            CliError::unverified(format!(
                "unverified: `{manifest}` does not parse, so which catalog entries it takes is unknown: {err}"
            ))
        })?;
        let reasons: BTreeSet<Through> = uses
            .iter()
            .filter(|entry| moved.contains_key(*entry))
            .map(|(_, name)| Through {
                file: path.to_owned(),
                name: name.clone(),
            })
            .collect();
        if !reasons.is_empty() {
            out.insert((*id).clone(), reasons);
        }
    }
    Ok(out)
}
