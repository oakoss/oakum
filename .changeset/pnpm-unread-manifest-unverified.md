---
oakum: major
---

### Changed

A pnpm `package.json` that cannot be read for its permissions (the file, a directory above it, or the file a link to it names) now reads as unverified (exit 2), where oakum printed pnpm's `ERR_PNPM_PACKAGE_MANIFEST_IO_ERROR` and exited 1: the look did not finish, as the same fault at a Cargo member manifest already reads. pnpm names no path, so oakum lists each `package.json` and directory in the workspace it could not read, the one pnpm stopped on among them.
