---
oakum: patch
---

On Windows, `check`, `status`, `generate`, `version` and `ci` no longer fail intermittently with `Access is denied` when a change touches a `Cargo.toml` or `Cargo.lock`: each temporary directory they write an earlier commit's tree into now gets a name no earlier one in the same run used.
