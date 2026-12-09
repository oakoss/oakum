//! A package's version in its manager's manifests: whether a member takes it
//! from the workspace root, and the text after a bump.

use std::fmt;

use semver::Version;

use super::json::{set_json_string, JsonEditError};
use super::toml::{
    cargo_package_version_inherits_workspace, cargo_workspace_version, set_toml_string,
    TomlEditError,
};
use crate::plan::PackageManager;

#[derive(Debug)]
pub enum VersionEditError {
    Toml(TomlEditError),
    Json(JsonEditError),
    /// The root already holds another version than the bump starts from.
    Conflict {
        current: String,
        next: String,
    },
}

impl From<TomlEditError> for VersionEditError {
    fn from(err: TomlEditError) -> Self {
        Self::Toml(err)
    }
}

impl From<JsonEditError> for VersionEditError {
    fn from(err: JsonEditError) -> Self {
        Self::Json(err)
    }
}

impl fmt::Display for VersionEditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Toml(err) => write!(f, "{err}"),
            Self::Json(err) => write!(f, "{err}"),
            Self::Conflict { current, next } => write!(
                f,
                "[workspace.package].version is already {current}; cannot also set {next}"
            ),
        }
    }
}

impl std::error::Error for VersionEditError {}

impl PackageManager {
    /// Whether a member's manifest takes its version from the workspace root:
    /// Cargo's `version.workspace = true`. A pnpm member always declares its own.
    ///
    /// # Errors
    ///
    /// The manifest does not parse.
    pub fn inherits_version(self, text: &str) -> Result<bool, TomlEditError> {
        match self {
            Self::Cargo => cargo_package_version_inherits_workspace(text),
            Self::Pnpm => Ok(false),
        }
    }

    /// A member manifest that declares its own version, set to `to`.
    ///
    /// # Errors
    ///
    /// The manifest does not parse, or holds no version to set.
    pub fn bump_version(self, text: &str, to: &Version) -> Result<String, VersionEditError> {
        let next = to.to_string();
        Ok(match self {
            Self::Cargo => set_toml_string(text, &["package", "version"], &next)?,
            Self::Pnpm => set_json_string(text, &["version"], &next)?,
        })
    }

    /// The workspace root inheriting members take their version from, moved
    /// from `from` to `to`; unchanged when it already holds `to`. Only Cargo
    /// members inherit, so a pnpm root is returned as it is.
    ///
    /// # Errors
    ///
    /// The root does not parse, or already holds a version other than `from`.
    pub fn set_root_version(
        self,
        text: &str,
        from: &Version,
        to: &Version,
    ) -> Result<String, VersionEditError> {
        if self == Self::Pnpm {
            return Ok(text.to_owned());
        }
        let next = to.to_string();
        if let Some(current) = cargo_workspace_version(text)? {
            if current == next {
                return Ok(text.to_owned());
            }
            if current != from.to_string() {
                return Err(VersionEditError::Conflict { current, next });
            }
        }
        Ok(set_toml_string(
            text,
            &["workspace", "package", "version"],
            &next,
        )?)
    }
}

#[cfg(test)]
mod tests {
    use semver::Version;

    use crate::plan::PackageManager;

    const ROOT: &str =
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.package]\nversion = \"1.0.0\"\n";

    #[test]
    fn a_cargo_root_moves_only_from_the_version_it_holds() {
        let (one, two) = (Version::new(1, 0, 0), Version::new(2, 0, 0));
        let moved = PackageManager::Cargo
            .set_root_version(ROOT, &one, &two)
            .expect("moves");
        assert!(moved.contains("version = \"2.0.0\""), "{moved}");
        assert_eq!(
            PackageManager::Cargo
                .set_root_version(&moved, &one, &two)
                .expect("already there"),
            moved
        );
        let refused = PackageManager::Cargo
            .set_root_version(ROOT, &two, &Version::new(3, 0, 0))
            .expect_err("holds 1.0.0, not 2.0.0");
        assert_eq!(
            refused.to_string(),
            "[workspace.package].version is already 1.0.0; cannot also set 3.0.0"
        );
    }

    #[test]
    fn only_a_cargo_member_inherits_its_version() {
        let inherits = "[package]\nname = \"a\"\nversion.workspace = true\n";
        assert!(PackageManager::Cargo
            .inherits_version(inherits)
            .expect("toml"));
        assert!(!PackageManager::Cargo
            .inherits_version("[package]\nname = \"a\"\nversion = \"1.0.0\"\n")
            .expect("toml"));
        assert!(!PackageManager::Pnpm
            .inherits_version("{\"version\":\"1.0.0\"}")
            .expect("never parsed"));
    }

    #[test]
    fn a_member_bumps_in_its_own_format() {
        let to = Version::new(1, 1, 0);
        assert_eq!(
            PackageManager::Cargo
                .bump_version("[package]\nname = \"a\"\nversion = \"1.0.0\"\n", &to)
                .expect("toml"),
            "[package]\nname = \"a\"\nversion = \"1.1.0\"\n"
        );
        assert_eq!(
            PackageManager::Pnpm
                .bump_version("{\"name\":\"a\",\"version\":\"1.0.0\"}\n", &to)
                .expect("json"),
            "{\"name\":\"a\",\"version\":\"1.1.0\"}\n"
        );
    }
}
