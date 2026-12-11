//! The pure half of pnpm discovery: a member's parsed `package.json`, the
//! workspace's catalogs and the member set in, a [`Package`] out. The probe
//! (the parent module) runs pnpm and reads the files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use semver::Version;
use serde::Deserialize;

use super::super::DiscoverError;
use crate::manifest::{split_name_version, CatalogFile};
use crate::plan::{
    Bounds, BuildResolution, DeclaredRange, Dependency, DependencyKind, Ecosystem, NpmKind,
    Package, PackageId, ResolvesDependenciesAt, Tracking, UnlinkedDependency, Workspace,
};

/// The workspace `members` make, each `(name, version, at, manifest)`;
/// `dir` turns `at` into the repository-relative manifest directory, one
/// member at a time so its error lands where that member is mapped.
pub(super) fn workspace<At>(
    members: Vec<(String, Version, At, PackageManifest)>,
    catalogs: &CatalogTable,
    mut dir: impl FnMut(At) -> Result<String, DiscoverError>,
) -> Result<Workspace, DiscoverError> {
    let versions: BTreeMap<String, Version> = members
        .iter()
        .map(|(name, version, _, _)| (name.clone(), version.clone()))
        .collect();
    let mut mapped = Vec::with_capacity(members.len());
    for (name, version, at, manifest) in members {
        let manifest_dir = dir(at)?;
        mapped.push(map_package(
            name,
            version,
            &manifest,
            &versions,
            catalogs,
            manifest_dir,
        )?);
    }
    Ok(Workspace::new(mapped)?)
}

fn package_has_bin(manifest: &PackageManifest) -> bool {
    match &manifest.bin {
        None => false,
        Some(PackageBin::Command(s)) => !s.is_empty(),
        Some(PackageBin::Map(map)) => !map.is_empty(),
    }
}

fn map_package(
    name: String,
    version: Version,
    manifest: &PackageManifest,
    members: &BTreeMap<String, Version>,
    catalogs: &CatalogTable,
    manifest_dir: String,
) -> Result<Package, DiscoverError> {
    let resolves = if package_has_bin(manifest) {
        ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget)
    } else {
        ResolvesDependenciesAt::Install
    };

    // npm gives `optionalDependencies` precedence: a same-named entry there
    // overrides the `dependencies` declaration at install time, so mapping
    // both would let the cascade act on a range or alias target that is
    // never effective.
    let effective_dependencies: BTreeMap<String, String> = manifest
        .dependencies
        .iter()
        .filter(|(key, _)| !manifest.optional_dependencies.contains_key(key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();

    let mut dependencies = Vec::new();
    let mut unlinked = Vec::new();
    for (kind, deps) in [
        (NpmKind::Normal, &effective_dependencies),
        (NpmKind::Peer, &manifest.peer_dependencies),
        (NpmKind::Optional, &manifest.optional_dependencies),
        (NpmKind::Development, &manifest.dev_dependencies),
    ] {
        for (declared_as, range_text) in deps {
            let trimmed = range_text.trim();
            // Catalog lookup keys on the manifest key and may rewrite the target
            // via npm: aliases — resolve before the membership filter.
            if trimmed.starts_with("catalog:") {
                let (on_name, range) =
                    resolve_catalog_dependency(&name, declared_as, trimmed, catalogs)?;
                let Some(member) = members.get(&on_name) else {
                    continue;
                };
                if !names_the_member(&range, member) {
                    unlinked.push(UnlinkedDependency {
                        on: on_name,
                        declared_as: declared_as.to_owned(),
                        kind,
                        range,
                    });
                    continue;
                }
                dependencies.push(Dependency {
                    on: on_name,
                    kind: DependencyKind::Npm(kind),
                    declared_as: declared_as.to_owned(),
                    range,
                });
                continue;
            }

            let Some(on_name) = resolve_dependency_name(declared_as, range_text) else {
                // Malformed npm:/workspace: must not vanish as "not a member".
                if trimmed.starts_with("npm:") || trimmed.starts_with("workspace:") {
                    return Err(
                        match parse_npm_declared_range(&name, declared_as, range_text) {
                            Err(err) => err,
                            Ok(_) => DiscoverError::Range {
                                package: name,
                                dependency: declared_as.to_owned(),
                                message: format!("unresolved dependency protocol {trimmed}"),
                            },
                        },
                    );
                }
                continue;
            };
            let Some(member) = members.get(on_name) else {
                continue;
            };
            let dependency = map_dependency(&name, declared_as, on_name, range_text, kind)?;
            if names_the_member(&dependency.range, member) {
                dependencies.push(dependency);
            } else {
                unlinked.push(UnlinkedDependency {
                    on: dependency.on,
                    declared_as: dependency.declared_as,
                    kind,
                    range: dependency.range,
                });
            }
        }
    }
    unlinked.retain(|dependency| !set_aside(manifest, dependency.kind, &dependency.declared_as));

    Ok(Package::new(
        PackageId::new(Ecosystem::Npm, name),
        version,
        resolves,
        npm_is_publishable(manifest.private),
        dependencies,
    )
    .with_unlinked_dependencies(unlinked)
    .with_manifest_dir(manifest_dir)
    .with_ships_library(npm_ships_library(manifest)))
}

/// An entry point a dependent imports: `main` or `exports`, whatever it holds.
pub(super) fn npm_ships_library(manifest: &PackageManifest) -> bool {
    manifest.main.is_some() || manifest.exports.is_some()
}

/// pnpm installs one declaration per key: optional over ordinary over dev,
/// and a peer only where no other section names it. Measured with pnpm 12.16.1.
fn set_aside(manifest: &PackageManifest, kind: NpmKind, key: &str) -> bool {
    let optional = manifest.optional_dependencies.contains_key(key);
    let ordinary = manifest.dependencies.contains_key(key);
    let dev = manifest.dev_dependencies.contains_key(key);
    match kind {
        NpmKind::Optional => false,
        NpmKind::Normal => optional,
        NpmKind::Development => optional || ordinary,
        NpmKind::Peer => optional || ordinary || dev,
    }
}

/// The workspace projects `manifest` takes at runtime, by name: a package by
/// the rules [`map_package`] keeps an edge by, and a project with no version
/// only through `workspace:`, since no registry range names it and a `link:`
/// path need not lead to the project that has the name. An entry those rules
/// cannot read is no edge, as a non-member is.
pub(super) fn runtime_links(
    owner: &str,
    manifest: &PackageManifest,
    members: &BTreeMap<String, Version>,
    unversioned: &BTreeSet<String>,
    catalogs: &CatalogTable,
) -> BTreeSet<String> {
    let effective = manifest
        .dependencies
        .iter()
        .filter(|(key, _)| !manifest.optional_dependencies.contains_key(key.as_str()));
    let runtime = effective
        .chain(&manifest.peer_dependencies)
        .chain(&manifest.optional_dependencies);
    let mut out = BTreeSet::new();
    for (declared_as, range_text) in runtime {
        let trimmed = range_text.trim();
        let (on_name, range) = if trimmed.starts_with("catalog:") {
            match resolve_catalog_dependency(owner, declared_as, trimmed, catalogs) {
                Ok((on_name, range)) => (on_name, Some(range)),
                Err(_) => continue,
            }
        } else {
            match resolve_dependency_name(declared_as, range_text) {
                Some(on_name) => (on_name.to_owned(), None),
                None => continue,
            }
        };
        if let Some(member) = members.get(&on_name) {
            let range = match range {
                Some(range) => Ok(range),
                None => parse_npm_declared_range(owner, declared_as, range_text),
            };
            if range.is_ok_and(|range| names_the_member(&range, member)) {
                out.insert(on_name);
            }
        } else if unversioned.contains(&on_name) && trimmed.starts_with("workspace:") {
            out.insert(on_name);
        }
    }
    out
}

/// pnpm installs a range the member's version does not satisfy from the
/// registry, so a member that shares the name is not what it depends on.
fn names_the_member(range: &DeclaredRange, member: &Version) -> bool {
    match range {
        DeclaredRange::Plain(bounds) | DeclaredRange::Catalog { bounds, .. } => {
            bounds.matches(member)
        }
        _ => true,
    }
}

fn npm_is_publishable(private: bool) -> bool {
    !private
}

/// Target package name for membership / `on`, distinct from the manifest key when
/// the dependent uses an npm or workspace alias (`"alias": "npm:real@^1"`).
pub(super) fn resolve_dependency_name<'a>(
    declared_as: &'a str,
    range_text: &'a str,
) -> Option<&'a str> {
    let text = range_text.trim();
    if let Some(rest) = text.strip_prefix("npm:") {
        return split_name_version(rest).map(|(name, _)| name);
    }
    if let Some(rest) = text.strip_prefix("workspace:") {
        let rest = rest.trim();
        if rest.is_empty()
            || rest == "*"
            || rest == "^"
            || rest == "~"
            || rest.starts_with('.')
            || rest.starts_with('/')
        {
            return Some(declared_as);
        }
        match split_name_version(rest) {
            Some((name, version)) if !name.is_empty() && !version.is_empty() => Some(name),
            _ => Some(declared_as),
        }
    } else {
        Some(declared_as)
    }
}

fn map_dependency(
    package: &str,
    declared_as: &str,
    on_name: &str,
    range_text: &str,
    kind: NpmKind,
) -> Result<Dependency, DiscoverError> {
    let range = parse_npm_declared_range(package, declared_as, range_text)?;
    Ok(Dependency {
        on: on_name.to_owned(),
        kind: DependencyKind::Npm(kind),
        declared_as: declared_as.to_owned(),
        range,
    })
}

pub(super) fn parse_npm_declared_range(
    package: &str,
    dependency: &str,
    text: &str,
) -> Result<DeclaredRange, DiscoverError> {
    let text = text.trim();
    if text.starts_with("catalog:") {
        return Err(DiscoverError::Range {
            package: package.to_owned(),
            dependency: dependency.to_owned(),
            message: format!("catalog protocol must be resolved via catalog lookup: {text}"),
        });
    }

    if let Some(rest) = text.strip_prefix("npm:") {
        let Some((_name, version)) = split_name_version(rest) else {
            return Err(DiscoverError::Range {
                package: package.to_owned(),
                dependency: dependency.to_owned(),
                message: format!("unsupported npm protocol {text}"),
            });
        };
        if version.is_empty() {
            return Err(DiscoverError::Range {
                package: package.to_owned(),
                dependency: dependency.to_owned(),
                message: format!("npm protocol missing version in {text}"),
            });
        }
        let bounds = Bounds::from_npm_text(version).map_err(|err| DiscoverError::Range {
            package: package.to_owned(),
            dependency: dependency.to_owned(),
            message: err.to_string(),
        })?;
        return Ok(DeclaredRange::Plain(bounds));
    }

    if let Some(rest) = text.strip_prefix("workspace:") {
        let rest = rest.trim();
        // `name@version` (incl. numeric names like `1@*`) vs bare range (`*`, `^1.2.3`).
        let range_body = match split_name_version(rest) {
            Some((name, version))
                if !name.is_empty()
                    && !version.is_empty()
                    && !name.starts_with('.')
                    && !name.starts_with('/') =>
            {
                version
            }
            _ => rest,
        };
        return parse_workspace_protocol(package, dependency, range_body);
    }

    let bounds = Bounds::from_npm_text(text).map_err(|err| DiscoverError::Range {
        package: package.to_owned(),
        dependency: dependency.to_owned(),
        message: err.to_string(),
    })?;
    Ok(DeclaredRange::Plain(bounds))
}

pub(super) fn resolve_catalog_dependency(
    package: &str,
    dependency: &str,
    text: &str,
    catalogs: &CatalogTable,
) -> Result<(String, DeclaredRange), DiscoverError> {
    let rest = text.strip_prefix("catalog:").unwrap_or(text).trim();
    let catalog_name = if rest.is_empty() || rest == "default" {
        None
    } else {
        Some(rest.to_owned())
    };
    let entry = catalogs
        .lookup(catalog_name.as_deref(), dependency)
        .ok_or_else(|| DiscoverError::UnresolvedCatalog {
            package: package.to_owned(),
            dependency: dependency.to_owned(),
            catalog_name: catalog_name.clone(),
            path: catalogs.path.clone(),
        })?;
    let (on_name, bounds) = parse_catalog_entry_value(package, dependency, entry, catalogs)?;
    Ok((
        on_name,
        DeclaredRange::Catalog {
            name: catalog_name,
            bounds,
        },
    ))
}

fn parse_catalog_entry_value(
    package: &str,
    dependency: &str,
    entry: &str,
    catalogs: &CatalogTable,
) -> Result<(String, Bounds), DiscoverError> {
    let entry = entry.trim();
    let yaml = catalogs.path.as_ref().map_or_else(
        || String::from("pnpm-workspace.yaml"),
        |p| p.display().to_string(),
    );
    if let Some(rest) = entry.strip_prefix("npm:") {
        let Some((name, version)) = split_name_version(rest) else {
            return Err(DiscoverError::Range {
                package: package.to_owned(),
                dependency: dependency.to_owned(),
                message: format!(
                    "catalog entry for {dependency} in {yaml}: unsupported npm protocol {entry}"
                ),
            });
        };
        if name.is_empty() || version.is_empty() {
            return Err(DiscoverError::Range {
                package: package.to_owned(),
                dependency: dependency.to_owned(),
                message: format!("catalog entry for {dependency} in {yaml}: npm protocol missing name or version in {entry}"),
            });
        }
        let bounds = Bounds::from_npm_text(version).map_err(|err| DiscoverError::Range {
            package: package.to_owned(),
            dependency: dependency.to_owned(),
            message: format!("catalog entry for {dependency} in {yaml}: {err}"),
        })?;
        return Ok((name.to_owned(), bounds));
    }
    if entry.starts_with("catalog:") || entry.starts_with("workspace:") {
        return Err(DiscoverError::Range {
            package: package.to_owned(),
            dependency: dependency.to_owned(),
            message: format!(
                "catalog entry for {dependency} in {yaml}: unsupported nested protocol {entry}"
            ),
        });
    }
    let bounds = Bounds::from_npm_text(entry).map_err(|err| DiscoverError::Range {
        package: package.to_owned(),
        dependency: dependency.to_owned(),
        message: format!("catalog entry for {dependency} in {yaml}: {err}"),
    })?;
    Ok((dependency.to_owned(), bounds))
}

fn parse_workspace_protocol(
    package: &str,
    dependency: &str,
    rest: &str,
) -> Result<DeclaredRange, DiscoverError> {
    let rest = rest.trim();
    if rest.is_empty() || rest == "*" {
        return Ok(DeclaredRange::WorkspaceTracking(Tracking::Exact));
    }
    if rest == "~" {
        return Ok(DeclaredRange::WorkspaceTracking(Tracking::Tilde));
    }
    if rest == "^" {
        return Ok(DeclaredRange::WorkspaceTracking(Tracking::Caret));
    }
    if rest.starts_with('.') || rest.starts_with('/') {
        return Err(DiscoverError::Range {
            package: package.to_owned(),
            dependency: dependency.to_owned(),
            message: format!("unsupported relative workspace protocol workspace:{rest}"),
        });
    }

    let bounds = Bounds::from_npm_text(rest).map_err(|err| DiscoverError::Range {
        package: package.to_owned(),
        dependency: dependency.to_owned(),
        message: format!("workspace:{rest}: {err}"),
    })?;
    Ok(DeclaredRange::Workspace(bounds))
}

#[derive(Debug, Default)]
pub(super) struct CatalogTable {
    pub(super) path: Option<PathBuf>,
    default: BTreeMap<String, String>,
    named: BTreeMap<String, BTreeMap<String, String>>,
}

impl CatalogTable {
    pub(super) fn empty() -> Self {
        Self::default()
    }

    /// Empty table that still names the yaml path that was searched (ADR-0010).
    pub(super) fn expected(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            ..Self::default()
        }
    }

    pub(super) fn loaded(
        path: PathBuf,
        default: BTreeMap<String, String>,
        mut named: BTreeMap<String, BTreeMap<String, String>>,
    ) -> Self {
        debug_assert!(
            !named.contains_key("default"),
            "catalogs.default must be folded into default before CatalogTable::loaded"
        );
        let _ = named.remove("default");
        Self {
            path: Some(path),
            default,
            named,
        }
    }

    /// The catalogs `text`, the contents of the `pnpm-workspace.yaml` at
    /// `path`, defines.
    pub(super) fn parse(path: PathBuf, text: &str) -> Result<Self, DiscoverError> {
        let file = CatalogFile::parse(text).map_err(|err| DiscoverError::InvalidMetadata {
            message: format!("{}: {err}", path.display()),
        })?;
        if file.has_null_named_table() {
            return Err(DiscoverError::InvalidMetadata {
                message: format!("{}: named catalog is null", path.display()),
            });
        }
        if file.has_duplicate_default() {
            return Err(DiscoverError::InvalidMetadata {
                message: format!(
                    "{}: the 'default' catalog was defined multiple times. Use the 'catalog' field or 'catalogs.default', but not both",
                    path.display()
                ),
            });
        }
        let mut named = CatalogFile::string_tables(file.catalogs.unwrap_or_default());
        let default = match file.catalog {
            Some(catalog) => CatalogFile::string_pins(catalog),
            None => named.remove("default").unwrap_or_default(),
        };
        Ok(Self::loaded(path, default, named))
    }

    /// `None` selects the default catalog.
    fn lookup(&self, catalog_name: Option<&str>, package: &str) -> Option<&str> {
        match catalog_name {
            None => self.default.get(package).map(String::as_str),
            Some(name) => self
                .named
                .get(name)
                .and_then(|catalog| catalog.get(package))
                .map(String::as_str),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum PackageBin {
    Command(String),
    Map(BTreeMap<String, String>),
}

#[derive(Debug, Deserialize)]
pub(super) struct PackageManifest {
    #[serde(default)]
    private: bool,
    #[serde(default)]
    main: Option<serde_json::Value>,
    #[serde(default)]
    exports: Option<serde_json::Value>,
    #[serde(default)]
    bin: Option<PackageBin>,
    #[serde(default)]
    dependencies: BTreeMap<String, String>,
    #[serde(default, rename = "devDependencies")]
    dev_dependencies: BTreeMap<String, String>,
    #[serde(default, rename = "peerDependencies")]
    peer_dependencies: BTreeMap<String, String>,
    #[serde(default, rename = "optionalDependencies")]
    optional_dependencies: BTreeMap<String, String>,
}
