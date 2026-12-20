//! In-memory manifest and lockfile edits. Filesystem writes belong to
//! `version` (ADR-0003).

mod cargo_dep;
mod cargo_lock;
mod catalog;
mod catalog_file;
mod dependency_tables;
mod inherited;
mod installed;
mod json;
mod key_path;
mod npm_lock;
mod npm_spec;
mod pnpm_lock;
mod pnpm_root;
mod rewrite;
mod toml;
mod version_edit;
mod workspace_root;
mod yaml_scalar;
mod yarn_lock;

#[cfg(test)]
mod roundtrip;

pub(crate) use cargo_dep::{
    dependency_entry, item_workspace_true, member_version, workspace_entry,
    workspace_entry_declares_version, EntryMiss, MemberVersion, WorkspaceMiss,
};
pub use cargo_lock::{retarget_cargo_lock, CargoLockBump, CargoLockError};
pub use catalog::{rewrite_catalog_yaml, AnchorNote, CatalogYamlError};
pub(crate) use catalog_file::{from_pnpm_yaml, CatalogFile};
pub use dependency_tables::{
    changed_outside_dependencies, npm_declaration_changes, npm_member_keys, parses_equal, NpmMoved,
    NpmSide,
};
pub use inherited::{
    collect_inherited_pins, needs_cargo_members, rewrite_collected_pins, InheritedError,
    InheritedPins, InheritedRewrites, InheritedSources,
};
pub use installed::Installed;
pub(crate) use json::package_json_version;
pub use json::{set_json_string, JsonEditError};
pub use key_path::{
    parse_key_path, parse_write_key_path, replace_json_at_key, KeyPathError, KeySegment,
};
pub use npm_lock::{
    npm_installed, npm_lock_agrees, retarget_npm_lock, NpmProjectChange, NpmRetarget,
};
pub(crate) use npm_spec::split_name_version;
pub use pnpm_lock::{
    pnpm_installed, pnpm_lock_drift, pnpm_locked_version, pnpm_recorded, retarget_pnpm_lock,
    PnpmCatalogChange, PnpmCatalogRef, PnpmImporterChange, PnpmLockDrift, PnpmLockDrifted,
    PnpmLockLeft, PnpmLockLeftReason, PnpmLockLinks, PnpmLockRetarget, PnpmLockSides, PnpmManifest,
};
pub use pnpm_root::{changed_catalog_entries, runtime_catalog_uses, CatalogEntry, Repinned};
pub use rewrite::{
    rewrite_dependencies, rewrite_dependency, rewrite_workspace_dependency, RewriteError,
};
pub(crate) use toml::{cargo_declared_version, cargo_workspace_version, DeclaredVersion};
pub use toml::{cargo_package_version_inherits_workspace, set_toml_string, TomlEditError};
pub use version_edit::VersionEditError;
pub use workspace_root::{
    cargo_locked_versions, root_changes, RootChanges, RootFile, RootFileError, RootFiles,
    RootReason,
};
pub use yarn_lock::{
    retarget_yarn_lock, yarn_installed, yarn_lock_drift, YarnLockDrift, YarnManifest,
    YarnProjectChange, YarnRetarget,
};
