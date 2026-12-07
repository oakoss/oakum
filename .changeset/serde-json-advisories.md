---
oakum: patch
---

oakum now builds with `serde_json` 1.0.157, which fixes RUSTSEC-2026-0650 (parsing untrusted JSON could overflow the stack; oakum parses `package.json` files into JSON values) and RUSTSEC-2026-0649 (deserializing a `RawValue` from a map skipped validation, a path oakum does not use). `cargo install oakum` without `--locked` can no longer resolve an affected version.
