# Publishing after the tag

`oakum release` stops at the tag and the GitHub release it creates ([ADR-0011](../decisions/0011-stop-at-the-tag.md)). Building binaries and publishing them is a workflow that reacts to the tag, and oakum checks that one exists: `release` reports a tag whose downstream workflow it could not confirm as `unverified`.

Two routes lead from the tag to the registries.

## Route 1: cargo-dist

[cargo-dist](https://axodotdev.github.io/cargo-dist/) generates a release workflow from `dist-workspace.toml`: it builds every target, packs archives and checksums, and publishes installers and a Homebrew formula. It is the least to maintain, and oakum recognises its workflows.

Have it upload into the release oakum created rather than creating its own: oakum creates the release so its notes are oakum's changelog section. In the generated `host` job, upload when `gh release view` finds the tag and create only when it does not. A hand-edited workflow needs `allow-dirty = ["ci"]` in `dist-workspace.toml`: without it `dist plan` refuses the file as out of date.

## Route 2: own the workflow

oakum's own release workflow, [`release.yml`](../../.github/workflows/release.yml), started from cargo-dist's and is maintained by hand ([ADR-0042](../decisions/0042-own-the-release-pipeline.md)). Each recipe below is the step that publishes one channel there.

### Homebrew

[`scripts/homebrew-formula.sh`](../../scripts/homebrew-formula.sh) renders the formula from the archives' `.sha256` files, so its checksums are the release's. The global build job writes it beside the archives:

```yaml
- name: Write the Homebrew formula
  env:
    VERSION: ${{ fromJson(needs.plan.outputs.val).releases[0].app_version }}
  run: |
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

[`scripts/release-assets.sh`](../../scripts/release-assets.sh) checks a directory of release assets against [`scripts/release-assets.txt`](../../scripts/release-assets.txt) before anything is uploaded: every pinned asset is present, each archive holds the layout installers unpack, and every checksum matches. Run it on a release:

```sh
gh release download v<version> -D assets
scripts/release-assets.sh assets
```
