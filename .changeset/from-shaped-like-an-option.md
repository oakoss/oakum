---
oakum: patch
---

A `--from` that begins with `-` no longer reaches git as one of its own options. git read `--from=--output=OUT` as its `--output` flag and wrote a stray `OUT..HEAD` file into the repository, from `check` as well as `version`, and `version` then exited 0 having versioned nothing. Wherever oakum reads it, such a `--from` now fails as one naming no ref does, and a ref whose name begins with `-` works as a `--from`.
