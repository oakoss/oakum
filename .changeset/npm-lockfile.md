---
oakum: minor
---

### Added

`oakum version` and `oakum ci version-pr` now rewrite an npm workspace's `package-lock.json`, or its `npm-shrinkwrap.json` when it has one, when a bump moves a workspace project's version or range: each project's recorded `version` and dependency ranges, the root's `version` at the top level, and in `lockfileVersion` 1 and 2 each member's `requires`, so the next `npm install` leaves the lockfile as it is. A value that had already drifted, a project the lockfile does not record, a `lockfileVersion` 1 or 2 entry under a member's name that is not the member (such as a registry package), or a lockfile oakum cannot read is left and named with `npm install` as the fix. `oakum check` still does not compare `package-lock.json`, since `npm ci` installs from a stale one.
