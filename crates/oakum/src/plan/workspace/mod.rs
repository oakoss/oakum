//! The workspace the planner reasons over: packages, their current versions, and
//! the intra-workspace edges between them.
//!
//! `discover` builds this by asking each package manager; nothing here reads a
//! manifest, so the cascade rules can be replayed against a recorded release
//! history.
//!
//! `String`, `Vec`, and friends come from `alloc` rather than the std prelude,
//! and the graph is a `BTreeMap` because `alloc` has no `HashMap` — see `plan`'s
//! module doc for what enforces that. Ordering is wanted independently: ADR-0012
//! checks the planner against `in/` + `out/` snapshot fixtures.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use semver::{Version, VersionReq};

mod error;
mod manager;
mod range;

pub use error::WorkspaceError;
pub use manager::{
    CargoRoot, LockFile, PackageManager, PassThrough, PnpmRoot, Reading, VersionPaths,
    WorkspaceFile, WorkspaceFileKind,
};
pub use range::{DeclaredRange, RangeProtocol, Tracking};

/// The registry namespace within which a package name is unique.
///
/// This is the identity axis, not the adapter axis. Discovery adapts per package
/// manager — pnpm and npm answer differently about the same directory — but npm,
/// pnpm, yarn, and bun packages all draw their names from one registry, so names
/// collide across those four and never across ecosystems.
///
/// Variant order sets [`PackageId`]'s sort order, which plans are compared by.
/// Reordering changes plan output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ecosystem {
    Npm,
    Cargo,
}

impl Ecosystem {
    #[must_use]
    pub const fn manifest_name(self) -> &'static str {
        match self {
            Self::Npm => "package.json",
            Self::Cargo => "Cargo.toml",
        }
    }

    /// Whether a range may be written with a [`RangeProtocol`] prefix. Cargo has
    /// no grammar for either one, and its `workspace = true` inheritance is a
    /// different mechanism that `cargo metadata` resolves to a plain range
    /// before oakum sees it.
    const fn has_range_protocols(self) -> bool {
        match self {
            Self::Npm => true,
            Self::Cargo => false,
        }
    }
}

impl fmt::Display for Ecosystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Npm => "npm",
            Self::Cargo => "cargo",
        })
    }
}

/// What identifies a package inside a workspace.
///
/// The ecosystem is part of the identity because a polyglot repository can hold a
/// crate and an npm package under the same name. Keyed by name alone the two
/// would collapse into one node carrying both packages' edges, and a release of
/// either would cascade into the other's dependents.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PackageId {
    pub ecosystem: Ecosystem,
    pub name: String,
}

impl PackageId {
    #[must_use]
    pub fn new(ecosystem: Ecosystem, name: impl Into<String>) -> Self {
        Self {
            ecosystem,
            name: name.into(),
        }
    }
}

impl fmt::Display for PackageId {
    /// Carries the ecosystem, because a bare name is what makes a message
    /// ambiguous in the repositories this has to describe.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.name, self.ecosystem)
    }
}

/// A section of `Cargo.toml` a dependency can be declared under.
///
/// Cargo's optional dependencies are `optional = true` entries in
/// `[dependencies]` rather than a section of their own, so they are `Normal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CargoKind {
    Normal,
    Build,
    Development,
}

impl CargoKind {
    #[must_use]
    pub const fn section(self) -> &'static str {
        match self {
            Self::Normal => "dependencies",
            Self::Build => "build-dependencies",
            Self::Development => "dev-dependencies",
        }
    }

    /// `Build` is the three-way line in Cargo that no surveyed tool draws: a
    /// build script cannot see `[dependencies]` and needs `[build-dependencies]`
    /// to do its work, so a change there can change the compiled output.
    /// release-please merges all three kinds; knope does not handle
    /// `build-dependencies` at all (ADR-0008).
    #[must_use]
    pub const fn is_runtime(self) -> bool {
        !matches!(self, Self::Development)
    }
}

impl fmt::Display for CargoKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Normal => "normal",
            Self::Build => "build",
            Self::Development => "development",
        })
    }
}

/// A section of `package.json` a dependency can be declared under.
///
/// Variant order is the order npm entries sort in where they are keyed by kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NpmKind {
    Normal,
    Peer,
    Optional,
    Development,
}

impl NpmKind {
    #[must_use]
    pub const fn section(self) -> &'static str {
        match self {
            Self::Normal => "dependencies",
            Self::Peer => "peerDependencies",
            Self::Optional => "optionalDependencies",
            Self::Development => "devDependencies",
        }
    }

    #[must_use]
    pub const fn is_runtime(self) -> bool {
        !matches!(self, Self::Development)
    }
}

impl fmt::Display for NpmKind {
    /// Callers phrase around these rather than prefixing an article:
    /// `optional` is the one that would need "an".
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Normal => "normal",
            Self::Peer => "peer",
            Self::Optional => "optional",
            Self::Development => "development",
        })
    }
}

/// The manifest section an edge was declared in, kept rather than reduced to
/// whether it cascades.
///
/// ADR-0008 decides which kinds are eligible, but the section survives into the
/// plan because `version` rewrites a range in the section it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DependencyKind {
    Cargo {
        kind: CargoKind,
        /// Cargo's target predicate, as `cargo metadata` reports it —
        /// `cfg(windows)` for a `[target.'cfg(windows)'.dependencies]` entry,
        /// `None` for an unconditional one.
        ///
        /// One package can be declared under one key in several target tables
        /// with a different range in each — see
        /// `docs/research/cargo-metadata-edge-shapes.md`. Without this they are
        /// indistinguishable, and a rewrite edits whichever table it finds first.
        target: Option<String>,
    },
    Npm(NpmKind),
}

impl DependencyKind {
    /// An unconditional Cargo kind.
    #[must_use]
    pub const fn cargo(kind: CargoKind) -> Self {
        Self::Cargo { kind, target: None }
    }

    #[must_use]
    pub const fn ecosystem(&self) -> Ecosystem {
        match self {
            Self::Cargo { .. } => Ecosystem::Cargo,
            Self::Npm(_) => Ecosystem::Npm,
        }
    }

    #[must_use]
    pub const fn section(&self) -> &'static str {
        match self {
            Self::Cargo { kind, .. } => kind.section(),
            Self::Npm(kind) => kind.section(),
        }
    }

    /// Whether releasing the dependency can change what the dependent ships.
    ///
    /// False does not mean absent. Development edges stay in the graph and their
    /// ranges are rewritten whenever the dependent is released for some other
    /// reason — dropping them would leave stale ranges in published manifests.
    /// The graph is larger than the cascade set, and this is the only thing that
    /// separates them.
    #[must_use]
    pub const fn is_runtime(&self) -> bool {
        match self {
            Self::Cargo { kind, .. } => kind.is_runtime(),
            Self::Npm(kind) => kind.is_runtime(),
        }
    }

    #[must_use]
    pub fn target(&self) -> Option<&str> {
        match self {
            Self::Cargo { target, .. } => target.as_deref(),
            Self::Npm(_) => None,
        }
    }
}

impl fmt::Display for DependencyKind {
    /// The kind's word, without its target.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cargo { kind, .. } => kind.fmt(f),
            Self::Npm(kind) => kind.fmt(f),
        }
    }
}

/// One intra-workspace edge.
///
/// Only intra-workspace edges belong in the graph. A dependency on a registry
/// package cannot be released by oakum, and carrying those edges would make every
/// traversal walk the whole transitive dependency set to reach the handful of
/// nodes that can move.
///
/// A manifest line is identified by the section this edge's kind maps to in the
/// dependent's ecosystem, the key it is written under, and the target table
/// holding it. `version` rewrites that line, and `Workspace::new` refuses a
/// repeat of those three, since one line cannot hold two ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dependency {
    /// A name in [`Self::kind`]'s ecosystem, which [`Workspace::new`] holds
    /// to the dependent's.
    pub on: String,
    pub kind: DependencyKind,
    /// The manifest key this edge is written under, which equals `on` unless
    /// the dependent renamed it — Cargo's `alias = { package = "real" }`, npm's
    /// `"alias": "npm:real@^1.0.0"`. A renamed edge rewritten by name lands on
    /// the wrong entry, or on none.
    pub declared_as: String,
    pub range: DeclaredRange,
}

impl Dependency {
    /// The package this edge points at.
    #[must_use]
    pub fn on_id(&self) -> PackageId {
        PackageId::new(self.kind.ecosystem(), self.on.clone())
    }
}

/// A member-named npm range the member's version does not satisfy: pnpm installs
/// it from the registry, though a stale pin meant as `workspace:` reads the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnlinkedDependency {
    pub on: String,
    /// The manifest key, which differs from `on` under an `npm:` alias.
    pub declared_as: String,
    pub kind: NpmKind,
    pub range: DeclaredRange,
}

/// A Cargo registry, git, or out-of-workspace path dependency, kept outside the
/// graph. `cargo metadata`
/// reports a `workspace = true` entry exactly like a written-out one; only the
/// member manifest tells them apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalDependency {
    /// The real package name, as `Cargo.lock` lists it.
    pub name: String,
    /// The manifest (and `[workspace.dependencies]`) key; the alias under a rename.
    pub declared_as: String,
    pub kind: CargoKind,
    /// Cargo's source id (`registry+…`, `git+…?branch=…`) as declared;
    /// `Cargo.lock` appends `#<commit>` to a git one. `None` for a path crate.
    pub source: Option<String>,
    /// `*` for a git dependency declared without a version.
    pub req: VersionReq,
    /// Written `workspace = true`.
    pub inherited: bool,
    pub declaration: Declaration,
}

/// How an external dependency is declared beyond its requirement and source,
/// as `cargo metadata` reports it after `workspace = true` inheritance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declaration {
    /// As [`DependencyKind::Cargo`]'s `target`.
    pub target: Option<String>,
    /// The features asked for, without the defaults.
    pub features: BTreeSet<String>,
    pub default_features: bool,
    pub optional: bool,
    /// A path dependency's repository-relative directory, which `source`
    /// leaves out. `None` for a registry or git one, or a path outside the
    /// repository.
    pub path: Option<String>,
}

impl Default for Declaration {
    fn default() -> Self {
        Self {
            target: None,
            features: BTreeSet::new(),
            default_features: true,
            optional: false,
            path: None,
        }
    }
}

/// A path dependency on a crate outside the workspace, in no member's
/// directory, so a change there reaches the package declaring it (ADR-0039).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathCrate {
    pub name: String,
    /// Repository-relative, no trailing slash.
    pub dir: String,
    pub kind: CargoKind,
}

/// When a package's dependency versions stop being re-resolvable, which is what
/// decides whether the range gate applies to it (ADR-0009).
///
/// Named for the mechanism rather than the effect, matching the config key.
/// "Delivery artifact" describes the consequence; a package resolving its
/// dependencies at build time is the fact that produces it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvesDependenciesAt {
    /// A consumer re-resolves at install time, so a dependency fix reaches it
    /// without a release. This is the case the range gate is correct for.
    Install,
    /// Dependencies are resolved once, at build time, and shipped inside the
    /// artifact. Nothing re-resolves afterward, so the range gate must not apply:
    /// a satisfied range means no bump, no bump means no tag, and the artifact
    /// users download keeps the version it was built against.
    Build(BuildResolution),
}

impl ResolvesDependenciesAt {
    /// Exhaustive, so a third variant is a compile error rather than a silent
    /// "not a delivery artifact" — the ADR-0009 under-release this type prevents.
    #[must_use]
    pub const fn is_build(self) -> bool {
        match self {
            Self::Build(_) => true,
            Self::Install => false,
        }
    }
}

/// Why a package was taken to resolve its dependencies at build time. ADR-0009
/// allows exactly these two routes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildResolution {
    /// The package manager reported a binary target: a `bin` target in
    /// `cargo metadata`, a `bin` field in npm. Derived from resolved targets and
    /// never from a `src/main.rs` on disk, which is what makes `autobins = false`
    /// and explicit `[[bin]]` entries come out right.
    BinaryTarget,
    /// `resolves-dependencies-at = "build"` in config. The one case that needs a
    /// declaration: a library that bundles its dependencies into its published
    /// output, and so ships them baked in without producing a binary.
    Declared,
}

/// A package as the planner sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    id: PackageId,
    version: Version,
    resolves_dependencies_at: ResolvesDependenciesAt,
    /// Whether a registry publish is allowed somewhere (ADR-0004 / ADR-0027).
    /// Derived from Cargo `publish` / npm `private`, never configured. Cargo
    /// allow-lists collapse to `true` in v0; retaining which registry is
    /// `okm-9sa`, and nothing needs it until a publish step exists.
    publishable: bool,
    dependencies: Vec<Dependency>,
    /// Empty for npm packages.
    external_dependencies: Vec<ExternalDependency>,
    /// Empty for Cargo packages.
    unlinked_dependencies: Vec<UnlinkedDependency>,
    /// `[package]` keys written `<key>.workspace = true`. Empty for npm packages.
    inherited_fields: BTreeSet<String>,
    /// Manifest keys of path dependencies written `workspace = true` under a
    /// runtime table. Empty for npm packages.
    inherited_path_dependencies: BTreeSet<String>,
    /// Empty for npm packages.
    path_crates: Vec<PathCrate>,
    /// Repository-relative directory (no trailing slash). Empty string is the
    /// repository root. Used for commit path fallback; plan math does not read it.
    manifest_dir: String,
    /// Ships a library its users depend on; discovery derives it from targets
    /// or entry points.
    ships_library: bool,
}

impl Package {
    #[must_use]
    pub fn new(
        id: PackageId,
        version: Version,
        resolves_dependencies_at: ResolvesDependenciesAt,
        publishable: bool,
        dependencies: Vec<Dependency>,
    ) -> Self {
        Self {
            id,
            version,
            resolves_dependencies_at,
            publishable,
            dependencies,
            external_dependencies: Vec::new(),
            unlinked_dependencies: Vec::new(),
            inherited_fields: BTreeSet::new(),
            inherited_path_dependencies: BTreeSet::new(),
            path_crates: Vec::new(),
            manifest_dir: String::new(),
            ships_library: false,
        }
    }

    #[must_use]
    pub const fn with_ships_library(mut self, ships: bool) -> Self {
        self.ships_library = ships;
        self
    }

    #[must_use]
    pub const fn ships_library(&self) -> bool {
        self.ships_library
    }

    #[must_use]
    pub fn with_path_crates(mut self, crates: Vec<PathCrate>) -> Self {
        self.path_crates = crates;
        self
    }

    #[must_use]
    pub fn with_external_dependencies(mut self, external: Vec<ExternalDependency>) -> Self {
        self.external_dependencies = external;
        self
    }

    #[must_use]
    pub fn with_unlinked_dependencies(mut self, unlinked: Vec<UnlinkedDependency>) -> Self {
        self.unlinked_dependencies = unlinked;
        self
    }

    #[must_use]
    pub fn with_inherited_fields(mut self, fields: BTreeSet<String>) -> Self {
        self.inherited_fields = fields;
        self
    }

    #[must_use]
    pub fn with_inherited_path_dependencies(mut self, keys: BTreeSet<String>) -> Self {
        self.inherited_path_dependencies = keys;
        self
    }

    /// Repository-relative package directory. Empty string is the repository root.
    #[must_use]
    pub fn with_manifest_dir(mut self, dir: impl Into<String>) -> Self {
        self.manifest_dir = dir.into();
        self
    }

    /// Config overlay for ADR-0009 bundled libraries (`resolves-dependencies-at = "build"`).
    /// A discovered binary target survives it: ADR-0040 reads the `bin`.
    #[must_use]
    pub fn with_resolves_dependencies_at(mut self, at: ResolvesDependenciesAt) -> Self {
        let binary = ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget);
        let declared = ResolvesDependenciesAt::Build(BuildResolution::Declared);
        if !(at == declared && self.resolves_dependencies_at == binary) {
            self.resolves_dependencies_at = at;
        }
        self
    }

    /// Repository-relative directory. Empty string is the repository root.
    #[must_use]
    pub fn manifest_dir(&self) -> &str {
        &self.manifest_dir
    }

    /// `name` in this package's directory, repository-relative.
    #[must_use]
    pub fn file_path(&self, name: &str) -> String {
        in_dir(&self.manifest_dir, name)
    }

    /// This package's own `Cargo.toml` or `package.json`.
    #[must_use]
    pub fn manifest_path(&self) -> String {
        self.file_path(self.id.ecosystem.manifest_name())
    }

    #[must_use]
    pub const fn id(&self) -> &PackageId {
        &self.id
    }

    /// Discovery reads every `package.json` through pnpm, so an npm package
    /// is pnpm's.
    #[must_use]
    pub const fn manager(&self) -> PackageManager {
        match self.id.ecosystem {
            Ecosystem::Cargo => PackageManager::Cargo,
            Ecosystem::Npm => PackageManager::Pnpm,
        }
    }

    /// Working-tree manifest version, not the tagged version (ADR-0014).
    #[must_use]
    pub const fn version(&self) -> &Version {
        &self.version
    }

    #[must_use]
    pub const fn resolves_dependencies_at(&self) -> ResolvesDependenciesAt {
        self.resolves_dependencies_at
    }

    /// Registry publish allowed. Unrelated to whether oakum versions the package
    /// (ADR-0027: versioning unpublishable packages is opt-in preference).
    #[must_use]
    pub const fn publishable(&self) -> bool {
        self.publishable
    }

    /// Every declared intra-workspace edge, development edges included.
    #[must_use]
    pub fn dependencies(&self) -> &[Dependency] {
        &self.dependencies
    }

    /// The subset of [`Package::dependencies`] a release can cascade along.
    pub fn runtime_dependencies(&self) -> impl Iterator<Item = &Dependency> {
        self.dependencies.iter().filter(|d| d.kind.is_runtime())
    }

    /// Every declared dependency outside the workspace, development ones included.
    #[must_use]
    pub fn external_dependencies(&self) -> &[ExternalDependency] {
        &self.external_dependencies
    }

    #[must_use]
    pub fn unlinked_dependencies(&self) -> &[UnlinkedDependency] {
        &self.unlinked_dependencies
    }

    #[must_use]
    pub const fn inherited_fields(&self) -> &BTreeSet<String> {
        &self.inherited_fields
    }

    #[must_use]
    pub const fn inherited_path_dependencies(&self) -> &BTreeSet<String> {
        &self.inherited_path_dependencies
    }

    #[must_use]
    pub fn path_crates(&self) -> &[PathCrate] {
        &self.path_crates
    }
}

/// The packages in a repository and the edges between them.
///
/// [`Workspace::new`] is the only place the set is checked, so a [`Package`] or
/// [`Dependency`] reached through a `Workspace` has been through those checks and
/// one built directly has not. Construction refuses any cycle that names two or
/// more packages (every edge kind — ADR-0008). A package depending on itself is
/// allowed: Cargo accepts a path self-dev-dependency, and a self-edge cannot
/// cascade into another package — but it still appears in
/// [`Workspace::runtime_dependents`], so a naive walk can loop; callers need a
/// visited set (or must treat dependent == dependency as already seen).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    packages: BTreeMap<PackageId, Package>,
    cargo: Option<CargoRoot>,
    pnpm: PnpmRoot,
}

impl Workspace {
    /// # Errors
    ///
    /// Returns [`WorkspaceError`] for a duplicate package, an empty set, or an
    /// edge that is any of the following:
    ///
    /// - declared with another ecosystem's kind
    /// - written with a range protocol its ecosystem does not have
    /// - carrying bounds (or a path-linked shape) its ecosystem cannot express
    /// - onto a package the workspace does not contain
    /// - a repeat of an existing `(section, key, target)`
    /// - part of a dependency cycle that names two or more packages
    ///
    /// Each is a discovery fault or a manifest mistake that under-cascades
    /// silently if let through: a dependent behind an unresolvable edge is
    /// reachable from no traversal at all, and an empty set makes "discovery
    /// found nothing" indistinguishable from "nothing to release" — never
    /// collapse "we didn't look" into "it's fine".
    ///
    /// The order of the edge checks is the order above, most fundamental first,
    /// so an edge breaking two rules reports the one that explains the other, and
    /// an edge that is itself unusable is reported before its interaction with
    /// any edge beside it. Cycle detection runs after every edge has passed those
    /// checks, so a broken line is never reported as a cycle.
    pub fn new(packages: impl IntoIterator<Item = Package>) -> Result<Self, WorkspaceError> {
        let mut map = BTreeMap::new();
        for package in packages {
            if let Some(existing) = map.insert(package.id.clone(), package) {
                return Err(WorkspaceError::DuplicatePackage { id: existing.id });
            }
        }

        if map.is_empty() {
            return Err(WorkspaceError::Empty);
        }

        for package in map.values() {
            let id = &package.id;
            let mut seen = BTreeSet::new();
            for dependency in &package.dependencies {
                let on = PackageId::new(id.ecosystem, dependency.on.clone());
                if dependency.kind.ecosystem() != id.ecosystem {
                    return Err(WorkspaceError::KindNotInEcosystem {
                        dependent: id.clone(),
                        dependency: on,
                        kind: dependency.kind.clone(),
                    });
                }
                let section = dependency.kind.section();
                if let Some(protocol) = dependency.range.protocol() {
                    if !id.ecosystem.has_range_protocols() {
                        return Err(WorkspaceError::RangeNotInEcosystem {
                            dependent: id.clone(),
                            dependency: on,
                            protocol,
                        });
                    }
                }
                if !dependency.range.fits_ecosystem(id.ecosystem) {
                    return Err(WorkspaceError::BoundsNotInEcosystem {
                        dependent: id.clone(),
                        dependency: on,
                    });
                }
                if !map.contains_key(&on) {
                    return Err(WorkspaceError::UnknownDependency {
                        dependent: id.clone(),
                        dependency: on,
                    });
                }
                // The manifest line, which the package it points at is no part
                // of: a key is unique within a section and target table whatever
                // it resolves to, so keying on the package would let two of them
                // share one line.
                if !seen.insert((section, &dependency.declared_as, dependency.kind.target())) {
                    return Err(WorkspaceError::DuplicateEdge {
                        dependent: id.clone(),
                        declared_as: dependency.declared_as.clone(),
                        section,
                        // The only way to reach this with a target set is a
                        // duplicate inside one target table, which is the case
                        // the bare section name describes wrongly.
                        target: dependency.kind.target().map(String::from),
                    });
                }
            }
        }

        if let Some(path) = multi_package_cycle(&map) {
            return Err(WorkspaceError::Cycle { path });
        }

        Ok(Self {
            packages: map,
            cargo: None,
            pnpm: PnpmRoot::default(),
        })
    }

    #[must_use]
    pub fn with_cargo_root(mut self, root: CargoRoot) -> Self {
        self.cargo = Some(root);
        self
    }

    #[must_use]
    pub const fn cargo_root(&self) -> Option<&CargoRoot> {
        self.cargo.as_ref()
    }

    /// Every file a manager keeps for the whole workspace, Cargo's before
    /// pnpm's, each manifest before its lock. Empty when no manager found a
    /// root.
    #[must_use]
    pub fn workspace_files(&self, reading: Reading) -> Vec<WorkspaceFile> {
        let file = |manager, kind, path| WorkspaceFile {
            manager,
            kind,
            path,
        };
        let mut files = Vec::new();
        if let Some(root) = &self.cargo {
            files.push(file(
                PackageManager::Cargo,
                WorkspaceFileKind::Manifest,
                root.manifest(reading),
            ));
        }
        for manager in PackageManager::ALL {
            if let Some(lock) = self.lock(manager) {
                let path = match reading {
                    Reading::InPlace => lock.path(),
                    Reading::Followed => lock.read_path(),
                };
                files.push(file(manager, WorkspaceFileKind::Lock, path));
            }
        }
        if let Some(path) = &self.pnpm.catalog_file {
            files.push(file(
                PackageManager::Pnpm,
                WorkspaceFileKind::Catalog,
                path.clone(),
            ));
        }
        files
    }

    /// Without a Cargo root, an inheriting member reads its own text as the
    /// root, so its version reads as unset rather than from a guessed path.
    #[must_use]
    pub fn version_paths(&self, package: &Package) -> VersionPaths {
        let manifest = package.manifest_path();
        let root = match package.manager() {
            PackageManager::Cargo => self
                .cargo
                .as_ref()
                .map(|root| root.manifest(Reading::InPlace))
                .filter(|root| *root != manifest),
            PackageManager::Pnpm => None,
        };
        VersionPaths { manifest, root }
    }

    /// `manager`'s lockfile, when discovery found where it keeps one.
    #[must_use]
    pub fn lock(&self, manager: PackageManager) -> Option<LockFile<'_>> {
        match manager {
            PackageManager::Cargo => self.cargo.as_ref().map(|root| LockFile {
                manager,
                dir: &root.dir,
                read: root.linked.as_ref().map(|(_, lock)| lock.as_str()),
            }),
            PackageManager::Pnpm => self.pnpm.lock_dir.as_deref().map(|dir| LockFile {
                manager,
                dir,
                read: None,
            }),
        }
    }

    /// # Errors
    ///
    /// The root's pass-through projects do not fit these packages, as
    /// [`Workspace::with_pass_through`] refuses.
    pub fn with_pnpm_root(mut self, root: PnpmRoot) -> Result<Self, WorkspaceError> {
        self.check_pass_through(&root.pass_through)?;
        self.pnpm = root;
        Ok(self)
    }

    #[must_use]
    pub const fn pnpm_root(&self) -> &PnpmRoot {
        &self.pnpm
    }

    #[must_use]
    pub fn with_catalog_file(mut self, path: impl Into<String>) -> Self {
        self.pnpm.catalog_file = Some(path.into());
        self
    }

    /// Empty string is the repository root.
    #[must_use]
    pub fn with_pnpm_lock_dir(mut self, dir: impl Into<String>) -> Self {
        self.pnpm.lock_dir = Some(dir.into());
        self
    }

    #[must_use]
    pub fn with_pnpm_projects(mut self, dirs: Vec<String>) -> Self {
        self.pnpm.projects = dirs;
        self
    }

    #[must_use]
    pub fn pnpm_projects(&self) -> &[String] {
        &self.pnpm.projects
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
    fn check_pass_through(&self, projects: &[PassThrough]) -> Result<(), WorkspaceError> {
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
    pub fn pass_through(&self) -> &[PassThrough] {
        &self.pnpm.pass_through
    }

    #[must_use]
    pub fn is_pass_through(&self, id: &PackageId) -> bool {
        self.pnpm
            .pass_through
            .iter()
            .any(|project| project.id == *id)
    }

    /// Each runtime dependent of `id` across packages and pass-through
    /// projects (ADR-0045), with the package when it is one. A walk that
    /// asks [`Workspace::runtime_dependents`] alone stops below a project
    /// with no version.
    #[must_use]
    pub fn runtime_dependent_nodes(&self, id: &PackageId) -> Vec<(PackageId, Option<&Package>)> {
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
        out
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

    /// After a package rebuild; a root `other` lacks is cleared.
    ///
    /// # Errors
    ///
    /// See [`Workspace::with_pnpm_root`].
    pub fn with_roots_of(mut self, other: &Self) -> Result<Self, WorkspaceError> {
        self.cargo.clone_from(&other.cargo);
        self.with_pnpm_root(other.pnpm.clone())
    }

    /// The Cargo workspace root's `Cargo.toml`, repository-relative.
    #[must_use]
    pub fn cargo_root_manifest(&self) -> Option<String> {
        self.cargo
            .as_ref()
            .map(|root| root.manifest(Reading::InPlace))
    }

    #[must_use]
    pub fn catalog_file(&self) -> Option<&str> {
        self.pnpm.catalog_file.as_deref()
    }

    #[must_use]
    pub fn get(&self, id: &PackageId) -> Option<&Package> {
        self.packages.get(id)
    }

    /// Ordered by [`PackageId`], so a plan built from this workspace is
    /// reproducible.
    pub fn packages(&self) -> impl Iterator<Item = &Package> {
        self.packages.values()
    }

    /// Every package declaring an edge on `id`, paired with the edge itself.
    ///
    /// One item per edge, so a package appears more than once when it declares
    /// the same dependency under more than one section, key, or target table —
    /// `peerDependencies` plus `devDependencies` is the ordinary way to write an
    /// npm plugin. Callers that bump have to reach a package once however many
    /// edges led them there.
    pub fn dependents<'a, 'b>(
        &'a self,
        id: &'b PackageId,
    ) -> impl Iterator<Item = (&'a Package, &'a Dependency)> + use<'a, 'b> {
        self.packages.values().flat_map(move |package| {
            package
                .dependencies
                .iter()
                .filter(move |d| package.id.ecosystem == id.ecosystem && d.on == id.name)
                .map(move |d| (package, d))
        })
    }

    /// The subset of [`Workspace::dependents`] a release can cascade along.
    pub fn runtime_dependents<'a, 'b>(
        &'a self,
        id: &'b PackageId,
    ) -> impl Iterator<Item = (&'a Package, &'a Dependency)> + use<'a, 'b> {
        self.dependents(id)
            .filter(|(_, dependency)| dependency.kind.is_runtime())
    }
}

/// Walks every edge (runtime and development). Returns a cycle path that names
/// two or more packages, with the start id repeated at the end. Self-edges alone
/// are ignored — Cargo accepts a path self-dev-dependency (ADR-0008).
fn multi_package_cycle(packages: &BTreeMap<PackageId, Package>) -> Option<Vec<PackageId>> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Color {
        White,
        Gray,
        Black,
    }

    fn visit(
        id: &PackageId,
        packages: &BTreeMap<PackageId, Package>,
        color: &mut BTreeMap<PackageId, Color>,
        path: &mut Vec<PackageId>,
    ) -> Option<Vec<PackageId>> {
        color.insert(id.clone(), Color::Gray);
        path.push(id.clone());

        if let Some(package) = packages.get(id) {
            for dependency in &package.dependencies {
                let next = &PackageId::new(id.ecosystem, dependency.on.clone());
                match color.get(next).copied().unwrap_or(Color::White) {
                    Color::Gray => {
                        let start = path
                            .iter()
                            .position(|step| step == next)
                            .expect("gray node must be on the DFS path");
                        // Self-edge: path[start..] is one node before the close.
                        if path.len() - start < 2 {
                            continue;
                        }
                        let mut cycle: Vec<PackageId> = path[start..].to_vec();
                        cycle.push(next.clone());
                        return Some(cycle);
                    }
                    Color::White => {
                        if let Some(cycle) = visit(next, packages, color, path) {
                            return Some(cycle);
                        }
                    }
                    Color::Black => {}
                }
            }
        }

        path.pop();
        color.insert(id.clone(), Color::Black);
        None
    }

    let mut color = BTreeMap::new();
    for id in packages.keys() {
        color.insert(id.clone(), Color::White);
    }

    let mut path = Vec::new();
    for id in packages.keys() {
        if color.get(id).copied() != Some(Color::White) {
            continue;
        }
        if let Some(cycle) = visit(id, packages, &mut color, &mut path) {
            return Some(cycle);
        }
    }
    None
}

/// `name` under `dir`, joined with `/`; an empty `dir` is the repository root.
fn in_dir(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        String::from(name)
    } else {
        alloc::format!("{dir}/{name}")
    }
}

// Held to `no_std` along with the rest of the module: `--all-targets` builds
// this through `crates/plan-no-std`, so a fixture reaching for `HashMap` or
// `Box` fails there rather than here.
#[cfg(test)]
mod tests;
