//! The writes `version` plans, in its order, for the inherited pins in a
//! `[workspace.dependencies]` table or a catalog: member `workspace = true`
//! and `catalog:` lines are not rewritten.

use std::collections::BTreeMap;

use cap_std::fs::Dir;
use oakum::plan::{PackageId, PackageManager, Workspace};
use semver::Version;

use super::super::refusals::{PlanningFailure, Refusals, Stop};
use super::super::write_set::{commit_writes, WriteSet};
use super::{Bump, ManagerWrites};

type BoxError = Box<dyn std::error::Error>;

/// What `version` writes to manager-owned files for `new_versions`, each
/// bumped from the workspace's version.
fn apply_manager_writes(
    dir: &Dir,
    workspace: &Workspace,
    new_versions: &BTreeMap<PackageId, Version>,
) -> Result<(), Box<dyn std::error::Error>> {
    let (write_set, refusals) = plan_manager_writes(dir, workspace, new_versions)?;
    if let Some(refusal) = refusals.into_iter().next() {
        return Err(refusal);
    }
    Ok(commit_writes(dir, &write_set.writes())?)
}

fn plan_manager_writes(
    dir: &Dir,
    workspace: &Workspace,
    new_versions: &BTreeMap<PackageId, Version>,
) -> Result<(WriteSet, Vec<BoxError>), BoxError> {
    plan_manager_writes_with(dir, workspace, new_versions, |_, _| Ok(()))
}

/// A stop is the error. A dependency-free package with no manifest gets one
/// naming its version, so a fixture writes only the files its test is about.
fn plan_manager_writes_with(
    dir: &Dir,
    workspace: &Workspace,
    new_versions: &BTreeMap<PackageId, Version>,
    extras: impl FnOnce(&mut WriteSet, &mut Refusals) -> Result<(), Stop>,
) -> Result<(WriteSet, Vec<BoxError>), BoxError> {
    for package in workspace.packages() {
        let path = package.manifest_path();
        if !package.dependencies().is_empty() || dir.exists(&path) {
            continue;
        }
        let (name, version) = (&package.id().name, package.version());
        let text = match package.manager() {
            PackageManager::Cargo => {
                format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n")
            }
            PackageManager::Pnpm => format!("{{\"name\":\"{name}\",\"version\":\"{version}\"}}\n"),
        };
        if !package.manifest_dir().is_empty() {
            dir.create_dir_all(package.manifest_dir())?;
        }
        dir.write(&path, text)?;
    }
    let bumps = new_versions
        .iter()
        .map(|(id, to)| {
            let from = workspace
                .get(id)
                .map_or_else(|| to.clone(), |package| package.version().clone());
            (
                id.clone(),
                Bump {
                    from,
                    to: to.clone(),
                },
            )
        })
        .collect();
    let mut write_set = WriteSet::new();
    let collected = Refusals::collect(|refusals| {
        ManagerWrites::with_bumps(dir, workspace, bumps).plan(&mut write_set, refusals, extras)
    });
    match collected {
        Ok(_) => Ok((write_set, Vec::new())),
        Err(PlanningFailure::Refused { refusals, .. }) => Ok((
            write_set,
            refusals.into_iter().map(|refusal| refusal.err).collect(),
        )),
        Err(PlanningFailure::Stopped { stop, .. }) => Err(stop.err),
    }
}

mod pins {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use cap_std::fs::Dir;
    use oakum::plan::{
        Bounds, CargoKind, DeclaredRange, Dependency, DependencyKind, Ecosystem, NpmKind, Package,
        PackageId, ResolvesDependenciesAt, Workspace,
    };
    use semver::Version;

    #[cfg(unix)]
    use crate::test_fixture::expect_refused;
    use crate::test_fixture::Fixture;

    use super::super::super::fs::repo_path_display;
    use super::apply_manager_writes;

    pub(super) fn scratch(label: &str) -> Fixture {
        Fixture::new("inherited", label)
    }

    pub(super) fn v(text: &str) -> Version {
        Version::parse(text).expect("version")
    }

    pub(super) fn cargo(name: &str) -> PackageId {
        PackageId::new(Ecosystem::Cargo, name)
    }

    fn npm(name: &str) -> PackageId {
        PackageId::new(Ecosystem::Npm, name)
    }

    pub(super) fn pkg(id: PackageId, dir: &str, deps: Vec<Dependency>) -> Package {
        Package::new(
            id,
            Version::new(0, 1, 0),
            ResolvesDependenciesAt::Install,
            true,
            deps,
        )
        .with_manifest_dir(dir)
    }

    pub(super) fn workspace_with(
        packages: impl IntoIterator<Item = Package>,
        cargo_root: Option<&str>,
        catalog: Option<&str>,
    ) -> Workspace {
        let mut workspace = Workspace::new(packages).expect("workspace");
        if let Some(dir) = cargo_root {
            workspace = workspace.with_cargo_root(oakum::plan::CargoRoot::new(dir));
        }
        if let Some(path) = catalog {
            workspace = workspace.with_catalog_file(path);
        }
        workspace
    }

    #[test]
    fn cargo_inherit_writes_workspace_toml_and_leaves_member() {
        let root = scratch("cargo");
        fs::create_dir_all(root.join("crates/app")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"   # keep\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "crates/core", vec![]),
                pkg(
                    cargo("app"),
                    "crates/app",
                    vec![Dependency {
                        on: "core".into(),
                        kind: DependencyKind::cargo(CargoKind::Normal),
                        declared_as: "core".into(),
                        range: DeclaredRange::Plain(
                            Bounds::from_cargo_text("^0.1.0").expect("range"),
                        ),
                    }],
                ),
            ],
            Some(""),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        let root_toml = fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert_eq!(
            root_toml,
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.2.0\"   # keep\n"
        );
        let member_before = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n";
        assert_eq!(
            fs::read_to_string(root.join("crates/app/Cargo.toml")).unwrap(),
            member_before
        );
    }

    #[test]
    fn cargo_workspace_version_inherit_names_the_path() {
        let root = scratch("cargo-inherit-version");
        fs::create_dir_all(root.join("crates/app")).unwrap();
        let workspace_toml = "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = { version.workspace = true }\n";
        fs::write(root.join("Cargo.toml"), workspace_toml).unwrap();
        fs::write(
            root.join("crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "crates/core", vec![]),
                pkg(cargo("app"), "crates/app", vec![cargo_core_dep()]),
            ],
            Some(""),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect_err("inherit");
        assert!(err.to_string().contains("Cargo.toml"), "{err}");
        assert!(
            err.to_string()
                .contains("workspace/dependencies/core/version"),
            "{err}"
        );
        assert!(err.to_string().contains("inherits"), "{err}");
        assert!(!err.to_string().contains("is missing"), "{err}");
        assert_eq!(
            fs::read_to_string(root.join("Cargo.toml")).unwrap(),
            workspace_toml
        );
    }

    /// The member's own `version` beside `workspace = true` is its pin, so
    /// the member write retargets it too.
    #[test]
    fn cargo_both_writes_workspace_toml_and_member_version() {
        let root = scratch("cargo-both");
        fs::create_dir_all(root.join("crates/app")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();
        let member = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true, version = \"^0.1.0\" }\n";
        fs::write(root.join("crates/app/Cargo.toml"), member).unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "crates/core", vec![]),
                pkg(
                    cargo("app"),
                    "crates/app",
                    vec![Dependency {
                        on: "core".into(),
                        kind: DependencyKind::cargo(CargoKind::Normal),
                        declared_as: "core".into(),
                        range: DeclaredRange::Plain(
                            Bounds::from_cargo_text("^0.1.0").expect("range"),
                        ),
                    }],
                ),
            ],
            Some(""),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("Cargo.toml")).unwrap(),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.2.0\"\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("crates/app/Cargo.toml")).unwrap(),
            member.replace("version = \"^0.1.0\"", "version = \"^0.2.0\"")
        );
    }

    #[test]
    fn cargo_member_pin_does_not_write_workspace_toml() {
        let root = scratch("own-pin");
        fs::create_dir_all(root.join("crates/app")).unwrap();
        let workspace_toml =
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n";
        fs::write(root.join("Cargo.toml"), workspace_toml).unwrap();
        fs::write(
            root.join("crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "crates/core", vec![]),
                pkg(
                    cargo("app"),
                    "crates/app",
                    vec![Dependency {
                        on: "core".into(),
                        kind: DependencyKind::cargo(CargoKind::Normal),
                        declared_as: "core".into(),
                        range: DeclaredRange::Plain(
                            Bounds::from_cargo_text("^0.1.0").expect("range"),
                        ),
                    }],
                ),
            ],
            Some(""),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("Cargo.toml")).unwrap(),
            workspace_toml
        );
        assert_eq!(
            fs::read_to_string(root.join("crates/app/Cargo.toml")).unwrap(),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = \"^0.2.0\"\n"
        );
    }

    #[test]
    fn cargo_workspace_under_subdirectory_is_opened() {
        let root = scratch("subdir-cargo");
        fs::create_dir_all(root.join("rust/crates/app")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"decoy\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("rust/Cargo.toml"),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("rust/crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "rust/crates/core", vec![]),
                pkg(
                    cargo("app"),
                    "rust/crates/app",
                    vec![Dependency {
                        on: "core".into(),
                        kind: DependencyKind::cargo(CargoKind::Normal),
                        declared_as: "core".into(),
                        range: DeclaredRange::Plain(
                            Bounds::from_cargo_text("^0.1.0").expect("range"),
                        ),
                    }],
                ),
            ],
            Some("rust"),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("rust/Cargo.toml")).unwrap(),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.2.0\"\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("Cargo.toml")).unwrap(),
            "[package]\nname = \"decoy\"\nversion = \"0.1.0\"\n"
        );
    }

    #[test]
    fn pnpm_catalog_writes_yaml_and_leaves_member() {
        let root = scratch("pnpm");
        fs::create_dir_all(root.join("packages/app")).unwrap();
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - 'packages/*'\ncatalog:\n  core: '^0.1.0'   # keep\n",
        )
        .unwrap();
        fs::write(
            root.join("packages/app/package.json"),
            "{\n  \"name\": \"app\",\n  \"dependencies\": {\n    \"core\": \"catalog:\"\n  }\n}\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "packages/core", vec![]),
                pkg(
                    npm("app"),
                    "packages/app",
                    vec![Dependency {
                        on: "core".into(),
                        kind: DependencyKind::Npm(NpmKind::Normal),
                        declared_as: "core".into(),
                        range: DeclaredRange::Catalog {
                            name: None,
                            bounds: Bounds::from_npm_text("^0.1.0").expect("range"),
                        },
                    }],
                ),
            ],
            None,
            Some("pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect("apply");

        let yaml = fs::read_to_string(root.join("pnpm-workspace.yaml")).unwrap();
        assert_eq!(
            yaml,
            "packages:\n  - 'packages/*'\ncatalog:\n  core: '^0.2.0'   # keep\n"
        );
        let member = fs::read_to_string(root.join("packages/app/package.json")).unwrap();
        assert_eq!(
            member,
            "{\n  \"name\": \"app\",\n  \"dependencies\": {\n    \"core\": \"catalog:\"\n  }\n}\n"
        );
    }

    #[test]
    fn catalog_under_subdirectory_is_opened() {
        let root = scratch("subdir-js");
        fs::create_dir_all(root.join("js/packages/app")).unwrap();
        fs::write(
            root.join("js/pnpm-workspace.yaml"),
            "catalog:\n  core: '^0.1.0'\n",
        )
        .unwrap();
        fs::write(root.join("js/packages/app/package.json"), CATALOG_MEMBER).unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "js/packages/core", vec![]),
                pkg(
                    npm("app"),
                    "js/packages/app",
                    vec![Dependency {
                        on: "core".into(),
                        kind: DependencyKind::Npm(NpmKind::Normal),
                        declared_as: "core".into(),
                        range: DeclaredRange::Catalog {
                            name: None,
                            bounds: Bounds::from_npm_text("^0.1.0").expect("range"),
                        },
                    }],
                ),
            ],
            None,
            Some("js/pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("js/pnpm-workspace.yaml")).unwrap(),
            "catalog:\n  core: '^0.2.0'\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("js/packages/app/package.json")).unwrap(),
            CATALOG_MEMBER
        );
    }

    const CATALOG_MEMBER: &str =
        "{\n  \"name\": \"app\",\n  \"dependencies\": {\n    \"core\": \"catalog:\"\n  }\n}\n";

    #[test]
    fn named_catalog_is_not_passed_as_none() {
        let root = scratch("named");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "catalog:\n  other: '^9.0.0'\ncatalogs:\n  pinned:\n    core: '1.0.0'\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "", vec![]),
                pkg(
                    npm("app"),
                    "",
                    vec![Dependency {
                        on: "core".into(),
                        kind: DependencyKind::Npm(NpmKind::Normal),
                        declared_as: "core".into(),
                        range: DeclaredRange::Catalog {
                            name: Some("pinned".into()),
                            bounds: Bounds::from_npm_text("1.0.0").expect("range"),
                        },
                    }],
                ),
            ],
            None,
            Some("pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("2.0.0"))]),
        )
        .expect("apply");

        let yaml = fs::read_to_string(root.join("pnpm-workspace.yaml")).unwrap();
        assert_eq!(
            yaml,
            "catalog:\n  other: '^9.0.0'\ncatalogs:\n  pinned:\n    core: '2.0.0'\n"
        );
    }

    fn cargo_core_dep() -> Dependency {
        Dependency {
            on: "core".into(),
            kind: DependencyKind::cargo(CargoKind::Normal),
            declared_as: "core".into(),
            range: DeclaredRange::Plain(Bounds::from_cargo_text("^0.1.0").expect("range")),
        }
    }

    fn npm_catalog_dep() -> Dependency {
        Dependency {
            on: "core".into(),
            kind: DependencyKind::Npm(NpmKind::Normal),
            declared_as: "core".into(),
            range: DeclaredRange::Catalog {
                name: None,
                bounds: Bounds::from_npm_text("^0.1.0").expect("range"),
            },
        }
    }

    #[test]
    fn pnpm_yaml_wins_when_package_json_catalog_also_exists() {
        let root = scratch("yaml-json");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "catalog:\n  core: '^0.1.0'\n",
        )
        .unwrap();
        let json = "{\n  \"catalog\": {\n    \"core\": \"^0.1.0\"\n  },\n  \"dependencies\": {\n    \"core\": \"catalog:\"\n  }\n}\n";
        fs::write(root.join("package.json"), json).unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "packages/core", vec![]),
                pkg(npm("app"), "", vec![npm_catalog_dep()]),
            ],
            None,
            Some("pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("pnpm-workspace.yaml")).unwrap(),
            "catalog:\n  core: '^0.2.0'\n"
        );
        assert_eq!(fs::read_to_string(root.join("package.json")).unwrap(), json);
    }

    #[test]
    fn opens_the_catalog_file_on_workspace() {
        let root = scratch("two-catalog");
        fs::create_dir_all(root.join("js/packages/app")).unwrap();
        fs::create_dir_all(root.join("other/packages/cli")).unwrap();
        fs::create_dir_all(root.join("catalogs")).unwrap();
        let decoy = "catalog:\n  core: '^0.1.0'\n";
        fs::write(root.join("js/pnpm-workspace.yaml"), decoy).unwrap();
        fs::write(root.join("other/pnpm-workspace.yaml"), decoy).unwrap();
        fs::write(root.join("catalogs/pnpm-workspace.yaml"), decoy).unwrap();
        fs::write(root.join("js/packages/app/package.json"), CATALOG_MEMBER).unwrap();
        fs::write(root.join("other/packages/cli/package.json"), CATALOG_MEMBER).unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "js/packages/core", vec![]),
                pkg(npm("app"), "js/packages/app", vec![npm_catalog_dep()]),
                pkg(npm("cli"), "other/packages/cli", vec![npm_catalog_dep()]),
            ],
            None,
            Some("catalogs/pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect("apply");
        assert_eq!(
            fs::read_to_string(root.join("catalogs/pnpm-workspace.yaml")).unwrap(),
            "catalog:\n  core: '^0.2.0'\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("js/pnpm-workspace.yaml")).unwrap(),
            decoy
        );
        assert_eq!(
            fs::read_to_string(root.join("other/pnpm-workspace.yaml")).unwrap(),
            decoy
        );
    }

    #[test]
    fn catalog_dependents_without_catalog_file_do_not_rewrite_disk() {
        let root = scratch("catalog-none");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "catalog:\n  core: '^0.1.0'\n",
        )
        .unwrap();
        let workspace = workspace_with(
            [
                pkg(npm("core"), "", vec![]),
                pkg(npm("app"), "", vec![npm_catalog_dep()]),
            ],
            None,
            None,
        );
        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect_err("missing catalog path");
        assert!(err.to_string().contains("catalog"), "{err}");
        assert_eq!(
            fs::read_to_string(root.join("pnpm-workspace.yaml")).unwrap(),
            "catalog:\n  core: '^0.1.0'\n"
        );
    }

    #[test]
    fn opens_the_cargo_workspace_root_on_workspace() {
        let root = scratch("two-cargo");
        fs::create_dir_all(root.join("rust/crates/app")).unwrap();
        fs::create_dir_all(root.join("go/crates/app")).unwrap();
        fs::create_dir_all(root.join("lib")).unwrap();
        let decoy = "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n";
        fs::write(root.join("rust/Cargo.toml"), decoy).unwrap();
        fs::write(root.join("go/Cargo.toml"), decoy).unwrap();
        fs::write(root.join("lib/Cargo.toml"), decoy).unwrap();
        fs::write(
            root.join("rust/crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();
        fs::write(
            root.join("go/crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "rust/crates/core", vec![]),
                pkg(cargo("app"), "rust/crates/app", vec![cargo_core_dep()]),
                pkg(cargo("cli"), "go/crates/app", vec![cargo_core_dep()]),
            ],
            Some("lib"),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");
        assert_eq!(
            fs::read_to_string(root.join("lib/Cargo.toml")).unwrap(),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.2.0\"\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("rust/Cargo.toml")).unwrap(),
            decoy
        );
        assert_eq!(
            fs::read_to_string(root.join("go/Cargo.toml")).unwrap(),
            decoy
        );
    }

    #[test]
    fn missing_cargo_workspace_toml_names_the_path() {
        let root = scratch("missing-cargo-root");
        fs::create_dir_all(root.join("rust/crates/app")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("rust/crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();
        let workspace = workspace_with(
            [
                pkg(cargo("core"), "crates/core", vec![]),
                pkg(cargo("app"), "rust/crates/app", vec![cargo_core_dep()]),
            ],
            Some("rust"),
            None,
        );
        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect_err("missing rust workspace");
        assert!(
            err.to_string()
                .contains(&repo_path_display(&Path::new("rust").join("Cargo.toml"))),
            "{err}"
        );
        assert!(err.to_string().contains("is missing"), "{err}");
        assert!(fs::read_to_string(root.join("Cargo.toml"))
            .unwrap()
            .contains("^0.1.0"));
    }

    #[test]
    fn workspace_in_a_comment_is_not_a_workspace_root() {
        let root = scratch("comment-ws");
        fs::create_dir_all(root.join("rust/crates/app")).unwrap();
        fs::write(
            root.join("rust/Cargo.toml"),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("rust/crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n# see [workspace]\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "rust/crates/core", vec![]),
                pkg(cargo("app"), "rust/crates/app", vec![cargo_core_dep()]),
            ],
            Some("rust"),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("rust/Cargo.toml")).unwrap(),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.2.0\"\n"
        );
    }

    #[test]
    fn spaced_workspace_header_is_still_a_workspace() {
        let root = scratch("spaced-ws");
        fs::create_dir_all(root.join("rust/crates/app")).unwrap();
        fs::write(
            root.join("rust/Cargo.toml"),
            "[ workspace ]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("rust/crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "rust/crates/core", vec![]),
                pkg(cargo("app"), "rust/crates/app", vec![cargo_core_dep()]),
            ],
            Some("rust"),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert!(fs::read_to_string(root.join("rust/Cargo.toml"))
            .unwrap()
            .contains("core = \"^0.2.0\""));
    }

    fn write_mixed(root: &std::path::Path) {
        fs::create_dir_all(root.join("rust/crates/app")).unwrap();
        fs::create_dir_all(root.join("web/packages/app")).unwrap();
        fs::write(
            root.join("rust/Cargo.toml"),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("rust/crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();
        fs::write(
            root.join("web/pnpm-workspace.yaml"),
            "catalog:\n  core: '^0.1.0'\n",
        )
        .unwrap();
        fs::write(
            root.join("web/packages/app/package.json"),
            "{\n  \"name\": \"app\",\n  \"dependencies\": {\n    \"core\": \"catalog:\"\n  }\n}\n",
        )
        .unwrap();
    }

    fn mixed_graph() -> Workspace {
        workspace_with(
            [
                pkg(cargo("core"), "rust/crates/core", vec![]),
                pkg(cargo("app"), "rust/crates/app", vec![cargo_core_dep()]),
                pkg(npm("core"), "web/packages/core", vec![]),
                pkg(npm("app"), "web/packages/app", vec![npm_catalog_dep()]),
            ],
            Some("rust"),
            Some("web/pnpm-workspace.yaml"),
        )
    }

    #[test]
    fn cargo_and_catalog_pins_both_write() {
        let root = scratch("mixed-ok");
        write_mixed(&root);
        let workspace = mixed_graph();
        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0")), (npm("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("rust/Cargo.toml")).unwrap(),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.2.0\"\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("web/pnpm-workspace.yaml")).unwrap(),
            "catalog:\n  core: '^0.2.0'\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn catalog_write_failure_restores_workspace() {
        use std::os::unix::fs::PermissionsExt;

        let root = scratch("mixed-restore");
        write_mixed(&root);
        let workspace = mixed_graph();
        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let web = root.join("web");
        let mut perms = fs::metadata(&web).unwrap().permissions();
        let original_mode = perms.mode();
        perms.set_mode(0o555);
        fs::set_permissions(&web, perms).unwrap();

        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0")), (npm("core"), v("0.2.0"))]),
        );
        let mut restore = fs::metadata(&web).unwrap().permissions();
        restore.set_mode(original_mode);
        fs::set_permissions(&web, restore).unwrap();
        expect_refused(err, "catalog write");

        assert_eq!(
            fs::read_to_string(root.join("rust/Cargo.toml")).unwrap(),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("web/pnpm-workspace.yaml")).unwrap(),
            "catalog:\n  core: '^0.1.0'\n"
        );
    }

    #[test]
    fn cargo_only_bump_ignores_two_catalog_files() {
        let root = scratch("cargo-ignores-catalogs");
        fs::create_dir_all(root.join("crates/app")).unwrap();
        fs::create_dir_all(root.join("js")).unwrap();
        fs::create_dir_all(root.join("other")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();
        fs::write(
            root.join("js/pnpm-workspace.yaml"),
            "catalog:\n  core: '^0.1.0'\n",
        )
        .unwrap();
        fs::write(
            root.join("other/pnpm-workspace.yaml"),
            "catalog:\n  core: '^0.1.0'\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "crates/core", vec![]),
                pkg(cargo("app"), "crates/app", vec![cargo_core_dep()]),
                pkg(npm("js"), "js", vec![]),
                pkg(npm("other"), "other", vec![]),
            ],
            Some(""),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert!(fs::read_to_string(root.join("Cargo.toml"))
            .unwrap()
            .contains("core = \"^0.2.0\""));
        assert_eq!(
            fs::read_to_string(root.join("js/pnpm-workspace.yaml")).unwrap(),
            "catalog:\n  core: '^0.1.0'\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("other/pnpm-workspace.yaml")).unwrap(),
            "catalog:\n  core: '^0.1.0'\n"
        );
    }

    #[test]
    fn npm_only_bump_ignores_two_cargo_workspaces() {
        let root = scratch("npm-ignores-cargo");
        fs::create_dir_all(root.join("rust")).unwrap();
        fs::create_dir_all(root.join("go")).unwrap();
        fs::write(root.join("rust/Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        fs::write(root.join("go/Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "catalog:\n  core: '^0.1.0'\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "", vec![]),
                pkg(npm("app"), "", vec![npm_catalog_dep()]),
                pkg(cargo("rust"), "rust", vec![]),
                pkg(cargo("go"), "go", vec![]),
            ],
            None,
            Some("pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("pnpm-workspace.yaml")).unwrap(),
            "catalog:\n  core: '^0.2.0'\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("rust/Cargo.toml")).unwrap(),
            "[workspace]\nmembers = []\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("go/Cargo.toml")).unwrap(),
            "[workspace]\nmembers = []\n"
        );
    }

    #[test]
    fn unparseable_workspace_toml_is_an_error() {
        let root = scratch("bad-toml");
        fs::create_dir_all(root.join("rust/crates/app")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = []\n[workspace.dependencies]\ncore = \"^9.9.9\"\n",
        )
        .unwrap();
        fs::write(
            root.join("rust/Cargo.toml"),
            "[workspace]\nthis is not valid toml\n",
        )
        .unwrap();
        fs::write(
            root.join("rust/crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "rust/crates/core", vec![]),
                pkg(cargo("app"), "rust/crates/app", vec![cargo_core_dep()]),
            ],
            Some("rust"),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect_err("bad toml");
        assert!(err.to_string().contains("TOML parse error"), "{err}");
        assert!(
            err.to_string()
                .contains(&repo_path_display(&Path::new("rust").join("Cargo.toml"))),
            "{err}"
        );
        assert!(fs::read_to_string(root.join("Cargo.toml"))
            .unwrap()
            .contains("core = \"^9.9.9\""));
    }

    #[test]
    fn version_workspace_true_writes_workspace_toml() {
        let root = scratch("version-ws");
        fs::create_dir_all(root.join("crates/app")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { version.workspace = true }\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "crates/core", vec![]),
                pkg(cargo("app"), "crates/app", vec![cargo_core_dep()]),
            ],
            Some(""),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("Cargo.toml")).unwrap(),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.2.0\"\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("crates/app/Cargo.toml")).unwrap(),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { version.workspace = true }\n"
        );
    }

    #[test]
    fn dev_inherit_writes_workspace_toml() {
        let root = scratch("dev-ws");
        fs::create_dir_all(root.join("crates/app")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dev-dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();

        let mut dep = cargo_core_dep();
        dep.kind = DependencyKind::cargo(CargoKind::Development);
        let workspace = workspace_with(
            [
                pkg(cargo("core"), "crates/core", vec![]),
                pkg(cargo("app"), "crates/app", vec![dep]),
            ],
            Some(""),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("Cargo.toml")).unwrap(),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.2.0\"\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("crates/app/Cargo.toml")).unwrap(),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dev-dependencies]\ncore = { workspace = true }\n"
        );
    }

    #[test]
    fn member_pin_ignores_two_cargo_workspaces() {
        let root = scratch("member-pin-two-ws");
        fs::create_dir_all(root.join("rust/crates/app")).unwrap();
        fs::create_dir_all(root.join("go")).unwrap();
        let rust = "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n";
        let go = "[workspace]\nmembers = []\n";
        fs::write(root.join("rust/Cargo.toml"), rust).unwrap();
        fs::write(root.join("go/Cargo.toml"), go).unwrap();
        fs::write(
            root.join("rust/crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "rust/crates/core", vec![]),
                pkg(cargo("app"), "rust/crates/app", vec![cargo_core_dep()]),
                pkg(cargo("other"), "go", vec![]),
            ],
            Some("rust"),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("rust/Cargo.toml")).unwrap(),
            rust
        );
        assert_eq!(fs::read_to_string(root.join("go/Cargo.toml")).unwrap(), go);
    }

    #[test]
    fn unparseable_yaml_is_an_error() {
        let root = scratch("bad-yaml");
        fs::write(root.join("pnpm-workspace.yaml"), "catalog: [\n").unwrap();
        fs::write(
            root.join("package.json"),
            "{\n  \"catalog\": {\n    \"core\": \"^0.1.0\"\n  }\n}\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "", vec![]),
                pkg(npm("app"), "", vec![npm_catalog_dep()]),
            ],
            None,
            Some("pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect_err("bad yaml");
        assert!(err.to_string().contains("pnpm-workspace.yaml"), "{err}");
        assert!(
            err.to_string().contains("not a valid catalog schema"),
            "{err}"
        );
        assert!(fs::read_to_string(root.join("package.json"))
            .unwrap()
            .contains("\"^0.1.0\""));
    }

    #[test]
    fn catalogs_only_yaml_is_opened() {
        let root = scratch("yaml-catalogs");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "catalogs:\n  pinned:\n    core: '1.0.0'\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "", vec![]),
                pkg(
                    npm("app"),
                    "",
                    vec![Dependency {
                        on: "core".into(),
                        kind: DependencyKind::Npm(NpmKind::Normal),
                        declared_as: "core".into(),
                        range: DeclaredRange::Catalog {
                            name: Some("pinned".into()),
                            bounds: Bounds::from_npm_text("1.0.0").expect("range"),
                        },
                    }],
                ),
            ],
            None,
            Some("pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("2.0.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("pnpm-workspace.yaml")).unwrap(),
            "catalogs:\n  pinned:\n    core: '2.0.0'\n"
        );
    }

    #[test]
    fn inherit_ignores_unused_cargo_workspace() {
        let root = scratch("unused-cargo-ws");
        fs::create_dir_all(root.join("rust/crates/app")).unwrap();
        fs::create_dir_all(root.join("go")).unwrap();
        let rust = "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n";
        let go = "[workspace]\nmembers = []\n";
        fs::write(root.join("rust/Cargo.toml"), rust).unwrap();
        fs::write(root.join("go/Cargo.toml"), go).unwrap();
        fs::write(
            root.join("rust/crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "rust/crates/core", vec![]),
                pkg(cargo("app"), "rust/crates/app", vec![cargo_core_dep()]),
                pkg(cargo("other"), "go", vec![]),
            ],
            Some("rust"),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("rust/Cargo.toml")).unwrap(),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.2.0\"\n"
        );
        assert_eq!(fs::read_to_string(root.join("go/Cargo.toml")).unwrap(), go);
        assert_eq!(
            fs::read_to_string(root.join("rust/crates/app/Cargo.toml")).unwrap(),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n"
        );
    }

    #[test]
    fn inherit_ignores_unused_catalog() {
        let root = scratch("unused-catalog");
        fs::create_dir_all(root.join("js/packages/app")).unwrap();
        fs::create_dir_all(root.join("other")).unwrap();
        fs::write(
            root.join("js/pnpm-workspace.yaml"),
            "catalog:\n  core: '^0.1.0'\n",
        )
        .unwrap();
        let other = "catalog:\n  leftover: '^9.0.0'\n";
        fs::write(root.join("other/pnpm-workspace.yaml"), other).unwrap();
        fs::write(root.join("js/packages/app/package.json"), CATALOG_MEMBER).unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "js/packages/core", vec![]),
                pkg(npm("app"), "js/packages/app", vec![npm_catalog_dep()]),
                pkg(npm("other"), "other", vec![]),
            ],
            None,
            Some("js/pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("js/pnpm-workspace.yaml")).unwrap(),
            "catalog:\n  core: '^0.2.0'\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("other/pnpm-workspace.yaml")).unwrap(),
            other
        );
    }

    #[test]
    fn sequence_catalog_yaml_is_an_error() {
        let root = scratch("seq-catalog");
        fs::write(root.join("pnpm-workspace.yaml"), "catalog: []\n").unwrap();
        fs::write(
            root.join("package.json"),
            "{\n  \"catalog\": {\n    \"core\": \"^0.1.0\"\n  }\n}\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "", vec![]),
                pkg(npm("app"), "", vec![npm_catalog_dep()]),
            ],
            None,
            Some("pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect_err("sequence catalog");
        assert!(err.to_string().contains("pnpm-workspace.yaml"), "{err}");
        assert!(
            err.to_string().contains("not a valid catalog schema"),
            "{err}"
        );
        assert!(fs::read_to_string(root.join("package.json"))
            .unwrap()
            .contains("\"^0.1.0\""));
    }

    #[test]
    fn inherit_ignores_own_pin_dependent_workspace() {
        let root = scratch("own-pin-dep-ws");
        fs::create_dir_all(root.join("rust/crates/app")).unwrap();
        fs::create_dir_all(root.join("go/crates/cli")).unwrap();
        let rust = "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n";
        let go = "[workspace]\nmembers = [\"crates/cli\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n";
        fs::write(root.join("rust/Cargo.toml"), rust).unwrap();
        fs::write(root.join("go/Cargo.toml"), go).unwrap();
        fs::write(
            root.join("rust/crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\n",
        )
        .unwrap();
        fs::write(
            root.join("go/crates/cli/Cargo.toml"),
            "[package]\nname = \"cli\"\nversion = \"0.1.0\"\n[dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "rust/crates/core", vec![]),
                pkg(cargo("app"), "rust/crates/app", vec![cargo_core_dep()]),
                pkg(cargo("cli"), "go/crates/cli", vec![cargo_core_dep()]),
            ],
            Some("rust"),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("rust/Cargo.toml")).unwrap(),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.2.0\"\n"
        );
        assert_eq!(fs::read_to_string(root.join("go/Cargo.toml")).unwrap(), go);
    }

    #[test]
    fn malformed_member_toml_names_the_package() {
        let root = scratch("bad-member");
        fs::create_dir_all(root.join("crates/app")).unwrap();
        let workspace_toml =
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n";
        fs::write(root.join("Cargo.toml"), workspace_toml).unwrap();
        fs::write(root.join("crates/app/Cargo.toml"), "not toml\n").unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "crates/core", vec![]),
                pkg(cargo("app"), "crates/app", vec![cargo_core_dep()]),
            ],
            Some(""),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect_err("member");
        assert!(err.to_string().contains("app"), "{err}");
        assert!(
            err.to_string().contains(&repo_path_display(
                &Path::new("crates/app").join("Cargo.toml"),
            )),
            "{err}"
        );
        assert_eq!(
            fs::read_to_string(root.join("Cargo.toml")).unwrap(),
            workspace_toml
        );
    }

    #[test]
    fn empty_catalogs_yaml_only_names_the_yaml() {
        let root = scratch("empty-catalogs-yaml-only");
        fs::write(root.join("pnpm-workspace.yaml"), "catalogs: {}\n").unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "", vec![]),
                pkg(npm("app"), "", vec![npm_catalog_dep()]),
            ],
            None,
            Some("pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect_err("empty catalogs");
        assert!(err.to_string().contains("pnpm-workspace.yaml"), "{err}");
        assert!(err.to_string().contains("catalog/core"), "{err}");
        assert!(err.to_string().contains("does not exist"), "{err}");
    }

    #[test]
    fn empty_catalogs_rewrite_names_the_yaml() {
        let root = scratch("empty-catalogs-rewrite");
        fs::write(root.join("pnpm-workspace.yaml"), "catalogs: {}\n").unwrap();
        fs::write(
            root.join("package.json"),
            "{\n  \"catalog\": {\n    \"core\": \"^0.1.0\"\n  }\n}\n",
        )
        .unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "", vec![]),
                pkg(npm("app"), "", vec![npm_catalog_dep()]),
            ],
            None,
            Some("pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect_err("empty catalogs");
        assert!(err.to_string().contains("pnpm-workspace.yaml"), "{err}");
        assert!(err.to_string().contains("catalog/core"), "{err}");
        assert!(err.to_string().contains("does not exist"), "{err}");
        assert!(fs::read_to_string(root.join("package.json"))
            .unwrap()
            .contains("\"^0.1.0\""));
    }

    #[test]
    fn empty_catalog_rewrite_names_the_yaml() {
        let root = scratch("empty-catalog-rewrite");
        fs::write(root.join("pnpm-workspace.yaml"), "catalog: {}\n").unwrap();

        let workspace = workspace_with(
            [
                pkg(npm("core"), "", vec![]),
                pkg(npm("app"), "", vec![npm_catalog_dep()]),
            ],
            None,
            Some("pnpm-workspace.yaml"),
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(npm("core"), v("0.2.0"))]),
        )
        .expect_err("empty catalog");
        assert!(err.to_string().contains("pnpm-workspace.yaml"), "{err}");
        assert!(err.to_string().contains("catalog/core"), "{err}");
        assert!(err.to_string().contains("does not exist"), "{err}");
    }

    #[test]
    fn invalid_utf8_member_names_the_file() {
        let root = scratch("utf8-member");
        fs::create_dir_all(root.join("crates/app")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/app\"]\n[workspace.dependencies]\ncore = \"^0.1.0\"\n",
        )
        .unwrap();
        fs::write(root.join("crates/app/Cargo.toml"), [0xff, 0xfe, b'c']).unwrap();

        let workspace = workspace_with(
            [
                pkg(cargo("core"), "crates/core", vec![]),
                pkg(cargo("app"), "crates/app", vec![cargo_core_dep()]),
            ],
            Some(""),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let err = apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect_err("utf8");
        assert!(
            err.to_string().contains(&repo_path_display(
                &Path::new("crates/app").join("Cargo.toml"),
            )),
            "{err}"
        );
        assert!(err.to_string().contains("failed to read"), "{err}");
    }
}

mod steps {
    use std::collections::BTreeMap;
    use std::fs;

    use cap_std::fs::Dir;

    use std::path::Path;

    use super::pins::{cargo, pkg, scratch, v, workspace_with};
    use super::{apply_manager_writes, plan_manager_writes, plan_manager_writes_with};

    fn inheritor(name: &str) -> String {
        format!("[package]\nname = \"{name}\"\nversion.workspace = true\n")
    }

    #[test]
    fn inheritors_bumped_apart_are_one_refusal() {
        let root = scratch("inheritors-apart");
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"alpha\", \"beta\"]\n[workspace.package]\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        for name in ["alpha", "beta"] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join("Cargo.toml"), inheritor(name)).unwrap();
        }
        let workspace = workspace_with(
            [
                pkg(cargo("alpha"), "alpha", vec![]),
                pkg(cargo("beta"), "beta", vec![]),
            ],
            Some(""),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let (_, refusals) = plan_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("alpha"), v("0.2.0")), (cargo("beta"), v("0.3.0"))]),
        )
        .expect("plan");

        let said: Vec<String> = refusals.iter().map(ToString::to_string).collect();
        assert_eq!(
            said,
            vec![
                "beta inherits [workspace.package].version but the plan needs 0.3.0; another inheritor needs 0.2.0"
            ]
        );
    }

    #[test]
    fn the_inheritor_refusal_keeps_its_place_among_members() {
        let root = scratch("inheritor-order");
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"aaa\", \"alpha\", \"beta\", \"gamma\"]\n[workspace.package]\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        for name in ["aaa", "alpha", "beta", "gamma"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        fs::write(
            root.join("aaa/Cargo.toml"),
            "[package]\nname = \"aaa\"\nversion = 1\n",
        )
        .unwrap();
        for name in ["alpha", "beta", "gamma"] {
            fs::write(root.join(name).join("Cargo.toml"), inheritor(name)).unwrap();
        }
        let workspace = workspace_with(
            ["aaa", "alpha", "beta", "gamma"].map(|name| pkg(cargo(name), name, vec![])),
            Some(""),
            None,
        );

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let (_, refusals) = plan_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([
                (cargo("aaa"), v("0.2.0")),
                (cargo("beta"), v("0.2.0")),
                (cargo("gamma"), v("0.2.0")),
            ]),
        )
        .expect("plan");

        let said: Vec<String> = refusals.iter().map(ToString::to_string).collect();
        assert_eq!(
            said,
            vec![
                "aaa/Cargo.toml: TOML path `version` is not a string",
                "alpha inherits [workspace.package].version and is not in the plan; writing 0.2.0 would change it without a changeset",
            ]
        );
    }

    #[test]
    fn a_root_that_inherits_moves_its_own_workspace_version() {
        let root = scratch("root-inherits");
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"core\"\nversion.workspace = true\n\n[workspace]\nmembers = [\".\"]\n[workspace.package]\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let workspace = workspace_with([pkg(cargo("core"), "", vec![])], Some(""), None);

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("Cargo.toml")).unwrap(),
            "[package]\nname = \"core\"\nversion.workspace = true\n\n[workspace]\nmembers = [\".\"]\n[workspace.package]\nversion = \"0.2.0\"\n"
        );
    }

    #[test]
    fn a_bump_retargets_cargo_lock() {
        let root = scratch("cargo-lock");
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/core\"]\n",
        )
        .unwrap();
        let lock = "version = 4\n\n[[package]]\nname = \"core\"\nversion = \"0.1.0\"\n";
        fs::write(root.join("Cargo.lock"), lock).unwrap();
        let workspace = workspace_with([pkg(cargo("core"), "crates/core", vec![])], Some(""), None);

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        apply_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("apply");

        assert_eq!(
            fs::read_to_string(root.join("Cargo.lock")).unwrap(),
            lock.replace("0.1.0", "0.2.0")
        );
    }

    #[test]
    fn extras_see_the_members_and_not_yet_the_lockfiles() {
        let root = scratch("extras-order");
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/core\"]\n",
        )
        .unwrap();
        fs::write(
            root.join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"core\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let workspace = workspace_with([pkg(cargo("core"), "crates/core", vec![])], Some(""), None);

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let mut seen = None;
        let (write_set, _) = plan_manager_writes_with(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
            |write_set, _| {
                seen = Some((
                    write_set
                        .planned(Path::new("crates/core/Cargo.toml"))
                        .is_some(),
                    write_set.planned(Path::new("Cargo.lock")).is_some(),
                ));
                Ok(())
            },
        )
        .expect("plan");

        assert_eq!(seen, Some((true, false)));
        assert!(write_set.planned(Path::new("Cargo.lock")).is_some());
    }

    #[test]
    fn a_cargo_bump_without_a_cargo_root_is_refused() {
        let root = scratch("no-cargo-root");
        let workspace = workspace_with([pkg(cargo("core"), "crates/core", vec![])], None, None);

        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();
        let (_, refusals) = plan_manager_writes(
            &dir,
            &workspace,
            &BTreeMap::from([(cargo("core"), v("0.2.0"))]),
        )
        .expect("plan");

        let said: Vec<String> = refusals.iter().map(ToString::to_string).collect();
        assert_eq!(
            said,
            vec![
                "cargo packages were bumped but no cargo workspace root is set, so Cargo.lock cannot be retargeted"
            ]
        );
    }
}
