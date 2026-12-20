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

    /// The root `Cargo.toml`, repository-relative.
    #[must_use]
    pub fn manifest(&self, reading: Reading) -> String {
        match (reading, &self.linked) {
            (Reading::Followed, Some((manifest, _))) => manifest.clone(),
            _ => super::in_dir(&self.dir, PackageManager::Cargo.manifest_name()),
        }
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
    pub(super) pass_through: Vec<super::PassThrough>,
    /// Project manifests oakum does not parse, repository-relative.
    pub(super) unread: Vec<String>,
    pub(super) lock: JsLock,
}

/// The lockfile a JavaScript workspace's installer keeps in `lock_dir`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JsLock {
    /// pnpm's, and Bun's, which discovery reads through pnpm.
    #[default]
    Pnpm,
    Npm,
    /// Records no workspace project, so a bump leaves nothing in it stale.
    YarnClassic,
    YarnBerry,
}

impl JsLock {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Pnpm => "pnpm-lock.yaml",
            Self::Npm => "package-lock.json",
            Self::YarnClassic | Self::YarnBerry => "yarn.lock",
        }
    }

    /// The files `version` rewrites, the first that exists winning: npm
    /// installs from `npm-shrinkwrap.json` over `package-lock.json` (measured
    /// on npm 11.19.1).
    #[must_use]
    pub const fn written(self) -> &'static [&'static str] {
        match self {
            Self::Pnpm => &["pnpm-lock.yaml"],
            Self::Npm => &["npm-shrinkwrap.json", "package-lock.json"],
            Self::YarnClassic => &[],
            Self::YarnBerry => &["yarn.lock"],
        }
    }

    #[must_use]
    pub const fn install(self) -> &'static str {
        match self {
            Self::Pnpm => "pnpm install",
            Self::Npm => "npm install",
            Self::YarnClassic | Self::YarnBerry => "yarn install",
        }
    }
}

/// The adapter axis (ADR-0012): what writes a package's manifest and
/// lockfile. [`Ecosystem`] is the identity axis, so several managers can share
/// one.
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

    #[must_use]
    pub const fn manifest_name(self) -> &'static str {
        self.ecosystem().manifest_name()
    }

    #[must_use]
    pub const fn lock_name(self) -> &'static str {
        match self {
            Self::Cargo => "Cargo.lock",
            Self::Pnpm => "pnpm-lock.yaml",
        }
    }

    /// The key a lockfile in `lock_dir` files the project in `project_dir`
    /// under: its directory relative to the lockfile's, `.` for the same
    /// directory, and `../` steps for a project outside it. Both are
    /// repository-relative with `/` separators.
    #[must_use]
    pub fn importer_key(self, lock_dir: &str, project_dir: &str) -> String {
        let lock: Vec<&str> = lock_dir.split('/').filter(|s| !s.is_empty()).collect();
        let project: Vec<&str> = project_dir.split('/').filter(|s| !s.is_empty()).collect();
        let shared = lock
            .iter()
            .zip(&project)
            .take_while(|(a, b)| a == b)
            .count();
        let mut steps = alloc::vec![".."; lock.len() - shared];
        steps.extend(&project[shared..]);
        if steps.is_empty() {
            String::from(".")
        } else {
            steps.join("/")
        }
    }
}

/// Which of two paths a root file reached through a link answers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// Where it sits, which `version` writes.
    InPlace,
    /// Where a link at the root leads, which a comparison reads.
    Followed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceFileKind {
    /// The manifest a workspace's shared version and pins live in.
    Manifest,
    Lock,
    Catalog,
}

/// A file a manager keeps for its whole workspace, repository-relative.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceFile {
    pub manager: PackageManager,
    pub kind: WorkspaceFileKind,
    pub path: String,
}

/// The files a package's version is read from, repository-relative.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionPaths {
    pub manifest: String,
    /// Cargo's workspace root, when it is not `manifest` itself.
    pub root: Option<String>,
}

/// A manager's lockfile, at the root [`super::Workspace::lock`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockFile<'a> {
    pub(super) manager: PackageManager,
    pub(super) name: &'static str,
    pub(super) dir: &'a str,
    pub(super) read: Option<&'a str>,
}

impl<'a> LockFile<'a> {
    #[must_use]
    pub const fn manager(&self) -> PackageManager {
        self.manager
    }

    /// Repository-relative; empty string is the repository root.
    #[must_use]
    pub const fn dir(&self) -> &'a str {
        self.dir
    }

    #[must_use]
    pub fn path(&self) -> String {
        super::in_dir(self.dir, self.name)
    }

    #[must_use]
    pub fn read_path(&self) -> String {
        self.read.map_or_else(|| self.path(), String::from)
    }

    #[must_use]
    pub fn importer(&self, project_dir: &str) -> String {
        self.manager.importer_key(self.dir, project_dir)
    }
}
