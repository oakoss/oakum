---
oakum: major
---

### Changed

npm and Yarn workspaces are discovered from the `workspaces` field in package.json, without running pnpm. The package manager is chosen from `packageManager` (the nearest one, as corepack reads it), then `pnpm-workspace.yaml`, then the lockfiles, and is npm otherwise; a pnpm or Bun workspace is read as before.

Corrections, each measured against npm 11, Yarn 4 and Yarn 1:

- Run from inside a member, oakum now finds the workspace root, where it planned against that one package.
- `!` exclusions are honoured for npm and Yarn Berry, a symlinked package is listed once, and a member's own `workspaces` is followed only for Yarn Berry.

Now refused, exit 1:

- a `packageManager` naming none of pnpm, npm, Yarn and Bun, or one that is not a string;
- lockfiles of more than one package manager in one directory with no `packageManager` declared, even beside `pnpm-workspace.yaml`;
- a `yarn.lock` that is neither a Berry nor a Classic lockfile, with no `packageManager` to tell them apart, and a `packageManager` naming Yarn with no major version (`yarn`, which corepack refuses, or `yarn@stable`) beside no `yarn.lock`; `yarn@0` and `yarn@1` read as Classic, later majors as Berry;
- a `package.json` or a lockfile that is a directory, which npm, pnpm and Yarn fail on, including a root `package.json` beside a Cargo crate, where oakum read only the crate; Bun passes over a `bun.lock` that is a directory, and so does oakum, while one that is any other non-file is refused;
- a `private` that is neither a boolean nor `null`, now with a message naming the fix (npm publish reads it by JavaScript truthiness and pnpm counts only `true`); a `null` `private` now reads as not private, as both do, in every workspace, pnpm's included;
- a `workspace:` range in a field npm or Yarn Classic installs, which both fail to install;
- a workspace member, or a `package.json` or lockfile read to choose the package manager, linked out of the repository, or a link loop among them (Yarn Berry looks past a member's looping `yarn.lock`; oakum names the link);
- two workspace packages of one name, a member that is the workspace root itself, and a workspace with no package carrying a `version`;
- a `workspaces` object without a `packages` list, which npm fails on and Yarn Berry reads as no members;
- `workspaces` glob syntax oakum does not match, named in the error, and on Windows a drive (`D:`) inside a pattern.

A member directory oakum cannot read is reported as unverified, exit 2.
