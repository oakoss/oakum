---
oakum: minor
---

### Changed

An `@oakoss/oakum` range in `package.json`, or an `npm:@oakoss/oakum@` alias, is now the install pin at the version `pnpm-lock.yaml` resolved it to, when the lockfile agrees with `package.json`. `check` and `release` verify it, and `add`, `generate`, `version` and `ci version-pr` no longer refuse it. Without such a lockfile, in `peerDependencies`, or under a pnpm workspace above the repository, a range stays `unverified`, naming `pnpm install` or an exact pin.
