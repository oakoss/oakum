---
oakum: major
---

A `.changeset/_schema.json` or `.changeset/README.md` oakum cannot read, such as one behind a directory it may not search or linked out of the repository, is now said as unverified: `check` opens the line with `unverified:` and its `schema` look reads `unverified` in `--json`, where it read `reported`, or nothing for the README, keeping the exit code; and `upgrade` exits 2 on a README it cannot read, where it skipped it and exited 0.
