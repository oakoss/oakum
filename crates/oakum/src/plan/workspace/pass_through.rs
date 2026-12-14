//! pnpm workspace projects with no version (ADR-0045): nodes the reach walks
//! cross beside the packages, which nothing plans, writes or tags.

use alloc::string::String;
use alloc::vec::Vec;

use super::{Dependency, Ecosystem, Package, PackageId, Workspace, WorkspaceError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassThrough {
    pub id: PackageId,
    pub dir: String,
    /// Runtime edges, to packages and to other pass-through projects.
    pub takes: Vec<PackageId>,
    pub taken_by: Vec<PackageId>,
}

/// Repository-relative `package.json5` / `package.yaml` paths, which oakum
/// does not parse: their projects' edges are unknown in either direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadManifests {
    pub paths: Vec<String>,
}

impl Workspace {
    #[must_use]
    pub fn with_unread_manifests(mut self, paths: Vec<String>) -> Self {
        self.pnpm.unread = paths;
        self
    }

    #[must_use]
    pub fn unread_manifests(&self) -> &[String] {
        &self.pnpm.unread
    }

    /// # Errors
    ///
    /// A project that is not npm, whose id a package or another project has,
    /// or with an edge to nothing in the workspace.
    pub fn with_pass_through(mut self, projects: Vec<PassThrough>) -> Result<Self, WorkspaceError> {
        self.check_pass_through(&projects)?;
        self.pnpm.pass_through = projects;
        Ok(self)
    }

    /// Every route that installs pass-through projects asks this: an id a
    /// package shares, or an edge to nothing, misleads the walks.
    pub(super) fn check_pass_through(
        &self,
        projects: &[PassThrough],
    ) -> Result<(), WorkspaceError> {
        let fault = |id: &PackageId, problem: String| WorkspaceError::PassThrough {
            id: id.clone(),
            problem,
        };
        let npm_package = |id: &PackageId| id.ecosystem == Ecosystem::Npm && self.get(id).is_some();
        for (at, project) in projects.iter().enumerate() {
            if project.id.ecosystem != Ecosystem::Npm {
                return Err(fault(&project.id, "is not an npm project".into()));
            }
            if self.get(&project.id).is_some() {
                return Err(fault(&project.id, "has a package's name".into()));
            }
            if projects[..at].iter().any(|seen| seen.id == project.id) {
                return Err(fault(&project.id, "is listed twice".into()));
            }
            if let Some(on) = project
                .takes
                .iter()
                .find(|on| !npm_package(on) && !projects.iter().any(|other| other.id == **on))
            {
                return Err(fault(
                    &project.id,
                    alloc::format!("takes `{on}`, which is not in the npm workspace"),
                ));
            }
            if let Some(by) = project.taken_by.iter().find(|by| !npm_package(by)) {
                return Err(fault(
                    &project.id,
                    alloc::format!(
                        "is taken by `{by}`, which is not a package in the npm workspace"
                    ),
                ));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn is_pass_through(&self, id: &PackageId) -> bool {
        self.pass_through_dir(id).is_some()
    }

    #[must_use]
    pub fn pass_through(&self) -> &[PassThrough] {
        &self.pnpm.pass_through
    }

    #[must_use]
    pub fn pass_through_dir(&self, id: &PackageId) -> Option<&str> {
        self.pnpm
            .pass_through
            .iter()
            .find(|project| project.id == *id)
            .map(|project| project.dir.as_str())
    }

    /// Each runtime dependent of `id` across packages and pass-through
    /// projects, with the package when it is one. A walk that asks
    /// [`Workspace::runtime_dependents`] alone stops below a project with no
    /// version.
    ///
    /// # Errors
    ///
    /// `id` is npm and the workspace has [`UnreadManifests`], any of which
    /// may depend on it.
    pub fn runtime_dependent_nodes(
        &self,
        id: &PackageId,
    ) -> Result<Vec<(PackageId, Option<&Package>)>, UnreadManifests> {
        if id.ecosystem == Ecosystem::Npm && !self.pnpm.unread.is_empty() {
            return Err(UnreadManifests {
                paths: self.pnpm.unread.clone(),
            });
        }
        let mut out: Vec<(PackageId, Option<&Package>)> = self
            .runtime_dependents(id)
            .map(|(package, _)| (package.id.clone(), Some(package)))
            .collect();
        for project in &self.pnpm.pass_through {
            if project.takes.contains(id) {
                out.push((project.id.clone(), None));
            }
            if project.id == *id {
                out.extend(
                    project
                        .taken_by
                        .iter()
                        .map(|taker| (taker.clone(), self.get(taker))),
                );
            }
        }
        Ok(out)
    }

    /// The runtime dependencies of `id` across the same graph as
    /// [`Workspace::runtime_dependent_nodes`].
    #[must_use]
    pub fn runtime_dependency_nodes(&self, id: &PackageId) -> Vec<PackageId> {
        let mut out: Vec<PackageId> = self
            .get(id)
            .map(|package| {
                package
                    .runtime_dependencies()
                    .map(Dependency::on_id)
                    .collect()
            })
            .unwrap_or_default();
        for project in &self.pnpm.pass_through {
            if project.taken_by.contains(id) {
                out.push(project.id.clone());
            }
            if project.id == *id {
                out.extend(project.takes.iter().cloned());
            }
        }
        out
    }
}
