---
oakum: patch
---

When `version`'s planning stops at a changelog the changelogs look already names, `check --json` now reports the version look as `unverified`, and `check` says once that nothing past that changelog was read. The look read `ok`, though its planning had stopped. The exit code was already 2 and does not change.
