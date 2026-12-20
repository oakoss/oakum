//! What `version` writes to the files package managers own: the dependency
//! pins in a workspace root or catalog, each member's manifest, and each
//! lockfile, planned in that order by [`ManagerWrites::plan`].

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use cap_std::fs::Dir;
use oakum::manifest::{
    collect_inherited_pins, needs_cargo_members, retarget_cargo_lock, retarget_npm_lock,
    retarget_pnpm_lock, retarget_yarn_lock, rewrite_collected_pins, rewrite_dependencies,
    CargoLockBump, InheritedError, InheritedSources, NpmProjectChange, PnpmCatalogChange,
    PnpmCatalogRef, PnpmImporterChange, YarnProjectChange,
};
use oakum::plan::{
    DeclaredRange, JsLock, LockFile, Package, PackageId, PackageManager, Plan, Workspace,
};
use oakum::state::BlockedReason;
use semver::Version;

use super::fs::repo_path_display;
use super::refusals::{Refusals, Stop};
use super::write_set::{read_planned, read_text, PlannedWrite, WriteSet};
use super::CliError;

/// A file as read: its repository-relative path and its text.
type Opened = (PathBuf, String);

/// A lockfile's write, beside a line for each entry it left.
type LockWrite = (PlannedWrite, Vec<String>);

/// What [`ManagerWrites::plan`] returns.
pub(super) struct ManagerNotes {
    pub(super) anchor_notes: Vec<String>,
    pub(super) lockfile_left: Vec<String>,
}

pub(super) struct Bump {
    pub(super) from: Version,
    pub(super) to: Version,
}

pub(super) struct ManagerWrites<'a> {
    dir: &'a Dir,
    workspace: &'a Workspace,
    bumps: BTreeMap<PackageId, Bump>,
    new_versions: BTreeMap<PackageId, Version>,
}

impl<'a> ManagerWrites<'a> {
    pub(super) fn new(dir: &'a Dir, workspace: &'a Workspace, plan: &Plan) -> Self {
        let bumps = plan
            .changes()
            .values()
            .map(|change| {
                let bump = Bump {
                    from: change.from().clone(),
                    to: change.to().clone(),
                };
                (change.id().clone(), bump)
            })
            .collect();
        Self::with_bumps(dir, workspace, bumps)
    }

    pub(super) fn with_bumps(
        dir: &'a Dir,
        workspace: &'a Workspace,
        bumps: BTreeMap<PackageId, Bump>,
    ) -> Self {
        let new_versions = bumps
            .iter()
            .map(|(id, bump)| (id.clone(), bump.to.clone()))
            .collect();
        Self {
            dir,
            workspace,
            bumps,
            new_versions,
        }
    }

    /// Pins, then members, then `extras`, then lockfiles: each step reads
    /// what the ones before it planned.
    pub(super) fn plan(
        self,
        write_set: &mut WriteSet,
        refusals: &mut Refusals,
        extras: impl FnOnce(&mut WriteSet, &mut Refusals) -> Result<(), Stop>,
    ) -> Result<ManagerNotes, Stop> {
        let anchor_notes = self.pins(write_set, refusals)?;
        self.members(write_set, refusals)?;
        extras(write_set, refusals)?;
        let lockfile_left = self.locks(write_set, refusals)?;
        Ok(ManagerNotes {
            anchor_notes,
            lockfile_left,
        })
    }

    /// The pins a Cargo `[workspace.dependencies]` table or a pnpm catalog
    /// holds for a bumped package. Returns a line for each thing a catalog
    /// rewrite does past a pin through a YAML anchor.
    fn pins(&self, write_set: &mut WriteSet, refusals: &mut Refusals) -> Result<Vec<String>, Stop> {
        Ok(refusals
            .keep((BlockedReason::Manifest, None), self.plan_pins(write_set))?
            .unwrap_or_default())
    }

    /// Each member a bump moves or a retarget reaches, one refusal per
    /// member, with every inheritor of a shared version refused once.
    fn members(&self, write_set: &mut WriteSet, refusals: &mut Refusals) -> Result<(), Stop> {
        if self.new_versions.is_empty() {
            return Ok(());
        }
        let mut inheritors_refused = false;
        for package in self.workspace.packages() {
            let bump = self.bumps.get(package.id());
            let retargets = package
                .dependencies()
                .iter()
                .any(|dep| self.new_versions.contains_key(&dep.on_id()));
            if bump.is_none() && !retargets {
                continue;
            }
            refusals.keep(
                (BlockedReason::Manifest, Some(package.id())),
                self.plan_member(write_set, package, bump, retargets, &mut inheritors_refused),
            )?;
        }
        Ok(())
    }

    /// Each manager's lockfile, after every write that can change a
    /// manifest or catalog. Returns one line per lockfile entry left for
    /// the manager's own install to finish.
    fn locks(
        &self,
        write_set: &mut WriteSet,
        refusals: &mut Refusals,
    ) -> Result<Vec<String>, Stop> {
        let mut left = Vec::new();
        for manager in PackageManager::ALL {
            let planned = match manager {
                PackageManager::Cargo => self.plan_cargo_lock(),
                PackageManager::Pnpm => self.plan_js_lock(write_set),
            };
            let Some((write, entries_left)) = refusals
                .keep((BlockedReason::Lockfile, None), planned)?
                .flatten()
            else {
                continue;
            };
            write_set.extend([write]);
            left.extend(entries_left);
        }
        Ok(left)
    }

    fn bumps_of(&self, manager: PackageManager) -> impl Iterator<Item = (&PackageId, &Bump)> {
        self.bumps.iter().filter(move |(id, _)| {
            self.workspace
                .get(id)
                .is_some_and(|package| package.manager() == manager)
        })
    }

    fn plan_pins(
        &self,
        write_set: &mut WriteSet,
    ) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        if self.new_versions.is_empty() {
            return Ok(Vec::new());
        }
        let mut member_texts = BTreeMap::new();
        if needs_cargo_members(self.workspace, &self.new_versions) {
            for id in self.new_versions.keys() {
                for (dependent, _) in self.workspace.dependents(id) {
                    if dependent.manager() != PackageManager::Cargo
                        || member_texts.contains_key(dependent.id())
                    {
                        continue;
                    }
                    let path = PathBuf::from(dependent.manifest_path());
                    member_texts.insert(dependent.id().clone(), self.pin_source(write_set, &path)?);
                }
            }
        }
        let members: BTreeMap<_, _> = member_texts
            .iter()
            .map(|(id, text)| (id.clone(), text.as_str()))
            .collect();

        let pins = collect_inherited_pins(self.workspace, &self.new_versions, &members)
            .map_err(|err| self.pin_err(err, None, None))?;
        let workspace_file = match self.workspace.cargo_root_manifest() {
            Some(path) if pins.needs_workspace() => {
                let path = PathBuf::from(path);
                let text = self.pin_source(write_set, &path)?;
                Some((path, text))
            }
            _ => None,
        };
        let catalog = match self.workspace.catalog_file() {
            Some(path) if pins.needs_catalog() => {
                let path = PathBuf::from(path);
                let text = self.pin_source(write_set, &path)?;
                Some((path, text))
            }
            _ => None,
        };
        let rewritten = rewrite_collected_pins(
            &pins,
            InheritedSources {
                workspace_toml: text_of(workspace_file.as_ref()),
                catalog: text_of(catalog.as_ref()),
            },
        )
        .map_err(|err| self.pin_err(err, workspace_file.as_ref(), catalog.as_ref()))?;

        for (opened, next) in [
            (workspace_file.as_ref(), rewritten.workspace_toml()),
            (catalog.as_ref(), rewritten.catalog()),
        ] {
            // A rewrite only touches a file it was handed.
            if let (Some((path, original)), Some(next)) = (opened, next) {
                write_set.extend([PlannedWrite::new(path.clone(), original.clone(), next)]);
            }
        }
        Ok(match &catalog {
            Some((path, _)) => rewritten
                .anchor_notes()
                .iter()
                .map(|note| format!("{}: {note}", repo_path_display(path)))
                .collect(),
            None => Vec::new(),
        })
    }

    /// A file the pins read: as planned so far, else as it sits, a missing
    /// one refused rather than created.
    fn pin_source(
        &self,
        write_set: &WriteSet,
        path: &Path,
    ) -> Result<String, Box<dyn std::error::Error>> {
        if let Some(write) = write_set.planned(path) {
            return Ok(write.next().to_owned());
        }
        read_text(self.dir, path)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} is missing", repo_path_display(path)),
            )
            .into()
        })
    }

    fn pin_err(
        &self,
        err: InheritedError,
        workspace_file: Option<&Opened>,
        catalog: Option<&Opened>,
    ) -> Box<dyn std::error::Error> {
        let member_path = match &err {
            InheritedError::Member { package, .. } | InheritedError::MissingMember(package) => self
                .workspace
                .get(package)
                .map(|member| PathBuf::from(member.manifest_path())),
            _ => None,
        };
        let path = match &err {
            InheritedError::Rewrite(_) | InheritedError::MissingWorkspaceToml => {
                workspace_file.map(|(path, _)| path.as_path())
            }
            InheritedError::CatalogYaml(_) | InheritedError::MissingCatalogFile => {
                catalog.map(|(path, _)| path.as_path())
            }
            InheritedError::Member { .. } | InheritedError::MissingMember(_) => {
                member_path.as_deref()
            }
            InheritedError::ConflictingPin { .. } | InheritedError::NotRetargetable { .. } => None,
        };
        match path {
            Some(path) => format!("{}: {err}", repo_path_display(path)).into(),
            None => err.into(),
        }
    }

    fn plan_member(
        &self,
        write_set: &mut WriteSet,
        package: &Package,
        bump: Option<&Bump>,
        retargets: bool,
        inheritors_refused: &mut bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let path = PathBuf::from(package.manifest_path());
        let (original, mut next) = write_set.source_text(self.dir, &path)?;
        if let Some(bump) = bump {
            if package
                .manager()
                .inherits_version(&next)
                .map_err(|err| format!("{}: {err}", repo_path_display(&path)))?
            {
                // Every inheritor checks the same set, so one refusal covers them all.
                if *inheritors_refused {
                    return Ok(());
                }
                if let Err(err) = self.ensure_inheritors_are_planned(write_set, &bump.to) {
                    *inheritors_refused = true;
                    return Err(err);
                }
                next = self.plan_root_version(write_set, package, &path, next, bump)?;
            } else {
                next = package
                    .manager()
                    .bump_version(&next, &bump.to)
                    .map_err(|err| format!("{}: {err}", repo_path_display(&path)))?;
            }
        }
        if retargets {
            next = rewrite_dependencies(
                package.id().ecosystem,
                &next,
                package.dependencies(),
                &self.new_versions,
            )
            .map_err(|err| -> Box<dyn std::error::Error> {
                format!("{}: {err}", repo_path_display(&path)).into()
            })?;
        }
        write_set.put_write(path, original, next);
        Ok(())
    }

    /// The root an inheriting member takes its version from, moved; when the
    /// member is that root, its own next text carries the move.
    fn plan_root_version(
        &self,
        write_set: &mut WriteSet,
        package: &Package,
        member_path: &Path,
        member_next: String,
        bump: &Bump,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let path = PathBuf::from(self.workspace.cargo_root_manifest().ok_or_else(|| {
            CliError::new(
                "a cargo package inherits [package].version from the workspace but no cargo workspace root is set",
            )
        })?);
        let set = |text: &str| {
            package
                .manager()
                .set_root_version(text, &bump.from, &bump.to)
                .map_err(|err| format!("{}: {err}", repo_path_display(&path)))
        };
        if member_path == path {
            return Ok(set(&member_next)?);
        }
        let (original, next) = write_set.source_text(self.dir, &path)?;
        let next = set(&next)?;
        write_set.put_write(path, original, next);
        Ok(member_next)
    }

    fn ensure_inheritors_are_planned(
        &self,
        write_set: &WriteSet,
        to: &Version,
    ) -> Result<(), Box<dyn std::error::Error>> {
        for package in self.workspace.packages() {
            if !package.manager().inherits_versions() {
                continue;
            }
            let path = PathBuf::from(package.manifest_path());
            let (_, text) = write_set.source_text(self.dir, &path)?;
            if !package
                .manager()
                .inherits_version(&text)
                .map_err(|err| format!("{}: {err}", repo_path_display(&path)))?
            {
                continue;
            }
            match self.bumps.get(package.id()) {
                Some(bump) if bump.to == *to => {}
                Some(bump) => {
                    return Err(format!(
                        "{} inherits [workspace.package].version but the plan needs {}; another inheritor needs {to}",
                        package.id().name,
                        bump.to
                    )
                    .into());
                }
                None => {
                    return Err(format!(
                        "{} inherits [workspace.package].version and is not in the plan; writing {to} would change it without a changeset",
                        package.id().name
                    )
                    .into());
                }
            }
        }
        Ok(())
    }

    fn plan_cargo_lock(&self) -> Result<Option<LockWrite>, Box<dyn std::error::Error>> {
        let bumps: Vec<CargoLockBump<'_>> = self
            .bumps_of(PackageManager::Cargo)
            .map(|(id, bump)| CargoLockBump {
                name: id.name.as_str(),
                from: &bump.from,
                to: &bump.to,
            })
            .collect();
        if bumps.is_empty() {
            return Ok(None);
        }
        let path = self
            .workspace
            .lock(PackageManager::Cargo)
            .map(|lock| PathBuf::from(lock.path()))
            .ok_or_else(|| {
                CliError::new(
                    "cargo packages were bumped but no cargo workspace root is set, so Cargo.lock cannot be retargeted",
                )
            })?;
        let Some(original) = read_planned(self.dir, &path)? else {
            return Ok(None);
        };
        let next = retarget_cargo_lock(&original, &bumps).map_err(
            |err| -> Box<dyn std::error::Error> {
                format!("{}: {err}", repo_path_display(&path)).into()
            },
        )?;
        Ok(Some((PlannedWrite::new(path, original, next), Vec::new())))
    }

    /// Reads the manifests and catalog after every other write is planned, so
    /// the lockfile follows what those writes changed rather than restating
    /// the rules that changed them. An entry it cannot rewrite is named, not
    /// refused: the files it did write are still right, and `pnpm install`
    /// finishes the job.
    fn plan_pnpm_lock(
        &self,
        write_set: &WriteSet,
    ) -> Result<Option<LockWrite>, Box<dyn std::error::Error>> {
        let Some(lock) = self.workspace.lock(PackageManager::Pnpm) else {
            return Ok(None);
        };
        if self.bumps_of(lock.manager()).next().is_none() {
            return Ok(None);
        }
        let path = PathBuf::from(lock.path());
        let Some(original) = read_planned(self.dir, &path)? else {
            return Ok(None);
        };

        let mut manifests = Vec::new();
        let mut catalog_refs = Vec::new();
        for package in self.workspace.packages() {
            if package.manager() != lock.manager() {
                continue;
            }
            let importer = lock.importer(package.manifest_dir());
            let mut edges = Vec::new();
            for dep in package.dependencies() {
                if !self.new_versions.contains_key(&dep.on_id()) {
                    continue;
                }
                if let DeclaredRange::Catalog { name, .. } = &dep.range {
                    catalog_refs.push((name.clone(), dep.declared_as.clone(), importer.clone()));
                }
                edges.push((dep.kind.section(), dep.declared_as.clone()));
            }
            if edges.is_empty() {
                continue;
            }
            let (before, after) =
                write_set.source_text(self.dir, &PathBuf::from(package.manifest_path()))?;
            manifests.push((importer, before, after, edges));
        }
        let edge_refs: Vec<Vec<(&str, &str)>> = manifests
            .iter()
            .map(|(_, _, _, edges)| {
                edges
                    .iter()
                    .map(|(section, key)| (*section, key.as_str()))
                    .collect()
            })
            .collect();
        let importers: Vec<PnpmImporterChange<'_>> = manifests
            .iter()
            .zip(&edge_refs)
            .map(|((importer, before, after, _), edges)| PnpmImporterChange {
                importer,
                original: before,
                next: after,
                edges,
            })
            .collect();

        let catalog_texts = match self.workspace.catalog_file() {
            Some(file) if !catalog_refs.is_empty() => {
                Some(write_set.source_text(self.dir, Path::new(file))?)
            }
            _ => None,
        };
        let refs: Vec<PnpmCatalogRef<'_>> = catalog_refs
            .iter()
            .map(|(name, key, importer)| PnpmCatalogRef {
                catalog: name.as_deref(),
                key,
                importer,
            })
            .collect();
        let catalog = (!refs.is_empty()).then(|| PnpmCatalogChange {
            files: catalog_texts
                .as_ref()
                .map(|(before, after)| (before.as_str(), after.as_str())),
            refs: &refs,
        });

        let retarget = retarget_pnpm_lock(&original, &importers, catalog);
        let left = left_lines(&path, JsLock::Pnpm, &retarget.left);
        Ok(Some((
            PlannedWrite::new(path, original, retarget.text),
            left,
        )))
    }
}

impl ManagerWrites<'_> {
    /// The JavaScript workspace's lockfile, by the installer that keeps it.
    fn plan_js_lock(
        &self,
        write_set: &WriteSet,
    ) -> Result<Option<LockWrite>, Box<dyn std::error::Error>> {
        match self.workspace.js_lock() {
            Some((JsLock::Pnpm, _)) => self.plan_pnpm_lock(write_set),
            Some((JsLock::YarnBerry, lock)) => self.plan_yarn_lock(write_set, &lock),
            Some((JsLock::Npm, lock)) => self.plan_npm_lock(write_set, &lock),
            Some((JsLock::YarnClassic, _)) | None => Ok(None),
        }
    }

    /// Each changed project's manifest write, keyed as `lock` files it.
    fn project_writes<'w>(
        &self,
        write_set: &'w WriteSet,
        lock: &LockFile<'_>,
    ) -> Vec<(String, &'w PlannedWrite)> {
        self.workspace
            .packages()
            .filter(|package| package.manager() == lock.manager())
            .filter_map(|package| {
                let write = write_set.planned(&PathBuf::from(package.manifest_path()))?;
                Some((lock.importer(package.manifest_dir()), write))
            })
            .collect()
    }

    /// An npm workspace's lockfile, after every manifest write:
    /// `npm-shrinkwrap.json` where there is one, since npm then ignores
    /// `package-lock.json` (measured on npm 11.19.1).
    fn plan_npm_lock(
        &self,
        write_set: &WriteSet,
        lock: &LockFile<'_>,
    ) -> Result<Option<LockWrite>, Box<dyn std::error::Error>> {
        if self.bumps_of(lock.manager()).next().is_none() {
            return Ok(None);
        }
        let shrinkwrap = Path::new(lock.dir()).join("npm-shrinkwrap.json");
        let (path, original) = if let Some(text) = read_planned(self.dir, &shrinkwrap)? {
            (shrinkwrap, text)
        } else {
            let path = PathBuf::from(lock.path());
            let Some(text) = read_planned(self.dir, &path)? else {
                return Ok(None);
            };
            (path, text)
        };
        let manifests = self.project_writes(write_set, lock);
        let changes: Vec<NpmProjectChange<'_>> = manifests
            .iter()
            .map(|(dir, write)| NpmProjectChange {
                dir,
                original: write.original(),
                next: write.next(),
            })
            .collect();
        let retarget = retarget_npm_lock(&original, &changes);
        let left = left_lines(&path, JsLock::Npm, &retarget.left);
        Ok(Some((
            PlannedWrite::new(path, original, retarget.text),
            left,
        )))
    }

    /// A Yarn 2+ workspace's `yarn.lock`, after every manifest write: it
    /// follows the ranges those writes changed. An entry it cannot rewrite is
    /// named, not refused, and `yarn install` finishes the job.
    fn plan_yarn_lock(
        &self,
        write_set: &WriteSet,
        lock: &LockFile<'_>,
    ) -> Result<Option<LockWrite>, Box<dyn std::error::Error>> {
        if self.bumps_of(lock.manager()).next().is_none() {
            return Ok(None);
        }
        let path = PathBuf::from(lock.path());
        let Some(original) = read_planned(self.dir, &path)? else {
            return Ok(None);
        };
        let manifests = self.project_writes(write_set, lock);
        let changes: Vec<YarnProjectChange<'_>> = manifests
            .iter()
            .map(|(dir, write)| YarnProjectChange {
                dir,
                original: write.original(),
                next: write.next(),
            })
            .collect();
        let retarget = retarget_yarn_lock(&original, &changes);
        let left = left_lines(&path, JsLock::YarnBerry, &retarget.left);
        Ok(Some((
            PlannedWrite::new(path, original, retarget.text),
            left,
        )))
    }
}

fn left_lines(path: &Path, lock: JsLock, left: &[impl std::fmt::Display]) -> Vec<String> {
    left.iter()
        .map(|left| {
            format!(
                "{}: left {left}; run `{}` to update it",
                repo_path_display(path),
                lock.install()
            )
        })
        .collect()
}

fn text_of(opened: Option<&Opened>) -> Option<&str> {
    opened.map(|(_, text)| text.as_str())
}

#[cfg(test)]
mod tests;
