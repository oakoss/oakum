---
oakum: patch
---

In a Bun workspace (a `bun.lock` at its root), discovery's errors now say oakum reads catalogs only from `pnpm-workspace.yaml` rather than Bun's `package.json` catalogs, and that it finds a Bun workspace's packages by running pnpm, which must be on PATH, whether oakum runs from the root or from a member's directory.
