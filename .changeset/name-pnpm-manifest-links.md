---
oakum: patch
---

### Fixed

A pnpm `package.json` that is a symlink loop or a link through a regular file, at the workspace root or a member, is now refused naming the link and what to change, where oakum printed pnpm's `ERR_PNPM_CLI_PREFIX_IO_ERROR` or `ERR_PNPM_PACKAGE_MANIFEST_IO_ERROR`. A member's `package.json` that is an absolute link to nothing is named beside "not in the workspace", as a relative one already was.
