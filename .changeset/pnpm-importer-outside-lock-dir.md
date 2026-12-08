---
oakum: patch
---

A lockfile change now reaches a pnpm member outside the lockfile's directory: `check` covers it with a dependency update, and under `dependency-updates = "release"` `status` and `version` release it. Its `../` importer key matched no member before, so the change went unseen.
