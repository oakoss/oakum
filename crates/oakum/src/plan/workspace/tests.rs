use alloc::format;
use alloc::string::ToString;
use alloc::vec;

use super::*;
use crate::plan::bounds::Bounds;

fn cargo(name: &str) -> PackageId {
    PackageId::new(Ecosystem::Cargo, name)
}

fn npm(name: &str) -> PackageId {
    PackageId::new(Ecosystem::Npm, name)
}

fn req(text: &str) -> VersionReq {
    VersionReq::parse(text).expect("test range should parse")
}

fn plain_cargo(text: &str) -> DeclaredRange {
    DeclaredRange::Plain(Bounds::from_cargo_text(text).expect("test cargo range"))
}

fn plain_npm(text: &str) -> DeclaredRange {
    DeclaredRange::Plain(Bounds::from_npm_text(text).expect("test npm range"))
}

fn workspace_npm(text: &str) -> DeclaredRange {
    DeclaredRange::Workspace(Bounds::from_npm_text(text).expect("test npm range"))
}

fn catalog_npm(name: Option<&str>, text: &str) -> DeclaredRange {
    DeclaredRange::Catalog {
        name: name.map(str::to_string),
        bounds: Bounds::from_npm_text(text).expect("test npm range"),
    }
}

fn edge(on: PackageId, kind: DependencyKind) -> Dependency {
    let declared_as = on.name.clone();
    let range = match on.ecosystem {
        Ecosystem::Cargo => plain_cargo("^1.0.0"),
        Ecosystem::Npm => plain_npm("^1.0.0"),
    };
    Dependency {
        on,
        kind,
        declared_as,
        target: None,
        range,
    }
}

fn package(id: PackageId, dependencies: Vec<Dependency>) -> Package {
    Package::new(
        id,
        Version::new(1, 0, 0),
        ResolvesDependenciesAt::Install,
        true,
        dependencies,
    )
}

#[test]
fn a_package_path_joins_its_directory_with_a_slash() {
    let root = package(cargo("core"), vec![]);
    let nested = package(npm("ui"), vec![]).with_manifest_dir("packages/ui");
    assert_eq!(root.manifest_path(), "Cargo.toml");
    assert_eq!(nested.manifest_path(), "packages/ui/package.json");
    assert_eq!(nested.file_path("CHANGELOG.md"), "packages/ui/CHANGELOG.md");

    let workspace = Workspace::new([root.clone()]).expect("workspace");
    assert_eq!(workspace.cargo_root_manifest(), None);
    for (dir, manifest) in [("", "Cargo.toml"), ("rust", "rust/Cargo.toml")] {
        let workspace = Workspace::new([root.clone()])
            .expect("workspace")
            .with_cargo_workspace_root(dir);
        assert_eq!(workspace.cargo_root_manifest().as_deref(), Some(manifest));
    }
}

#[test]
fn a_duplicate_package_is_refused() {
    let error = Workspace::new([
        package(cargo("core"), vec![]),
        package(cargo("core"), vec![]),
    ])
    .expect_err("two packages under one id should not build a workspace");

    assert_eq!(
        error,
        WorkspaceError::DuplicatePackage { id: cargo("core") }
    );
    assert_eq!(
        error.to_string(),
        "the workspace reports core (cargo) more than once"
    );
}

/// Discovery returning nothing and a repository with nothing to release are
/// different facts. pnpm reports the first as exit 0 with an empty list when
/// a stray ancestor reparents the workspace, so the message has to name that.
#[test]
fn an_empty_workspace_is_refused_and_names_the_likely_cause() {
    let error = Workspace::new([]).expect_err("an empty workspace should be refused");

    assert_eq!(error, WorkspaceError::Empty);
    assert!(
        error.to_string().contains("reparent the workspace"),
        "message gives the reader nothing to check: {error}"
    );
}

#[test]
fn discovery_paths_survive_a_package_rebuild() {
    let bare = Workspace::new([package(cargo("core"), vec![])]).expect("workspace");
    assert_eq!(bare.cargo_workspace_root(), None);
    assert_eq!(bare.catalog_file(), None);
    let original = bare
        .with_cargo_workspace_root("rust")
        .with_catalog_file("js/pnpm-workspace.yaml")
        .with_pnpm_lock_dir("js");
    let rebuilt = Workspace::new(original.packages().cloned())
        .expect("workspace")
        .with_discovery_paths(&original);
    assert_eq!(rebuilt.cargo_workspace_root(), Some("rust"));
    assert_eq!(rebuilt.catalog_file(), Some("js/pnpm-workspace.yaml"));
    assert_eq!(rebuilt.pnpm_lock_dir(), Some("js"));
}

/// An edge onto a package the workspace does not contain reaches nothing, so
/// accepting it means a dependent that no traversal can find.
#[test]
fn an_edge_onto_a_package_outside_the_workspace_is_refused_by_name() {
    let error = Workspace::new([package(
        cargo("cli"),
        vec![edge(cargo("core"), DependencyKind::Normal)],
    )])
    .expect_err("an unresolvable edge should not build a workspace");

    // The whole rendered string, not that both names appear somewhere: the
    // message reads the same either way round, and one naming the two ends
    // backwards sends the reader to the wrong manifest.
    assert_eq!(
        error.to_string(),
        "cli (cargo) depends on core (cargo), which the workspace does not contain"
    );
    assert_eq!(
        error,
        WorkspaceError::UnknownDependency {
            dependent: cargo("cli"),
            dependency: cargo("core"),
        }
    );
}

/// See [`PackageId`]: keyed by name alone the two collapse into one node.
#[test]
fn one_name_in_two_ecosystems_is_two_packages() {
    let workspace = Workspace::new([
        package(cargo("oakum"), vec![]),
        package(npm("oakum"), vec![]),
    ])
    .expect("distinct ecosystems should not collide");

    assert_eq!(workspace.packages().count(), 2);
    // `is_some()` would hold whichever of the two came back.
    assert_eq!(
        workspace.get(&cargo("oakum")).map(Package::id),
        Some(&cargo("oakum"))
    );

    let cargo_only = Workspace::new([package(cargo("oakum"), vec![])]).expect("should build");
    assert!(cargo_only.get(&npm("oakum")).is_none());
}

/// The other half of that separation. Distinct ids stop the packages merging;
/// only this stops an edge crossing between them.
#[test]
fn an_edge_across_ecosystems_is_refused() {
    let error = Workspace::new([
        package(cargo("core"), vec![]),
        package(
            npm("cli"),
            vec![edge(cargo("core"), DependencyKind::Normal)],
        ),
    ])
    .expect_err("a cross-ecosystem edge should be refused");

    assert_eq!(
        error.to_string(),
        "cli (npm) declares an edge on core (cargo), which no manifest can express"
    );
    assert_eq!(
        error,
        WorkspaceError::CrossEcosystemDependency {
            dependent: npm("cli"),
            dependency: cargo("core"),
        }
    );
}

/// Lookups have to match the whole id, not the name.
#[test]
fn dependents_does_not_match_across_ecosystems() {
    let workspace = Workspace::new([
        package(npm("shared"), vec![]),
        package(cargo("shared"), vec![]),
        package(
            cargo("cli"),
            vec![edge(cargo("shared"), DependencyKind::Normal)],
        ),
    ])
    .expect("workspace should build");

    let found: Vec<&PackageId> = workspace
        .dependents(&cargo("shared"))
        .map(|(package, _)| package.id())
        .collect();
    assert_eq!(found, vec![&cargo("cli")]);
    assert_eq!(workspace.dependents(&npm("shared")).count(), 0);
}

/// ADR-0008's separation, in both directions: the edge stays in the graph so
/// its range is still rewritten, and out of the cascade set so it never bumps.
#[test]
fn a_development_edge_stays_in_the_graph_and_out_of_the_cascade_set() {
    let workspace = Workspace::new([
        package(cargo("config"), vec![]),
        package(
            cargo("cli"),
            vec![edge(cargo("config"), DependencyKind::Development)],
        ),
    ])
    .expect("a development edge should build a workspace");

    let cli = workspace.get(&cargo("cli")).expect("cli should be present");
    assert_eq!(cli.dependencies().len(), 1);
    assert_eq!(cli.runtime_dependencies().count(), 0);

    let dependents: Vec<&PackageId> = workspace
        .dependents(&cargo("config"))
        .map(|(package, _)| package.id())
        .collect();
    assert_eq!(dependents, vec![&cargo("cli")]);
    assert_eq!(workspace.runtime_dependents(&cargo("config")).count(), 0);
}

/// See [`DependencyKind::is_runtime`] for why `Build` is on the cascade side.
#[test]
fn every_kind_lands_on_the_side_adr_0008_puts_it() {
    for kind in [
        DependencyKind::Normal,
        DependencyKind::Peer,
        DependencyKind::Optional,
        DependencyKind::Build,
    ] {
        assert!(kind.is_runtime(), "{kind:?} should cascade");
    }
    assert!(!DependencyKind::Development.is_runtime());
}

/// The table `version` writes through. Three of the ten pairings are nothing;
/// see [`DependencyKind::section`] for why Cargo has no optional section.
#[test]
fn every_kind_maps_to_the_section_its_ecosystem_writes() {
    use DependencyKind::{Build, Development, Normal, Optional, Peer};

    for (ecosystem, kind, section) in [
        (Ecosystem::Npm, Normal, Some("dependencies")),
        (Ecosystem::Npm, Peer, Some("peerDependencies")),
        (Ecosystem::Npm, Optional, Some("optionalDependencies")),
        (Ecosystem::Npm, Development, Some("devDependencies")),
        (Ecosystem::Npm, Build, None),
        (Ecosystem::Cargo, Normal, Some("dependencies")),
        (Ecosystem::Cargo, Build, Some("build-dependencies")),
        (Ecosystem::Cargo, Development, Some("dev-dependencies")),
        (Ecosystem::Cargo, Peer, None),
        (Ecosystem::Cargo, Optional, None),
    ] {
        assert_eq!(kind.section(ecosystem), section, "{ecosystem} {kind:?}");
    }
}

/// A kind its ecosystem has no section for would be written back nowhere.
#[test]
fn a_kind_the_ecosystem_has_no_section_for_is_refused() {
    let error = Workspace::new([
        package(cargo("core"), vec![]),
        package(
            cargo("cli"),
            vec![edge(cargo("core"), DependencyKind::Peer)],
        ),
    ])
    .expect_err("a Cargo peer dependency should be refused");

    assert_eq!(
        error.to_string(),
        "cli (cargo) declares core (cargo) with kind peer, which cargo has no section for"
    );
    assert_eq!(
        error,
        WorkspaceError::KindNotInEcosystem {
            dependent: cargo("cli"),
            dependency: cargo("core"),
            kind: DependencyKind::Peer,
        }
    );
}

/// Declaring a package as both a peer and a development dependency is the
/// ordinary way to write an npm plugin, so a dependent arrives twice.
#[test]
fn a_package_declared_in_two_sections_yields_one_edge_each() {
    let workspace = Workspace::new([
        package(npm("host"), vec![]),
        package(
            npm("plugin"),
            vec![
                edge(npm("host"), DependencyKind::Peer),
                edge(npm("host"), DependencyKind::Development),
            ],
        ),
    ])
    .expect("two sections naming one dependency should build a workspace");

    let kinds: Vec<DependencyKind> = workspace
        .dependents(&npm("host"))
        .map(|(_, dependency)| dependency.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![DependencyKind::Peer, DependencyKind::Development]
    );
    assert_eq!(workspace.runtime_dependents(&npm("host")).count(), 1);
}

/// Two entries under one key, one section, and one target table are two
/// ranges for one manifest line, and whichever the gate reads decides whether
/// the cascade fires.
#[test]
fn one_dependency_declared_twice_under_one_key_is_refused() {
    let mut tighter = edge(cargo("core"), DependencyKind::Normal);
    tighter.range = plain_cargo("=1.0.0");

    let error = Workspace::new([
        package(cargo("core"), vec![]),
        package(
            cargo("cli"),
            vec![edge(cargo("core"), DependencyKind::Normal), tighter],
        ),
    ])
    .expect_err("two ranges for one entry should be refused");

    assert_eq!(
        error.to_string(),
        "cli (cargo) declares `core` more than once in dependencies"
    );
    assert_eq!(
        error,
        WorkspaceError::DuplicateEdge {
            dependent: cargo("cli"),
            declared_as: "core".to_string(),
            section: "dependencies",
            target: None,
        }
    );
}

/// Two packages behind one key is a state no manifest can hold — the shape a
/// broken alias resolver produces.
#[test]
fn two_packages_under_one_key_is_refused() {
    let mut collides = edge(cargo("utils"), DependencyKind::Normal);
    collides.declared_as = "shared".to_string();
    let mut first = edge(cargo("core"), DependencyKind::Normal);
    first.declared_as = "shared".to_string();

    let error = Workspace::new([
        package(cargo("core"), vec![]),
        package(cargo("utils"), vec![]),
        package(cargo("cli"), vec![first, collides]),
    ])
    .expect_err("one key naming two packages should be refused");

    assert_eq!(
        error,
        WorkspaceError::DuplicateEdge {
            dependent: cargo("cli"),
            declared_as: "shared".to_string(),
            section: "dependencies",
            target: None,
        }
    );
}

/// Two entries onto one package under different keys. Cargo builds this only
/// while the aliased entry is an unenabled optional dependency, and npm
/// aliases are ordinary separate keys — either way the uniqueness rule must
/// not refuse it. See `docs/research/cargo-metadata-edge-shapes.md`.
#[test]
fn a_renamed_edge_alongside_the_plain_one_is_not_a_duplicate() {
    let mut renamed = edge(cargo("core"), DependencyKind::Normal);
    renamed.declared_as = "core_alias".to_string();

    let workspace = Workspace::new([
        package(cargo("core"), vec![]),
        package(
            cargo("cli"),
            vec![edge(cargo("core"), DependencyKind::Normal), renamed],
        ),
    ])
    .expect("a rename beside the plain entry should build a workspace");

    assert_eq!(workspace.dependents(&cargo("core")).count(), 2);
}

/// Verified against `cargo metadata`: one key under `cfg(unix)` and
/// `cfg(windows)` reports two entries with different ranges, identical in
/// every other field. Keying without the target refuses that legal manifest.
#[test]
fn one_key_in_two_target_tables_is_not_a_duplicate() {
    let mut unix = edge(cargo("core"), DependencyKind::Normal);
    unix.target = Some("cfg(unix)".to_string());
    let mut windows = edge(cargo("core"), DependencyKind::Normal);
    windows.target = Some("cfg(windows)".to_string());
    windows.range = plain_cargo("=1.0.0");

    let workspace = Workspace::new([
        package(cargo("core"), vec![]),
        package(cargo("cli"), vec![unix, windows]),
    ])
    .expect("two target tables should build a workspace");

    assert_eq!(workspace.runtime_dependents(&cargo("core")).count(), 2);
}

/// `workspace:` and `catalog:` are pnpm, yarn, and bun protocols. Accepting one
/// on a Cargo package would have `version` write `workspace:^1.5.0` into a
/// `Cargo.toml`, and `admits` expand it as though pnpm had rewritten it.
#[test]
fn a_range_protocol_the_ecosystem_does_not_have_is_refused() {
    // Cargo has workspace dependencies, so the `workspace:` message carries a
    // clause saying which mechanism is being refused.
    let inheritance = "; Cargo's `workspace = true` inheritance is a different \
                           mechanism and reaches the planner as a plain range";

    for (range, protocol, tail) in [
        (
            DeclaredRange::WorkspaceTracking(Tracking::Caret),
            RangeProtocol::Workspace,
            inheritance,
        ),
        (
            workspace_npm("^1.0.0"),
            RangeProtocol::Workspace,
            inheritance,
        ),
        (catalog_npm(None, "^1.0.0"), RangeProtocol::Catalog, ""),
    ] {
        let mut dependency = edge(cargo("core"), DependencyKind::Normal);
        dependency.range = range;

        let error = Workspace::new([
            package(cargo("core"), vec![]),
            package(cargo("cli"), vec![dependency]),
        ])
        .expect_err("a protocol range on a Cargo package should be refused");

        assert_eq!(
            error,
            WorkspaceError::RangeNotInEcosystem {
                dependent: cargo("cli"),
                dependency: cargo("core"),
                protocol,
            }
        );
        // Named ends, not both names alone: swapped, the message sends
        // the reader to core's manifest when the bad range is in cli's.
        assert_eq!(
            error.to_string(),
            format!(
                "cli (cargo) declares core (cargo) with a `{protocol}` range, \
                     which cargo has no protocol for{tail}"
            )
        );
    }

    // The pre-armed half of that guard, which `Workspace::new` cannot reach
    // while Cargo is the only ecosystem without range protocols.
    assert_eq!(
        WorkspaceError::RangeNotInEcosystem {
            dependent: npm("cli"),
            dependency: npm("core"),
            protocol: RangeProtocol::Workspace,
        }
        .to_string(),
        "cli (npm) declares core (npm) with a `workspace:` range, which npm has no protocol for"
    );

    // The same range on an npm package is the whole point of the variant.
    for range in [
        DeclaredRange::WorkspaceTracking(Tracking::Caret),
        workspace_npm("^1.0.0"),
        catalog_npm(None, "^1.0.0"),
        catalog_npm(Some("react18"), "^1.0.0 || ^2.0.0"),
    ] {
        Workspace::new([
            package(npm("core"), vec![]),
            package(npm("cli"), {
                let mut d = edge(npm("core"), DependencyKind::Normal);
                d.range = range;
                vec![d]
            }),
        ])
        .expect("npm protocol / tracking ranges should build");
    }
}

/// Multi-package cycles refuse at construction (any edge kind). A self-edge
/// alone is allowed: Cargo accepts `path = "."` under `[dev-dependencies]`.
#[test]
fn a_multi_package_cycle_is_refused_and_a_self_edge_is_not() {
    for kind in [DependencyKind::Normal, DependencyKind::Development] {
        Workspace::new([package(cargo("core"), vec![edge(cargo("core"), kind)])])
            .unwrap_or_else(|e| panic!("a {kind} self-edge should build: {e}"));
    }

    for kind in [DependencyKind::Normal, DependencyKind::Development] {
        let error = Workspace::new([
            package(cargo("a"), vec![edge(cargo("b"), kind)]),
            package(cargo("b"), vec![edge(cargo("a"), kind)]),
        ])
        .expect_err("a two-node cycle should refuse");
        match &error {
            WorkspaceError::Cycle { path } => {
                assert!(path.len() >= 3, "{path:?}");
                assert_eq!(path.first(), path.last());
                let distinct: BTreeSet<_> = path.iter().collect();
                assert_eq!(distinct.len(), 2);
            }
            other => panic!("expected Cycle, got {other:?}"),
        }
        assert!(
            error
                .to_string()
                .starts_with("found cycle in dependency graph: "),
            "{error}"
        );
    }

    // Self-edge still appears in runtime_dependents; callers must not loop.
    let workspace = Workspace::new([package(
        cargo("core"),
        vec![edge(cargo("core"), DependencyKind::Normal)],
    )])
    .expect("workspace should build");
    let reached: Vec<&PackageId> = workspace
        .runtime_dependents(&cargo("core"))
        .map(|(package, _)| package.id())
        .collect();
    assert_eq!(reached, vec![&cargo("core")]);
}

#[test]
fn a_development_cycle_is_refused_like_a_runtime_one() {
    // release-please #2452 shape: two packages that only devDepend on each other.
    let error = Workspace::new([
        package(
            npm("eslint-plugin-treekeeper"),
            vec![edge(
                npm("eslint-plugin-node-specifier"),
                DependencyKind::Development,
            )],
        ),
        package(
            npm("eslint-plugin-node-specifier"),
            vec![edge(
                npm("eslint-plugin-treekeeper"),
                DependencyKind::Development,
            )],
        ),
    ])
    .expect_err("a development-only cycle should refuse");

    assert!(matches!(error, WorkspaceError::Cycle { .. }));
    let message = error.to_string();
    assert!(
        message.contains("eslint-plugin-treekeeper")
            && message.contains("eslint-plugin-node-specifier"),
        "{message}"
    );
}

#[test]
fn a_three_node_cycle_names_every_package() {
    let error = Workspace::new([
        package(cargo("a"), vec![edge(cargo("b"), DependencyKind::Normal)]),
        package(cargo("b"), vec![edge(cargo("c"), DependencyKind::Build)]),
        package(
            cargo("c"),
            vec![edge(cargo("a"), DependencyKind::Development)],
        ),
    ])
    .expect_err("a three-node mixed-kind cycle should refuse");

    let WorkspaceError::Cycle { path } = error else {
        panic!("expected Cycle");
    };
    assert_eq!(path.len(), 4);
    assert_eq!(path.first(), path.last());
    let distinct: BTreeSet<_> = path.iter().cloned().collect();
    assert_eq!(
        distinct,
        BTreeSet::from([cargo("a"), cargo("b"), cargo("c")])
    );
}

#[test]
fn an_unknown_dependency_is_reported_before_a_cycle() {
    let error = Workspace::new([
        package(
            cargo("a"),
            vec![
                edge(cargo("b"), DependencyKind::Normal),
                edge(cargo("absent"), DependencyKind::Normal),
            ],
        ),
        package(cargo("b"), vec![edge(cargo("a"), DependencyKind::Normal)]),
    ])
    .expect_err("unknown dependency should win over the a↔b cycle");

    assert_eq!(
        error,
        WorkspaceError::UnknownDependency {
            dependent: cargo("a"),
            dependency: cargo("absent"),
        }
    );
}

#[test]
fn a_mixed_kind_two_node_cycle_is_refused() {
    let error = Workspace::new([
        package(cargo("a"), vec![edge(cargo("b"), DependencyKind::Normal)]),
        package(
            cargo("b"),
            vec![edge(cargo("a"), DependencyKind::Development)],
        ),
    ])
    .expect_err("runtime↔development between the same pair is still a cycle");

    assert!(matches!(error, WorkspaceError::Cycle { .. }));
}

#[test]
fn a_self_edge_does_not_hide_a_multi_package_cycle() {
    let error = Workspace::new([
        package(
            cargo("a"),
            vec![
                edge(cargo("a"), DependencyKind::Development),
                edge(cargo("b"), DependencyKind::Normal),
            ],
        ),
        package(cargo("b"), vec![edge(cargo("a"), DependencyKind::Normal)]),
    ])
    .expect_err("self-edge plus a↔b must still refuse");

    let WorkspaceError::Cycle { path } = error else {
        panic!("expected Cycle");
    };
    let distinct: BTreeSet<_> = path.iter().collect();
    assert!(distinct.contains(&&cargo("a")) && distinct.contains(&&cargo("b")));
}

#[test]
fn a_diamond_is_not_a_cycle() {
    Workspace::new([
        package(
            cargo("a"),
            vec![
                edge(cargo("b"), DependencyKind::Normal),
                edge(cargo("c"), DependencyKind::Normal),
            ],
        ),
        package(cargo("b"), vec![edge(cargo("d"), DependencyKind::Normal)]),
        package(cargo("c"), vec![edge(cargo("d"), DependencyKind::Normal)]),
        package(cargo("d"), vec![]),
    ])
    .expect("a diamond DAG should build");
}

/// An edge can break more than one rule at once, and the report has to be the
/// fault that explains the others — otherwise the reader is sent to add a
/// package that would still be rejected, or to a section that is not the
/// problem.
///
/// The duplicate pairing needs a *pair* of edges, not one edge with two
/// faults: the duplicate check only runs on an edge whose key-mate already
/// passed everything, so a fixture repeating one broken edge trips the other
/// fault first and pins nothing.
#[test]
fn a_two_fault_edge_reports_the_fault_that_explains_the_other() {
    let keyed = |on: PackageId| {
        let mut dependency = edge(on, DependencyKind::Normal);
        dependency.declared_as = "shared".to_string();
        dependency
    };

    // Cross-ecosystem outranks no-such-section: an edge into another
    // ecosystem is not one a manifest could hold whatever section it names.
    assert!(matches!(
        Workspace::new([package(
            npm("cli"),
            vec![edge(cargo("core"), DependencyKind::Build)]
        )]),
        Err(WorkspaceError::CrossEcosystemDependency { .. })
    ));

    // No-such-section outranks unresolvable.
    assert!(matches!(
        Workspace::new([package(
            cargo("cli"),
            vec![edge(cargo("absent"), DependencyKind::Peer)]
        )]),
        Err(WorkspaceError::KindNotInEcosystem { .. })
    ));

    // Unresolvable outranks duplicate: reporting the duplicate would hide the
    // missing package behind a complaint about how often it is named.
    assert!(matches!(
        Workspace::new([
            package(cargo("core"), vec![]),
            package(
                cargo("cli"),
                vec![keyed(cargo("core")), keyed(cargo("absent"))]
            ),
        ]),
        Err(WorkspaceError::UnknownDependency { .. })
    ));

    // Cross-ecosystem outranks the missing target table, which is the same
    // ordering the section check gets and for the same reason.
    let mut targeted = edge(cargo("core"), DependencyKind::Normal);
    targeted.target = Some("cfg(windows)".to_string());
    assert!(matches!(
        Workspace::new([package(npm("cli"), vec![targeted])]),
        Err(WorkspaceError::CrossEcosystemDependency { .. })
    ));

    // No-such-section outranks the range protocol: an edge with no section to
    // live in is not yet a question about how its range is spelled.
    let mut sectionless = edge(cargo("core"), DependencyKind::Peer);
    sectionless.range = DeclaredRange::WorkspaceTracking(Tracking::Caret);
    assert!(matches!(
        Workspace::new([
            package(cargo("core"), vec![]),
            package(cargo("cli"), vec![sectionless]),
        ]),
        Err(WorkspaceError::KindNotInEcosystem { .. })
    ));

    // Cross-ecosystem outranks it too — and this ordering also keeps the
    // message honest, since it renders the dependent's ecosystem.
    let mut crossed = edge(npm("core"), DependencyKind::Normal);
    crossed.range = DeclaredRange::WorkspaceTracking(Tracking::Caret);
    assert!(matches!(
        Workspace::new([
            package(npm("core"), vec![]),
            package(cargo("cli"), vec![crossed]),
        ]),
        Err(WorkspaceError::CrossEcosystemDependency { .. })
    ));

    // No-such-section outranks the missing target table: an edge with no
    // section to live in is not yet a question about which table holds it.
    let mut sectionless = edge(npm("core"), DependencyKind::Build);
    sectionless.target = Some("cfg(windows)".to_string());
    assert!(matches!(
        Workspace::new([
            package(npm("core"), vec![]),
            package(npm("cli"), vec![sectionless]),
        ]),
        Err(WorkspaceError::KindNotInEcosystem { .. })
    ));

    // An unusable range protocol outranks unresolvable, on the same reasoning.
    let mut protocol_on_absent = edge(cargo("absent"), DependencyKind::Normal);
    protocol_on_absent.range = DeclaredRange::WorkspaceTracking(Tracking::Caret);
    assert!(matches!(
        Workspace::new([package(cargo("cli"), vec![protocol_on_absent])]),
        Err(WorkspaceError::RangeNotInEcosystem { .. })
    ));

    // And the missing target table outranks unresolvable: an npm edge cannot
    // carry one whether or not the package it names exists.
    let mut absent = edge(npm("absent"), DependencyKind::Normal);
    absent.target = Some("cfg(windows)".to_string());
    assert!(matches!(
        Workspace::new([package(npm("cli"), vec![absent])]),
        Err(WorkspaceError::TargetNotInEcosystem { .. })
    ));
}

/// npm has no target tables, so an edge carrying one is a discovery fault —
/// and it widens the uniqueness key, letting two ranges through for one
/// `package.json` entry.
#[test]
fn an_npm_edge_carrying_a_target_is_refused() {
    let mut targeted = edge(npm("core"), DependencyKind::Normal);
    targeted.target = Some("cfg(windows)".to_string());

    let error = Workspace::new([
        package(npm("core"), vec![]),
        package(npm("cli"), vec![targeted]),
    ])
    .expect_err("an npm target should be refused");

    assert_eq!(
        error.to_string(),
        "cli (npm) declares core (npm) under target `cfg(windows)`, which npm has no tables for"
    );
    assert_eq!(
        error,
        WorkspaceError::TargetNotInEcosystem {
            dependent: npm("cli"),
            dependency: npm("core"),
            target: "cfg(windows)".to_string(),
        }
    );
}

/// The section is derived, so a duplicate outside the default one has to name
/// the table `version` would actually edit.
#[test]
fn a_duplicate_names_the_section_and_target_table_it_fired_in() {
    let npm_dev = Workspace::new([
        package(npm("core"), vec![]),
        package(
            npm("cli"),
            vec![
                edge(npm("core"), DependencyKind::Development),
                edge(npm("core"), DependencyKind::Development),
            ],
        ),
    ])
    .expect_err("a repeated npm development edge should be refused");
    assert_eq!(
        npm_dev.to_string(),
        "cli (npm) declares `core` more than once in devDependencies"
    );

    let mut windows = edge(cargo("core"), DependencyKind::Normal);
    windows.target = Some("cfg(windows)".to_string());
    let in_target = Workspace::new([
        package(cargo("core"), vec![]),
        package(cargo("cli"), vec![windows.clone(), windows]),
    ])
    .expect_err("a repeated edge inside one target table should be refused");
    assert_eq!(
        in_target.to_string(),
        "cli (cargo) declares `core` more than once in [target.'cfg(windows)'.dependencies]"
    );
}

/// `Display` is reachable only through `KindNotInEcosystem`, so the words are
/// pinned here directly. The Cargo-optional render has to name the fix rather
/// than read as "unsupported": Cargo does have optional dependencies, and a
/// reader told otherwise may delete the flag instead of the wrong kind.
#[test]
fn every_kind_renders_its_own_word() {
    for (kind, word) in [
        (DependencyKind::Normal, "normal"),
        (DependencyKind::Peer, "peer"),
        (DependencyKind::Optional, "optional"),
        (DependencyKind::Build, "build"),
        (DependencyKind::Development, "development"),
    ] {
        assert_eq!(kind.to_string(), word);
    }

    let cargo_optional = WorkspaceError::KindNotInEcosystem {
        dependent: cargo("cli"),
        dependency: cargo("core"),
        kind: DependencyKind::Optional,
    }
    .to_string();
    assert!(
        cargo_optional.contains("`optional = true` entries in [dependencies]"),
        "the message does not name the fix: {cargo_optional}"
    );

    let npm_optional = WorkspaceError::KindNotInEcosystem {
        dependent: npm("cli"),
        dependency: npm("core"),
        kind: DependencyKind::Optional,
    }
    .to_string();
    assert!(
        !npm_optional.contains("optional = true"),
        "npm carries Cargo's advice: {npm_optional}"
    );

    let npm_build = WorkspaceError::KindNotInEcosystem {
        dependent: npm("cli"),
        dependency: npm("core"),
        kind: DependencyKind::Build,
    }
    .to_string();
    assert_eq!(
        npm_build,
        "cli (npm) declares core (npm) with kind build, which npm has no section for"
    );
}

/// Plans are compared whole, so order has to come from the ids rather than
/// from insertion or a hash seed.
#[test]
fn packages_iterate_in_id_order_whatever_order_they_arrived_in() {
    let workspace = Workspace::new([
        package(cargo("zephyr"), vec![]),
        package(npm("alpha"), vec![]),
        package(cargo("alpha"), vec![]),
    ])
    .expect("workspace should build");

    let order: Vec<&PackageId> = workspace.packages().map(Package::id).collect();
    assert_eq!(
        order,
        vec![&npm("alpha"), &cargo("alpha"), &cargo("zephyr")]
    );
}

/// The pair above ties on name and breaks on ecosystem, which sorts the same
/// way whichever field leads. This pair does not: name-major would reverse it.
#[test]
fn ids_sort_by_ecosystem_before_name() {
    let workspace = Workspace::new([
        package(cargo("alpha"), vec![]),
        package(npm("zephyr"), vec![]),
    ])
    .expect("workspace should build");

    let order: Vec<&PackageId> = workspace.packages().map(Package::id).collect();
    assert_eq!(order, vec![&npm("zephyr"), &cargo("alpha")]);
}

/// The publish-time rewrites ADR-0010 records, plus a prerelease case it does
/// not cover — see `DeclaredRange::expand_tracking` for why the pre survives.
#[test]
fn a_tracking_range_publishes_as_adr_0010_says() {
    for (version, exact, tilde, caret) in [
        ("1.5.0", "=1.5.0", "~1.5.0", "^1.5.0"),
        ("1.5.0-rc.1", "=1.5.0-rc.1", "~1.5.0-rc.1", "^1.5.0-rc.1"),
    ] {
        let version = Version::parse(version).expect("test version should parse");
        for (tracking, published) in [
            (Tracking::Exact, exact),
            (Tracking::Tilde, tilde),
            (Tracking::Caret, caret),
        ] {
            assert_eq!(
                DeclaredRange::expand_tracking(tracking, &version),
                req(published),
                "{version} {tracking:?}"
            );
        }
    }
}

/// The gate has to be able to fire. Expanding against the version the
/// dependency is moving *to* would produce a range that contains it.
#[test]
fn an_exact_tracking_range_excludes_the_version_it_is_gating() {
    let at_last_tag = Version::new(1, 5, 0);
    let bumped_to = Version::new(1, 6, 0);

    let published = DeclaredRange::expand_tracking(Tracking::Exact, &at_last_tag);
    assert!(!published.matches(&bumped_to));
    assert!(published.matches(&at_last_tag));
}

#[test]
fn workspace_tracking_admits_via_tag_expansion() {
    let at_tag = Version::new(1, 5, 0);
    let same = Version::new(1, 5, 0);
    let minor = Version::new(1, 6, 0);
    let major = Version::new(2, 0, 0);

    let exact = DeclaredRange::WorkspaceTracking(Tracking::Exact);
    assert!(exact.admits(&at_tag, &same));
    assert!(!exact.admits(&at_tag, &minor));

    let tilde = DeclaredRange::WorkspaceTracking(Tracking::Tilde);
    assert!(tilde.admits(&at_tag, &same));
    assert!(!tilde.admits(&at_tag, &minor));

    let caret = DeclaredRange::WorkspaceTracking(Tracking::Caret);
    assert!(caret.admits(&at_tag, &same));
    assert!(caret.admits(&at_tag, &minor));
    assert!(!caret.admits(&at_tag, &major));
}

/// A range that carries its own bounds gates on them, whatever the tag says.
#[test]
fn a_declared_range_admits_through_the_bounds_it_carries() {
    let moved_on = Version::new(9, 9, 9);
    for range in [
        plain_cargo("^1.5.0"),
        workspace_npm("^1.5.0"),
        catalog_npm(Some("react18"), "^1.5.0"),
    ] {
        assert!(range.admits(&moved_on, &Version::new(1, 5, 0)));
        assert!(!range.admits(&moved_on, &Version::new(2, 0, 0)));
    }
}

#[test]
fn workspace_and_catalog_admit_through_their_carried_req() {
    let at_tag = Version::new(9, 9, 9);

    for range in [workspace_npm("^1.5.0"), catalog_npm(None, "^1.5.0")] {
        assert!(range.admits(&at_tag, &Version::new(1, 5, 0)));
        assert!(!range.admits(&at_tag, &Version::new(2, 0, 0)));
    }

    // Forms VersionReq cannot parse — proves protocol arms use npm Bounds.
    for range in [
        workspace_npm("^1.0.0 || ^2.0.0"),
        catalog_npm(None, "^1.0.0 || ^2.0.0"),
    ] {
        assert!(range.admits(&at_tag, &Version::new(1, 5, 0)));
        assert!(range.admits(&at_tag, &Version::new(2, 1, 0)));
        assert!(!range.admits(&at_tag, &Version::new(3, 0, 0)));
    }

    for range in [
        workspace_npm("1.5.0"),
        catalog_npm(Some("react18"), "1.5.0"),
    ] {
        assert!(range.admits(&at_tag, &Version::new(1, 5, 0)));
        assert!(!range.admits(&at_tag, &Version::new(1, 6, 0)));
    }
}

#[test]
fn path_linked_on_cargo_builds_a_workspace() {
    let mut path = edge(cargo("core"), DependencyKind::Normal);
    path.range = DeclaredRange::PathLinked;
    let workspace = Workspace::new([
        package(cargo("core"), vec![]),
        package(cargo("cli"), vec![path]),
    ])
    .expect("path-linked Cargo edges should build");

    let edge = &workspace.get(&cargo("cli")).expect("cli").dependencies()[0];
    assert!(edge.range.is_path_linked());
    assert_eq!(workspace.dependents(&cargo("core")).count(), 1);
}

#[test]
fn path_linked_never_admits() {
    let at_tag = Version::new(1, 0, 0);
    let next = Version::new(1, 0, 1);
    assert!(!DeclaredRange::PathLinked.admits(&at_tag, &at_tag));
    assert!(!DeclaredRange::PathLinked.admits(&at_tag, &next));
    assert_eq!(DeclaredRange::PathLinked.protocol(), None);
    assert!(DeclaredRange::PathLinked.is_path_linked());
    assert_eq!(
        DeclaredRange::PathLinked.retargeted_text(&Version::new(0, 2, 0)),
        None
    );
}

#[test]
fn retarget_keeps_workspace_prefix_and_skips_tracking() {
    let new = Version::new(0, 2, 0);
    assert_eq!(
        plain_cargo("^0.1.3").retargeted_text(&new).as_deref(),
        Some("^0.2.0")
    );
    assert_eq!(
        workspace_npm("^0.1.3").retargeted_text(&new).as_deref(),
        Some("workspace:^0.2.0")
    );
    assert_eq!(
        DeclaredRange::WorkspaceTracking(Tracking::Caret).retargeted_text(&new),
        None
    );
    assert_eq!(catalog_npm(None, "^0.1.3").retargeted_text(&new), None);
}

#[test]
fn npm_plain_admits_via_js_semver_not_version_req() {
    let at_tag = Version::new(1, 5, 0);
    let range = plain_npm("1.5.0");
    assert!(range.admits(&at_tag, &Version::new(1, 5, 0)));
    assert!(!range.admits(&at_tag, &Version::new(1, 6, 0)));
}

#[test]
fn bare_version_at_declared_range_keeps_ecosystem_meaning() {
    let at_tag = Version::new(1, 5, 0);
    let cargo = plain_cargo("1.5.0");
    let npm = plain_npm("1.5.0");
    assert!(cargo.admits(&at_tag, &Version::new(1, 6, 0)));
    assert!(!npm.admits(&at_tag, &Version::new(1, 6, 0)));
}

#[test]
fn a_range_shape_the_ecosystem_cannot_express_is_refused() {
    let mut path_on_npm = edge(npm("core"), DependencyKind::Normal);
    path_on_npm.range = DeclaredRange::PathLinked;
    assert_eq!(
        Workspace::new([
            package(npm("core"), vec![]),
            package(npm("cli"), vec![path_on_npm]),
        ])
        .expect_err("path-linked is Cargo-only"),
        WorkspaceError::BoundsNotInEcosystem {
            dependent: npm("cli"),
            dependency: npm("core"),
        }
    );

    let mut npm_bounds_on_cargo = edge(cargo("core"), DependencyKind::Normal);
    npm_bounds_on_cargo.range = plain_npm("^1.0.0");
    assert_eq!(
        Workspace::new([
            package(cargo("core"), vec![]),
            package(cargo("cli"), vec![npm_bounds_on_cargo]),
        ])
        .expect_err("npm Bounds on Cargo is refused"),
        WorkspaceError::BoundsNotInEcosystem {
            dependent: cargo("cli"),
            dependency: cargo("core"),
        }
    );

    let mut cargo_bounds_on_npm = edge(npm("core"), DependencyKind::Normal);
    cargo_bounds_on_npm.range = plain_cargo("^1.0.0");
    assert_eq!(
        Workspace::new([
            package(npm("core"), vec![]),
            package(npm("cli"), vec![cargo_bounds_on_npm]),
        ])
        .expect_err("Cargo Bounds on npm is refused"),
        WorkspaceError::BoundsNotInEcosystem {
            dependent: npm("cli"),
            dependency: npm("core"),
        }
    );

    let cargo_bounds = Bounds::from_cargo_text("^1.0.0").expect("cargo");
    for range in [
        DeclaredRange::Workspace(cargo_bounds.clone()),
        DeclaredRange::Catalog {
            name: None,
            bounds: cargo_bounds,
        },
    ] {
        let mut edge = edge(npm("core"), DependencyKind::Normal);
        edge.range = range;
        assert_eq!(
            Workspace::new([
                package(npm("core"), vec![]),
                package(npm("cli"), vec![edge]),
            ])
            .expect_err("Cargo Bounds on npm protocol arms is refused"),
            WorkspaceError::BoundsNotInEcosystem {
                dependent: npm("cli"),
                dependency: npm("core"),
            }
        );
    }
}

/// The row that broke release-plz: a caret on a `0.x` version does not span a
/// minor bump. A claim about the semver crate, and it decides every cascade
/// in a pre-1.0 workspace.
#[test]
fn a_caret_on_a_zero_major_excludes_the_next_minor() {
    assert!(!req("^0.1.3").matches(&Version::new(0, 2, 0)));
    assert!(req("^1.1.3").matches(&Version::new(1, 2, 0)));
}

/// See [`DeclaredRange`]: `1.5.0` and `=1.5.0` are what pnpm and yarn write
/// for the same `workspace:*` declaration, and Cargo's parser reads the first
/// as a caret.
#[test]
fn cargos_grammar_reads_a_bare_version_as_a_caret() {
    assert_ne!(req("1.5.0"), req("=1.5.0"));
    assert!(req("1.5.0").matches(&Version::new(1, 6, 0)));
    assert!(!req("=1.5.0").matches(&Version::new(1, 6, 0)));
}

#[test]
fn either_route_to_build_time_resolution_reads_as_one() {
    for resolution in [BuildResolution::BinaryTarget, BuildResolution::Declared] {
        assert!(ResolvesDependenciesAt::Build(resolution).is_build());
    }
    assert!(!ResolvesDependenciesAt::Install.is_build());
}

/// ADR-0009 turns on this field surviving construction, and ADR-0014 on the
/// version doing the same. A constructor that dropped either would be the
/// under-release both exist to prevent.
#[test]
fn a_package_keeps_the_version_and_resolution_it_was_built_with() {
    let workspace = Workspace::new([Package::new(
        cargo("cli"),
        Version::new(2, 3, 4),
        ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget),
        true,
        vec![],
    )])
    .expect("workspace should build");

    let cli = workspace.get(&cargo("cli")).expect("cli should be present");
    assert_eq!(cli.version(), &Version::new(2, 3, 4));
    assert_eq!(
        cli.resolves_dependencies_at(),
        ResolvesDependenciesAt::Build(BuildResolution::BinaryTarget)
    );
}

#[test]
fn both_ecosystems_render_their_own_name() {
    assert_eq!(npm("x").to_string(), "x (npm)");
    assert_eq!(cargo("x").to_string(), "x (cargo)");
}

/// Each kind a manifest can declare, in sort order within its ecosystem: its
/// section (the `table` in `status --json`), whether it cascades, and the word
/// `check --explain` prints.
const DECLARABLE_KINDS: [(Ecosystem, &str, &str, bool); 7] = [
    (Ecosystem::Npm, "normal", "dependencies", true),
    (Ecosystem::Npm, "peer", "peerDependencies", true),
    (Ecosystem::Npm, "optional", "optionalDependencies", true),
    (Ecosystem::Npm, "development", "devDependencies", false),
    (Ecosystem::Cargo, "normal", "dependencies", true),
    (Ecosystem::Cargo, "build", "build-dependencies", true),
    (Ecosystem::Cargo, "development", "dev-dependencies", false),
];

/// The section, cascade flag and word the vocabulary gives `kind` in
/// `ecosystem`, with a value that sorts as the kind does.
fn kind_facts(ecosystem: Ecosystem, kind: &str) -> (&'static str, bool, String, DependencyKind) {
    let kind = match kind {
        "normal" => DependencyKind::Normal,
        "peer" => DependencyKind::Peer,
        "optional" => DependencyKind::Optional,
        "build" => DependencyKind::Build,
        "development" => DependencyKind::Development,
        other => panic!("no kind named {other}"),
    };
    let section = kind
        .section(ecosystem)
        .expect("a declarable kind has a section");
    (section, kind.is_runtime(), kind.to_string(), kind)
}

#[test]
fn every_declarable_kind_keeps_its_section_cascade_word_and_order() {
    let mut previous: Option<(Ecosystem, DependencyKind)> = None;
    for (ecosystem, name, section, runtime) in DECLARABLE_KINDS {
        let (observed_section, observed_runtime, word, kind) = kind_facts(ecosystem, name);
        assert_eq!(
            (observed_section, observed_runtime, word.as_str()),
            (section, runtime, name),
            "{name} ({ecosystem})"
        );
        if let Some((last_ecosystem, last)) = previous {
            if last_ecosystem == ecosystem {
                assert!(
                    last < kind,
                    "{name} ({ecosystem}) sorts after the kind before it"
                );
            }
        }
        previous = Some((ecosystem, kind));
    }
}
