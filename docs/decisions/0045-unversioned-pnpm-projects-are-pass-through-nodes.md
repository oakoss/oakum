# An unversioned pnpm project is a node reach passes through, not a package

- Status: accepted
- Date: 2026-12-10
- Deciders: Jace Babin

## Context and Problem Statement

pnpm discovery drops a workspace project that has no `version`: `Workspace` holds packages, and a package has a version. [ADR-0039](0039-derive-what-a-change-reaches-and-what-covers-it.md) walks a change up runtime edges "through other non-managed packages", and the code does that for a project that has a version and is unmanaged. A project with no version is not in the graph, so the walk stops below it.

Measured on `main` (`okm-m0rk`): `cli` (a bin) depends on `glue` (private, no version), which depends on `mid` (a managed library), which depends on `lib` (private, no version), which takes `is-odd`. A lockfile change to `is-odd` under `dependency-updates = "release"` releases nothing, and `check --strict` reports no managed package changed, both exit 0. Give `glue` a version and the same change releases `cli`. `root_files`' lockfile walk crosses unversioned importers by their `link:` entries (`okm-k8my.10`), but only up to the first member; `built_into` and `plan::reach` then walk the workspace graph, which has no `glue`.

How should an unversioned project take part in the graph walks without becoming something oakum could release?

## Decision Drivers

- `Workspace::packages()` has about a hundred callers that plan, write, tag and report; each assumes a package has a version and can be managed.
- ADR-0039's walk is defined over non-managed nodes; only the node is missing.
- A workspace with no lockfile still declares the edge, in `glue`'s `package.json` (`"mid": "workspace:*"`).
- Discovery stays read-only, and `plan` stays `no_std` ([ADR-0024](0024-no-std-plan-crate.md)).

## Considered Options

- An unversioned project becomes a `Package` that is never managed (a placeholder version, or an optional one)
- `Workspace` holds unversioned projects apart, as pass-through nodes with their runtime edges, which the reach walks cross and nothing else sees

## Decision Outcome

Chosen option: **pass-through nodes**, the shape Cargo's path crates outside the workspace already take (`PathCrate`, read by `path_crate_changes` beside the packages, never among them). Discovery reads each unversioned project's `package.json`, which it already lists, and records its name, directory and runtime dependencies on workspace projects. `Workspace` keeps them beside its packages and answers the walks ADR-0039 defines (`plan::reach`, `built_into`, the dependency-update walk) with dependents found through them. `packages()` keeps meaning the projects that have versions, so none of its callers changes.

Which projects become nodes:

- Not the workspace root: it is a project to pnpm, and as a node every path in no package would belong to it.
- Not a project with no `name`: no `workspace:` dependency can name it.
- Not a project whose name a package or another unversioned project also has: an edge to that name would be ambiguous, so a package keeps it and two unversioned projects lose it.

An edge to an unversioned project is a `workspace:` dependency only: no registry range names it, and a `link:` path need not lead to the project with that name. A `package.json` that does not read gives its project no edges, as before this decision, when none was read.

Out of scope, each its own question:

- An unversioned project's own files reach nothing still (`okm-lhf1`, since amended below), and a catalog entry it takes is a declaration in one of them. Owning them would make `check --strict` refuse a change there that passes today, under change files without conventional commits: measured, exit 0 becomes 1. That is the next minor, where this is a fix.
- A release cascading past a non-managed dependent ([ADR-0008](0008-cascade-only-along-runtime-edges.md); `okm-46sj`): it stops at an unmanaged dependent with a version today too. Decided in [ADR-0046](0046-cascade-past-packages-oakum-does-not-version.md): it carries on past both.

### Consequences

- Good, because a change below an unversioned project crosses it as it crosses an unmanaged versioned one, from the lockfile or a catalog entry a package takes.
- Good, because no caller of `packages()` can plan, write or tag an unversioned project, since none can see one.
- Good, because the edge comes from `package.json`, so a workspace without a lockfile walks the same.
- Bad, because a walk now asks two places for dependents; a new walk that asks only `packages()` stops below an unversioned project again.
- Neutral, because `root_files`' lockfile link walk may become unnecessary once the graph crosses these projects; `okm-f0d4` decides that.

## More Information

**Amended 2026-12-13 (`okm-ey10`):** a project whose manifest is a `package.json5` or `package.yaml` has no `package.json` to read, and pnpm 12 lists it with neither name nor version, so its edges are unknown in both directions. Discovery records that manifest, and `Workspace::runtime_dependent_nodes` refuses any npm node while one is recorded, so a walk over the npm graph stops unverified naming it, and a commit's scope does not stand in for the walk: a lockfile entry change exits 2 in `check`, `status`, `version` and `generate`, a change to an unversioned package exits 2 in `check` and `generate`, and `status` reports its advisory coverage as not checked. Any `pnpm-lock.yaml` entry change walks, its own importer's included, since the builds above it are found through dependents; a change to a managed package's own files walks nothing and passes. oakum parses neither format. A `package.json` that serde rejects still gives its project no edges. The lockfiles look cannot compare such a project's importer either: `check` says so on a line of its own and keeps its exit, since every run in the workspace would otherwise exit 2 whether or not it touched the project, and `status` lists it in `lockfile_unread`. pnpm before 12 lists the project by name, so oakum sees one with no `version`; what oakum says of that name points at the manifest to convert.

**Amended 2026-12-14 (`okm-lhf1`):** an unversioned project owns the paths under its directory as a package does, by the longest-prefix rule `changed_packages` applies to both, so a change to its files walks to the packages that take it, as it would from a versioned project left out by `exclude`: under change files `check --strict` asks those packages for intent, exit 1 where it was 0, and `generate` writes their bump from the commit. Its `package.json` is read for what moved, as a package's is: a devDependency edit asks nothing, and an edit outside its dependencies asks for intent. A dependency it adds or drops asks for an update, not intent, since no release names its declarations (`okm-k8my.10`). A catalog entry it takes reaches the packages above it as a package's does, lockfile or none. `version` reads its declarations as an excluded package's, so a moved range, in its `package.json` or its catalog, is named as declared (`is-even ^1.0.0 → ^1.0.1`), and a lock row that moved alone by what was resolved. With an unread manifest in the workspace (the `okm-ey10` amendment), such a change is unverified, exit 2, as any walk up the npm graph is.

**Amended 2026-12-14 ([ADR-0046](0046-cascade-past-packages-oakum-does-not-version.md)):** a release now cascades past a project with no version, so with an unread manifest in the workspace any npm release is unverified, exit 2; a change to a managed package's own files still walks nothing.
