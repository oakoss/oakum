# Package managers are an enum the workspace answers for, not a trait

- Status: accepted
- Date: 2026-12-08
- Deciders: Jace Babin

## Context and Problem Statement

[ADR-0012](0012-scope-v0-to-version-math-and-the-github-layer.md) makes the package manager the adapter unit, but until `okm-k8my.3` nothing named one: five loose `Workspace` fields held what discovery found about Cargo's and pnpm's root files, about fifteen `cli/` files joined lock names onto those directories four different ways, and about thirty sites matched on `Ecosystem`, the identity axis, to pick a manager's behavior. Bun (`okm-ef86`) is next. What shape lets a manager be added without touching every caller?

## Decision Drivers

- `plan` compiles `no_std` against only `semver` and `js-semver` ([ADR-0024](0024-no-std-plan-crate.md)), so `Workspace` can hold plain data but no parser.
- Every adapter ships in the binary ([ADR-0013](0013-no-plugin-runtime.md)); the set is closed.
- A seam with one adapter is hypothetical: a concern only one manager has is data or a default, not an interface.
- Adding a manager should fail to compile at each place that must decide something for it.

## Considered Options

- One trait per concern (versions, lockfile, pins) behind a per-manager adapter object
- A `PackageManager` enum with the workspace's root data in `plan`, its text behavior in `manifest`, and `match` at each decision

## Decision Outcome

Chosen option: **the enum**. `PackageManager` lives in `plan` beside `Ecosystem` and maps onto it; `Package::manager()` derives it while discovery reads every `package.json` through pnpm. The workspace holds one root per manager (`CargoRoot`, `PnpmRoot`) and answers the questions callers ask: `lock(manager)` (where a lockfile sits, where a comparison reads it, and the importer key it files a project under), `workspace_files(Reading)` (every root file, in place or where its link leads), and `version_paths(package)`. The version edits take text and return text, as inherent methods on `PackageManager` in `manifest`, so `plan` stays `no_std`. Queries never fail; a missing root is `None` or an empty list, and the command that must write somewhere refuses.

A workspace has at most one root per manager, which is what discovery finds today: one `cargo metadata` and one `pnpm list -r`.

### Consequences

- Good, because a new manager is a variant, its root, its version edits and its discovery, and the compiler lists every `match` that has to decide for it; `ALL`, kept by hand, has a test that a new variant breaks
- Good, because the rule that a lockfile is written in place but compared through its link is two named readings rather than a choice each caller makes
- Bad, because a concern that becomes per-manager later (publishing, ADR-0012's `publish` slot) adds an arm to every `match` over it rather than a method to one impl
