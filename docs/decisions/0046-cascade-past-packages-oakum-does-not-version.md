# Cascade past a package oakum does not version, to the managed package above it

- Status: accepted
- Date: 2026-12-14
- Deciders: Jace Babin
- Amends: [ADR-0008](0008-cascade-only-along-runtime-edges.md), [ADR-0009](0009-delivery-artifacts-always-cascade.md), [ADR-0045](0045-unversioned-pnpm-projects-are-pass-through-nodes.md)

## Context and Problem Statement

`cli` (a bin) takes `glue`, a private package oakum does not version, and `glue` takes `mid`, which oakum releases. A `mid: patch` released `mid` alone: the cascade read only `mid`'s direct dependents, found `glue`, and stopped, since `glue` has no version to move. Without `glue` in between, `cli` cascades from `mid` under ADR-0009. `cli` builds `mid` in either way, so the fix reached its users only on `cli`'s next unrelated release (`okm-46sj`).

[ADR-0039](0039-derive-what-a-change-reaches-and-what-covers-it.md) already walks past such packages for a *change*: a change to `glue` is `cli`'s change. A *release* of `mid` stopped short of the same walk. Should a managed release cascade past a dependent oakum does not version?

## Decision Drivers

- A dependent that ships changed behavior must be released, or the fix is undelivered (ADR-0008).
- One answer to "what does this reach" for a change and for a release: a change to `glue` releases `cli`, so a release of what `glue` takes should too.
- No configuration: which packages ship which is a fact in the graph ([ADR-0004](0004-derive-facts-configure-preference.md)).

## Considered Options

- **Stop at the unmanaged dependent**, as before.
- **Carry on past it to the first managed package on each path**, under the reach rule of ADR-0039.
- **Re-judge each hop above it under ADR-0010**: an unmanaged package's version never moves, so a range onto it always admits, and only build-time dependents and path-linked edges would fire.

## Decision Outcome

Chosen option: **carry on past it to the first managed package on each path**, because it is the rule a change to the same package already follows, and it releases the bin that builds the fix in.

The edge from the released package onto the unmanaged one is judged as any edge is: ADR-0008 decides whether it can fire, and ADR-0009 and ADR-0010 whether it does. Once it fires, the cascade carries on along every runtime edge onto the unmanaged package, through any number of packages oakum does not version (excluded, private with `private-packages.version` unset, or a pnpm project with no version, [ADR-0045](0045-unversioned-pnpm-projects-are-pass-through-nodes.md)), and lands on the first managed package of each path, which cascades at the cascade level. A pnpm project with no version is never published, so an edge onto it always fires. The unmanaged packages get no version bump, changelog or tag; `version` may still rewrite their declaration onto a bumped package, as it did before.

A cascade names the planned package it came from (`cascaded from mid`), since that is the version the changelog names. Among several, the shortest path wins, counting the packages oakum does not version, then the path with fewer of them, then the lowest by name, so a direct managed dependency is named before one reached through an internal package. The cascade level applies as on a direct edge: under a `minor` cascade, a managed package with patch intent above an unmanaged one is raised to minor. `check --explain` shows each hop: the edge onto the unmanaged package reads `carry on (not version-managed)`, and the rest of the path the plan took reads `(carried)`, ending in the cascade where it lands; the plan records that path, so the trace is the one the plan followed. An edge onto an unmanaged package that no planned path went on from adds `the plan took no path past it`. A cascade that bumps nothing carries nothing.

Releases are planned each after what it takes, through pnpm projects with no version as well, so a project that loops back onto the package it takes orders nothing. Two packages that take each other through such projects have no such order, and every command that plans refuses them, exit 1, naming the packages on the loop and the fix (drop a link that closes it; a `version` on a project between them only makes it a package on the same loop), as `Workspace::new` refuses a cycle their own edges close (ADR-0008).

In a workspace holding a pnpm project oakum cannot read (the ADR-0045 amendment of 2026-12-13), its edges are unknown in both directions, so any npm package's release may carry through it: an npm release there is unverified, exit 2, in `status`, `check`, `version` and `migrate` (before it writes), naming the manifest, as every walk up the npm graph is. ADR-0045 let such a release plan when no change walked past a project; a change to a managed package's own files still walks nothing. A Cargo release is not affected.

### Consequences

- Good, because a fix in a library a bin takes through an internal package reaches users in the release that carries the fix.
- Good, because a change and a release now reach the same packages.
- Bad, because a release can now plan packages it did not plan before: a plan that was correct by the old rule changes, which is a breaking change in what `version` releases.
- Neutral, because `version` already rewrites an excluded package's declaration onto a bumped one, so `glue`'s range on `mid` moves as it did.

## More Information

- `crates/oakum/src/plan/compose.rs` (`past_unmanaged`) and `crates/oakum/src/plan/explain.rs` implement it; `plan::reach` is the ADR-0039 walk it mirrors.
