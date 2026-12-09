//! Which package manager owns a package, and the root files each manager
//! keeps for its whole workspace.

use alloc::string::String;
use alloc::vec::Vec;

use super::Ecosystem;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CargoRoot {
    /// Empty string is the repository root.
    pub(super) dir: String,
    /// Where the root `Cargo.toml` and `Cargo.lock` lead when either is a
    /// link; `None` reads them in place.
    pub(super) linked: Option<(String, String)>,
}

impl CargoRoot {
    #[must_use]
    pub fn new(dir: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            linked: None,
        }
    }

    #[must_use]
    pub fn with_linked(mut self, manifest: String, lock: String) -> Self {
        self.linked = Some((manifest, lock));
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PnpmRoot {
    /// Empty string is the repository root.
    pub(super) lock_dir: Option<String>,
    /// May name a `pnpm-workspace.yaml` that does not exist.
    pub(super) catalog_file: Option<String>,
    /// Every project pnpm reports, the root and unversioned ones included.
    pub(super) projects: Vec<String>,
}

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
