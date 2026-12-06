---
oakum: major
---

A placeholder version (`0.0.0` or `0.1.0` with no earlier changelog section) below a released tag is now caught before any write under change files, as any manifest below its tag already was: `version` and `ci version-pr` refuse it, and `status` and `ci pr-status` list it as set by hand and block the plan. It used to be bumped (a `0.1.0` under `v0.2.0` to `0.1.1`, a version below one already released) and reported by `check` alone. To check it these commands now read tags for a plan of new packages too. In a shallow clone or one set not to fetch tags they still version it, and say on stderr that the tags were not read; with no commit yet there is nothing to read. Where the tags are there but cannot be read, such as two versions on one commit or a bare `v<version>` tag several packages could own, such a plan is now unverified (exit 2), as `check` already reports it, where it used to version.
