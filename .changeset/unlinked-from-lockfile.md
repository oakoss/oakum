---
oakum: minor
---

### Changed

`status` reads which member-named dependencies pnpm installs from the registry out of `pnpm-lock.yaml`, so it no longer lists a dependency that an override with a parent selector or a `link:` value links to the member. Without a lockfile, or with one that disagrees with the manifests, status lists none and says why: `status --json` gains `unlinked_look` (`ran`, `failed` or `not-asked`) and `unlinked_failure`. The exit code is unchanged.
