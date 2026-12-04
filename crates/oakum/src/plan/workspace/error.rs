//! Why a set of packages cannot become a [`Workspace`](super::Workspace).

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use super::{DependencyKind, Ecosystem, PackageId, RangeProtocol};

/// A workspace that cannot be planned over, reported before any planning starts.
///
/// Messages name packages and manifest keys rather than files. Discovery holds
/// the paths and is where a location belongs in a message; by the time a
/// [`Package`](super::Package) exists the path is deliberately gone, so nothing in the planner
/// can reach for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceError {
    Empty,
    DuplicatePackage {
        id: PackageId,
    },
    CrossEcosystemDependency {
        dependent: PackageId,
        dependency: PackageId,
    },
    KindNotInEcosystem {
        dependent: PackageId,
        dependency: PackageId,
        kind: DependencyKind,
    },
    TargetNotInEcosystem {
        dependent: PackageId,
        dependency: PackageId,
        target: String,
    },
    RangeNotInEcosystem {
        dependent: PackageId,
        dependency: PackageId,
        protocol: RangeProtocol,
    },
    /// Bounds or path-linked shape that cannot appear on this ecosystem
    /// (ADR-0026): e.g. [`DeclaredRange::PathLinked`](super::DeclaredRange::PathLinked)
    /// on npm, or [`Bounds::Npm`](crate::plan::bounds::Bounds::Npm) on a Cargo plain.
    BoundsNotInEcosystem {
        dependent: PackageId,
        dependency: PackageId,
    },
    UnknownDependency {
        dependent: PackageId,
        dependency: PackageId,
    },
    DuplicateEdge {
        dependent: PackageId,
        declared_as: String,
        section: &'static str,
        target: Option<String>,
    },
    /// A dependency cycle naming two or more packages. `path` is the cycle
    /// walk with the first id repeated at the end (`a → b → a`).
    Cycle {
        path: Vec<PackageId>,
    },
}

impl fmt::Display for WorkspaceError {
    // Each variant needs its own wording; folding them into helpers obscures the
    // message that discovery surfaces.
    #[expect(clippy::too_many_lines)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str(
                "discovery reported no packages; a workspace file above the repository root can \
                 reparent the workspace, so check which root the package manager resolved",
            ),
            Self::DuplicatePackage { id } => {
                write!(f, "the workspace reports {id} more than once")
            }
            Self::CrossEcosystemDependency {
                dependent,
                dependency,
            } => write!(
                f,
                "{dependent} declares an edge on {dependency}, which no manifest can express"
            ),
            Self::KindNotInEcosystem {
                dependent,
                dependency,
                kind,
            } => {
                write!(
                    f,
                    "{dependent} declares {dependency} with kind {kind}, which {} has no section for",
                    dependent.ecosystem
                )?;
                // Cargo does have optional dependencies, so the bare message
                // reads as "unsupported" when the fault is a mis-mapped kind.
                if (dependent.ecosystem, kind) == (Ecosystem::Cargo, &DependencyKind::Optional) {
                    f.write_str(
                        "; Cargo declares optional dependencies as `optional = true` entries in \
                         [dependencies], which is the normal kind",
                    )?;
                }
                Ok(())
            }
            Self::TargetNotInEcosystem {
                dependent,
                dependency,
                target,
            } => write!(
                f,
                "{dependent} declares {dependency} under target `{target}`, which {} has no tables for",
                dependent.ecosystem
            ),
            Self::RangeNotInEcosystem {
                dependent,
                dependency,
                protocol,
            } => {
                write!(
                    f,
                    "{dependent} declares {dependency} with a `{protocol}` range, which {} has no \
                     protocol for",
                    dependent.ecosystem
                )?;
                // Cargo is the only ecosystem this variant can name today, so the
                // ecosystem half is pre-armed rather than live: a third one
                // without range protocols must not be handed Cargo's advice.
                if (dependent.ecosystem, protocol) == (Ecosystem::Cargo, &RangeProtocol::Workspace)
                {
                    f.write_str(
                        "; Cargo's `workspace = true` inheritance is a different mechanism and \
                         reaches the planner as a plain range",
                    )?;
                }
                Ok(())
            }
            Self::BoundsNotInEcosystem {
                dependent,
                dependency,
            } => write!(
                f,
                "{dependent} declares {dependency} with a range shape {} cannot express",
                dependent.ecosystem
            ),
            Self::UnknownDependency {
                dependent,
                dependency,
            } => write!(
                f,
                "{dependent} depends on {dependency}, which the workspace does not contain"
            ),
            Self::DuplicateEdge {
                dependent,
                declared_as,
                section,
                target,
            } => match target {
                Some(target) => write!(
                    f,
                    "{dependent} declares `{declared_as}` more than once in \
                     [target.'{target}'.{section}]"
                ),
                None => write!(
                    f,
                    "{dependent} declares `{declared_as}` more than once in {section}"
                ),
            },
            Self::Cycle { path } => {
                debug_assert!(
                    path.len() >= 3 && path.first() == path.last(),
                    "Cycle.path must be a closed multi-package walk"
                );
                f.write_str("found cycle in dependency graph: ")?;
                for (i, id) in path.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" -> ")?;
                    }
                    write!(f, "{id}")?;
                }
                Ok(())
            }
        }
    }
}

impl core::error::Error for WorkspaceError {}
