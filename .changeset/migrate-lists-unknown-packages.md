---
oakum: minor
---

### Added

`oakum migrate` now lists, under "remaining", each converted bump file that names a package the workspace lacks, named where it was written (a bumpy file as `.changeset/<name>`), ahead of the note headings `check --strict` reaches after it. A project pnpm lists with no `version` is asked for one, as `check` asks; any other name is to check, or to delete from the file. Before, the package was named only before the pending writes, so a reader working through the remaining steps missed what `check --strict` refuses first.
