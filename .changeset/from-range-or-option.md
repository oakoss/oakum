---
oakum: patch
---

A `--from` that is a range (`HEAD~1..HEAD`) or reads as an option (`--all`) is now refused as a ref git does not have, "no base ref to diff from (git has no `HEAD~1..HEAD`)", by `status`, `ci pr-status` and `check`, rather than with `git rev-parse`'s own output. `generate` refuses the same way, and for a `--from` git does not have at all, where it used to fail with `git log`'s error. Exit codes are unchanged.
