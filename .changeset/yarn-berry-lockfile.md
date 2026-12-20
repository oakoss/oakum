---
oakum: major
---

### Changed

`oakum version` and `oakum ci version-pr` now rewrite a Yarn 2+ workspace's `yarn.lock` when a bump moves a workspace range: each project's recorded dependency, and the descriptor in the key of the workspace entry it resolves to, merged and sorted as Yarn writes them. `yarn install --immutable` then passes, where it failed with YN0028. A descriptor a project outside the bump still declares or a registry entry holds, an entry that had already drifted, or a lockfile oakum cannot read is left and named with `yarn install` as the fix, as `pnpm-lock.yaml` entries are with `pnpm install`. The version pull request's list of those entries is now headed "Lockfile entries left for the package manager".

`oakum check`'s lockfiles look now compares a Yarn 2+ `yarn.lock` with the workspace's manifests and exits 1 on a dependency it records with another range, or a workspace entry whose key names a descriptor no project or entry declares, so a lockfile a bump left behind is refused where `check` passed it before. A `yarn.lock` oakum cannot read, such as one with CRLF line endings or a Yarn 1 lockfile beside a Yarn 2+ `packageManager`, exits 2.
