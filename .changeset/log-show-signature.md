---
oakum: patch
---

With `log.showSignature` set, `check`, `generate`, `status` and `version` read signed commits correctly; before, git's signature verdict landed where oakum reads a commit hash, and the run failed or left coverage unverified.
