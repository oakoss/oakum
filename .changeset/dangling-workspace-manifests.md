---
oakum: major
---

A `Cargo.toml`, `pnpm-workspace.yaml`, or root `package.json` that is a symlink to nothing is now refused (exit 1) by every command that discovers the workspace, naming the link and each hop of its chain, from the root or a subdirectory. It read as "no Cargo.toml or package.json found; nothing to discover", or for `pnpm-workspace.yaml` as "pnpm list reported no versioned packages". Under a `pnpm-workspace.yaml`, a dangling `package.json` is one package and is handled as before. A symlink loop, or an absolute or out-of-repository link to a missing target, at one of these files is now unverified (exit 2) where it read as nothing to discover (exit 1).

A Cargo workspace member whose `Cargo.toml` links to nothing is named the same way, where cargo's own message named only a failed read; `version` exits 1 on it, where it exited 2. One whose `Cargo.toml` is a symlink loop, or an absolute or out-of-repository link to a missing target, is now unverified (exit 2) naming the link, where `check` and `status` passed on cargo's message with exit 1.

A `.changeset/_config.toml` or `.changeset` that links to nothing is named in every command, `init` included, where it said "failed to resolve … No such file or directory". The exit stays 1.
