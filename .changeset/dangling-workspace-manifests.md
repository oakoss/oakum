---
oakum: major
---

A `Cargo.toml`, `pnpm-workspace.yaml`, or `package.json` that is a symlink to nothing is now refused (exit 1) by every command that discovers the workspace, naming the link and each hop of its chain, from the root or a subdirectory. It read as "no Cargo.toml or package.json found; nothing to discover", or for `pnpm-workspace.yaml` as "pnpm list reported no versioned packages". A dangling `package.json` that a `pnpm-workspace.yaml` at the root or above it lists as a package is handled as before. A symlink loop, or an absolute or out-of-repository link to a missing target, at one of these files is now unverified (exit 2) where it read as nothing to discover (exit 1).

A Cargo workspace member whose `Cargo.toml` links to nothing is named the same way, where cargo's own message named only a failed read; `version` exits 1 on it, where it exited 2. One whose `Cargo.toml` is a symlink loop, or an absolute or out-of-repository link to a missing target, is now unverified (exit 2) naming the link, where `check` and `status` passed on cargo's message with exit 1. A root or member `Cargo.toml` that cargo could not open, such as one without read permission, is unverified (exit 2) too, where cargo's message exited 1.

A `.changeset/_config.toml` or `.changeset` that links to nothing is named in every command, `init` included, where it said "failed to resolve … No such file or directory". The exit stays 1. One that is a symlink loop or a link out of the repository is now unverified (exit 2), where it exited 1; `init` and `migrate`, which first look in `.changeset` for unfinished writes, still exit 1 on a `.changeset` that loops.

A link whose path runs through a regular file is a link to nothing: at these files, and at a workflow file under `.github/workflows` where oakum looks for its install pin, it is refused (exit 1) naming the link, where it read as unverified (exit 2).
