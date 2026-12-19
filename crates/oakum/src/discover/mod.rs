//! Workspace discovery.
//!
//! Ask the package manager rather than parsing manifests: `cargo metadata`
//! resolves `version.workspace = true` and lists implicit members that a
//! `members` array never mentions. `pnpm list` returns the flat member set for
//! npm-shaped workspaces.
//!
//! Discovery must not mutate the repository. `cargo metadata` without
//! `--no-deps` writes a `Cargo.lock` into a crate that had none, and `pnpm exec`
//! performs an install. Both are disqualified from this path.
//!
//! A stray `pnpm-workspace.yaml` above the repository silently reparents the
//! workspace root: `pnpm list -r` reports that ancestor's packages and omits the
//! one you asked about, exit 0, nothing on stderr. Assert the resolved root is
//! inside the repository before planning. Subdirectory roots are fine; ancestor
//! roots are not.

#[expect(
    clippy::disallowed_methods,
    reason = "discovery runs cargo metadata and peeks Cargo.toml for path-linked edges"
)]
mod cargo;
#[expect(
    clippy::disallowed_methods,
    reason = "children run under a wall-clock deadline read from the environment"
)]
pub mod child;
#[expect(
    clippy::disallowed_methods,
    reason = "lists a child's descendants from /proc or ps so a deadline kill reaches them"
)]
mod descendants;
mod error;
#[expect(
    clippy::disallowed_methods,
    reason = "discovery path helpers canonicalize on the I/O boundary"
)]
mod paths;
#[expect(
    clippy::disallowed_methods,
    reason = "discovery runs pnpm list / root -w and reads pnpm-workspace.yaml"
)]
mod pnpm;

pub use cargo::{
    cargo_members, discover_cargo, discover_cargo_under, running_toolchain,
    workspace_from_cargo_metadata, CargoMember, Toolchain,
};
pub use error::DiscoverError;
pub use npm::{discover_npm, root_workspaces, workspace_members, Dialect};
pub use pnpm::{discover_pnpm, pnpm_version};
pub use select::{select_package_manager, JsManager};

mod npm;
#[expect(
    clippy::disallowed_methods,
    reason = "reads packageManager, lockfiles and pnpm-workspace.yaml above a package"
)]
mod select;
