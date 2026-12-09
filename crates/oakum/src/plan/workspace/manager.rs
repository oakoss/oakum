//! Which package manager owns a package, and the root files each manager
//! keeps for its whole workspace.

use super::Ecosystem;

/// The adapter axis (ADR-0012): what writes a package's manifest and
/// lockfile. [`Ecosystem`] is the identity axis, so several managers can share
/// one.
///
/// Variant order is the order `version` plans lockfile writes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PackageManager {
    Cargo,
    Pnpm,
}

impl PackageManager {
    pub const ALL: [Self; 2] = [Self::Cargo, Self::Pnpm];

    #[must_use]
    pub const fn ecosystem(self) -> Ecosystem {
        match self {
            Self::Cargo => Ecosystem::Cargo,
            Self::Pnpm => Ecosystem::Npm,
        }
    }

    /// A member's own manifest.
    #[must_use]
    pub const fn manifest_name(self) -> &'static str {
        self.ecosystem().manifest_name()
    }

    /// The lockfile at the manager's workspace root.
    #[must_use]
    pub const fn lock_name(self) -> &'static str {
        match self {
            Self::Cargo => "Cargo.lock",
            Self::Pnpm => "pnpm-lock.yaml",
        }
    }
}
