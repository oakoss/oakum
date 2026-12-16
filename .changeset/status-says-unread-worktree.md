---
oakum: patch
---

### Fixed

When `git status` cannot list the working tree, `status` now says so (`unverified: the working tree could not be checked, …`) instead of calling a package covered only by an uncommitted bump file uncovered with no reason given. `check` already said it.
