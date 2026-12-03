---
oakum: major
---

The npm package ships the binary in a per-platform package (`@oakoss/oakum-linux-x64` and the like) instead of downloading it from the GitHub release in `postinstall`, so installing from npm needs only the registry and no `--allow-build` approval. `init` and `migrate` print `pnpm add -D @oakoss/oakum@<version>`, and the printed npm workflow drops its `pnpm exec oakum --version` step. A repository that exempts oakum from pnpm's `minimumReleaseAge` needs `'@oakoss/oakum-*'` in `minimumReleaseAgeExclude` beside `'@oakoss/oakum'`, or the install fails on the platform package. An install that omits optional dependencies gets no binary, and `oakum` then exits 1 naming the missing package. The `allowBuilds` entry for `@oakoss/oakum` is no longer needed. When a signal kills oakum, `oakum` from npm exits with 128 plus the signal's number, as a shell reports it, where 0.12.1 exited 0.
