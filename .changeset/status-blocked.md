---
oakum: minor
---

`status` and `ci pr-status` now report every problem that would stop `version` from versioning the plan, under one Blocked section placed before the plan: a changelog entry that leaves a comment open, an `extra-files` key that cannot be found, a manifest or lockfile that cannot be rewritten, a changelog template that does not parse, and a version set by hand. They used to show such a plan as clear, and `version` then refused it. `status --json` gains `blocked`, one entry per problem with a stable `reason` (`hand_set`, `template`, `manifest`, `extra_file`, `lockfile`, `changelog`), the package where there is one, and the detail; it is empty exactly when `version`'s planning refuses nothing (a missing config or install pin is reported as before). `hand_set` is unchanged. When a file the plan would write cannot be read, `status` reports the plan unverified (exit 2) rather than blocked or clear. `status` still exits 0 for a blocked plan.
