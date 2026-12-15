---
oakum: major
---

### Changed

A symlink loop (or a chain of more than 40 links), a link out of the repository, or an absolute link oakum does not follow is now refused (exit 1) naming the link and what to change, as a link to nothing is, where it read as unverified (exit 2). `status` lists it as blocked and exits 0 where `version` needs the file, and the changelog of a package the plan does not release is no finding. This covers the config, bump files, the install-pin files and directories, workspace discovery (root and member manifests, member directories, `pnpm-workspace.yaml`), templates, `--notes-file`, changelogs, extra files and lockfiles. An absolute link to a file inside the repository still works at `.changeset/_config.toml`, a template or `--notes-file`, a `[workspace] members` directory, and `pnpm-workspace.yaml`. A permission or I/O error stays unverified (exit 2).
