# Own oakum's release pipeline instead of generating it with cargo-dist

- Status: accepted
- Date: 2026-12-04
- Deciders: Jace Babin

## Context and Problem Statement

[ADR-0021](0021-distribute-through-three-channels.md) chose to have cargo-dist generate the release, "rather than hand-built". Since then most of what ships has moved out of what cargo-dist generates:

- **npm:** oakum publishes per-platform packages itself ([ADR-0041](0041-ship-npm-binaries-in-platform-packages.md)).
- **crates.io:** the `publish-crates-io` job is hand-added.
- **Hosting:** the `host` job uploads into the release `oakum release` created, and creates one only when the tag has none.
- **Homebrew:** the formula is pushed with an App token.

`dist-workspace.toml` keeps those edits alive with `allow-dirty = ["ci"]` and a comment describing a regenerate, reformat and re-apply routine for `release.yml`. What cargo-dist still does for oakum (v0.34.0):

- plans the build matrix from the tag;
- builds each target with `cargo-auditable` on native runners: `macos-15` (arm64), `macos-15-intel`, `ubuntu-22.04-arm`, `ubuntu-22.04` and `windows-2022`, read from release run 47415657060;
- packs the archives and their checksums;
- attests provenance;
- writes the Homebrew formula;
- generates the shell and PowerShell installers and `dist-manifest.json`.

Should oakum keep a generated pipeline it mostly overrides, or own the pipeline outright?

This is about oakum's own release workflow, not the tool. [ADR-0011](0011-stop-at-the-tag.md) stands: `oakum release` stops at the tag and the GitHub release. It names cargo-dist as what reacts to the tag, and the option it rejects, owning the pipeline through artifact publication, is about the oakum tool, not this repository's CI. [ADR-0012](0012-scope-v0-to-version-math-and-the-github-layer.md) stands too: building and distributing binaries does not become an oakum command, and under [ADR-0013](0013-no-plugin-runtime.md) not a plugin either.

## Decision Drivers

- `release.yml` can be changed as a plain workflow, without a regeneration routine to undo and re-apply
- Every channel keeps working: Homebrew, npm, crates.io, `cargo binstall`, mise's `github:oakoss/oakum`, and `taiki-e/install-action`. The last three read the GitHub release's asset names.
- A broken release build shows up on a pull request, not mid-release: with `pr-run-mode = "skip"`, `release.yml` runs only on a tag today
- Each step can be reverted on its own
- No new oakum feature, command or config key

## Considered Options

- **Keep cargo-dist generating `release.yml`**, with the hand edits re-applied after each regeneration
- **Own `release.yml`, keep cargo-dist as a build tool**: stop regenerating, but still call `dist build`
- **Replace cargo-dist in oakum's release workflow**: a plain workflow builds, packs, attests and publishes, and cargo-dist goes

## Decision Outcome

Chosen option: **replace cargo-dist in oakum's release workflow**, reached through the second option as its first step. Each step is a pull request proven by a build on that pull request and a dry run on a throwaway tag that publishes nothing. The Homebrew step and the cutover also wait for a real release.

The steps, in order:

1. Own `release.yml` as written; drop `allow-dirty`
2. Own the Homebrew formula
3. Own the build matrix and the archives
4. Remove cargo-dist

`dist-workspace.toml` stays until the last step, so any earlier step reverts to cargo-dist with one commit.

**Amended 2026-12-05 (`okm-orpr.2`):** two parts of step 1 could not be done as written. `allow-dirty = ["ci"]` stays until cargo-dist goes: without it, dist 0.34.0's `dist plan` exits 255 and refuses `release.yml` as out of date (measured). And no step is proven on a throwaway tag, since the trigger matches any tag holding `x.y.z` and such a tag is a release run. A step is proven by the pull-request build instead, which builds every archive, checks them with `scripts/release-assets.sh` and skips host and every publish job; what only a release exercises waits for one.

**Done 2026-12-06 (`okm-orpr.6`, 0.17.0):** cargo-dist is removed after 0.16.0, the first release built by the owned archive build and formula, passed every check in [Publishing after the tag](../guide/publishing.md). `dist-workspace.toml`, its Renovate managers and Cargo's `dist` profile are gone. The tag check in `plan` replaces `dist plan`; `scripts/release-source.sh` writes `source.tar.gz` (`git archive` under `oakum-<version>/`) and `sha256.sum`, both matching what dist published for v0.16.0 file for file; `host` uploads with `gh` and leaves the body `oakum release` wrote, without dist's install notes. The installers and `dist-manifest.json` are no longer published, and `release.yml`'s matrix is the one list of release targets.

**ARM64 2026-12-07 (`okm-orpr.7`):** the matrix adds `aarch64-unknown-linux-musl` on `ubuntu-22.04-arm` and `aarch64-pc-windows-msvc` on `windows-11-arm`, and the asset contract pins their archives. [ADR-0041](0041-ship-npm-binaries-in-platform-packages.md)'s amendment says which npm packages carry them.

### The asset contract

The release assets stay the ones v0.15.0 published, pinned by a test that lists the assets and unpacks each archive:

- **Archives:** `oakum-<target>.tar.xz` for macOS and Linux, holding one top-level `oakum-<target>/` directory. `oakum-x86_64-pc-windows-msvc.zip` for Windows, holding its files at the root. Both hold the binary, `LICENSE`, `README.md`, `CHANGELOG.md` and `schema.json`.
- **Targets:** the same six. The Linux x64 musl build stays `static-pie` ([ADR-0041](0041-ship-npm-binaries-in-platform-packages.md)).
- **Checksums:** an `<archive>.sha256` per archive and a combined `sha256.sum`, each line `<sha256> *<name>`, each file ending in a blank line.
- **Source:** `source.tar.gz` and its `.sha256`.
- **Provenance:** GitHub artifact attestations for every archive.
- **Homebrew:** the `oakum.rb` formula, published to `oakoss/homebrew-tap`.

`oakum-installer.sh`, `oakum-installer.ps1` and `dist-manifest.json` are dropped at the cutover. Summed over the 36 releases with assets on 2026-12-04, each has exactly 56 downloads, the same as `source.tar.gz` and close to the retired `oakum-npm-package.tar.gz` (52). Four unrelated assets at one count reads as a crawler fetching each asset, not as an install path in use. The binary archives spread from 41 (macOS x64) to about 5,900 (Linux x64 glibc). The README names the shell installer once ("Homebrew and the shell installer fetch from the GitHub release") and calls the channels "one cargo-dist build"; the cutover edits both. A curl-pipe-sh installer of oakum's own, about 150 lines of POSIX `sh` and 80 of PowerShell plus a CI job on three operating systems, is reopened only if a user asks.

### Consequences

- Good, because `release.yml` is edited like any other workflow, and the `allow-dirty` routine goes
- Good, because the archives build on pull requests, so a broken release build is found before a tag
- Good, because owning the matrix allows targets cargo-dist could not build here: Windows ARM64 (dropped for a cargo-xwin bug) and Linux ARM64 with musl (Alpine ARM64 gets no binary today), on GitHub's native ARM runners
- Bad, because the archive layout, the checksum format and the Homebrew formula become code oakum maintains, and the formula's only test is `brew audit` on the tap
- Bad, because removing the installers breaks any `curl … | sh` line that uses them. The cutover's changelog note names the replacement channels, and its bump file is `major` (a minor below 1.0.0)
- Neutral, because `check`'s handoff look reads oakum's own `release.yml` as tag-triggered whoever wrote it (`cli/handoff.rs` checks a tag push before dist's first-line header, which matters only for dist's dispatch mode). The header recognition keeps its tests for users, and what `check` reports for the owned workflow is measured before the cutover
- Neutral, because linesmith and claude-plugins keep cargo-dist. Whether they share oakum's pipeline is a later decision.

### Confirmation

Each step's pull-request build passes, and the asset test passes unchanged from step 1 to the cutover. Revisit if keeping the archive contract costs more than the regeneration routine did.

## More Information

- Supersedes [ADR-0021](0021-distribute-through-three-channels.md)'s "generated by cargo-dist rather than hand-built". Its three channels and the shim-surface rule stand.
- [ADR-0011](0011-stop-at-the-tag.md) and [ADR-0012](0012-scope-v0-to-version-math-and-the-github-layer.md) still describe oakum the tool: it stops at the tag, and users keep whatever reacts to their tags, cargo-dist included.
- `docs/guide/publishing.md` grows one recipe per step, landing with the step that proves it, and keeps cargo-dist as a documented route for users.
- Work is tracked under `okm-orpr`.
