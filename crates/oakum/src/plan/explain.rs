//! Decision trace for `--explain` (ADR-0009 / ADR-0010 / ADR-0022 / ADR-0026).
//!
//! Built from a finished [`Plan`] and the workspace facts compose used. Covers
//! every planned bump (including zero-major remaps) and every edge evaluation
//! from those bumps, including decisions not to cascade. States the reason for
//! a skip; does not warn when a library correctly stays put.

use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use semver::Version;

use super::bump::{AppliedBump, BumpLevel};
use super::cascade::{edge_cascades, CascadeAs, CascadeDecision};
use super::compose::{ChangeSource, Plan, PlannedChange};
use super::workspace::{DeclaredRange, Dependency, DependencyKind, Package, PackageId, Workspace};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Explain {
    entries: Vec<ExplainEntry>,
}

impl Explain {
    #[must_use]
    pub fn entries(&self) -> &[ExplainEntry] {
        &self.entries
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

impl fmt::Display for Explain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, entry) in self.entries.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(f, "{entry}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExplainEntry {
    Bump {
        id: PackageId,
        from: Version,
        to: Version,
        applied: AppliedBump,
        source: ChangeSource,
    },
    /// One dependent may declare the same package under several sections,
    /// aliases, or target tables; `kind`, `declared_as`, and `target` identify
    /// which edge ([`Workspace::dependents`] yields one item per edge).
    Edge {
        trigger: PackageId,
        dependent: PackageId,
        kind: DependencyKind,
        declared_as: String,
        target: Option<String>,
        /// Same rules as [`super::cascade::cascading_dependents`], not
        /// working-tree [`super::cascade::cascade_decision`].
        decision: CascadeDecision,
        published_range: Option<DeclaredRange>,
        action: EdgeAction,
    },
    /// A hop a cascade took past what oakum does not version (ADR-0046): onto
    /// a pnpm project with no version, whose edges oakum knows by name only,
    /// or out of an unversioned node along a path compose recorded.
    Carried {
        trigger: PackageId,
        dependent: PackageId,
        action: EdgeAction,
    },
}

impl fmt::Display for ExplainEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Carried {
                trigger,
                dependent,
                action,
            } => write!(f, "edge {trigger} → {dependent} (carried) → {action}"),
            Self::Bump {
                id,
                from,
                to,
                applied,
                source,
            } => {
                write!(f, "bump {id}: {from} → {to} ({})", applied.effective())?;
                if applied.was_remapped() {
                    write!(
                        f,
                        "; {} remapped {} → {}",
                        applied.versioning(),
                        applied.requested(),
                        applied.effective()
                    )?;
                }
                match source {
                    ChangeSource::Intent => write!(f, "; intent"),
                    ChangeSource::Cascade { trigger } => {
                        write!(f, "; cascade from {trigger}")
                    }
                }
            }
            Self::Edge {
                trigger,
                dependent,
                kind,
                declared_as,
                target,
                decision,
                published_range,
                action,
            } => {
                write!(f, "edge {trigger} → {dependent} ({kind} as {declared_as}")?;
                if let Some(target) = target {
                    write!(f, ", target {target}")?;
                }
                write!(f, "): {decision}")?;
                if let Some(range) = published_range {
                    match range {
                        DeclaredRange::PathLinked => {
                            write!(f, "; declared path-linked (no version)")?;
                        }
                        DeclaredRange::Catalog { bounds, .. } => {
                            write!(f, "; declared {range} (= {bounds})")?;
                        }
                        _ => write!(f, "; declared {range}")?,
                    }
                }
                write!(f, " → {action}")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EdgeAction {
    Cascade(BumpLevel),
    /// Dependency rewrite only ([`CascadeAs::None`]).
    RewriteOnly,
    /// Not a runtime edge (ADR-0008).
    SkipNotRuntime,
    /// Install-time edge; the published range still admits the new version.
    SkipRangeSatisfied,
    /// Install-time edge with no declaration at the last reachable tag.
    SkipNoPublishedRange,
    /// The edge fires onto a package the config does not version, and the
    /// cascade carries on along the runtime edges onto that package.
    CarryUnmanaged,
    /// [`EdgeAction::CarryUnmanaged`] onto a node no planned cascade went past.
    CarryUnmanagedNowhere,
}

impl fmt::Display for EdgeAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cascade(level) => write!(f, "cascade {level}"),
            Self::RewriteOnly => f.write_str("rewrite only"),
            Self::SkipNotRuntime => f.write_str("skip (not runtime)"),
            Self::SkipRangeSatisfied => f.write_str("skip (range still satisfied)"),
            Self::SkipNoPublishedRange => f.write_str("skip (no declared range)"),
            Self::CarryUnmanaged => f.write_str("carry on (not version-managed)"),
            Self::CarryUnmanagedNowhere => {
                f.write_str("carry on (not version-managed); the plan took no path past it")
            }
        }
    }
}

/// Trace a finished plan under the same cascade inputs compose used.
///
/// Every planned package is a trigger; each declared edge onto it is recorded
/// (including development). Self-edges are omitted: they cannot cascade onto
/// another package. A firing edge onto a package `plan` does not hold is one
/// [`super::compose::compose_managed`] did not manage.
///
/// Classification matches [`super::cascade::cascading_dependents`]: build-time
/// Always short-circuits before `published_range_of`; install-time edges use the
/// published declaration (ADR-0014), including path-linked Always (ADR-0026).
///
/// `cascade_as` and `published_range_of` must match the values passed to
/// [`super::compose::compose`] for `plan`. Mismatched inputs produce a trace that
/// does not describe that plan.
pub fn explain_plan<R>(
    workspace: &Workspace,
    plan: &Plan,
    cascade_as: CascadeAs,
    mut published_range_of: R,
) -> Explain
where
    R: FnMut(&Package, &Dependency) -> Option<DeclaredRange>,
{
    let mut entries = Vec::new();
    // A firing edge the plan has no package for is one compose carried on
    // past; only a cascade that bumps carries.
    let bumps = cascade_as.bump_level().is_some();
    // Every node on a path the plan took; it went past no other.
    let taken: BTreeSet<&PackageId> = plan
        .changes()
        .values()
        .filter_map(PlannedChange::carried)
        .flat_map(|(_, via)| via)
        .collect();
    let carry = |onto: &PackageId| {
        if taken.contains(onto) {
            EdgeAction::CarryUnmanaged
        } else {
            EdgeAction::CarryUnmanagedNowhere
        }
    };

    for change in plan.changes().values() {
        entries.push(bump_entry(change));

        for (dependent, edge) in workspace.dependents(change.id()) {
            if dependent.id() == change.id() {
                continue;
            }
            let mut entry =
                edge_entry(change, dependent, edge, cascade_as, &mut published_range_of);
            if let ExplainEntry::Edge { action, .. } = &mut entry {
                if matches!(action, EdgeAction::Cascade(_)) && plan.get(dependent.id()).is_none() {
                    *action = carry(dependent.id());
                }
            }
            entries.push(entry);
        }
        if bumps {
            entries.extend(
                projects_taking(workspace, change.id())
                    .into_iter()
                    .map(|project| ExplainEntry::Carried {
                        trigger: change.id().clone(),
                        action: carry(&project),
                        dependent: project,
                    }),
            );
        }
    }

    // Past its first edge, a carried cascade is the path compose recorded.
    let mut hops = BTreeSet::new();
    for change in plan.changes().values() {
        let Some((trigger, via)) = change.carried() else {
            continue;
        };
        let Some((last, between)) = via.split_last() else {
            continue;
        };
        let mut at = core::iter::once(trigger).chain(between).peekable();
        while let Some(from) = at.next() {
            let to = at.peek().copied().unwrap_or(last);
            if from != trigger && hops.insert((from.clone(), to.clone())) {
                entries.push(ExplainEntry::Carried {
                    trigger: from.clone(),
                    dependent: to.clone(),
                    action: EdgeAction::CarryUnmanaged,
                });
            }
        }
        entries.push(ExplainEntry::Carried {
            trigger: last.clone(),
            dependent: change.id().clone(),
            action: fire_action(cascade_as),
        });
    }

    Explain { entries }
}

/// The pnpm projects with no version that take `id`, as compose's walk reads
/// them from [`Workspace::runtime_dependent_nodes`].
fn projects_taking(workspace: &Workspace, id: &PackageId) -> Vec<PackageId> {
    workspace
        .pass_through()
        .iter()
        .filter(|project| project.takes.contains(id))
        .map(|project| project.id.clone())
        .collect()
}

fn bump_entry(change: &PlannedChange) -> ExplainEntry {
    ExplainEntry::Bump {
        id: change.id().clone(),
        from: change.from().clone(),
        to: change.to().clone(),
        applied: change.applied(),
        source: change.source().clone(),
    }
}

fn edge_entry<R>(
    trigger: &PlannedChange,
    dependent: &Package,
    edge: &Dependency,
    cascade_as: CascadeAs,
    published_range_of: &mut R,
) -> ExplainEntry
where
    R: FnMut(&Package, &Dependency) -> Option<DeclaredRange>,
{
    let identity = |decision, published_range, action| ExplainEntry::Edge {
        trigger: trigger.id().clone(),
        dependent: dependent.id().clone(),
        kind: edge.kind.clone(),
        declared_as: edge.declared_as.clone(),
        target: edge.kind.target().map(String::from),
        decision,
        published_range,
        action,
    };

    if !edge.kind.is_runtime() {
        return identity(CascadeDecision::Never, None, EdgeAction::SkipNotRuntime);
    }

    if dependent.resolves_dependencies_at().is_build() {
        return identity(CascadeDecision::Always, None, fire_action(cascade_as));
    }

    match published_range_of(dependent, edge) {
        None => identity(
            CascadeDecision::IfRangeUnsatisfied,
            None,
            EdgeAction::SkipNoPublishedRange,
        ),
        Some(published) => {
            let decision = if published.is_path_linked() {
                CascadeDecision::Always
            } else {
                CascadeDecision::IfRangeUnsatisfied
            };
            let fires = edge_cascades(dependent, edge, &published, trigger.from(), trigger.to());
            let action = if fires {
                fire_action(cascade_as)
            } else {
                EdgeAction::SkipRangeSatisfied
            };
            identity(decision, Some(published), action)
        }
    }
}

fn fire_action(cascade_as: CascadeAs) -> EdgeAction {
    match cascade_as.bump_level() {
        Some(level) => EdgeAction::Cascade(level),
        None => EdgeAction::RewriteOnly,
    }
}

#[cfg(test)]
mod tests {
    use alloc::collections::{BTreeMap, BTreeSet};
    use alloc::string::{String, ToString};
    use alloc::vec;
    use alloc::vec::Vec;

    use semver::Version;

    use super::*;
    use crate::plan::aggregate::{aggregate, AggregatedBump, BumpFile};
    use crate::plan::bump::{BumpLevel, Versioning};
    use crate::plan::compose::{compose, compose_managed, compose_with};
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

    fn plan_and_explain(
        workspace: &Workspace,
        entries: Vec<(PackageId, BumpLevel)>,
    ) -> (Plan, Explain) {
        let plan = compose(
            workspace,
            &intent(entries),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
        )
        .expect("plan");
        let explain = explain_plan(workspace, &plan, CascadeAs::Patch, |_, edge| {
            Some(edge.range.clone())
        });
        (plan, explain)
    }

    fn edge_actions(explain: &Explain) -> Vec<(&PackageId, &PackageId, &EdgeAction)> {
        explain
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                ExplainEntry::Edge {
                    trigger,
                    dependent,
                    action,
                    ..
                }
                | ExplainEntry::Carried {
                    trigger,
                    dependent,
                    action,
                } => Some((trigger, dependent, action)),
                ExplainEntry::Bump { .. } => None,
            })
            .collect()
    }

    fn edge_between<'a>(
        explain: &'a Explain,
        trigger: &PackageId,
        dependent: &PackageId,
    ) -> &'a ExplainEntry {
        explain
            .entries()
            .iter()
            .find(|entry| match entry {
                ExplainEntry::Edge {
                    trigger: t,
                    dependent: d,
                    ..
                } => t == trigger && d == dependent,
                ExplainEntry::Bump { .. } | ExplainEntry::Carried { .. } => false,
            })
            .expect("edge entry")
    }

    #[test]
    fn library_skip_names_range_still_satisfied() {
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

        let (plan, explain) = plan_and_explain(&workspace, vec![(cargo("core"), BumpLevel::Patch)]);
        assert!(plan.get(&cargo("lib")).is_none());

        match edge_between(&explain, &cargo("core"), &cargo("lib")) {
            ExplainEntry::Edge {
                decision,
                action,
                published_range,
                ..
            } => {
                assert_eq!(*decision, CascadeDecision::IfRangeUnsatisfied);
                assert_eq!(*action, EdgeAction::SkipRangeSatisfied);
                assert!(published_range.is_some());
            }
            ExplainEntry::Bump { .. } | ExplainEntry::Carried { .. } => panic!("expected edge"),
        }

        let text = explain.to_string();
        assert!(text.contains("if-range-unsatisfied"), "{text}");
        assert!(text.contains("skip (range still satisfied)"), "{text}");
        assert!(text.contains("^0.1.3"), "{text}");
    }

    #[test]
    fn binary_always_cascade_is_stated() {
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

        let (plan, explain) = plan_and_explain(&workspace, vec![(cargo("core"), BumpLevel::Patch)]);
        assert!(plan.get(&cargo("cli")).is_some());

        match edge_between(&explain, &cargo("core"), &cargo("cli")) {
            ExplainEntry::Edge {
                decision,
                published_range,
                action,
                ..
            } => {
                assert_eq!(*decision, CascadeDecision::Always);
                assert!(published_range.is_none());
                assert_eq!(*action, EdgeAction::Cascade(BumpLevel::Patch));
            }
            ExplainEntry::Bump { .. } | ExplainEntry::Carried { .. } => panic!("expected edge"),
        }

        let text = explain.to_string();
        assert!(text.contains("always"), "{text}");
        assert!(text.contains("cascade from"), "{text}");
        assert!(text.contains("; intent"), "{text}");
    }

    #[test]
    fn development_edge_is_never_not_wallpaper_warn() {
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
        ])
        .expect("workspace");

        let (_, explain) = plan_and_explain(&workspace, vec![(cargo("core"), BumpLevel::Minor)]);
        let text = explain.to_string();
        assert!(text.contains("never"), "{text}");
        assert!(text.contains("skip (not runtime)"), "{text}");
    }

    #[test]
    fn zero_major_remap_is_named_on_bump() {
        let workspace = Workspace::new([package(
            cargo("core"),
            ResolvesDependenciesAt::Install,
            vec![],
        )])
        .expect("workspace");

        let (plan, explain) = plan_and_explain(&workspace, vec![(cargo("core"), BumpLevel::Major)]);
        let core = plan.get(&cargo("core")).expect("core");
        assert!(core.applied().was_remapped());
        assert_eq!(core.to(), &Version::new(0, 2, 0));

        let text = explain.to_string();
        assert!(text.contains("zero-major remapped major → minor"), "{text}");
    }

    #[test]
    fn rewrite_only_when_cascade_as_none() {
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

        let plan = compose(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::None,
        )
        .expect("plan");
        assert!(plan.get(&cargo("cli")).is_none());

        let explain = explain_plan(&workspace, &plan, CascadeAs::None, |_, edge| {
            Some(edge.range.clone())
        });
        assert_eq!(
            edge_actions(&explain)
                .into_iter()
                .find(|(_, d, _)| **d == cargo("cli"))
                .expect("edge")
                .2,
            &EdgeAction::RewriteOnly
        );
        assert!(explain.to_string().contains("rewrite only"));
    }

    #[test]
    fn no_published_range_is_stated() {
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
            |_, _| None,
            |id| {
                workspace
                    .get(id)
                    .expect("package in workspace")
                    .version()
                    .clone()
            },
        )
        .expect("plan");
        assert!(plan.get(&cargo("lib")).is_none());

        let explain = explain_plan(&workspace, &plan, CascadeAs::Patch, |_, _| None);
        assert_eq!(
            edge_actions(&explain)[0].2,
            &EdgeAction::SkipNoPublishedRange
        );
        assert!(explain.to_string().contains("skip (no declared range)"));
    }

    #[test]
    fn path_linked_published_range_always_cascades() {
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
            |_, _| Some(DeclaredRange::PathLinked),
            |id| {
                workspace
                    .get(id)
                    .expect("package in workspace")
                    .version()
                    .clone()
            },
        )
        .expect("plan");
        assert!(plan.get(&cargo("lib")).is_some());

        let explain = explain_plan(&workspace, &plan, CascadeAs::Patch, |_, _| {
            Some(DeclaredRange::PathLinked)
        });
        match edge_between(&explain, &cargo("core"), &cargo("lib")) {
            ExplainEntry::Edge {
                decision,
                action,
                published_range,
                ..
            } => {
                assert_eq!(*decision, CascadeDecision::Always);
                assert_eq!(*action, EdgeAction::Cascade(BumpLevel::Patch));
                assert_eq!(*published_range, Some(DeclaredRange::PathLinked));
            }
            ExplainEntry::Bump { .. } | ExplainEntry::Carried { .. } => panic!("expected edge"),
        }
        let text = explain.to_string();
        assert!(text.contains("always"), "{text}");
        assert!(text.contains("path-linked (no version)"), "{text}");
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

        let (plan, explain) = plan_and_explain(&workspace, vec![(cargo("core"), BumpLevel::Minor)]);
        assert!(plan.get(&cargo("lib")).is_some());

        match edge_between(&explain, &cargo("core"), &cargo("lib")) {
            ExplainEntry::Edge {
                decision, action, ..
            } => {
                assert_eq!(*decision, CascadeDecision::IfRangeUnsatisfied);
                assert_eq!(*action, EdgeAction::Cascade(BumpLevel::Patch));
            }
            ExplainEntry::Bump { .. } | ExplainEntry::Carried { .. } => panic!("expected edge"),
        }
        let text = explain.to_string();
        assert!(text.contains("if-range-unsatisfied"), "{text}");
        assert!(text.contains("cascade patch"), "{text}");
    }

    #[test]
    fn build_time_always_does_not_call_published_range_of() {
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
            CascadeAs::Patch,
            |_, _| panic!("build-time Always must not look up published range"),
            |id| {
                workspace
                    .get(id)
                    .expect("package in workspace")
                    .version()
                    .clone()
            },
        )
        .expect("plan");

        let explain = explain_plan(&workspace, &plan, CascadeAs::Patch, |_, _| {
            panic!("build-time Always must not look up published range")
        });
        match edge_between(&explain, &cargo("core"), &cargo("cli")) {
            ExplainEntry::Edge {
                decision,
                published_range,
                action,
                ..
            } => {
                assert_eq!(*decision, CascadeDecision::Always);
                assert!(published_range.is_none());
                assert_eq!(*action, EdgeAction::Cascade(BumpLevel::Patch));
            }
            ExplainEntry::Bump { .. } | ExplainEntry::Carried { .. } => panic!("expected edge"),
        }
    }

    #[test]
    fn working_tree_path_linked_uses_published_plain_for_gate() {
        let mut dep = edge(cargo("core"), DependencyKind::cargo(CargoKind::Normal));
        dep.range = DeclaredRange::PathLinked;
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(cargo("lib"), ResolvesDependenciesAt::Install, vec![dep]),
        ])
        .expect("workspace");

        let published =
            DeclaredRange::Plain(crate::plan::Bounds::from_cargo_text("^0.1.3").expect("range"));
        let plan = compose_with(
            &workspace,
            &intent(vec![(cargo("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_, _| Some(published.clone()),
            |id| {
                workspace
                    .get(id)
                    .expect("package in workspace")
                    .version()
                    .clone()
            },
        )
        .expect("plan");
        assert!(plan.get(&cargo("lib")).is_none());

        let explain = explain_plan(&workspace, &plan, CascadeAs::Patch, |_, _| {
            Some(published.clone())
        });
        match edge_between(&explain, &cargo("core"), &cargo("lib")) {
            ExplainEntry::Edge {
                decision, action, ..
            } => {
                assert_eq!(*decision, CascadeDecision::IfRangeUnsatisfied);
                assert_eq!(*action, EdgeAction::SkipRangeSatisfied);
            }
            ExplainEntry::Bump { .. } | ExplainEntry::Carried { .. } => panic!("expected edge"),
        }
    }

    #[test]
    fn catalog_display_is_protocol_token_with_bounds_beside() {
        use crate::plan::bounds::Bounds;
        use crate::plan::workspace::Tracking;

        let unnamed = DeclaredRange::Catalog {
            name: None,
            bounds: Bounds::from_npm_text("1.5.0").expect("bounds"),
        };
        let named = DeclaredRange::Catalog {
            name: Some(String::from("default")),
            bounds: Bounds::from_npm_text("1.5.0").expect("bounds"),
        };
        assert_eq!(unnamed.to_string(), "catalog:");
        assert_eq!(named.to_string(), "catalog:default");
        assert_eq!(Tracking::Exact.to_string(), "*");
        assert_eq!(Tracking::Tilde.to_string(), "~");
        assert_eq!(Tracking::Caret.to_string(), "^");
        assert_eq!(
            DeclaredRange::Workspace(Bounds::from_cargo_text("^1.5.0").expect("bounds"))
                .to_string(),
            "workspace:^1.5.0"
        );
        assert_eq!(
            DeclaredRange::WorkspaceTracking(Tracking::Exact).to_string(),
            "workspace:*"
        );

        let unnamed_text = ExplainEntry::Edge {
            trigger: cargo("core"),
            dependent: cargo("lib"),
            kind: DependencyKind::cargo(CargoKind::Normal),
            declared_as: String::from("core"),
            target: None,
            decision: CascadeDecision::IfRangeUnsatisfied,
            published_range: Some(unnamed),
            action: EdgeAction::SkipRangeSatisfied,
        }
        .to_string();
        assert!(
            unnamed_text.contains("declared catalog: (= 1.5.0)"),
            "{unnamed_text}"
        );

        let named_text = ExplainEntry::Edge {
            trigger: cargo("core"),
            dependent: cargo("lib"),
            kind: DependencyKind::cargo(CargoKind::Normal),
            declared_as: String::from("core"),
            target: None,
            decision: CascadeDecision::IfRangeUnsatisfied,
            published_range: Some(named),
            action: EdgeAction::SkipRangeSatisfied,
        }
        .to_string();
        assert!(
            named_text.contains("declared catalog:default (= 1.5.0)"),
            "{named_text}"
        );
    }

    #[test]
    fn a_cascade_onto_an_unmanaged_package_carries_on_to_the_one_above() {
        let bin = ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget);
        let normal = || DependencyKind::cargo(CargoKind::Normal);
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(cargo("glue"), bin, vec![edge(cargo("core"), normal())]),
            package(cargo("cli"), bin, vec![edge(cargo("glue"), normal())]),
        ])
        .expect("workspace");
        let managed = |package: &Package| *package.id() != cargo("glue");
        let traced = |cascade_as| {
            let plan = compose_managed(
                &workspace,
                &intent(vec![(cargo("core"), BumpLevel::Patch)]),
                |_| Versioning::ZeroMajor,
                cascade_as,
                managed,
            )
            .expect("intent is managed");
            explain_plan(&workspace, &plan, cascade_as, |_, edge| {
                Some(edge.range.clone())
            })
        };

        let rewrite_only = traced(CascadeAs::None);
        assert_eq!(
            edge_actions(&rewrite_only),
            [(&cargo("core"), &cargo("glue"), &EdgeAction::RewriteOnly)],
            "nothing carries when nothing cascades"
        );

        let explain = traced(CascadeAs::Patch);
        let actions: Vec<(&str, &str, &EdgeAction)> = edge_actions(&explain)
            .into_iter()
            .map(|(from, to, action)| (from.name.as_str(), to.name.as_str(), action))
            .collect();
        assert_eq!(
            actions,
            [
                ("core", "glue", &EdgeAction::CarryUnmanaged),
                ("glue", "cli", &EdgeAction::Cascade(BumpLevel::Patch)),
            ]
        );
        assert!(explain
            .to_string()
            .contains("carry on (not version-managed)"));
    }

    /// `core` and a pnpm project with no version, `glue`, that takes it and
    /// is taken by each of `taken_by`; a patch to `core` under `cascade_as`.
    fn traced_through_glue(taken_by: &[&str], cascade_as: CascadeAs) -> Explain {
        let npm = |name: &str| PackageId::new(Ecosystem::Npm, name);
        let names: BTreeSet<&str> = ["core"].iter().chain(taken_by).copied().collect();
        let workspace = Workspace::new(names.into_iter().map(|name| {
            Package::new(
                npm(name),
                Version::new(0, 1, 0),
                ResolvesDependenciesAt::Install,
                true,
                vec![],
            )
        }))
        .expect("workspace")
        .with_pass_through(vec![crate::plan::workspace::PassThrough {
            id: npm("glue"),
            dir: "glue".into(),
            takes: vec![npm("core")],
            taken_by: taken_by.iter().map(|by| npm(by)).collect(),
        }])
        .expect("pass-through");
        let plan = compose_managed(
            &workspace,
            &intent(vec![(npm("core"), BumpLevel::Patch)]),
            |_| Versioning::ZeroMajor,
            cascade_as,
            |_| true,
        )
        .expect("plan");
        explain_plan(&workspace, &plan, cascade_as, |_, _| None)
    }

    /// Each hop of a carried cascade is the one compose took, whatever the
    /// projects are named and whatever else reaches them.
    #[test]
    fn a_carried_cascade_is_traced_along_the_path_compose_took() {
        use crate::plan::workspace::PassThrough;
        let npm = |name: &str| PackageId::new(Ecosystem::Npm, name);
        let project = |name: &str, takes: &[&str], taken_by: &[&str]| PassThrough {
            id: npm(name),
            dir: name.into(),
            takes: takes.iter().map(|on| npm(on)).collect(),
            taken_by: taken_by.iter().map(|by| npm(by)).collect(),
        };
        let landing = |names: &[&str], projects: Vec<PassThrough>, released: &str| {
            let workspace = Workspace::new(names.iter().map(|name| {
                Package::new(
                    npm(name),
                    Version::new(0, 1, 0),
                    ResolvesDependenciesAt::Install,
                    true,
                    vec![],
                )
            }))
            .expect("workspace")
            .with_pass_through(projects)
            .expect("pass-through");
            let plan = compose_managed(
                &workspace,
                &intent(vec![(npm(released), BumpLevel::Patch)]),
                |_| Versioning::ZeroMajor,
                CascadeAs::Patch,
                |_| true,
            )
            .expect("plan");
            explain_plan(&workspace, &plan, CascadeAs::Patch, |_, _| None)
                .entries()
                .iter()
                .filter_map(|entry| match entry {
                    ExplainEntry::Carried {
                        trigger,
                        dependent,
                        action: EdgeAction::Cascade(_),
                    } => Some((trigger.name.clone(), dependent.name.clone())),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let hop = |from: &str, to: &str| vec![(String::from(from), String::from(to))];

        assert_eq!(
            landing(
                &["mid", "cli"],
                vec![project("glue", &["mid", "cli"], &["cli"])],
                "mid"
            ),
            hop("glue", "cli"),
            "`cli` taking the project back hides nothing"
        );

        // `a` and `b` both reach `glue`, and the plan names `cli` from `a`:
        // the plan still went past `glue` for `b`'s hop onto it.
        let workspace = Workspace::new(["a", "b", "cli"].map(|name| {
            Package::new(
                npm(name),
                Version::new(0, 1, 0),
                ResolvesDependenciesAt::Install,
                true,
                vec![],
            )
        }))
        .expect("workspace")
        .with_pass_through(vec![project("glue", &["a", "b"], &["cli"])])
        .expect("pass-through");
        let plan = compose_managed(
            &workspace,
            &intent(vec![
                (npm("a"), BumpLevel::Patch),
                (npm("b"), BumpLevel::Patch),
            ]),
            |_| Versioning::ZeroMajor,
            CascadeAs::Patch,
            |_| true,
        )
        .expect("plan");
        let explain = explain_plan(&workspace, &plan, CascadeAs::Patch, |_, _| None);
        assert!(
            !edge_actions(&explain)
                .iter()
                .any(|(_, _, action)| **action == EdgeAction::CarryUnmanagedNowhere),
            "{explain}"
        );
        for first in ["m", "y"] {
            assert_eq!(
                landing(
                    &["b", "core"],
                    vec![
                        project(first, &["core"], &[]),
                        project("x", &[first, "b"], &["core"]),
                    ],
                    "b"
                ),
                hop("x", "core"),
                "with the other project named `{first}`"
            );
        }
    }

    #[test]
    fn a_hop_through_a_project_lands_only_where_compose_cascades() {
        let npm = |name: &str| PackageId::new(Ecosystem::Npm, name);
        assert_eq!(
            edge_actions(&traced_through_glue(&["cli"], CascadeAs::None)),
            [],
            "a managed `cli` above the project is not read as unversioned"
        );
        assert_eq!(
            edge_actions(&traced_through_glue(&["core"], CascadeAs::Patch)),
            [(
                &npm("core"),
                &npm("glue"),
                &EdgeAction::CarryUnmanagedNowhere
            )],
            "the hop back onto `core` cascades nothing"
        );
    }

    #[test]
    fn self_edge_is_omitted_from_explain() {
        let id = cargo("core");
        let workspace = Workspace::new([package(
            id.clone(),
            ResolvesDependenciesAt::Install,
            vec![edge(id.clone(), DependencyKind::cargo(CargoKind::Normal))],
        )])
        .expect("workspace");

        let (_, explain) = plan_and_explain(&workspace, vec![(id, BumpLevel::Patch)]);
        assert!(
            edge_actions(&explain).is_empty(),
            "self-edges must not appear: {explain}"
        );
    }

    #[test]
    fn multi_edge_entries_carry_manifest_identity() {
        let targeted = edge(
            cargo("core"),
            DependencyKind::Cargo {
                kind: CargoKind::Normal,
                target: Some(String::from("cfg(windows)")),
            },
        );
        let workspace = Workspace::new([
            package(cargo("core"), ResolvesDependenciesAt::Install, vec![]),
            package(
                cargo("plugin"),
                ResolvesDependenciesAt::Install,
                vec![
                    targeted,
                    edge(cargo("core"), DependencyKind::cargo(CargoKind::Development)),
                ],
            ),
        ])
        .expect("workspace");

        let (_, explain) = plan_and_explain(&workspace, vec![(cargo("core"), BumpLevel::Patch)]);
        let edges: Vec<_> = explain
            .entries()
            .iter()
            .filter_map(|e| match e {
                ExplainEntry::Edge {
                    kind,
                    target,
                    action,
                    ..
                } => Some((kind.clone(), target.as_deref(), action)),
                ExplainEntry::Bump { .. } | ExplainEntry::Carried { .. } => None,
            })
            .collect();
        assert_eq!(edges.len(), 2);
        assert!(edges.iter().any(|(k, t, a)| {
            matches!(
                k,
                DependencyKind::Cargo {
                    kind: CargoKind::Normal,
                    ..
                }
            ) && *t == Some("cfg(windows)")
                && **a == EdgeAction::SkipRangeSatisfied
        }));
        assert!(edges.iter().any(|(k, t, a)| {
            *k == DependencyKind::cargo(CargoKind::Development)
                && t.is_none()
                && **a == EdgeAction::SkipNotRuntime
        }));
        let text = explain.to_string();
        assert!(
            text.contains("normal as core, target cfg(windows)"),
            "{text}"
        );
        assert!(text.contains("development as core"), "{text}");
    }

    /// xorshift64, so a failing case reproduces from the seed.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 % n as u64).expect("less than n")
        }
    }

    /// Whether fired edges lead from `trigger` to `id` through packages
    /// `managed` rejects only.
    fn carried_to(
        fired: &BTreeMap<(&PackageId, &PackageId), bool>,
        trigger: &PackageId,
        id: &PackageId,
        managed: &dyn Fn(&PackageId) -> bool,
    ) -> bool {
        let mut seen = BTreeSet::from([trigger]);
        let mut at = vec![trigger];
        while let Some(from) = at.pop() {
            for ((_, to), _) in fired
                .iter()
                .filter(|((source, _), lands)| *source == from && **lands)
            {
                if *to == id {
                    return true;
                }
                if !managed(to) && seen.insert(*to) {
                    at.push(*to);
                }
            }
        }
        false
    }

    /// Whether `explain` and the `plan` it explains tell one story: each
    /// package requests the higher of its intent and, when an edge explain
    /// fires reaches it and `managed` accepts it, `cascade_as`; a cascade names
    /// a trigger whose fired edges reach it through unmanaged packages only;
    /// and an edge read as unmanaged lands on a package `managed` rejects.
    fn disagreement(
        workspace: &Workspace,
        intent: &BTreeMap<PackageId, AggregatedBump>,
        plan: &Plan,
        explain: &Explain,
        cascade_as: CascadeAs,
        managed: &dyn Fn(&PackageId) -> bool,
    ) -> Option<String> {
        let mut fired: BTreeMap<(&PackageId, &PackageId), bool> = BTreeMap::new();
        for entry in &explain.entries {
            let (ExplainEntry::Edge {
                trigger,
                dependent,
                action,
                ..
            }
            | ExplainEntry::Carried {
                trigger,
                dependent,
                action,
            }) = entry
            else {
                continue;
            };
            if matches!(
                action,
                EdgeAction::CarryUnmanaged | EdgeAction::CarryUnmanagedNowhere
            ) && managed(dependent)
            {
                return Some(alloc::format!(
                    "{trigger} -> {dependent} read as unmanaged onto a managed package"
                ));
            }
            let lands = matches!(
                action,
                EdgeAction::Cascade(_)
                    | EdgeAction::RewriteOnly
                    | EdgeAction::CarryUnmanaged
                    | EdgeAction::CarryUnmanagedNowhere
            );
            *fired.entry((trigger, dependent)).or_default() |= lands;
        }
        for package in workspace.packages() {
            let id = package.id();
            let intended = intent
                .get(id)
                .map(AggregatedBump::level)
                .filter(|level| level.is_release());
            let reached = fired.iter().any(|((_, to), lands)| *to == id && *lands);
            let cascaded = cascade_as.bump_level().filter(|_| reached && managed(id));
            let expected = intended.max(cascaded);
            let planned = plan.get(id);
            let agrees = planned.map(|change| change.applied().requested()) == expected
                && match planned.map(PlannedChange::source) {
                    Some(ChangeSource::Intent) => intended.is_some(),
                    Some(ChangeSource::Cascade { trigger }) => {
                        intended.is_none() && carried_to(&fired, trigger, id, managed)
                    }
                    None => true,
                };
            if !agrees {
                return Some(alloc::format!(
                    "{id}: planned as {:?}; intent {intended:?}, an edge reaches it {reached}, managed {}",
                    planned.map(|change| (change.applied().requested(), change.source())),
                    managed(id)
                ));
            }
        }
        None
    }

    /// Two to seven packages, each depending only on earlier ones or itself,
    /// sometimes twice on one; and the edges whose published range is absent.
    fn random_workspace(
        rng: &mut Rng,
    ) -> (Workspace, Vec<&'static str>, BTreeSet<(PackageId, String)>) {
        const NAMES: [&str; 8] = ["a", "b", "c", "d", "m", "x", "y", "z"];
        const RANGES: [&str; 5] = ["^0.1.3", "=0.1.3", "^0.1", "*", "^1.2"];
        const VERSIONS: [(u64, u64, u64); 3] = [(0, 1, 3), (1, 2, 3), (0, 0, 7)];
        const KINDS: [DependencyKind; 4] = [
            DependencyKind::cargo(CargoKind::Normal),
            DependencyKind::cargo(CargoKind::Normal),
            DependencyKind::cargo(CargoKind::Build),
            DependencyKind::cargo(CargoKind::Development),
        ];
        let mut names = NAMES.to_vec();
        for i in (1..names.len()).rev() {
            names.swap(i, rng.below(i + 1));
        }
        names.truncate(2 + rng.below(6));
        let mut packages = Vec::new();
        let mut unpublished = BTreeSet::new();
        for (i, name) in names.iter().enumerate() {
            let mut dependencies = Vec::new();
            for (j, on) in names[..=i].iter().enumerate() {
                if rng.below(if j == i { 8 } else { 3 }) != 0 {
                    continue;
                }
                for copy in 0..=usize::from(rng.below(4) == 0) {
                    let range = if rng.below(6) == 0 {
                        DeclaredRange::PathLinked
                    } else {
                        DeclaredRange::Plain(
                            crate::plan::Bounds::from_cargo_text(RANGES[rng.below(RANGES.len())])
                                .expect("range"),
                        )
                    };
                    let declared_as = alloc::format!("{on}-{copy}");
                    if rng.below(6) == 0 {
                        unpublished.insert((cargo(name), declared_as.clone()));
                    }
                    dependencies.push(Dependency {
                        on: String::from(*on),
                        kind: KINDS[rng.below(KINDS.len())].clone(),
                        declared_as,
                        range,
                    });
                }
            }
            let resolves = if rng.below(2) == 0 {
                ResolvesDependenciesAt::Install
            } else {
                ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget)
            };
            let (major, minor, patch) = VERSIONS[rng.below(VERSIONS.len())];
            packages.push(Package::new(
                cargo(name),
                Version::new(major, minor, patch),
                resolves,
                true,
                dependencies,
            ));
        }
        let workspace = Workspace::new(packages).expect("an acyclic workspace");
        (workspace, names, unpublished)
    }

    #[test]
    fn explain_fires_exactly_the_edges_compose_planned_through() {
        const LEVELS: [BumpLevel; 4] = [
            BumpLevel::None,
            BumpLevel::Patch,
            BumpLevel::Minor,
            BumpLevel::Major,
        ];
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        for case in 0..20_000 {
            let (workspace, names, unpublished) = random_workspace(&mut rng);
            let mut entries = Vec::new();
            for name in &names {
                if rng.below(3) == 0 {
                    entries.push((cargo(name), LEVELS[rng.below(LEVELS.len())]));
                }
            }
            let intent = intent(entries);
            // Minor is the level at which an edge can raise a package's own intent.
            let cascade_as = [CascadeAs::Patch, CascadeAs::Minor, CascadeAs::None][rng.below(3)];
            let unmanaged: BTreeSet<PackageId> = names
                .iter()
                .filter(|_| rng.below(5) == 0)
                .map(|name| cargo(name))
                .collect();
            let declared = |_: &Package, edge: &Dependency| Some(edge.range.clone());
            let published = |package: &Package, edge: &Dependency| {
                (!unpublished.contains(&(package.id().clone(), edge.declared_as.clone())))
                    .then(|| edge.range.clone())
            };

            // Managed sets go through `compose_managed`, absent published ranges
            // through `compose_with`: no entry point takes both.
            let with_managed = compose_managed(
                &workspace,
                &intent,
                |_| Versioning::ZeroMajor,
                cascade_as,
                |package| !unmanaged.contains(package.id()),
            );
            if let Ok(plan) = &with_managed {
                let explain = explain_plan(&workspace, plan, cascade_as, declared);
                let managed = |id: &PackageId| !unmanaged.contains(id);
                if let Some(why) =
                    disagreement(&workspace, &intent, plan, &explain, cascade_as, &managed)
                {
                    panic!("case {case} (managed): {why}\n{workspace:?}\n{intent:?}");
                }
            }
            let with_published = compose_with(
                &workspace,
                &intent,
                |_| Versioning::ZeroMajor,
                cascade_as,
                published,
                |id| workspace.get(id).expect("member").version().clone(),
            );
            if let Ok(plan) = &with_published {
                let explain = explain_plan(&workspace, plan, cascade_as, published);
                if let Some(why) =
                    disagreement(&workspace, &intent, plan, &explain, cascade_as, &|_| true)
                {
                    panic!("case {case} (published): {why}\n{workspace:?}\n{intent:?}");
                }
            }
        }
    }
}
