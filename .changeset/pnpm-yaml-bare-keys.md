---
oakum: patch
---

### Fixed

`check` no longer reports `pnpm-lock.yaml` as drifted when the workspace depends on a package named like a YAML 1.1 boolean, such as `n`, `y` or `on`: pnpm writes those names as bare keys, and oakum read them as `true` or `false`. `autoInstallPeers` in `pnpm-workspace.yaml` is read as pnpm reads it, so `'no'`, `'off'` and the other words pnpm accepts no longer count as unset.
