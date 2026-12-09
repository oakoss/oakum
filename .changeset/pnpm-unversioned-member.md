---
oakum: patch
---

A `pnpm-lock.yaml` change under a workspace project without a `version` now reaches the packages that link to it: `check` covers it with a dependency update, and under `dependency-updates = "release"` `status` and `version` release them. Each said nothing changed before.
