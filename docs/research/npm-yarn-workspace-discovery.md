# npm and Yarn workspace discovery without pnpm

- Date: 2026-12-18
- Author: Jace Babin
- Scope: How npm, Yarn Berry and Yarn Classic list a `package.json` `workspaces` field, pick a workspace root and a package manager, and treat odd lockfiles and links, so oakum can read them without running pnpm (OKM-720).

## Question

oakum found every `package.json` workspace by running pnpm ([workspace-discovery.md](workspace-discovery.md)), so an npm or Yarn repository without pnpm on PATH could not be read, and pnpm's view of a `workspaces` field differs from the managers' own. What does each manager list, which root and which manager does a run in a member use, and how does each treat the edge cases a reader must refuse or pass over? The ADR-0012 amendment decided to read the field directly; these runs fix what "directly" must reproduce.

## Sources

Every finding is from scratch repositories built and run on 2026-12-18, macOS (Darwin, APFS), unless it says otherwise:

- npm 11.21.3 (via node 26.15.0, and 24.22.3 for corepack runs).
- Yarn 4.5.0 (Berry) and Yarn 1.22.22 (Classic), each through corepack under node 24.22.3; node 26.15.1 ships no corepack.
- pnpm 12.29.0 for the comparison runs; Bun 1.5.0.
- npm's own source for its `!` rule: `@npmcli/map-workspaces`, `appendNegatedPatterns`.
- Linux non-root rows: `rust:1.100.1` container, UID 1000.

The OKM-720 comments (`tm show OKM-720`) record each run's fixture, command and output: M1–M15, M16–M23 with the Linux rows, and M28–M32; the tables below keep their outcomes.

## Findings

### What pnpm 12 read from an npm or Yarn workspace

- From the root, pnpm 12 lists the same packages and edges as the managers for a plain `packages/*` layout.
- From a member directory, pnpm treats the member as a lone package: `projects: ["packages/app"]`, with no dependencies. Running oakum from a member therefore planned against that one package.
- `!packages/skip`: pnpm includes it. npm and Berry exclude it; Classic includes it (it ignores `!` entries).
- A symlinked member: pnpm lists it twice; the three managers once.
- A member's own nested `workspaces`: pnpm and Berry include the nested package; npm and Classic do not.

### How each manager expands the globs

| Case | npm | Berry | Classic |
|---|---|---|---|
| `*` crosses `/` | no | no | no |
| `*` matches a dot directory | no | no | no |
| `./packages/*/` | read as `packages/*` | same | same |
| `**` through a symlinked directory | matches inside the link, does not descend further | descends, names by link path | as npm |
| A `*`-matched link | named by real path | named by link path | named by link path |
| `!` order: `["packages/*","!packages/skip","packages/skip"]` | includes skip (a later positive drops each earlier negation its own text matches) | excludes skip (any negation excludes) | `!` ignored |
| A pattern's base directory listed | — | never | — |
| `node_modules` under a glob | skipped (any directory so named) | skipped | skipped |
| A matched directory with no `package.json` | skipped | skipped | skipped |
| A dangling directory or `package.json` link | passed over | passed over | passed over |
| A `package.json` that is not a file | error | error | error |
| A `package.json` that is `[]` | skipped | listed | skipped |
| Duplicate workspace names | `EDUPLICATEWORKSPACE` | `Duplicate workspace name` | `more than one workspace with name` |
| A member linking to the root (`packages/up -> ..`) | lists the root as a workspace | refused (duplicate `root`) | lists `packages/up` |
| A nested member's link to an ancestor whose list is empty (`p/a/up -> ..`) | — | listed | — |
| A nested member's link back to itself (`p/a/up -> .`) | — | refused (duplicate name) | — |
| A nested link to an ancestor whose list names a new member (`p/a/up -> ..`, `p` lists `q`) | — | lists `p/a/up/q` | — |
| A nameless workspace listed directly and again through a nested link | — | lists it under both paths | — |
| A literal segment on APFS, wrong case | matches | matches | matches |
| A wildcard segment, wrong case | no match | no match | no match |

### Which root a run uses

- npm: the nearest `package.json` above the start whose `workspaces` lists it; else the start's own list; else the start alone.
- Berry: its project, the nearest `yarn.lock`, else the outermost `package.json` whether or not it lists anything. The start must be a member of it, or Berry refuses ("nearest package directory is not part of the project"); it never falls back inward. A member's `yarn.lock` that links to nothing is no boundary (the whole workspace is listed from it); a real one makes the member its own project. A member `yarn.lock` that is a self-link is passed over too, and `yarn workspaces list` from it exits 0.
- Classic: only the nearest listing, which must list the start ("Cannot find the root of your workspace") and whose `private` must be truthy as JavaScript reads it (`"false"` and `1` pass; `0`, `""` and `false` fail).
- All three run from the nearest `package.json` above the start; a start reached only through a member link is no member.
- Non-string `name` or `version`: Classic refuses; npm and Berry accept.

### Which manager corepack runs

- The nearest `package.json` declaring `packageManager` wins: a member declaring `yarn@1.22.22` under a `yarn@4.5.0` root runs 1.22.22 there; a member declaring none runs the root's.
- No declaration anywhere: `corepack yarn` runs 1.22.22.
- A root declaring `npm@…` makes `corepack yarn` refuse.
- A bare `"packageManager": "yarn"`: corepack refuses, `No version specified for yarn in "packageManager" of package.json`.
- `yarn@0.28.4` runs (prints `0.28.4`); `yarn@0.27.5` crashes on a missing `semver` module of its own. Yarn 0.x is Classic's line.
- `yarn.lock` formats: Classic writes `# yarn lockfile v1`; Berry writes a `__metadata:` block.

### The `workspace:` protocol

| Field | npm | Classic | Berry |
|---|---|---|---|
| `dependencies` | `EUNSUPPORTEDPROTOCOL` | `Couldn't find any versions … that matches "workspace:*"` | installs |
| `devDependencies` | fails | fails | installs |
| `optionalDependencies` | fails | fails | installs |
| `peerDependencies` | fails | installs (Classic does not install peers) | installs |

### Odd lockfiles

| Lockfile | npm | pnpm | Classic | Berry | Bun |
|---|---|---|---|---|---|
| Links to nothing | installs (absent) | — | installs, `No lockfile found` | installs | — |
| Is a directory | fails, `ERR_INVALID_ARG_TYPE` | fails, `Is a directory` | fails, `EISDIR` | fails, `EISDIR` | installs, `Ignoring lockfile` |
| Is a FIFO | — | — | — | — | hangs until killed |

A dangling `pnpm-workspace.yaml` could not be told apart: pnpm 12 lists every package with or without one.

### Platform notes

- glibc 2.27+ `getcwd(3)` returns `ENOENT` both for a removed working directory and for one outside the process root (documented in the man page, not run), so the error kind cannot tell them apart.
- In the Linux non-root container, a working directory under a mode-000 parent, a removed one, an unreadable member, and a start under a mode-111 parent all behave as oakum's tests expect. Whether Linux took cap-std's `O_PATH` route through the 111 parent (inferred from cap-primitives 4.0.3's source) was not distinguished by the run.

## Conclusions

oakum can read npm and Yarn workspaces without running pnpm if it follows each manager's own rules: a per-manager glob dialect, root choice and `workspace:` support, with the nearest `packageManager` deciding the manager as corepack reads it. Without a declaration, corepack picks no manager from lockfiles, so that fallback (several lockfiles refused, then `pnpm-workspace.yaml`, then the one lockfile, then npm) is oakum's own rule. Where a manager refuses or fails, oakum refuses too, and where every manager passes something over, so does oakum. oakum is stricter in two places: it refuses a link loop, which Berry passes over in a member's `yarn.lock`, and a non-string `name` or `version`, which npm and Berry accept. The managers disagree on enough cases that pnpm's listing was wrong for npm and Yarn repositories in four of the shapes above.

## Implications / actions

- OKM-720 implements this (discover/select.rs, discover/npm/).
- OKM-722 needs Berry's link-path spelling of members for its lockfile.
- OKM-723 stays open for what still goes through pnpm: Bun workspaces, pnpm workspaces, and `workspaces` roots that declare pnpm.

## Open questions

- Whether Bun hangs on a socket or a symlink to a FIFO as on a FIFO (oakum refuses all three).
- Whether Linux searches past a mode-111 parent through `O_PATH`.
- What corepack does with `"packageManager": null` in a nearer manifest when a farther one declares a manager (oakum refuses the null).
