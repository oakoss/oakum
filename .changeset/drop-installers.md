---
oakum: major
---

Releases no longer publish the shell and PowerShell installers (`oakum-installer.sh`, `oakum-installer.ps1`) or `dist-manifest.json`, so a `curl … | sh` install from a release fails from 0.17.0 on. Install with `brew install oakoss/tap/oakum`, `pnpm add -D @oakoss/oakum@<version>` (or npm), `cargo install oakum` or `cargo binstall oakum`, mise's `github:oakoss/oakum` backend, or taiki-e/install-action, all of which read the same release archives or registries. A release's notes are its changelog section alone, without cargo-dist's install instructions. The archives, their `.sha256` files, `sha256.sum`, `source.tar.gz` and the Homebrew formula are unchanged.
