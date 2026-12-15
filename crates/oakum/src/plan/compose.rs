//! Compose aggregated intent and a workspace into a release plan.
//!
//! Starts from packages named in bump-file intent, walks runtime dependents
//! through [`super::cascade::cascading_dependents`], and folds cascade bumps
//! with highest-wins against direct intent. Pure: no I/O (ADR-0002 / ADR-0024).

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use core::fmt;

use semver::Version;

use super::aggregate::AggregatedBump;
use super::bump::{apply_bump, AppliedBump, BumpError, BumpLevel, Versioning};
use super::cascade::{cascading_dependents, CascadeAs};
use super::workspace::{DeclaredRange, Dependency, Package, PackageId, UnreadManifests, Workspace};

/// Why a package appears in the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangeSource {
    Intent,
    Cascade { trigger: PackageId },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedChange {
    id: PackageId,
    from: Version,
    to: Version,
    applied: AppliedBump,
    source: ChangeSource,
}

impl PlannedChange {
    #[must_use]
    pub const fn id(&self) -> &PackageId {
        &self.id
    }

    #[must_use]
    pub const fn from(&self) -> &Version {
        &self.from
    }

    #[must_use]
    pub const fn to(&self) -> &Version {
        &self.to
    }

    #[must_use]
    pub const fn applied(&self) -> AppliedBump {
        self.applied
    }

    #[must_use]
    pub const fn source(&self) -> &ChangeSource {
        &self.source
    }
}

/// Planned bumps in stable [`PackageId`] order for fixtures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    changes: BTreeMap<PackageId, PlannedChange>,
}

impl Plan {
    #[must_use]
    pub fn changes(&self) -> &BTreeMap<PackageId, PlannedChange> {
        &self.changes
    }

    #[must_use]
    pub fn get(&self, id: &PackageId) -> Option<&PlannedChange> {
        self.changes.get(id)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.changes.len()
    }
}

/// Why [`compose`] could not produce a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposeError {
    UnknownPackage(PackageId),
    /// Release intent names a package the `managed` predicate rejects.
    Unmanaged(PackageId),
    Bump(BumpError),
    /// A cascade crossed an npm package oakum does not version, in a workspace
    /// with projects it cannot read, any of which may take that package.
    Unread(UnreadManifests),
}

impl fmt::Display for ComposeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownPackage(id) => write!(f, "unknown package in intent: {id}"),
            Self::Unmanaged(id) => write!(f, "intent names a package that is not managed: {id}"),
            Self::Bump(err) => write!(f, "bump failed: {err}"),
            Self::Unread(unread) => write!(
                f,
                "a cascade crosses a project oakum does not read: {}",
                unread.paths.join(", ")
            ),
        }
    }
}

impl core::error::Error for ComposeError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Bump(err) => Some(err),
            Self::UnknownPackage(_) | Self::Unmanaged(_) | Self::Unread(_) => None,
        }
    }
}

impl From<BumpError> for ComposeError {
    fn from(value: BumpError) -> Self {
        Self::Bump(value)
    }
}

/// Walk intent through the cascade rules into a [`Plan`].
///
/// `versioning` supplies each package's versioning policy (ADR-0022). The
/// versions and dependency ranges come from the working-tree manifests;
/// [`compose_with`] takes both as adapters.
///
/// Cascaded dependents take [`CascadeAs`]'s bump level (default patch). When
/// that is [`CascadeAs::None`], the edge fires for rewrite only and the
/// dependent is omitted from the plan.
///
/// The walk uses the working-tree dependency graph. Edges removed since the
/// last tag are not visible here; discovery must feed a tagged graph (or an
/// equivalent dependent set) before those can cascade.
///
/// # Errors
///
/// As [`compose_with`].
pub fn compose<Ver>(
    workspace: &Workspace,
    intent: &BTreeMap<PackageId, AggregatedBump>,
    versioning: Ver,
    cascade_as: CascadeAs,
) -> Result<Plan, ComposeError>
where
    Ver: FnMut(&PackageId) -> Versioning,
{
    compose_with(
        workspace,
        intent,
        versioning,
        cascade_as,
        declared_range,
        |id| manifest_version(workspace, id),
    )
}

/// [`compose`] where only some packages are versioned. A package `managed`
/// rejects is never planned; a cascade onto it carries on to the managed
/// packages above it.
///
/// # Errors
///
/// As [`compose_with`], and [`ComposeError::Unmanaged`] when release intent
/// names a package `managed` rejects.
pub fn compose_managed<Ver, M>(
    workspace: &Workspace,
    intent: &BTreeMap<PackageId, AggregatedBump>,
    versioning: Ver,
    cascade_as: CascadeAs,
    managed: M,
) -> Result<Plan, ComposeError>
where
    Ver: FnMut(&PackageId) -> Versioning,
    M: FnMut(&Package) -> bool,
{
    walk(
        workspace,
        intent,
        versioning,
        cascade_as,
        managed,
        declared_range,
        |id| manifest_version(workspace, id),
    )
}

/// The dependency range as the working-tree manifest declares it. The package
/// is unread; the signature is the adapter's.
#[must_use]
pub fn declared_range(_: &Package, dependency: &Dependency) -> Option<DeclaredRange> {
    Some(dependency.range.clone())
}

/// The version the working-tree manifest carries. `compose` asks only for
/// packages the workspace holds, so a miss is a bug in the walk, not input.
fn manifest_version(workspace: &Workspace, id: &PackageId) -> Version {
    workspace
        .get(id)
        .expect("compose only asks for workspace packages")
        .version()
        .clone()
}

/// [`compose`] with both adapters supplied: `version_at_tag` for the version
/// each package had at its last reachable tag (ADR-0014), `published_range_of`
/// for each install-time edge's published declaration, or `None` when the
/// edge did not exist at that tag. The adapters are the seam that keeps I/O
/// out of `plan` (ADR-0024). One exists, the manifest, which [`compose`]
/// supplies.
///
/// # Errors
///
/// Returns [`ComposeError::UnknownPackage`] when intent names a package absent
/// from `workspace`, or [`ComposeError::Bump`] on version overflow.
pub fn compose_with<R, V, Ver>(
    workspace: &Workspace,
    intent: &BTreeMap<PackageId, AggregatedBump>,
    versioning: Ver,
    cascade_as: CascadeAs,
    published_range_of: R,
    version_at_tag: V,
) -> Result<Plan, ComposeError>
where
    R: FnMut(&Package, &Dependency) -> Option<DeclaredRange>,
    V: FnMut(&PackageId) -> Version,
    Ver: FnMut(&PackageId) -> Versioning,
{
    walk(
        workspace,
        intent,
        versioning,
        cascade_as,
        |_| true,
        published_range_of,
        version_at_tag,
    )
}

/// Packages with every runtime dependency before its dependents, including one
/// taken through pnpm projects with no version (ADR-0045), ties in
/// [`PackageId`] order. [`Workspace::new`] refuses multi-package cycles; one
/// only a project closes leaves its packages last, in [`PackageId`] order.
fn dependencies_first(workspace: &Workspace) -> Vec<&Package> {
    let nodes: BTreeSet<PackageId> = workspace
        .packages()
        .map(|package| package.id().clone())
        .chain(
            workspace
                .pass_through()
                .iter()
                .map(|project| project.id.clone()),
        )
        .collect();
    let mut waiting: BTreeMap<&PackageId, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<PackageId, BTreeSet<&PackageId>> = BTreeMap::new();
    for node in &nodes {
        let on: BTreeSet<PackageId> = workspace
            .runtime_dependency_nodes(node)
            .into_iter()
            .filter(|on| on != node && nodes.contains(on))
            .collect();
        waiting.insert(node, on.len());
        for dependency in on {
            dependents.entry(dependency).or_default().insert(node);
        }
    }
    let mut ready: BTreeSet<&PackageId> = waiting
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut order: Vec<&Package> = Vec::new();
    while let Some(id) = ready.pop_first() {
        waiting.remove(id);
        order.extend(workspace.get(id));
        for dependent in dependents.remove(id).unwrap_or_default() {
            let count = waiting.get_mut(dependent).expect("a dependent is a node");
            *count -= 1;
            if *count == 0 {
                ready.insert(dependent);
            }
        }
    }
    order.extend(waiting.keys().filter_map(|id| workspace.get(id)));
    order
}

/// The pnpm projects with no version that take `id`: never published, they
/// take it through the workspace, so a release of it always reaches them.
pub(super) fn projects_taking(workspace: &Workspace, id: &PackageId) -> Vec<PackageId> {
    workspace
        .pass_through()
        .iter()
        .filter(|project| project.takes.contains(id))
        .map(|project| project.id.clone())
        .collect()
}

/// Each package once, after every runtime dependency: its level is the higher
/// of its intent and, when an edge onto a planned dependency fires, `cascade_as`.
/// A dependency's version is final before any edge onto it is read.
fn walk<R, V, Ver, M>(
    workspace: &Workspace,
    intent: &BTreeMap<PackageId, AggregatedBump>,
    mut versioning: Ver,
    cascade_as: CascadeAs,
    mut managed: M,
    mut published_range_of: R,
    mut version_at_tag: V,
) -> Result<Plan, ComposeError>
where
    R: FnMut(&Package, &Dependency) -> Option<DeclaredRange>,
    V: FnMut(&PackageId) -> Version,
    Ver: FnMut(&PackageId) -> Versioning,
    M: FnMut(&Package) -> bool,
{
    // Bumped as they are read, so an overflow reports before a later entry's
    // refusal, in intent order.
    let mut intended: BTreeMap<&PackageId, (BumpLevel, Version)> = BTreeMap::new();
    for (id, aggregated) in intent {
        let Some(package) = workspace.get(id) else {
            return Err(ComposeError::UnknownPackage(id.clone()));
        };
        if !aggregated.level().is_release() {
            // Coverage-only `none`: no direct bump, though a cascade may still
            // plan it (ADR-0028).
            continue;
        }
        if !managed(package) {
            return Err(ComposeError::Unmanaged(id.clone()));
        }
        let from = version_at_tag(id);
        apply_bump(&from, aggregated.level(), versioning(id))?;
        intended.insert(id, (aggregated.level(), from));
    }

    // A package's path is every package from intent to it, unmanaged ones
    // included. A cascade names the trigger with the shortest path, then the
    // fewest unmanaged packages on it, then the lowest in `PackageId` order.
    let mut triggers: BTreeMap<PackageId, Trigger> = BTreeMap::new();
    let mut changes = BTreeMap::new();
    for package in dependencies_first(workspace) {
        let id = package.id();
        let intent = intended.remove(id);
        let trigger = triggers.remove(id);
        let cascade_level = cascade_as.bump_level().filter(|_| trigger.is_some());
        let Some(requested) = intent.as_ref().map(|(level, _)| *level).max(cascade_level) else {
            continue;
        };
        let (source, mut path, carried, from) = match (intent, trigger) {
            (Some((_, from)), _) => (ChangeSource::Intent, Vec::new(), 0, from),
            (
                None,
                Some(Trigger {
                    path,
                    carried,
                    id: trigger,
                }),
            ) => (
                ChangeSource::Cascade { trigger },
                path,
                carried,
                version_at_tag(id),
            ),
            (None, None) => unreachable!("a package with no level was skipped"),
        };
        path.push(id.clone());
        let (to, applied) = apply_bump(&from, requested, versioning(id))?;
        let firing: BTreeSet<PackageId> =
            cascading_dependents(workspace, id, &from, &to, &mut published_range_of)
                .map(|dependent| dependent.id().clone())
                .chain(projects_taking(workspace, id))
                .collect();
        for (dependent, via) in
            past_unmanaged(workspace, firing, &mut managed).map_err(ComposeError::Unread)?
        {
            let candidate = Trigger {
                carried: carried + via.len(),
                path: path.iter().chain(&via).cloned().collect(),
                id: id.clone(),
            };
            triggers
                .entry(dependent)
                .and_modify(|best| {
                    if candidate.key() < best.key() {
                        best.clone_from(&candidate);
                    }
                })
                .or_insert(candidate);
        }
        changes.insert(
            id.clone(),
            PlannedChange {
                id: id.clone(),
                from,
                to,
                applied,
                source,
            },
        );
    }
    Ok(Plan { changes })
}

/// The planned package a cascade names, and the path that reached its target.
#[derive(Clone)]
struct Trigger {
    path: Vec<PackageId>,
    carried: usize,
    id: PackageId,
}

impl Trigger {
    fn key(&self) -> (usize, usize, &[PackageId]) {
        (self.path.len(), self.carried, &self.path)
    }
}

/// The managed packages a cascade lands on, from the nodes it fired onto,
/// each with the unmanaged nodes it passed through, nearest the trigger
/// first. A package `managed` rejects, or a pnpm project with no version, has
/// no version to move, so the cascade carries on along every runtime edge onto
/// it, as a change to it reaches (ADR-0039), to the first managed package on
/// each path; the shortest path wins, then the lowest.
///
/// # Errors
///
/// [`UnreadManifests`] when the cascade crosses an npm node in a workspace
/// with projects oakum cannot read (ADR-0045).
fn past_unmanaged<M>(
    workspace: &Workspace,
    firing: BTreeSet<PackageId>,
    managed: &mut M,
) -> Result<BTreeMap<PackageId, Vec<PackageId>>, UnreadManifests>
where
    M: FnMut(&Package) -> bool,
{
    let mut landed = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut queue: VecDeque<(PackageId, Vec<PackageId>)> =
        firing.into_iter().map(|id| (id, Vec::new())).collect();
    while let Some((id, via)) = queue.pop_front() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if workspace.get(&id).is_some_and(&mut *managed) {
            landed.insert(id, via);
            continue;
        }
        let above: BTreeSet<PackageId> = workspace
            .runtime_dependent_nodes(&id)?
            .into_iter()
            .map(|(dependent, _)| dependent)
            .filter(|dependent| *dependent != id)
            .collect();
        let mut next = via;
        next.push(id);
        queue.extend(above.into_iter().map(|dependent| (dependent, next.clone())));
    }
    Ok(landed)
}

#[cfg(test)]
mod tests {
    use alloc::collections::BTreeMap;
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    use semver::Version;

    use super::*;
    use crate::plan::aggregate::{aggregate, BumpFile};
    use crate::plan::bump::BumpLevel;
    use crate::plan::workspace::{
        BuildResolution, CargoKind, DeclaredRange, Dependency, DependencyKind, Ecosystem, Package,
        PackageId, ResolvesDependenciesAt, Workspace,
    };

    fn cargo(name: &str) -> PackageId {
        PackageId::new(Ecosystem::Cargo, name)
    }

    fn edge(on: PackageId, kind: DependencyKind) -> Dependency {
        let declared_as = on.name.clone();
        let range =
            DeclaredRange::Plain(crate::plan::Bounds::from_cargo_text("^0.1.3").expect("range"));
        Dependency {
            on: on.name,
            kind,
            declared_as,
            range,
        }
    }

    fn package(
        id: PackageId,
        resolves: ResolvesDependenciesAt,
        dependencies: Vec<Dependency>,
    ) -> Package {
        Package::new(id, Version::new(0, 1, 3), resolves, true, dependencies)
    }

    fn intent(entries: Vec<(PackageId, BumpLevel)>) -> BTreeMap<PackageId, AggregatedBump> {
        aggregate([BumpFile {
            id: String::from("change.md"),
            entries,
            note: String::from("note"),
        }])
    }

    fn tag_versions(workspace: &Workspace) -> impl FnMut(&PackageId) -> Version + '_ {
        |id| {
            workspace
                .get(id)
                .expect("package in workspace")
                .version()
                .clone()
        }
    }

    #[test]
    fn binary_always_cascades_despite_satisfied_range() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("cli"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
        ])
        .expect("workspace");

        // Patch stays inside ^0.1.3; binary Always still fires (linesmith shape).
        let plan = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        assert!(plan.get(&cargo("core")).is_some());
        let cli = plan.get(&cargo("cli")).expect("cli cascades");
        assert_eq!(cli.applied().requested(), BumpLevel::Patch);
        assert_eq!(
            cli.source(),
            &ChangeSource::Cascade {
                trigger: cargo("core")
            }
        );
        assert_eq!(cli.to(), &Version::new(0, 1, 4));
    }

    #[test]
    fn library_skips_when_published_range_still_resolves() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("lib"),
                ResolvesDependenciesAt::Install,
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
        ])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        assert!(plan.get(&cargo("core")).is_some());
        assert!(
            plan.get(&cargo("lib")).is_none(),
            "^0.1.3 still admits 0.1.4"
        );
    }

    #[test]
    fn library_cascades_when_published_range_excludes_new_version() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("lib"),
                ResolvesDependenciesAt::Install,
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
        ])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Minor)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        let core = plan.get(&cargo("core")).expect("core");
        assert_eq!(core.to(), &Version::new(0, 2, 0));
        let lib = plan.get(&cargo("lib")).expect("lib cascades");
        assert_eq!(lib.applied().requested(), BumpLevel::Patch);
        assert_eq!(lib.to(), &Version::new(0, 1, 4));
    }

    #[test]
    fn development_edge_never_cascades() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("tool"),
                ResolvesDependenciesAt::Install,
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Development),
                )],
            ),
            package(
                cargo("cli"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
        ])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Minor)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        assert!(plan.get(&cargo("cli")).is_some());
        assert!(
            plan.get(&cargo("tool")).is_none(),
            "Development edges stay Never"
        );
    }

    #[test]
    fn unknown_intent_package_errors() {
        let workspace = Workspace::new([package(
            cargo("core"),
            ResolvesDependenciesAt::Install,
            vec![],
        )])
        .expect("workspace");

        let err = compose_with(
            &workspace,
            &intent(vec![(cargo("missing"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect_err("missing package");
        assert_eq!(err, ComposeError::UnknownPackage(cargo("missing")));
    }

    #[test]
    fn cascade_as_none_omits_dependent_bump() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("cli"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
        ])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::None,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        assert!(plan.get(&cargo("core")).is_some());
        assert!(plan.get(&cargo("cli")).is_none());
    }

    #[test]
    fn none_intent_alone_omits_package_from_plan() {
        let workspace = Workspace::new([package(
            cargo("core"),
            ResolvesDependenciesAt::Install,
            vec![],
        )])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::None)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        assert!(
            plan.get(&cargo("core")).is_none(),
            "coverage-only none must not schedule a release"
        );
        assert!(plan.changes().is_empty());
    }

    #[test]
    fn cascade_still_bumps_package_with_none_intent() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("cli"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
        ])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![
                (cargo("core"), BumpLevel::Patch),
                (cargo("cli"), BumpLevel::None),
            ]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        assert!(plan.get(&cargo("core")).is_some());
        let cli = plan
            .get(&cargo("cli"))
            .expect("cli cascades despite none intent");
        assert_eq!(cli.applied().requested(), BumpLevel::Patch);
        assert_eq!(
            cli.source(),
            &ChangeSource::Cascade {
                trigger: cargo("core")
            }
        );
        assert_eq!(cli.to(), &Version::new(0, 1, 4));
    }

    #[test]
    fn intent_highest_wins_over_cascade_patch() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("cli"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
        ])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![
                (cargo("core"), BumpLevel::Patch),
                (cargo("cli"), BumpLevel::Minor),
            ]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        let cli = plan.get(&cargo("cli")).expect("cli");
        assert_eq!(cli.applied().requested(), BumpLevel::Minor);
        assert_eq!(cli.source(), &ChangeSource::Intent);
        assert_eq!(cli.to(), &Version::new(0, 2, 0));
    }

    #[test]
    fn multi_hop_always_chain() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("mid"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("app"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(cargo("mid"), DependencyKind::cargo(CargoKind::Normal))],
            ),
        ])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        let mid = plan.get(&cargo("mid")).expect("mid");
        assert_eq!(
            mid.source(),
            &ChangeSource::Cascade {
                trigger: cargo("core")
            }
        );
        let app = plan.get(&cargo("app")).expect("app");
        assert_eq!(
            app.source(),
            &ChangeSource::Cascade {
                trigger: cargo("mid")
            }
        );
    }

    #[test]
    fn diamond_schedules_app_once() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("left"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("right"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("app"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![
                    edge(cargo("left"), DependencyKind::cargo(CargoKind::Normal)),
                    edge(cargo("right"), DependencyKind::cargo(CargoKind::Normal)),
                ],
            ),
        ])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        assert_eq!(plan.len(), 4);
        assert!(plan.get(&cargo("app")).is_some());
    }

    #[test]
    fn an_edge_reads_its_trigger_at_the_raised_version() {
        // aaa and right both raise to 0.2.0: ^0.2.0 admits aaa's, =0.1.3
        // excludes right's, so app cascades from right alone.
        let mut from_left = edge(cargo("aaa"), DependencyKind::cargo(CargoKind::Normal));
        from_left.range =
            DeclaredRange::Plain(crate::plan::Bounds::from_cargo_text("^0.2.0").expect("range"));
        let mut from_right = edge(cargo("right"), DependencyKind::cargo(CargoKind::Normal));
        from_right.range =
            DeclaredRange::Plain(crate::plan::Bounds::from_cargo_text("=0.1.3").expect("range"));
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("aaa"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("right"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("app"),
                ResolvesDependenciesAt::Install,
                vec![from_left, from_right],
            ),
        ])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![
                (cargo("core"), BumpLevel::Patch),
                (cargo("aaa"), BumpLevel::Patch),
                (cargo("right"), BumpLevel::Patch),
            ]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Minor,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        let app = plan.get(&cargo("app")).expect("right still requires app");
        assert_eq!(
            app.source(),
            &ChangeSource::Cascade {
                trigger: cargo("right")
            }
        );
    }

    #[test]
    fn cascade_as_minor_raises_intent_and_its_dependents_read_the_raise() {
        let mut leaf_edge = edge(cargo("aaa"), DependencyKind::cargo(CargoKind::Normal));
        leaf_edge.range =
            DeclaredRange::Plain(crate::plan::Bounds::from_cargo_text("^0.2.0").expect("range"));
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("aaa"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("leaf"),
                ResolvesDependenciesAt::Install,
                vec![leaf_edge],
            ),
        ])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![
                (cargo("core"), BumpLevel::Patch),
                (cargo("aaa"), BumpLevel::Patch),
            ]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Minor,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        let mid = plan.get(&cargo("aaa")).expect("aaa");
        assert_eq!(mid.applied().requested(), BumpLevel::Minor);
        assert_eq!(mid.to(), &Version::new(0, 2, 0));
        assert_eq!(mid.source(), &ChangeSource::Intent);
        assert!(
            plan.get(&cargo("leaf")).is_none(),
            "final aaa 0.2.0 still admits ^0.2.0"
        );
    }

    #[test]
    fn intent_is_not_raised_by_an_edge_the_final_version_satisfies() {
        let mut leaf_edge = edge(cargo("aaa"), DependencyKind::cargo(CargoKind::Normal));
        leaf_edge.range =
            DeclaredRange::Plain(crate::plan::Bounds::from_cargo_text("^0.2.0").expect("range"));
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("aaa"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("leaf"),
                ResolvesDependenciesAt::Install,
                vec![leaf_edge],
            ),
        ])
        .expect("workspace");

        // aaa@0.1.4 would escape ^0.2.0 and raise leaf to minor; aaa's final
        // 0.2.0 is admitted, so leaf keeps its patch intent.
        let plan = compose_with(
            &workspace,
            &intent(vec![
                (cargo("core"), BumpLevel::Patch),
                (cargo("aaa"), BumpLevel::Patch),
                (cargo("leaf"), BumpLevel::Patch),
            ]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Minor,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        let leaf = plan.get(&cargo("leaf")).expect("leaf stays in plan");
        assert_eq!(leaf.source(), &ChangeSource::Intent);
        assert_eq!(leaf.applied().requested(), BumpLevel::Patch);
        assert_eq!(leaf.to(), &Version::new(0, 1, 4));
    }

    #[test]
    fn raised_trigger_still_cascades_when_final_version_excludes_range() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("aaa"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("leaf"),
                ResolvesDependenciesAt::Install,
                vec![edge(cargo("aaa"), DependencyKind::cargo(CargoKind::Normal))],
            ),
        ])
        .expect("workspace");

        // ^0.1.3 admits patch 0.1.4 but excludes minor 0.2.0 — after the raise,
        // leaf must cascade (false-negative if only the stale entry was walked).
        let plan = compose_with(
            &workspace,
            &intent(vec![
                (cargo("core"), BumpLevel::Patch),
                (cargo("aaa"), BumpLevel::Patch),
            ]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Minor,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        assert!(plan.get(&cargo("leaf")).is_some());
    }

    #[test]
    fn equal_level_cascade_keeps_intent_source() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("cli"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
        ])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![
                (cargo("core"), BumpLevel::Patch),
                (cargo("cli"), BumpLevel::Patch),
            ]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");

        let cli = plan.get(&cargo("cli")).expect("cli");
        assert_eq!(cli.source(), &ChangeSource::Intent);
        assert_eq!(cli.to(), &Version::new(0, 1, 4));
    }

    #[test]
    fn version_at_tag_is_plan_from() {
        let workspace = Workspace::new([Package::new(
            cargo("core"),
            Version::new(0, 1, 4),
            ResolvesDependenciesAt::Install,
            true,
            vec![],
        )])
        .expect("workspace");

        let plan = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            |_| Version::new(0, 1, 3),
        )
        .expect("plan");

        let core = plan.get(&cargo("core")).expect("core");
        assert_eq!(core.from(), &Version::new(0, 1, 3));
        assert_eq!(core.to(), &Version::new(0, 1, 4));
    }

    #[test]
    fn bump_overflow_surfaces_as_compose_error() {
        let workspace = Workspace::new([package(
            cargo("core"),
            ResolvesDependenciesAt::Install,
            vec![],
        )])
        .expect("workspace");

        let err = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            |_| Version::new(0, 0, u64::MAX),
        )
        .expect_err("overflow");
        assert_eq!(err, ComposeError::Bump(BumpError::Overflow));
    }

    #[test]
    fn a_cascade_carries_through_an_unmanaged_package() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("mid"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("leaf"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(cargo("mid"), DependencyKind::cargo(CargoKind::Normal))],
            ),
        ])
        .expect("workspace");

        let all = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, edge| Some(edge.range.clone()),
            tag_versions(&workspace),
        )
        .expect("plan");
        assert!(all.get(&cargo("mid")).is_some());
        assert!(all.get(&cargo("leaf")).is_some());

        let plan = compose_managed(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |package| package.id() != &cargo("mid"),
        )
        .expect("intent managed");
        assert!(plan.get(&cargo("core")).is_some());
        assert!(plan.get(&cargo("mid")).is_none());
        let leaf = plan
            .get(&cargo("leaf"))
            .expect("leaf ships core through mid");
        assert_eq!(
            leaf.source(),
            &ChangeSource::Cascade {
                trigger: cargo("core")
            }
        );
    }

    /// `cli` takes `lib` through `glue`, a pnpm project with no version; with
    /// a manifest oakum cannot read, the walk past `glue` cannot finish, while
    /// a release reaching only managed packages still plans.
    #[test]
    fn a_cascade_through_a_project_with_no_version_needs_every_manifest_read() {
        use crate::plan::workspace::{PassThrough, UnreadManifests};
        let npm = |name: &str| PackageId::new(Ecosystem::Npm, name);
        let workspace = |unread: Vec<String>| {
            Workspace::new(["cli", "lib"].map(|name| {
                Package::new(
                    npm(name),
                    Version::new(0, 1, 0),
                    ResolvesDependenciesAt::Install,
                    true,
                    vec![],
                )
            }))
            .expect("workspace")
            .with_pass_through(vec![PassThrough {
                id: npm("glue"),
                dir: "glue".into(),
                takes: vec![npm("lib")],
                taken_by: vec![npm("cli")],
            }])
            .expect("pass-through")
            .with_unread_manifests(unread)
        };
        let plan = |workspace: &Workspace, name: &str| {
            compose_managed(
                workspace,
                &intent(vec![(npm(name), BumpLevel::Patch)]),
                |_| Versioning::ZeroMajor,
                CascadeAs::Patch,
                |_| true,
            )
        };

        let read = plan(&workspace(Vec::new()), "lib").expect("plan");
        assert_eq!(
            read.get(&npm("cli")).map(PlannedChange::source),
            Some(&ChangeSource::Cascade {
                trigger: npm("lib")
            })
        );

        let unread = vec![String::from("x/package.yaml")];
        assert_eq!(
            plan(&workspace(unread.clone()), "lib"),
            Err(ComposeError::Unread(UnreadManifests {
                paths: unread.clone()
            }))
        );
        assert!(plan(&workspace(unread), "cli").is_ok());
    }

    #[test]
    fn a_cascade_through_unmanaged_packages_stops_where_an_edge_would() {
        let bin = ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget);
        let normal = || DependencyKind::cargo(CargoKind::Normal);
        let ranged = |on: &str, range: &str| Dependency {
            on: on.into(),
            kind: normal(),
            declared_as: on.into(),
            range: DeclaredRange::Plain(
                crate::plan::Bounds::from_cargo_text(range).expect("range"),
            ),
        };
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(cargo("a"), bin, vec![edge(cargo("core"), normal())]),
            package(cargo("b"), bin, vec![edge(cargo("a"), normal())]),
            package(cargo("top"), bin, vec![edge(cargo("b"), normal())]),
            package(
                cargo("dev"),
                bin,
                vec![edge(
                    cargo("b"),
                    DependencyKind::cargo(CargoKind::Development),
                )],
            ),
            package(
                cargo("admits"),
                ResolvesDependenciesAt::Install,
                vec![ranged("core", "^0.1")],
            ),
            package(cargo("above"), bin, vec![edge(cargo("admits"), normal())]),
        ])
        .expect("workspace");
        let unmanaged = [cargo("a"), cargo("b"), cargo("admits")];
        let plan_as = |cascade_as| {
            compose_managed(
                &workspace,
                &intent(vec![(cargo("core"), BumpLevel::Patch)]),
                |_| Versioning::ZeroMajor,
                cascade_as,
                |package| !unmanaged.contains(package.id()),
            )
            .expect("intent managed")
        };

        let plan = plan_as(CascadeAs::Patch);
        let planned: Vec<&str> = plan.changes().keys().map(|id| id.name.as_str()).collect();
        assert_eq!(planned, ["core", "top"]);
        assert_eq!(
            plan.get(&cargo("top")).expect("top").source(),
            &ChangeSource::Cascade {
                trigger: cargo("core")
            }
        );

        let rewrite_only = plan_as(CascadeAs::None);
        let planned: Vec<&str> = rewrite_only
            .changes()
            .keys()
            .map(|id| id.name.as_str())
            .collect();
        assert_eq!(planned, ["core"]);
    }

    #[test]
    fn a_direct_cascade_onto_a_managed_dependent_is_kept() {
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("mid"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("leaf"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![edge(
                    cargo("core"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
        ])
        .expect("workspace");

        let plan = compose_managed(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |package| package.id() != &cargo("mid"),
        )
        .expect("intent managed");
        assert!(plan.get(&cargo("core")).is_some());
        assert!(plan.get(&cargo("mid")).is_none());
        assert!(
            plan.get(&cargo("leaf")).is_some(),
            "direct cascade from managed intent must remain"
        );
    }

    /// `a` sorts first, so the walk reaches `leaf` through it before `z`.
    #[test]
    fn a_managed_package_another_managed_trigger_reaches_survives_an_excluded_one() {
        let binary = ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget);
        let workspace = Workspace::new([
            package(cargo("root"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("a"),
                binary,
                vec![edge(
                    cargo("root"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("z"),
                binary,
                vec![edge(
                    cargo("root"),
                    DependencyKind::cargo(CargoKind::Normal),
                )],
            ),
            package(
                cargo("leaf"),
                binary,
                vec![
                    edge(cargo("a"), DependencyKind::cargo(CargoKind::Normal)),
                    edge(cargo("z"), DependencyKind::cargo(CargoKind::Normal)),
                ],
            ),
        ])
        .expect("workspace");

        let plan = compose_managed(
            &workspace,
            &intent(vec![(cargo("root"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |package| package.id() != &cargo("a"),
        )
        .expect("intent managed");
        assert!(plan.get(&cargo("a")).is_none());
        assert_eq!(
            plan.get(&cargo("leaf")).map(PlannedChange::source),
            Some(&ChangeSource::Cascade {
                trigger: cargo("z")
            })
        );
    }

    #[test]
    fn unmanaged_release_intent_is_refused() {
        let workspace = Workspace::new([package(
            cargo("core"),
            ResolvesDependenciesAt::Install,
            vec![],
        )])
        .expect("workspace");
        let err = compose_managed(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_| false,
        )
        .expect_err("unmanaged intent");
        assert_eq!(err, ComposeError::Unmanaged(cargo("core")));
    }

    /// `none` plans no change, so it names an unmanaged package freely (ADR-0028).
    #[test]
    fn a_none_entry_for_an_unmanaged_package_plans_nothing() {
        let workspace = Workspace::new([package(
            cargo("core"),
            ResolvesDependenciesAt::Install,
            vec![],
        )])
        .expect("workspace");
        let plan = compose_managed(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::None)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_| false,
        )
        .expect("none is not release intent");
        assert!(plan.is_empty());
    }

    #[test]
    fn duplicate_and_self_edges_still_order_the_package() {
        let mut build_edge = edge(cargo("core"), DependencyKind::cargo(CargoKind::Build));
        build_edge.declared_as = String::from("core-build");
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("app"),
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
                vec![
                    edge(cargo("core"), DependencyKind::cargo(CargoKind::Normal)),
                    build_edge,
                    edge(cargo("app"), DependencyKind::cargo(CargoKind::Normal)),
                ],
            ),
        ])
        .expect("workspace");

        let plan = compose(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
        )
        .expect("plan");

        assert!(plan.get(&cargo("app")).is_some(), "{plan:?}");
    }

    #[test]
    fn an_overflow_reports_before_a_later_unknown_intent() {
        let workspace = Workspace::new([Package::new(
            cargo("a"),
            Version::new(0, 1, u64::MAX),
            ResolvesDependenciesAt::Install,
            true,
            vec![],
        )])
        .expect("workspace");

        let err = compose(
            &workspace,
            &intent(vec![
                (cargo("a"), BumpLevel::Patch),
                (cargo("z"), BumpLevel::Patch),
            ]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
        )
        .expect_err("a's patch overflows");
        assert!(matches!(err, ComposeError::Bump(_)), "{err:?}");
    }
}
