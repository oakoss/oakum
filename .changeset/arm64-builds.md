---
oakum: minor
---

Releases now include Windows ARM64 (`oakum-aarch64-pc-windows-msvc.zip`) and Linux ARM64 musl (`oakum-aarch64-unknown-linux-musl.tar.xz`) archives. On npm, Windows on ARM64 installs the new `@oakoss/oakum-win32-arm64` with a native build instead of running the x64 one under emulation, and `@oakoss/oakum-linux-arm64` now carries the static musl build, which runs on any Linux arm64 libc, Alpine included, where it used to need glibc.
