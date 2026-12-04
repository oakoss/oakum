//! Apply [`DeclaredRange::retargeted_text`] to a dependent's manifest.
//!
//! Development edges use the same path as runtime edges (ADR-0008). Tracking
//! tokens and `catalog:` return `Ok(None)`. A path-only table has no version
//! key and is [`RewriteError::MissingKey`]. Cargo `workspace = true` with no
//! `version` key is inheritance, not a pin.

use semver::Version;
use toml_edit::{DocumentMut, Item};

use crate::plan::workspace::{
    CargoKind, DeclaredRange, Dependency, DependencyKind, Ecosystem, NpmKind,
};

use super::cargo_dep::{
    dependency_entry, item_workspace_true, workspace_entry, EntryMiss, WorkspaceMiss,
};
use super::json::JsonEditError;
use super::toml::{emit_toml, set_preserving_decor};

/// # Errors
///
/// Returns [`RewriteError`] when any one rewrite fails.
pub fn rewrite_dependencies(
    ecosystem: Ecosystem,
    text: &str,
    deps: &[Dependency],
    new_versions: &std::collections::BTreeMap<crate::plan::workspace::PackageId, Version>,
) -> Result<String, RewriteError> {
    let mut out = text.to_owned();
    for dep in deps {
        let Some(new) = new_versions.get(&dep.on) else {
            continue;
        };
        if let Some(next) = rewrite_dependency(ecosystem, &out, dep, new)? {
            out = next;
        }
    }
    Ok(out)
}

/// Returns `Ok(None)` when the line must not change.
///
/// # Errors
///
/// Returns [`RewriteError`] when the document is missing the section or key,
/// a pin is not a string, or the text is not valid TOML/JSONC.
pub fn rewrite_dependency(
    ecosystem: Ecosystem,
    text: &str,
    dep: &Dependency,
    new_version: &Version,
) -> Result<Option<String>, RewriteError> {
    debug_assert_eq!(
        dep.kind.ecosystem(),
        ecosystem,
        "Workspace::new refuses a kind from another ecosystem"
    );
    let Some(new_range) = dep.range.retargeted_text(new_version) else {
        return Ok(None);
    };
    match &dep.kind {
        DependencyKind::Cargo { .. } => rewrite_cargo(text, dep, &new_range),
        DependencyKind::Npm(kind) => rewrite_npm(text, dep, *kind, &new_range),
    }
}

/// Rewrite the pin in `[workspace.dependencies]`, not a member `workspace = true` line.
///
/// # Errors
///
/// Returns [`RewriteError`] when the table or key is missing, the pin is not
/// a string, the pin inherits via `version.workspace = true`, or the text is
/// not TOML.
pub fn rewrite_workspace_dependency(
    text: &str,
    declared_as: &str,
    new_range: &str,
) -> Result<String, RewriteError> {
    let mut doc: DocumentMut = text.parse().map_err(RewriteError::Toml)?;
    let item = workspace_dep_item(&mut doc, declared_as)?;
    set_cargo_version(item, new_range, &workspace_pin_path(declared_as))?;
    Ok(emit_toml(&doc, text))
}

/// Where Cargo reads this member edge's pin from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CargoInheritHome {
    /// `workspace = true` and no member `version` key, or `version.workspace = true`.
    WorkspaceTable,
    /// Member `version` pin, or a non-workspace table such as path-only.
    MemberKey,
    /// `workspace = true` and a member `version` string. Cargo reads the
    /// workspace table; the member key is leftover.
    Both,
}

impl CargoInheritHome {
    #[must_use]
    pub const fn rewrites_workspace(self) -> bool {
        matches!(self, Self::WorkspaceTable | Self::Both)
    }

    #[must_use]
    pub const fn rewrites_member(self) -> bool {
        matches!(self, Self::MemberKey | Self::Both)
    }
}

pub(crate) fn cargo_dependency_home(
    text: &str,
    dep: &Dependency,
) -> Result<CargoInheritHome, RewriteError> {
    let mut doc: DocumentMut = text.parse().map_err(RewriteError::Toml)?;
    let item = cargo_dep_item(&mut doc, dep)?;
    Ok(cargo_inherit_home(item))
}

fn rewrite_cargo(
    text: &str,
    dep: &Dependency,
    new_range: &str,
) -> Result<Option<String>, RewriteError> {
    let mut doc: DocumentMut = text.parse().map_err(RewriteError::Toml)?;
    let item = cargo_dep_item(&mut doc, dep)?;
    if !cargo_inherit_home(item).rewrites_member() {
        return Ok(None);
    }
    set_cargo_version(item, new_range, &cargo_pin_path(dep))?;
    Ok(Some(emit_toml(&doc, text)))
}

fn rewrite_npm(
    text: &str,
    dep: &Dependency,
    kind: NpmKind,
    new_range: &str,
) -> Result<Option<String>, RewriteError> {
    let section = kind.section();
    let path = [section, dep.declared_as.as_str()];
    let current = match crate::manifest::json::json_string(text, &path) {
        Ok(value) => value,
        Err(JsonEditError::Missing { path }) if path == section => {
            return Err(RewriteError::MissingSection);
        }
        Err(err) => return Err(err.into()),
    };
    let value = npm_spec(dep, new_range, &current);
    let out = crate::manifest::json::replace_json_string(text, &path, &value)?;
    Ok(Some(out))
}

/// `"core": "npm:core@^1.0.0"` must keep `npm:`; pnpm uses that form to pin
/// the registry instead of workspace linking.
fn npm_spec(dep: &Dependency, new_range: &str, current: &str) -> String {
    if current.starts_with("npm:") {
        return format!("npm:{}@{new_range}", dep.on.name);
    }
    if let Some(rest) = current.strip_prefix("workspace:") {
        if rest.contains('@') {
            let range = new_range.strip_prefix("workspace:").unwrap_or(new_range);
            return format!("workspace:{}@{range}", dep.on.name);
        }
        return new_range.to_owned();
    }
    if dep.declared_as == dep.on.name {
        return new_range.to_owned();
    }
    match &dep.range {
        DeclaredRange::Workspace(_) => {
            let range = new_range.strip_prefix("workspace:").unwrap_or(new_range);
            format!("workspace:{}@{range}", dep.on.name)
        }
        DeclaredRange::Plain(_) => format!("npm:{}@{new_range}", dep.on.name),
        _ => new_range.to_owned(),
    }
}

fn cargo_dep_item<'a>(
    doc: &'a mut DocumentMut,
    dep: &Dependency,
) -> Result<&'a mut Item, RewriteError> {
    let path = cargo_pin_path(dep);
    let (kind, target) = cargo_kind(dep);
    dependency_entry(doc, kind, target, &dep.declared_as).map_err(|miss| match miss {
        EntryMiss::TargetTable | EntryMiss::TargetPredicate | EntryMiss::SectionTable => {
            RewriteError::MissingSection
        }
        EntryMiss::Key => RewriteError::MissingKey { path },
    })
}

fn cargo_kind(dep: &Dependency) -> (CargoKind, Option<&str>) {
    match &dep.kind {
        DependencyKind::Cargo { kind, target } => (*kind, target.as_deref()),
        DependencyKind::Npm(_) => {
            unreachable!("Workspace::new refuses an npm kind on a Cargo package")
        }
    }
}

fn workspace_dep_item<'a>(
    doc: &'a mut DocumentMut,
    declared_as: &str,
) -> Result<&'a mut Item, RewriteError> {
    workspace_entry(doc, declared_as).map_err(|miss| match miss {
        WorkspaceMiss::WorkspaceTable | WorkspaceMiss::DependenciesTable => {
            RewriteError::MissingSection
        }
        WorkspaceMiss::Key => RewriteError::MissingKey {
            path: workspace_pin_path(declared_as),
        },
    })
}

fn cargo_inherit_home(item: &Item) -> CargoInheritHome {
    if version_workspace_true(item) {
        return CargoInheritHome::WorkspaceTable;
    }
    match (item_workspace_true(item), item.get("version").is_some()) {
        (true, true) => CargoInheritHome::Both,
        (true, false) => CargoInheritHome::WorkspaceTable,
        (false, _) => CargoInheritHome::MemberKey,
    }
}

fn version_workspace_true(item: &Item) -> bool {
    item.get("version").is_some_and(item_workspace_true)
}

fn cargo_pin_path(dep: &Dependency) -> String {
    let (kind, target) = cargo_kind(dep);
    let section = kind.section();
    match target {
        Some(target) => format!("target/{target}/{section}/{}", dep.declared_as),
        None => format!("{section}/{}", dep.declared_as),
    }
}

fn workspace_pin_path(declared_as: &str) -> String {
    format!("workspace/dependencies/{declared_as}")
}

fn set_cargo_version(item: &mut Item, new_range: &str, path: &str) -> Result<(), RewriteError> {
    if let Some(existing) = item.as_str() {
        if !same_requirement(existing, new_range) {
            set_preserving_decor(item, new_range);
        }
        return Ok(());
    }
    if item.as_table().is_none() && item.as_inline_table().is_none() {
        return Err(RewriteError::NotString {
            path: path.to_owned(),
        });
    }
    if version_workspace_true(item) {
        return Err(RewriteError::Inherited {
            path: format!("{path}/version"),
        });
    }
    if let Some(existing) = item.get("version") {
        let Some(existing) = existing.as_str() else {
            return Err(RewriteError::NotString {
                path: format!("{path}/version"),
            });
        };
        if !same_requirement(existing, new_range) {
            set_preserving_decor(&mut item["version"], new_range);
        }
        return Ok(());
    }
    Err(RewriteError::MissingKey {
        path: path.to_owned(),
    })
}

/// A range kept as it was comes back in cargo's spelling (`< 2.0.0` as
/// `<2.0.0`), which is no change to write.
fn same_requirement(existing: &str, new_range: &str) -> bool {
    match (
        semver::VersionReq::parse(existing),
        semver::VersionReq::parse(new_range),
    ) {
        (Ok(existing), Ok(new)) => existing == new,
        _ => false,
    }
}

#[derive(Debug)]
pub enum RewriteError {
    Toml(toml_edit::TomlError),
    Json(JsonEditError),
    MissingSection,
    MissingKey { path: String },
    Inherited { path: String },
    NotString { path: String },
}

impl From<JsonEditError> for RewriteError {
    fn from(err: JsonEditError) -> Self {
        match err {
            JsonEditError::Missing { path } => Self::MissingKey { path },
            JsonEditError::NotString { path } => Self::NotString { path },
            other => Self::Json(other),
        }
    }
}

impl core::fmt::Display for RewriteError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Toml(err) => write!(f, "{err}"),
            Self::Json(err) => write!(f, "{err}"),
            Self::MissingSection => f.write_str("manifest is missing the dependency section"),
            Self::MissingKey { path } => write!(f, "dependency `{path}` is missing"),
            Self::Inherited { path } => {
                write!(
                    f,
                    "dependency `{path}` inherits its version from the workspace"
                )
            }
            Self::NotString { path } => write!(f, "dependency `{path}` is not a string"),
        }
    }
}

impl std::error::Error for RewriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Toml(err) => Some(err),
            Self::Json(err) => Some(err),
            Self::MissingSection
            | Self::MissingKey { .. }
            | Self::Inherited { .. }
            | Self::NotString { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use semver::Version;

    use crate::plan::bounds::Bounds;
    use crate::plan::workspace::{
        CargoKind, DeclaredRange, Dependency, DependencyKind, Ecosystem, NpmKind, PackageId,
        Tracking,
    };

    use super::{
        cargo_dependency_home, rewrite_dependencies, rewrite_dependency,
        rewrite_workspace_dependency, CargoInheritHome,
    };

    fn unix_normal() -> DependencyKind {
        DependencyKind::Cargo {
            kind: CargoKind::Normal,
            target: Some("cfg(unix)".into()),
        }
    }

    fn cargo_dep(kind: DependencyKind, name: &str, range: &str) -> Dependency {
        Dependency {
            on: PackageId::new(Ecosystem::Cargo, name),
            kind,
            declared_as: name.to_owned(),
            range: DeclaredRange::Plain(Bounds::from_cargo_text(range).expect("range")),
        }
    }

    fn npm_dep(kind: DependencyKind, name: &str, range: DeclaredRange) -> Dependency {
        Dependency {
            on: PackageId::new(Ecosystem::Npm, name),
            kind,
            declared_as: name.to_owned(),
            range,
        }
    }

    fn v(text: &str) -> Version {
        Version::parse(text).expect("version")
    }

    #[test]
    fn cargo_string_keeps_trailing_comment() {
        let src = "[dependencies]\ncore = \"^0.1.0\"   # keep\n";
        let out = rewrite_dependency(
            Ecosystem::Cargo,
            src,
            &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "^0.1.0"),
            &v("0.2.0"),
        )
        .expect("rewrite")
        .expect("changed");
        assert_eq!(out, "[dependencies]\ncore = \"^0.2.0\"   # keep\n");
    }

    #[test]
    fn a_cargo_bound_the_new_version_still_meets_keeps_its_spelling() {
        for src in [
            "[dependencies]\ncore = \"< 2.0.0\"\n",
            "[dependencies]\ncore = { path = \"../core\", version = \"< 2.0.0\" }\n",
        ] {
            let out = rewrite_dependency(
                Ecosystem::Cargo,
                src,
                &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "< 2.0.0"),
                &v("1.1.0"),
            )
            .expect("rewrite");
            assert!(out.as_deref().is_none_or(|out| out == src), "{out:?}");
        }
    }

    #[test]
    fn cargo_target_table_is_rewritten() {
        let src = "[target.'cfg(unix)'.dependencies]\ncore = \"^0.1.0\"\n";
        let dep = cargo_dep(unix_normal(), "core", "^0.1.0");
        let out = rewrite_dependency(Ecosystem::Cargo, src, &dep, &v("0.2.0"))
            .expect("rewrite")
            .expect("changed");
        assert_eq!(
            out,
            "[target.'cfg(unix)'.dependencies]\ncore = \"^0.2.0\"\n"
        );
    }

    #[test]
    fn cargo_dev_edge_is_rewritten() {
        let src = "[dev-dependencies]\ncore = \"^0.1.0\"\n";
        let out = rewrite_dependency(
            Ecosystem::Cargo,
            src,
            &cargo_dep(
                DependencyKind::cargo(CargoKind::Development),
                "core",
                "^0.1.0",
            ),
            &v("0.2.0"),
        )
        .expect("rewrite")
        .expect("changed");
        assert_eq!(out, "[dev-dependencies]\ncore = \"^0.2.0\"\n");
    }

    #[test]
    fn an_underscore_dev_section_is_rewritten_where_it_is() {
        let src = "[dev_dependencies]\ncore = \"^0.1.0\"\n";
        let out = rewrite_dependency(
            Ecosystem::Cargo,
            src,
            &cargo_dep(
                DependencyKind::cargo(CargoKind::Development),
                "core",
                "^0.1.0",
            ),
            &v("0.2.0"),
        )
        .expect("rewrite")
        .expect("changed");
        assert_eq!(out, "[dev_dependencies]\ncore = \"^0.2.0\"\n");
    }

    #[test]
    fn cargo_build_edge_is_rewritten() {
        let src = "[build-dependencies]\ncore = \"^0.1.0\"\n";
        let out = rewrite_dependency(
            Ecosystem::Cargo,
            src,
            &cargo_dep(DependencyKind::cargo(CargoKind::Build), "core", "^0.1.0"),
            &v("0.2.0"),
        )
        .expect("rewrite")
        .expect("changed");
        assert_eq!(out, "[build-dependencies]\ncore = \"^0.2.0\"\n");
    }

    #[test]
    fn cargo_table_version_keeps_path() {
        let src = "[dependencies]\ncore = { version = \"^0.1.0\", path = \"../core\" }\n";
        let out = rewrite_dependency(
            Ecosystem::Cargo,
            src,
            &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "^0.1.0"),
            &v("0.2.0"),
        )
        .expect("rewrite")
        .expect("changed");
        assert_eq!(
            out,
            "[dependencies]\ncore = { version = \"^0.2.0\", path = \"../core\" }\n"
        );
    }

    #[test]
    fn cargo_workspace_dependency_string_is_rewritten() {
        let src = "[workspace.dependencies]\ncore = \"0.1.0\"   # pin\nunused = \"1.0.0\"\n";
        let out = rewrite_workspace_dependency(src, "core", "0.2.0").expect("rewrite");
        assert_eq!(
            out,
            "[workspace.dependencies]\ncore = \"0.2.0\"   # pin\nunused = \"1.0.0\"\n"
        );
    }

    #[test]
    fn cargo_workspace_dependency_table_keeps_path() {
        let src =
            "[workspace.dependencies]\ncore = { version = \"0.1.0\", path = \"crates/core\" }\n";
        let out = rewrite_workspace_dependency(src, "core", "0.2.0").expect("rewrite");
        assert_eq!(
            out,
            "[workspace.dependencies]\ncore = { version = \"0.2.0\", path = \"crates/core\" }\n"
        );
    }

    #[test]
    fn cargo_workspace_inline_dependencies_are_rewritten() {
        let src = "[workspace]\ndependencies = { core = \"0.1.0\" }\n";
        let out = rewrite_workspace_dependency(src, "core", "0.2.0").expect("rewrite");
        assert_eq!(out, "[workspace]\ndependencies = { core = \"0.2.0\" }\n");
    }

    #[test]
    fn cargo_workspace_inline_missing_key_is_missing_key() {
        let src = "[workspace]\ndependencies = { other = \"0.1.0\" }\n";
        let err = rewrite_workspace_dependency(src, "core", "0.2.0").expect_err("missing");
        assert!(matches!(
            err,
            super::RewriteError::MissingKey { ref path } if path == "workspace/dependencies/core"
        ));
        assert_eq!(
            err.to_string(),
            "dependency `workspace/dependencies/core` is missing"
        );
    }

    #[test]
    fn cargo_workspace_inline_table_keeps_path() {
        let src = "[workspace]\ndependencies = { core = { version = \"0.1.0\", path = \"crates/core\" } }\n";
        let out = rewrite_workspace_dependency(src, "core", "0.2.0").expect("rewrite");
        assert_eq!(
            out,
            "[workspace]\ndependencies = { core = { version = \"0.2.0\", path = \"crates/core\" } }\n"
        );
    }

    #[test]
    fn cargo_workspace_without_dependencies_is_missing_section() {
        let err = rewrite_workspace_dependency(
            "[workspace]\nmembers = [\"crates/*\"]\n",
            "core",
            "0.2.0",
        )
        .expect_err("section");
        assert!(matches!(err, super::RewriteError::MissingSection));
    }

    #[test]
    fn cargo_workspace_version_workspace_true_is_inherited() {
        let src = "[workspace.dependencies]\ncore = { version.workspace = true }\n";
        let err = rewrite_workspace_dependency(src, "core", "0.2.0").expect_err("inherit");
        assert!(matches!(
            err,
            super::RewriteError::Inherited { ref path } if path == "workspace/dependencies/core/version"
        ));
        assert_eq!(
            err.to_string(),
            "dependency `workspace/dependencies/core/version` inherits its version from the workspace"
        );
    }

    #[test]
    fn cargo_workspace_version_number_is_not_a_string() {
        let src = "[workspace.dependencies]\ncore = { version = 1 }\n";
        let err = rewrite_workspace_dependency(src, "core", "0.2.0").expect_err("kind");
        assert!(matches!(
            err,
            super::RewriteError::NotString { ref path } if path == "workspace/dependencies/core/version"
        ));
        assert_eq!(
            err.to_string(),
            "dependency `workspace/dependencies/core/version` is not a string"
        );
    }

    #[test]
    fn cargo_workspace_bare_integer_is_not_a_string() {
        let src = "[workspace.dependencies]\ncore = 1\n";
        let err = rewrite_workspace_dependency(src, "core", "0.2.0").expect_err("kind");
        assert!(matches!(
            err,
            super::RewriteError::NotString { ref path } if path == "workspace/dependencies/core"
        ));
    }

    #[test]
    fn cargo_workspace_path_only_is_missing_key() {
        let src = "[workspace.dependencies]\ncore = { path = \"crates/core\" }\n";
        let err = rewrite_workspace_dependency(src, "core", "0.2.0").expect_err("path");
        assert!(matches!(
            err,
            super::RewriteError::MissingKey { ref path } if path == "workspace/dependencies/core"
        ));
        assert_eq!(
            err.to_string(),
            "dependency `workspace/dependencies/core` is missing"
        );
    }

    #[test]
    fn cargo_inherit_home_names_workspace_member_and_both() {
        let inherit = cargo_dependency_home(
            "[dependencies]\ncore = { workspace = true }\n",
            &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "^0.1.0"),
        )
        .expect("parse");
        assert_eq!(inherit, CargoInheritHome::WorkspaceTable);
        assert!(inherit.rewrites_workspace());
        assert!(!inherit.rewrites_member());

        let pin = cargo_dependency_home(
            "[dependencies]\ncore = \"^0.1.0\"\n",
            &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "^0.1.0"),
        )
        .expect("parse");
        assert_eq!(pin, CargoInheritHome::MemberKey);
        assert!(!pin.rewrites_workspace());
        assert!(pin.rewrites_member());

        let both = cargo_dependency_home(
            "[dependencies]\ncore = { workspace = true, version = \"^0.1.0\" }\n",
            &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "^0.1.0"),
        )
        .expect("parse");
        assert_eq!(both, CargoInheritHome::Both);
        assert!(both.rewrites_workspace());
        assert!(both.rewrites_member());
    }

    #[test]
    fn cargo_workspace_true_is_left_alone() {
        let src = "[dependencies]\ncore = { workspace = true }\n";
        let out = rewrite_dependency(
            Ecosystem::Cargo,
            src,
            &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "^0.1.0"),
            &v("0.2.0"),
        )
        .expect("rewrite");
        assert_eq!(out, None);
    }

    #[test]
    fn cargo_workspace_true_with_version_is_rewritten() {
        let src = "[dependencies]\ncore = { workspace = true, version = \"^0.1.0\" }\n";
        let out = rewrite_dependency(
            Ecosystem::Cargo,
            src,
            &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "^0.1.0"),
            &v("0.2.0"),
        )
        .expect("rewrite")
        .expect("changed");
        assert_eq!(
            out,
            "[dependencies]\ncore = { workspace = true, version = \"^0.2.0\" }\n"
        );
    }

    #[test]
    fn npm_catalog_protocol_is_left_alone() {
        let src = "{\n  \"dependencies\": {\n    \"core\": \"catalog:\"\n  }\n}\n";
        let dep = npm_dep(
            DependencyKind::Npm(NpmKind::Normal),
            "core",
            DeclaredRange::Catalog {
                name: None,
                bounds: Bounds::from_npm_text("^0.1.0").expect("npm"),
            },
        );
        let out = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("0.2.0")).expect("rewrite");
        assert_eq!(out, None);
    }

    #[test]
    fn tracking_range_is_left_alone() {
        for (spec, tracking) in [
            ("workspace:^", Tracking::Caret),
            ("workspace:*", Tracking::Exact),
            ("workspace:~", Tracking::Tilde),
        ] {
            let src = format!("{{\n  \"dependencies\": {{\n    \"core\": \"{spec}\"\n  }}\n}}\n");
            let dep = npm_dep(
                DependencyKind::Npm(NpmKind::Normal),
                "core",
                DeclaredRange::WorkspaceTracking(tracking),
            );
            let out = rewrite_dependency(Ecosystem::Npm, &src, &dep, &v("0.2.0")).expect("rewrite");
            assert_eq!(out, None, "{spec}");
        }
    }

    #[test]
    fn npm_dev_edge_is_rewritten() {
        let src = "{\n  \"devDependencies\": {\n    \"core\": \"^0.1.0\"\n  }\n}\n";
        let dep = npm_dep(
            DependencyKind::Npm(NpmKind::Development),
            "core",
            DeclaredRange::Plain(Bounds::from_npm_text("^0.1.3").expect("npm")),
        );
        let out = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("0.2.0"))
            .expect("rewrite")
            .expect("changed");
        assert_eq!(
            out,
            "{\n  \"devDependencies\": {\n    \"core\": \"^0.2.0\"\n  }\n}\n"
        );
    }

    #[test]
    fn npm_peer_edge_is_rewritten() {
        let src = "{\n  \"peerDependencies\": {\n    \"core\": \"^0.1.0\"\n  }\n}\n";
        let dep = npm_dep(
            DependencyKind::Npm(NpmKind::Peer),
            "core",
            DeclaredRange::Plain(Bounds::from_npm_text("^0.1.0").expect("npm")),
        );
        let out = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("0.2.0"))
            .expect("rewrite")
            .expect("changed");
        assert_eq!(
            out,
            "{\n  \"peerDependencies\": {\n    \"core\": \"^0.2.0\"\n  }\n}\n"
        );
    }

    #[test]
    fn npm_optional_edge_is_rewritten() {
        let src = "{\n  \"optionalDependencies\": {\n    \"core\": \"^0.1.0\"\n  }\n}\n";
        let dep = npm_dep(
            DependencyKind::Npm(NpmKind::Optional),
            "core",
            DeclaredRange::Plain(Bounds::from_npm_text("^0.1.0").expect("npm")),
        );
        let out = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("0.2.0"))
            .expect("rewrite")
            .expect("changed");
        assert_eq!(
            out,
            "{\n  \"optionalDependencies\": {\n    \"core\": \"^0.2.0\"\n  }\n}\n"
        );
    }

    #[test]
    fn npm_workspace_prefix_survives() {
        let src = "{\n  \"dependencies\": {\n    \"core\": \"workspace:^0.1.3\"\n  }\n}\n";
        let dep = npm_dep(
            DependencyKind::Npm(NpmKind::Normal),
            "core",
            DeclaredRange::Workspace(Bounds::from_npm_text("^0.1.3").expect("npm")),
        );
        let out = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("0.2.0"))
            .expect("rewrite")
            .expect("changed");
        assert_eq!(
            out,
            "{\n  \"dependencies\": {\n    \"core\": \"workspace:^0.2.0\"\n  }\n}\n"
        );
    }

    #[test]
    fn npm_alias_keeps_protocol_and_target() {
        let src = "{\n  \"dependencies\": {\n    \"core-alias\": \"npm:core@^1.2.3\"\n  }\n}\n";
        let mut dep = npm_dep(
            DependencyKind::Npm(NpmKind::Normal),
            "core",
            DeclaredRange::Plain(Bounds::from_npm_text("^1.2.3").expect("npm")),
        );
        dep.declared_as = "core-alias".into();
        let out = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("2.0.0"))
            .expect("rewrite")
            .expect("changed");
        assert_eq!(
            out,
            "{\n  \"dependencies\": {\n    \"core-alias\": \"npm:core@^2.0.0\"\n  }\n}\n"
        );
    }

    #[test]
    fn cargo_member_integer_is_not_a_string() {
        let src = "[dependencies]\ncore = 1\n";
        let err = rewrite_dependency(
            Ecosystem::Cargo,
            src,
            &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "^0.1.0"),
            &v("0.2.0"),
        )
        .expect_err("kind");
        assert!(matches!(
            err,
            super::RewriteError::NotString { ref path } if path == "dependencies/core"
        ));
    }

    #[test]
    fn npm_number_is_not_a_string() {
        let src = "{\n  \"dependencies\": {\n    \"core\": 1\n  }\n}\n";
        let dep = npm_dep(
            DependencyKind::Npm(NpmKind::Normal),
            "core",
            DeclaredRange::Plain(Bounds::from_npm_text("^0.1.0").expect("npm")),
        );
        let err = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("0.2.0")).expect_err("kind");
        assert!(matches!(
            err,
            super::RewriteError::NotString { ref path } if path == "dependencies/core"
        ));
        assert_eq!(
            err.to_string(),
            "dependency `dependencies/core` is not a string"
        );
    }

    #[test]
    fn cargo_path_only_table_is_missing_key() {
        let src = "[dependencies]\ncore = { path = \"../core\" }\n";
        let err = rewrite_dependency(
            Ecosystem::Cargo,
            src,
            &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "^0.1.0"),
            &v("0.2.0"),
        )
        .expect_err("path-only");
        assert!(matches!(
            err,
            super::RewriteError::MissingKey { ref path } if path == "dependencies/core"
        ));
        assert_eq!(err.to_string(), "dependency `dependencies/core` is missing");
    }

    #[test]
    fn cargo_missing_key_is_an_error() {
        let src = "[dependencies]\nother = \"^0.1.0\"\n";
        let err = rewrite_dependency(
            Ecosystem::Cargo,
            src,
            &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "^0.1.0"),
            &v("0.2.0"),
        )
        .expect_err("missing");
        assert!(matches!(
            err,
            super::RewriteError::MissingKey { ref path } if path == "dependencies/core"
        ));
        assert_eq!(err.to_string(), "dependency `dependencies/core` is missing");
    }

    #[test]
    fn cargo_target_missing_key_is_an_error() {
        let src = "[target.'cfg(unix)'.dependencies]\nother = \"^0.1.0\"\n";
        let dep = cargo_dep(unix_normal(), "core", "^0.1.0");
        let err =
            rewrite_dependency(Ecosystem::Cargo, src, &dep, &v("0.2.0")).expect_err("missing");
        assert!(matches!(
            err,
            super::RewriteError::MissingKey { ref path } if path == "target/cfg(unix)/dependencies/core"
        ));
        assert_eq!(
            err.to_string(),
            "dependency `target/cfg(unix)/dependencies/core` is missing"
        );
    }

    #[test]
    fn cargo_version_workspace_true_is_left_alone() {
        let src = "[dependencies]\ncore = { version.workspace = true }\n";
        let out = rewrite_dependency(
            Ecosystem::Cargo,
            src,
            &cargo_dep(DependencyKind::cargo(CargoKind::Normal), "core", "^0.1.0"),
            &v("0.2.0"),
        )
        .expect("rewrite");
        assert_eq!(out, None);
    }

    #[test]
    fn npm_missing_key_is_an_error() {
        let src = "{\n  \"dependencies\": {\n    \"other\": \"^0.1.0\"\n  }\n}\n";
        let dep = npm_dep(
            DependencyKind::Npm(NpmKind::Normal),
            "core",
            DeclaredRange::Plain(Bounds::from_npm_text("^0.1.0").expect("npm")),
        );
        let err = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("0.2.0")).expect_err("missing");
        assert!(matches!(
            err,
            super::RewriteError::MissingKey { ref path } if path == "dependencies/core"
        ));
        assert_eq!(err.to_string(), "dependency `dependencies/core` is missing");
    }

    #[test]
    fn npm_missing_section_is_an_error() {
        let src = "{\n  \"name\": \"app\"\n}\n";
        let dep = npm_dep(
            DependencyKind::Npm(NpmKind::Normal),
            "core",
            DeclaredRange::Plain(Bounds::from_npm_text("^0.1.0").expect("npm")),
        );
        let err = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("0.2.0")).expect_err("section");
        assert!(matches!(err, super::RewriteError::MissingSection));
    }

    #[test]
    fn npm_same_key_protocol_is_kept() {
        let src = "{\n  \"dependencies\": {\n    \"core\": \"npm:core@^1.2.3\"\n  }\n}\n";
        let dep = npm_dep(
            DependencyKind::Npm(NpmKind::Normal),
            "core",
            DeclaredRange::Plain(Bounds::from_npm_text("^1.2.3").expect("npm")),
        );
        let out = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("2.0.0"))
            .expect("rewrite")
            .expect("changed");
        assert_eq!(
            out,
            "{\n  \"dependencies\": {\n    \"core\": \"npm:core@^2.0.0\"\n  }\n}\n"
        );
    }

    #[test]
    fn npm_same_key_workspace_name_is_kept() {
        let src = "{\n  \"dependencies\": {\n    \"core\": \"workspace:core@^1.2.3\"\n  }\n}\n";
        let dep = npm_dep(
            DependencyKind::Npm(NpmKind::Normal),
            "core",
            DeclaredRange::Workspace(Bounds::from_npm_text("^1.2.3").expect("npm")),
        );
        let out = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("2.0.0"))
            .expect("rewrite")
            .expect("changed");
        assert_eq!(
            out,
            "{\n  \"dependencies\": {\n    \"core\": \"workspace:core@^2.0.0\"\n  }\n}\n"
        );
    }

    #[test]
    fn npm_workspace_alias_keeps_protocol_and_target() {
        let src =
            "{\n  \"dependencies\": {\n    \"core-alias\": \"workspace:core@^1.2.3\"\n  }\n}\n";
        let mut dep = npm_dep(
            DependencyKind::Npm(NpmKind::Normal),
            "core",
            DeclaredRange::Workspace(Bounds::from_npm_text("^1.2.3").expect("npm")),
        );
        dep.declared_as = "core-alias".into();
        let out = rewrite_dependency(Ecosystem::Npm, src, &dep, &v("2.0.0"))
            .expect("rewrite")
            .expect("changed");
        assert_eq!(
            out,
            "{\n  \"dependencies\": {\n    \"core-alias\": \"workspace:core@^2.0.0\"\n  }\n}\n"
        );
    }

    #[test]
    fn rewrite_dependencies_accumulates_and_skips_unmapped() {
        let src = "{\n  \"dependencies\": {\n    \"core\": \"^0.1.0\",\n    \"lib\": \"^0.1.0\",\n    \"other\": \"^0.1.0\"\n  }\n}\n";
        let deps = [
            npm_dep(
                DependencyKind::Npm(NpmKind::Normal),
                "core",
                DeclaredRange::Plain(Bounds::from_npm_text("^0.1.0").expect("npm")),
            ),
            npm_dep(
                DependencyKind::Npm(NpmKind::Normal),
                "lib",
                DeclaredRange::Plain(Bounds::from_npm_text("^0.1.0").expect("npm")),
            ),
            npm_dep(
                DependencyKind::Npm(NpmKind::Normal),
                "other",
                DeclaredRange::Plain(Bounds::from_npm_text("^0.1.0").expect("npm")),
            ),
        ];
        let new_versions = [
            (PackageId::new(Ecosystem::Npm, "core"), v("0.2.0")),
            (PackageId::new(Ecosystem::Npm, "lib"), v("0.3.0")),
        ]
        .into_iter()
        .collect();
        let out = rewrite_dependencies(Ecosystem::Npm, src, &deps, &new_versions).expect("rewrite");
        assert_eq!(
            out,
            "{\n  \"dependencies\": {\n    \"core\": \"^0.2.0\",\n    \"lib\": \"^0.3.0\",\n    \"other\": \"^0.1.0\"\n  }\n}\n"
        );
    }
}
