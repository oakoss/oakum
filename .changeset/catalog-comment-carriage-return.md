---
oakum: patch
---

### Fixed

`oakum version` rewrites a pnpm catalog entry in a `pnpm-workspace.yaml` whose lines end in a lone carriage return when a comment sits between the entry's anchor or tag and its value, where it refused a block scalar entry as not a string and any other entry's file as not a valid catalog.
