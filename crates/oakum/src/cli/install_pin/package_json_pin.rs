//! The root `package.json` pin: an exact `@oakoss/oakum` (or `oakum`)
//! version, or a range `pnpm-lock.yaml` settles (ADR-0038). Parsing and
//! settling take their files as text; [`read`] supplies them from disk.

use std::path::{Path, PathBuf};

use cap_std::fs::Dir;
use oakum::manifest::{pnpm_lock_drift, pnpm_recorded, PnpmManifest};
use semver::Version;

use super::workflow_pins::exact_version;
use super::{read_pin_source, FoundPin, NPM_PACKAGE};
use crate::cli::CliError;

const PNPM_LOCK: &str = oakum::plan::PackageManager::Pnpm.lock_name();

/// The pin in the root `package.json`.
pub(super) fn read(
    dir: &Dir,
    enclosing: Option<&Path>,
) -> Result<Option<FoundPin>, Box<dyn std::error::Error>> {
    let Some(manifest) = read_pin_source(dir, Path::new("package.json"))? else {
        return Ok(None);
    };
    let mut file = |path: &str| read_pin_source(dir, Path::new(path));
    let version = pin_in(&manifest, |name, raw| {
        settle_range(&manifest, enclosing, &mut file, name, raw)
    })?;
    Ok(version.map(|version| FoundPin {
        source: PathBuf::from("package.json"),
        version,
    }))
}

/// The version `manifest` pins, with `settle` answering each range outside
/// `peerDependencies`.
fn pin_in(
    manifest: &str,
    mut settle: impl FnMut(&str, &str) -> Result<Version, CliError>,
) -> Result<Option<Version>, CliError> {
    let value: serde_json::Value = serde_json::from_str(manifest).map_err(|err| {
        CliError::unverified(format!(
            "unverified: `package.json` is not valid JSON: {err}"
        ))
    })?;
    let Some(object) = value.as_object() else {
        return Err(CliError::unverified(
            "unverified: `package.json` is not a JSON object",
        ));
    };
    let mut pin: Option<(&str, Version)> = None;
    for section in [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ] {
        let Some(section_value) = object.get(section) else {
            continue;
        };
        let Some(deps) = section_value.as_object() else {
            return Err(CliError::unverified(format!(
                "unverified: `package.json` `{section}` is not an object"
            )));
        };
        for name in [NPM_PACKAGE, "oakum"] {
            let Some(oakum) = deps.get(name) else {
                continue;
            };
            let Some(raw) = oakum.as_str() else {
                return Err(CliError::unverified(format!(
                    "unverified: `package.json` pins `{name}` with a non-string value"
                )));
            };
            let version = match exact_version(raw) {
                Some(version) => version,
                None if section == "peerDependencies" => {
                    return Err(CliError::unverified(format!(
                        "unverified: `package.json` pins `{name}` as `{raw}` in `peerDependencies`, which is not an exact version; pin an exact version"
                    )));
                }
                None => settle(name, raw)?,
            };
            match &pin {
                None => pin = Some((name, version)),
                Some((first, existing)) if *existing != version => {
                    return Err(CliError::unverified(format!(
                        "unverified: `package.json` pins `{first}` as `{existing}` and `{name}` as `{version}`; keep one exact version"
                    )));
                }
                Some(_) => {}
            }
        }
    }
    Ok(pin.map(|(_, version)| version))
}

/// A range is the version `pnpm-lock.yaml` resolved it to, read only from a
/// lockfile that governs the root and agrees with `manifest`, as `check`'s
/// lockfiles look compares them. Other lockfiles wait until oakum discovers
/// their workspaces (ADR-0038). `file` reads a root file only once the checks
/// before it pass.
fn settle_range(
    manifest: &str,
    enclosing: Option<&Path>,
    file: &mut impl FnMut(&str) -> Result<Option<String>, CliError>,
    name: &str,
    raw: &str,
) -> Result<Version, CliError> {
    let unsettled = |why: &str| {
        CliError::unverified(format!(
            "unverified: `package.json` pins `{name}` as `{raw}`, which is not an exact version, and {why}"
        ))
    };
    if name != NPM_PACKAGE && !raw.starts_with("npm:@oakoss/oakum@") {
        return Err(unsettled(&format!(
            "only an `npm:{NPM_PACKAGE}@` range under `{name}` names oakum; pin an exact version"
        )));
    }
    if let Some(workspace) = enclosing {
        return Err(unsettled(&format!(
            "`{}` above the repository decides what pnpm installs here; pin an exact version",
            workspace.display()
        )));
    }
    let Some(lock) = file(PNPM_LOCK)? else {
        return Err(unsettled(&format!(
            "there is no `{PNPM_LOCK}` to read the version it resolved to; pin an exact version"
        )));
    };
    let workspace = file("pnpm-workspace.yaml")?;
    let root = [PnpmManifest {
        importer: String::from("."),
        text: Ok(Some(manifest.to_owned())),
    }];
    let drift = pnpm_lock_drift(&lock, "", &root, workspace.as_deref()).map_err(|why| {
        unsettled(&format!(
            "`{PNPM_LOCK}` could not be compared: {why}; pin an exact version"
        ))
    })?;
    if !drift.drifted.is_empty() || !drift.unread.is_empty() {
        return Err(unsettled(&format!(
            "`{PNPM_LOCK}` does not agree with `package.json`; run `pnpm install` to update it, or pin an exact version"
        )));
    }
    match pnpm_recorded(&lock, ".", name).map_err(|why| {
        unsettled(&format!(
            "`{PNPM_LOCK}` could not be read: {why}; pin an exact version"
        ))
    })? {
        Some((specifier, version)) if specifier == raw => {
            resolved_version(&version).ok_or_else(|| {
                unsettled(&format!(
                    "`{PNPM_LOCK}` resolves it to `{version}`, not a published version; pin an exact version"
                ))
            })
        }
        _ => Err(unsettled(&format!(
            "`{PNPM_LOCK}` does not record it; run `pnpm install` to update it, or pin an exact version"
        ))),
    }
}

/// A lockfile version without its peer suffix, and without the
/// `@oakoss/oakum@` an `npm:` alias records before it.
fn resolved_version(recorded: &str) -> Option<Version> {
    let bare = recorded.split_once('(').map_or(recorded, |(bare, _)| bare);
    let bare = bare
        .strip_prefix(NPM_PACKAGE)
        .and_then(|rest| rest.strip_prefix('@'))
        .unwrap_or(bare);
    exact_version(bare)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// `manifest`'s pin, a range settled against `lock` alone.
    fn pin(
        manifest: &str,
        lock: Option<&str>,
        enclosing: Option<&str>,
    ) -> Result<Option<Version>, String> {
        let enclosing = enclosing.map(PathBuf::from);
        let mut file = |path: &str| {
            Ok((path == PNPM_LOCK)
                .then(|| lock.map(str::to_owned))
                .flatten())
        };
        pin_in(manifest, |name, raw| {
            settle_range(manifest, enclosing.as_deref(), &mut file, name, raw)
        })
        .map_err(|err| err.to_string())
    }

    /// A pnpm file is read only once the checks before it pass: a directory
    /// where one belongs cannot be read, so it shows which reads happened.
    #[test]
    fn read_reaches_a_pnpm_file_only_when_a_range_needs_it() {
        use crate::test_fixture::Fixture;
        for (label, manifest, unreadable, expect) in [
            (
                "exact",
                r#"{"devDependencies":{"oakum":"0.4.2"}}"#,
                PNPM_LOCK,
                Ok("0.4.2"),
            ),
            (
                "unscoped range",
                r#"{"devDependencies":{"oakum":"^0.4.0"}}"#,
                PNPM_LOCK,
                Err("only an `npm:@oakoss/oakum@` range"),
            ),
            (
                "no lock",
                r#"{"devDependencies":{"@oakoss/oakum":"^0.4.0"}}"#,
                "pnpm-workspace.yaml",
                Err("there is no `pnpm-lock.yaml`"),
            ),
        ] {
            let root = Fixture::new("package-json-pin", label);
            std::fs::write(root.join("package.json"), manifest).unwrap();
            std::fs::create_dir(root.join(unreadable)).unwrap();
            let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
            let found = read(&dir, None).map_err(|err| err.to_string());
            match (found, expect) {
                (Ok(Some(pin)), Ok(version)) => {
                    assert_eq!(pin.version.to_string(), version, "{label}");
                    assert_eq!(pin.source, PathBuf::from("package.json"), "{label}");
                }
                (Err(err), Err(why)) => assert!(err.contains(why), "{label}: {err}"),
                (found, _) => panic!("{label}: {found:?}"),
            }
        }
    }

    #[test]
    fn an_exact_pin_under_either_name_is_read() {
        for manifest in [
            r#"{"devDependencies":{"oakum":"0.4.2"}}"#,
            r#"{"devDependencies":{"@oakoss/oakum":"0.4.2"}}"#,
        ] {
            assert_eq!(
                pin(manifest, None, None),
                Ok(Some(Version::new(0, 4, 2))),
                "{manifest}"
            );
        }
    }

    #[test]
    fn a_pin_that_cannot_be_read_is_unverified() {
        for (manifest, why) in [
            ("[]", "not a JSON object"),
            (r#"{"devDependencies":"oakum@latest"}"#, "not an object"),
            (
                r#"{"devDependencies":{"oakum":{"version":"0.0.0"}}}"#,
                "non-string",
            ),
            (r#"{"optionalDependencies":{"oakum":"latest"}}"#, "latest"),
            (
                r#"{"dependencies":{"oakum":"0.0.0"},"devDependencies":{"oakum":"latest"}}"#,
                "latest",
            ),
            (
                r#"{"dependencies":{"oakum":"0.0.0"},"peerDependencies":{"oakum":"latest"}}"#,
                "latest",
            ),
            (
                r#"{"devDependencies":{"oakum":"^0.1.0"}}"#,
                "`^0.1.0`, which is not an exact version",
            ),
            (
                r#"{"devDependencies":{"oakum":"npm:@oakoss/oakum@0.4.2"}}"#,
                "pins `oakum` as `npm:@oakoss/oakum@0.4.2`, which is not an exact version",
            ),
            (
                r#"{"dependencies":{"oakum":"0.0.0"},"devDependencies":{"oakum":"1.0.0"}}"#,
                "pins `oakum` as `0.0.0` and `oakum` as `1.0.0`",
            ),
            (
                r#"{"devDependencies":{"@oakoss/oakum":"0.4.2","oakum":"0.4.3"}}"#,
                "pins `@oakoss/oakum` as `0.4.2` and `oakum` as `0.4.3`",
            ),
        ] {
            let err = pin(manifest, None, None).expect_err(manifest);
            assert!(err.contains(why), "{manifest}: {err}");
        }
    }

    /// The shape pnpm 12.26.0 wrote for a root whose `devDependencies` hold
    /// each `(key, specifier, version)`: `^0.13.0` as `0.13.0`, and its `npm:`
    /// alias as `'@oakoss/oakum@0.13.0'`.
    fn range_lock(entries: &[(&str, &str, &str)]) -> String {
        let mut lock = String::from(
            "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .:\n    devDependencies:\n",
        );
        for (key, specifier, version) in entries {
            let _ = write!(
                lock,
                "      '{key}':\n        specifier: {specifier}\n        version: '{version}'\n"
            );
        }
        lock
    }

    const SCOPED_RANGE: &str = r#"{"devDependencies":{"@oakoss/oakum":"^0.13.0"}}"#;

    #[test]
    fn a_range_is_the_version_the_lockfile_resolved() {
        let alias = r#"{"devDependencies":{"oakum":"npm:@oakoss/oakum@^0.13.0"}}"#;
        for (label, manifest, entry) in [
            (
                "scoped",
                SCOPED_RANGE,
                ("@oakoss/oakum", "^0.13.0", "0.13.1"),
            ),
            (
                "peer suffix",
                SCOPED_RANGE,
                ("@oakoss/oakum", "^0.13.0", "0.13.1(typescript@5.6.0)"),
            ),
            (
                "alias",
                alias,
                ("oakum", "npm:@oakoss/oakum@^0.13.0", "@oakoss/oakum@0.13.1"),
            ),
            (
                "alias peer suffix",
                alias,
                (
                    "oakum",
                    "npm:@oakoss/oakum@^0.13.0",
                    "@oakoss/oakum@0.13.1(typescript@5.6.0)",
                ),
            ),
        ] {
            assert_eq!(
                pin(manifest, Some(&range_lock(&[entry])), None),
                Ok(Some(Version::new(0, 13, 1))),
                "{label}"
            );
        }
    }

    #[test]
    fn a_range_the_lockfile_does_not_settle_is_unverified() {
        let locked = range_lock(&[("@oakoss/oakum", "^0.13.0", "0.13.1")]);
        for (label, manifest, lock, enclosing, why) in [
            (
                "stale",
                r#"{"devDependencies":{"@oakoss/oakum":"^0.14.0"}}"#,
                Some(locked.clone()),
                None,
                "`pnpm-lock.yaml` does not agree with `package.json`; run `pnpm install`",
            ),
            (
                "other section",
                r#"{"dependencies":{"@oakoss/oakum":"^0.13.0"}}"#,
                Some(locked.clone()),
                None,
                "`pnpm-lock.yaml` does not agree with `package.json`",
            ),
            (
                "no lock",
                SCOPED_RANGE,
                None,
                None,
                "there is no `pnpm-lock.yaml`",
            ),
            (
                "unreadable lock",
                SCOPED_RANGE,
                Some(String::from("lockfileVersion: '9.0'\n")),
                None,
                "`pnpm-lock.yaml` could not be compared",
            ),
            (
                "linked",
                SCOPED_RANGE,
                Some(range_lock(&[("@oakoss/oakum", "^0.13.0", "link:../oakum")])),
                None,
                "not a published version",
            ),
            (
                "unscoped",
                r#"{"devDependencies":{"oakum":"^0.13.0"}}"#,
                Some(range_lock(&[("oakum", "^0.13.0", "0.13.1")])),
                None,
                "only an `npm:@oakoss/oakum@` range under `oakum` names oakum",
            ),
            (
                "alias elsewhere",
                r#"{"devDependencies":{"oakum":"npm:other@^0.13.0"}}"#,
                Some(range_lock(&[(
                    "oakum",
                    "npm:other@^0.13.0",
                    "other@0.13.1",
                )])),
                None,
                "only an `npm:@oakoss/oakum@` range under `oakum` names oakum",
            ),
            (
                "enclosed",
                SCOPED_RANGE,
                Some(locked.clone()),
                Some("/outer/pnpm-workspace.yaml"),
                "`/outer/pnpm-workspace.yaml` above the repository",
            ),
        ] {
            let err = pin(manifest, lock.as_deref(), enclosing).expect_err(label);
            assert!(err.contains(why), "{label}: {err}");
            assert!(
                err.contains("pin an exact version"),
                "{label} names no remedy: {err}"
            );
        }
    }

    /// A peer range says what a consumer may install, not what is installed.
    #[test]
    fn a_peer_range_is_not_read_from_the_lockfile() {
        let err = pin(
            r#"{"devDependencies":{"@oakoss/oakum":"0.13.1"},"peerDependencies":{"@oakoss/oakum":"^0.13.0"}}"#,
            Some(&range_lock(&[("@oakoss/oakum", "0.13.1", "0.13.1")])),
            None,
        )
        .expect_err("peer range");
        assert!(err.contains("in `peerDependencies`"), "{err}");
        assert!(err.contains("pin an exact version"), "{err}");
        assert!(!err.contains("pnpm install"), "{err}");
    }
}
