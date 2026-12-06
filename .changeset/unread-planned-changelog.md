---
oakum: major
---

A package the plan bumps whose `CHANGELOG.md` cannot be read (a directory, not UTF-8, a dangling or escaping symlink) now leaves `status` and `version` unverified (exit 2), naming the file, whether or not the package is tagged. `status` used to clear such a plan when the changelog did not decide whether the version was set by hand, though `version` then refused it at the write (exit 1); `version` now stops before writing anything. A changelog symlink that leads out of the repository is named as one where those reads fail, not as cap-std's "a path led outside of the filesystem".
