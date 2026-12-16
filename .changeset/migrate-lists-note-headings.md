---
oakum: minor
---

### Added

`oakum migrate` now lists, under "remaining", each converted note whose heading `check --strict` would report: one at a changelog section's level (`##`, `###`) that would split the section it lands in, or one with nothing under it. It names the file, the heading and the fix in `check`'s own words, and leaves the note as converted.
