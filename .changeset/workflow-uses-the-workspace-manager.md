---
oakum: major
---

### Changed

The workflow `oakum workflow`, `oakum init` and `oakum migrate` print for an npm or Yarn workspace installs and runs oakum with that package manager, where it printed pnpm's steps, whose `pnpm install --frozen-lockfile` fails without `pnpm-lock.yaml`. npm runs `npm ci --ignore-scripts` and `npm exec --offline -- oakum`; Yarn runs `corepack enable`, then `yarn install --immutable --mode=skip-build` (Yarn 2 and later) or `yarn install --frozen-lockfile --ignore-scripts` (Yarn 1), and `yarn oakum`. The manager is the one discovery chooses, so these commands no longer ask pnpm for a version in an npm or Yarn workspace, and a repository holding the lockfiles of more than one manager with no `packageManager` now exits 1 naming them, as discovery does. The step that tells a repository to add `@oakoss/oakum`, and the advice where nothing pins oakum, name that manager's exact add: `npm install -D -E`, `yarn add -D`, or Yarn 1's `yarn add -D -W`; where the manager cannot be chosen, the advice names no manager's command. A Yarn 2+ repository whose `packageManager` pins no exact Yarn is also told to run `corepack use yarn@<version>` first, since corepack may otherwise run Yarn 1 there. pnpm and Bun workspaces get the same workflow as before.
