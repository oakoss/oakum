//! The range a dependent declares for a workspace member, and the protocols
//! that defer its bounds to publish time.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use semver::{Comparator, Op, Version, VersionReq};

use super::Ecosystem;
use crate::plan::bounds::Bounds;

/// How far a `workspace:` protocol range follows the package it points at.
///
/// pnpm's publish-time rewrites are what make this a declaration rather than a
/// convention: for a dependency at `1.5.0`, `workspace:*` publishes as an exact
/// `1.5.0`, `workspace:~` as `~1.5.0`, and `workspace:^` as `^1.5.0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tracking {
    /// `workspace:*`, and a bare `workspace:`, which pnpm treats as `workspace:*`.
    Exact,
    Tilde,
    Caret,
}

impl fmt::Display for Tracking {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Exact => "*",
            Self::Tilde => "~",
            Self::Caret => "^",
        })
    }
}

/// A prefix that replaces a range's bounds with a reference resolved at publish
/// time. Both are pnpm, yarn, and bun spellings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeProtocol {
    Workspace,
    Catalog,
}

impl fmt::Display for RangeProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Workspace => "workspace:",
            Self::Catalog => "catalog:",
        })
    }
}

/// The range a dependent declared for an intra-workspace dependency.
///
/// Two things are needed downstream and neither is recoverable from the other:
/// the bounds the published manifest imposes, which ADR-0010 gates the cascade
/// on, and the protocol prefix `version` has to write back.
///
/// Plain bounds are [`Bounds`]: Cargo text via [`Bounds::from_cargo_text`], npm
/// text via [`Bounds::from_npm_text`] (ADR-0026). Never parse npm strings with
/// `VersionReq` — bare `1.5.0` is a caret in Cargo and an exact pin in npm
/// (ADR-0018). Equality is ecosystem-aware for the same reason.
///
/// `workspace:` / `catalog:` arms also carry [`Bounds`]: after oakum peels the
/// protocol, the published range is still npm grammar on npm packages (including
/// `||`). Tracking forms expand at the tag version instead.
///
/// [`DeclaredRange::PathLinked`] is a Cargo path edge with no declared version:
/// there is nothing for ADR-0010's gate to compare, so the planner always
/// cascades (ADR-0026). [`Workspace::new`](super::Workspace::new) refuses ecosystem/range pairings that
/// cannot appear in a real manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeclaredRange {
    /// A plain range: Cargo `^1.5.0` / `=1.5.0`, or npm bare / `||` / hyphen.
    /// npm rejects the workspace protocol outright with `EUNSUPPORTEDPROTOCOL`.
    Plain(Bounds),
    /// `workspace:` carrying its own bounds, as in `workspace:^1.5.0`. Publishes
    /// as those bounds alone, but the prefix has to survive a rewrite: without it
    /// the range resolves against the registry instead of the workspace member.
    Workspace(Bounds),
    /// A `workspace:` form whose bounds come from the dependency's version at
    /// publish time.
    WorkspaceTracking(Tracking),
    /// `catalog:` or `catalog:<name>`, carrying the bounds the catalog names.
    ///
    /// Discovery resolves it, since that is where `pnpm-workspace.yaml` can be
    /// read, and an entry it cannot resolve is an error naming the file rather
    /// than a range that passes: bumpy short-circuits its range check to `true`
    /// for every `catalog:` range while shipping the resolver it declines to
    /// call, which silently under-releases every catalog consumer (ADR-0010).
    /// `bounds` is mandatory to force that resolution, and a `*` here has to come
    /// from the catalog saying `*` rather than from a fallback.
    Catalog {
        /// `None` for the default catalog, which is written as a bare `catalog:`.
        name: Option<String>,
        bounds: Bounds,
    },
    /// Cargo path dependency with no `version` key (ADR-0026). Always cascades.
    PathLinked,
}

impl fmt::Display for DeclaredRange {
    /// Manifest protocol spelling. Catalog bounds are not part of the token
    /// (`catalog:` / `catalog:<name>`); print bounds separately when the
    /// ADR-0010 gate range is needed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plain(bounds) => write!(f, "{bounds}"),
            Self::Workspace(bounds) => write!(f, "workspace:{bounds}"),
            Self::WorkspaceTracking(tracking) => write!(f, "workspace:{tracking}"),
            Self::Catalog { name: None, .. } => f.write_str("catalog:"),
            Self::Catalog {
                name: Some(name), ..
            } => write!(f, "catalog:{name}"),
            Self::PathLinked => f.write_str("path-linked"),
        }
    }
}

impl DeclaredRange {
    /// The protocol prefix this range is written with, or `None` for a plain one
    /// or a path-linked edge.
    ///
    /// `version` rewrites through the same answer, so the mapping lives here
    /// rather than at its call site. Use [`DeclaredRange::is_path_linked`] before
    /// treating a no-protocol range as a plain `version` line.
    #[must_use]
    pub const fn protocol(&self) -> Option<RangeProtocol> {
        match self {
            Self::Workspace(_) | Self::WorkspaceTracking(_) => Some(RangeProtocol::Workspace),
            Self::Catalog { .. } => Some(RangeProtocol::Catalog),
            Self::Plain(_) | Self::PathLinked => None,
        }
    }

    #[must_use]
    pub const fn is_path_linked(&self) -> bool {
        matches!(self, Self::PathLinked)
    }

    pub(super) fn expand_tracking(tracking: Tracking, version_at_last_tag: &Version) -> VersionReq {
        VersionReq {
            comparators: Vec::from([Comparator {
                op: match tracking {
                    Tracking::Exact => Op::Exact,
                    Tracking::Tilde => Op::Tilde,
                    Tracking::Caret => Op::Caret,
                },
                major: version_at_last_tag.major,
                minor: Some(version_at_last_tag.minor),
                patch: Some(version_at_last_tag.patch),
                // A prerelease dropped here publishes a pin on a version that was
                // never released.
                pre: version_at_last_tag.pre.clone(),
            }]),
        }
    }

    /// [`DeclaredRange::PathLinked`] never admits; ADR-0026 always cascades.
    ///
    /// `version_at_last_tag` is the version before the bump (ADR-0014): the new
    /// one would make every tracking form admit itself, so nothing cascades.
    /// A tracking form is expanded rather than read as `true`, bumpy's bug:
    /// pnpm publishes `workspace:*` as an exact version, the tightest pin.
    #[must_use]
    pub fn admits(&self, version_at_last_tag: &Version, candidate: &Version) -> bool {
        match self {
            Self::PathLinked => false,
            Self::Plain(bounds) | Self::Workspace(bounds) | Self::Catalog { bounds, .. } => {
                bounds.matches(candidate)
            }
            Self::WorkspaceTracking(tracking) => {
                Self::expand_tracking(*tracking, version_at_last_tag).matches(candidate)
            }
        }
    }

    /// `None` when the line must not change: `workspace:*`/`^`/`~` (pnpm
    /// expands at publish), `catalog:` (version lives in the catalog file), a
    /// blank npm range (any version, kept as written), or a path-only Cargo
    /// edge (no version key).
    ///
    /// Development edges use the same function. Rewriting is universal;
    /// [`DependencyKind::is_runtime`](super::DependencyKind::is_runtime) gates bumping (ADR-0008).
    #[must_use]
    pub fn retargeted_text(&self, new: &Version) -> Option<String> {
        match self {
            Self::Plain(bounds) | Self::Workspace(bounds) if bounds.is_blank() => None,
            Self::Plain(bounds) => bounds.retargeted(new),
            Self::Workspace(bounds) => bounds
                .retargeted(new)
                .map(|range| alloc::format!("workspace:{range}")),
            Self::WorkspaceTracking(_) | Self::Catalog { .. } | Self::PathLinked => None,
        }
    }

    pub(super) const fn fits_ecosystem(&self, ecosystem: Ecosystem) -> bool {
        matches!(
            (ecosystem, self),
            (
                Ecosystem::Cargo,
                Self::PathLinked | Self::Plain(Bounds::Cargo(_))
            ) | (
                Ecosystem::Npm,
                Self::Plain(Bounds::Npm { .. })
                    | Self::Workspace(Bounds::Npm { .. })
                    | Self::Catalog {
                        bounds: Bounds::Npm { .. },
                        ..
                    }
                    | Self::WorkspaceTracking(_)
            )
        )
    }
}
