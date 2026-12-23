# Publishing after the tag

`oakum release` stops at the tag and the GitHub release it creates ([ADR-0011](../decisions/0011-stop-at-the-tag.md)). Building binaries and publishing them is a workflow that reacts to the tag, and oakum checks that one exists: `release` reports a tag whose downstream workflow it could not confirm as `unverified`.

Two routes lead from the tag to the registries.

## Route 1: cargo-dist

[cargo-dist](https://axodotdev.github.io/cargo-dist/) generates a release workflow from `dist-workspace.toml`: it builds every target, packs archives and checksums, and publishes installers and a Homebrew formula. It is the least to maintain, and oakum recognises its workflows.

Have it upload into the release oakum created rather than creating its own: oakum creates the release so its notes are oakum's changelog section. In the generated `host` job, upload when `gh release view` finds the tag and create only when it does not. A hand-edited workflow needs `allow-dirty = ["ci"]` in `dist-workspace.toml`: without it `dist plan` refuses the file as out of date.

## Route 2: own the workflow

oakum's own release workflow, [`release.yml`](../../.github/workflows/release.yml), started from cargo-dist's and is maintained by hand; since 0.17.0 it runs no cargo-dist at all ([ADR-0042](../decisions/0042-own-the-release-pipeline.md)). Its releases carry no shell or PowerShell installer: install oakum with `brew install oakoss/tap/oakum`, `pnpm add -D @oakoss/oakum@<version>` (or npm), `cargo install oakum` or `cargo binstall oakum`, mise's `github:oakoss/oakum` backend, or taiki-e/install-action. Its `plan` job reads the version from the tag, refusing one that is not `crates/oakum`'s version ([`scripts/release-version.sh`](../../scripts/release-version.sh)), and a version with a `-` before any `+` build metadata is a prerelease, which publishes no package. Each recipe below is the step that publishes one channel there.

### Archives

The `build-local-artifacts` job builds each target on its own runner, the list in its matrix, and packs it with [`scripts/release-archive.sh`](../../scripts/release-archive.sh): a `.tar.xz` holding `oakum-<target>/`, or a flat `.zip` on Windows, beside its `.sha256`:

```sh
rustup target add "$TARGET"
cargo install cargo-auditable --version 0.7.8 --locked
cargo auditable build --release --locked -p oakum --target "$TARGET"
scripts/release-archive.sh "$TARGET" target/distrib
```

`cargo auditable` embeds the dependency tree, which `cargo audit bin` reads back. The Windows builds, x64 and arm64, set `RUSTFLAGS=-C target-feature=+crt-static`, so `oakum.exe` does not need the Visual C++ redistributable, and the job refuses a build that imports it; the job also refuses a musl build that is not statically linked (`static-pie linked` on x86_64, `statically linked` on aarch64). On a tag, [`actions/attest`](https://github.com/actions/attest) signs each archive's provenance. Check it:

```sh
gh release download v<version> -p 'oakum-x86_64-unknown-linux-musl.tar.xz'
gh attestation verify oakum-x86_64-unknown-linux-musl.tar.xz --repo oakoss/oakum
```

### Source archive and checksums

[`scripts/release-source.sh`](../../scripts/release-source.sh) writes what spans every target, once the archives are in: `source.tar.gz`, the tagged commit's tracked files under `oakum-<version>/`, with its `.sha256`, and `sha256.sum`, every archive's line and the source's, sorted by name:

```sh
scripts/release-source.sh "$VERSION" target/distrib
```

Check a release's sums against its files:

```sh
gh release download v<version> -D sums
(cd sums && sha256sum -c sha256.sum)
```

### Homebrew

[`scripts/homebrew-formula.sh`](../../scripts/homebrew-formula.sh) renders the formula from the archives' `.sha256` files, so its checksums are the release's. The global build job writes it beside the archives, with `VERSION` read from the tag:

```sh
scripts/homebrew-formula.sh "$VERSION" target/distrib > target/distrib/oakum.rb
ruby -c target/distrib/oakum.rb
```

The `publish-homebrew-formula` job commits it to the tap as `Formula/oakum.rb`, authenticated with a short-lived GitHub App token scoped to the tap rather than a personal access token.

Check a release's formula against its archives (from the first release after 0.15.1, whose formula cargo-dist wrote):

```sh
gh release download v<version> -p 'oakum.rb' -p '*.sha256' -D formula-check
scripts/homebrew-formula.sh <version> formula-check | diff - formula-check/oakum.rb
```

No output means the published formula is the one the archives produce.

### The asset contract

[`scripts/release-assets.sh`](../../scripts/release-assets.sh) checks a directory of release assets against [`scripts/release-assets.txt`](../../scripts/release-assets.txt) before anything is uploaded: every pinned asset is present, each archive holds the layout Homebrew and npm unpack, and every checksum matches. Run it on a release:

```sh
gh release download v<version> -D assets
scripts/release-assets.sh assets
```

### The release body

The `host` job uploads every asset into the release `oakum release` created and leaves its body, the version's changelog section, as written. Only when that release is missing does it create one, with the same section read from `crates/oakum/CHANGELOG.md`.

## Which release is Latest

GitHub marks one release per repository Latest, and `releases/latest/download/…` URLs follow it. A release oakum creates takes Latest only when no release holds it or the holder is an earlier version of the same package, and never as a prerelease. For a stable release, when another package's release holds it, or a tag oakum cannot attribute to a package, `release` leaves it there and says so on stderr; when it could not read which release is Latest, it creates the release without taking Latest and says that instead. It prints nothing about Latest for a prerelease, or when the same package already holds Latest at the same or a newer version.

No config key changes this. In a repository with several packages, run `gh release edit <tag> --latest` once on a release of the package whose downloads people follow, and later stable releases of that package keep it.
