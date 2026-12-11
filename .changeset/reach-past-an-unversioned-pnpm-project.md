---
oakum: patch
---

A dependency update below a pnpm workspace project that has no `version` now reaches the packages above it. With `cli` taking `glue` (no version), which takes a library `mid`, a lockfile change to a dependency `mid` takes released nothing, and `check` reported no package changed; `cli` is now covered by the update and, under `dependency-updates = "release"`, released. A project with no version is still never released itself.
