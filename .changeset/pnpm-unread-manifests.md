---
oakum: major
---

A pnpm workspace project whose manifest is a `package.json5` or `package.yaml`, which oakum does not read, is now named rather than skipped. pnpm lists such a project with no name or version, so a change that has to travel up the npm graph past it, from an unversioned package or a `pnpm-lock.yaml` entry, could miss the packages above it: with `cli` taking a `package.yaml` project that takes `mid`, a lockfile change below `mid` released nothing and `check --strict` passed. Such a change is now unverified, naming the manifest, whatever scope the commit gives: a lockfile change exits 2 in `check`, `status`, `version` and `generate`, and a change to an unversioned package exits 2 in `check` and `generate` while `status` reports its coverage as not checked; converting it to `package.json` lets oakum follow it. A change to a versioned package's own files is unaffected.
