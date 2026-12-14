---
oakum: minor
---

`status` now says when `pnpm-lock.yaml` has drifted from the manifests, which `check --strict` refuses (exit 1) until `pnpm install` updates it. `status` said nothing, so its plan read as one `check` would pass. It says the drift on stderr in `check`'s words, lists the drifted entries in the summary and pull-request comment, and adds `lockfile_drifted` to `status --json`, beside `lockfile_unread` and, like it, empty unless `lockfile_look` is `ran`, with `lockfile` naming the lockfile compared. The summary and comment name a lockfile in a subdirectory and the directory `pnpm install` runs in. Its exit stays 0, and `version` does not refuse a drifted lockfile.
