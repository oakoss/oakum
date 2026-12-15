---
oakum: major
---

`upgrade`, and `init` and `migrate` adopting a repository, refuse a `.changeset/_schema.json` they cannot read (a permission error, or a link `upgrade` may not follow) as unverified, exit 2, and write nothing. `upgrade` and `init` read such a file as stale, overwrote it, said it was regenerated or replaced, and exited 0, while the next `check` still could not read it. `upgrade` also refuses a schema that is not a regular file, naming it, before staging anything.
