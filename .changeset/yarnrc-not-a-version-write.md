---
oakum: major
---

`check` no longer excuses a `.yarnrc.yml` edit riding in a version commit as one of `version`'s own writes: `version` never writes that file, so the edit now counts as a change to the package whose directory holds it and needs covering intent like any other change; with change files alone, `check --strict` refuses it without a bump file.
