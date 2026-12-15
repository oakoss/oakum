---
oakum: major
---

A Cargo workspace member listed by name in `[workspace] members` whose directory is a symlink to nothing (a link through a regular file included), or that is a file rather than a directory, is now refused (exit 1) by every command that discovers the workspace, naming the link and each hop, where cargo left it out and the run went on without that package. One oakum cannot follow either, such as a symlink loop or an absolute link to nothing, is unverified (exit 2). A member a glob such as `crates/*` matches is not checked: oakum does not expand cargo's globs.
