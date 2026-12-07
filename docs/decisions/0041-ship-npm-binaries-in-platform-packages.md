# Ship the npm binary in per-platform packages

- Status: accepted
- Date: 2026-12-03
- Deciders: Jace Babin

## Context and Problem Statement

[ADR-0021](0021-distribute-through-three-channels.md) made `@oakoss/oakum` a fetcher: cargo-dist's npm installer, whose `postinstall` downloads the platform binary from the GitHub release. That gives the npm channel two origins at install time, and the download has one URL and no retry. cargo-dist v0.34.0, the latest release, still carries `// FIXME: implement NPM installer handling of fallback download URLs` in its `binary.js` template (read 2026-12-03). On 2026-11-30 claude-plugins' CI failed `pnpm install` when that download got HTTP 618 from `release-assets.githubusercontent.com`; a rerun passed (CPL-498, reported by that repository).

The script also costs every consumer a step. pnpm 10 and later skip unapproved install scripts, so the install command needs `--allow-build` and the repository an `allowBuilds` entry, and pnpm 11 and later fail the install without it. The workflow `init` prints installs with `--ignore-scripts`, so the binary arrived on the first `pnpm exec oakum` instead.

How should the npm channel deliver the binary?

## Decision Drivers

- Installing from npm should need only the npm registry, through the same lockfile and cache as every other dependency
- No install script: nothing for pnpm to approve, nothing for `--ignore-scripts` to skip
- Every host the fetcher served keeps working, including glibc older than the gnu build needs and Windows on ARM64
- The version stays in lockstep with the other channels, and the exact `@oakoss/oakum` pin stays the one install pin ([ADR-0038](0038-the-install-pin-is-the-version.md))
- [ADR-0018](0018-own-the-plan-engine.md) still holds: nothing that computes a version moves into JavaScript

## Considered Options

- **Keep the fetcher**, and patch retries into cargo-dist's generated script
- **Per-platform packages**: one npm package per platform carrying its binary, listed as exact-version `optionalDependencies` of `@oakoss/oakum`, with a launcher that runs the installed one
- **One bundle** carrying every platform's binary

## Decision Outcome

Chosen option: **per-platform packages**, the shape Biome, oxlint, turbo, esbuild and git-cliff ship (each lists platform packages in `optionalDependencies`, read with `npm view` on 2026-12-03). It removes the second origin and the install script together; retries would keep both. A bundle downloads every platform's binary on every install.

cargo-dist has no option for this, so oakum owns the npm channel: `npm/build.mjs` repackages the archives cargo-dist builds, and the `publish-npm` job in `release.yml` publishes them with `npm/publish.mjs`. cargo-dist keeps building, attesting and hosting the archives, and keeps the shell, PowerShell and Homebrew installers.

### The packages

`npm/platforms.json` is the one table: the build, the launcher and a test that every `targets` entry in `dist-workspace.toml` is packaged or excluded all read it.

| Package | Archive | Serves |
|---|---|---|
| `@oakoss/oakum-darwin-arm64` | `aarch64-apple-darwin` | macOS arm64 |
| `@oakoss/oakum-darwin-x64` | `x86_64-apple-darwin` | macOS x64 |
| `@oakoss/oakum-linux-x64` | `x86_64-unknown-linux-musl` | Linux x64, any libc |
| `@oakoss/oakum-linux-arm64` | `aarch64-unknown-linux-gnu` | Linux arm64, glibc |
| `@oakoss/oakum-win32-x64` | `x86_64-pc-windows-msvc` | Windows x64 and arm64 |

*Amended 2026-12-07 (`okm-orpr.7`):* the release workflow builds `aarch64-unknown-linux-musl` and `aarch64-pc-windows-msvc` now that oakum owns its matrix ([ADR-0042](0042-own-the-release-pipeline.md)). `@oakoss/oakum-linux-arm64` ships the static musl build for any libc, as linux-x64 does, and drops its `libc` field, so Alpine arm64 gets a binary; the gnu arm64 archive stays for Homebrew and the release. `@oakoss/oakum-win32-arm64` ships the native arm64 build, and `@oakoss/oakum-win32-x64` serves x64 alone. The two bullets below on Windows arm64 and Linux arm64 describe the table above, before the amendment.

- **Linux x64 ships the static musl build only.** The fetcher used the gnu build where glibc was at least 2.35 (its `glibcMinimum`) and fell back to static musl below that. Measured 2026-12-03 on the v0.12.1 archives: the gnu build fails on Debian 11 (glibc 2.31) with ``version `GLIBC_2.32' not found``; the musl build is `static-pie linked`, runs on Rocky 8 (glibc 2.28), Debian 11, Ubuntu 24.04 and Alpine, and reaches GitHub over TLS in `init` on Rocky 8 and Alpine. One build serves every host the fetcher did, with no libc detection. The gnu archive stays for the other channels.
- **Names say the host, not the build.** pnpm 12.16.1 skipped a package named `…-linux-x64-musl` on glibc, logging `"libc":["musl"]` that its manifest did not declare, so a toolchain word in a name changes what installs.
- **Windows on ARM64 runs the x64 build**, as the fetcher's `aarch64-pc-windows-msvc` entry did: the win32 package declares `cpu: ["x64", "arm64"]`.
- **Linux arm64 declares `libc: ["glibc"]`.** No musl arm64 build exists, which the fetcher could not serve either; npm 11.20.0 and pnpm 12.16.1 both skip the package on Alpine arm64, and the launcher names it.

### The launcher and the publish order

`@oakoss/oakum`'s `bin` is a Node launcher that resolves the package for `process.platform`-`process.arch`, runs its binary, and exits with the binary's code, or with 128 plus the signal's number when a signal killed it, the status a shell reports. It does not re-raise the signal: SIGUSR1 would start Node's inspector on 127.0.0.1:9229 (measured, 5 of 5 runs on Node 26.13.0) and Node ignores SIGPIPE. A missing package is an error that names it and exits 1: an install that omitted optional dependencies is not a success. Node stays on the path of every invocation, as with the fetcher's `run-oakum.js`.

`publish.mjs` publishes the platform packages first and `@oakoss/oakum` last, stopping at the first failure, so the main package never names a version that is not on the registry. A version the registry already has is skipped so a rerun can finish; a registry that cannot be asked stops the run, since `npm view` exits 1 for both a missing version and an unreachable registry and only its JSON error code tells them apart. A half-published release is stopped and reported, never rolled back ([ADR-0011](0011-stop-at-the-tag.md)).

### Consequences

- Good, because an npm install needs only the registry, and a registry mirror serves oakum like any other package
- Good, because `--allow-build` and `allowBuilds` go away; `init` and `migrate` print `pnpm add -D @oakoss/oakum@<version>`, and the printed workflow drops its `pnpm exec oakum --version` step, which existed to fetch the binary before a token was held
- Good, because a leftover `allowBuilds` entry for `@oakoss/oakum` is harmless: pnpm 12.16.1 installed with it present
- Bad, because the npm channel is now code oakum maintains, not cargo-dist's, and each new platform package needs a first publish and a trusted publisher before a release can publish it
- Bad, because a release can half-succeed in one more way: some platform packages published and `@oakoss/oakum` not
- Neutral, because a lockfile lists all five platform packages; each host downloads only its own. A lockfile written on macOS installs the right package on Linux: with `@biomejs/biome@2.6.10`, which ships the same way, a macOS `package-lock.json` and `pnpm-lock.yaml` listed all ten platform packages, and `npm ci` and `pnpm install --frozen-lockfile` on Linux x64 installed `cli-linux-x64` and ran it (measured 2026-12-03: lockfiles written by npm 11.20.0 and pnpm 12.16.1, installed by npm 10.9.9 and pnpm 12.16.1)

## More Information

- Supersedes [ADR-0021](0021-distribute-through-three-channels.md)'s "the npm package is a fetcher, not a bundle". Its three channels and the shim-surface rule stand.
- Supersedes [ADR-0038](0038-the-install-pin-is-the-version.md)'s amendments on the npm pin advice (`--allow-build`), on the printed workflow fetching the binary in a `pnpm exec oakum --version` step before a token is held, and on a bare name exempting oakum from pnpm's release-age gate: the platform packages need `'@oakoss/oakum-*'` too, or pnpm 10, 11 and 12 fail the install with `ERR_PNPM_NO_MATURE_MATCHING_VERSION` (measured 2026-12-03 on `@biomejs/biome`, which ships the same way).
- [cargo-dist's npm installer](../research/cargo-dist-npm-installer.md) — what the fetcher shipped
