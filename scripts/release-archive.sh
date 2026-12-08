#!/usr/bin/env bash
# Packs the release build for <target> into <dir> (ADR-0042):
# `oakum-<target>.tar.xz` holding `oakum-<target>/`, or a flat
# `oakum-<target>.zip` on Windows, beside its `.sha256`. Reads the binary from
# `target/<target>/release/`.
#
# Usage: scripts/release-archive.sh <target> <dir>
set -euo pipefail

target=${1:?usage: release-archive.sh <target> <dir>}
dir=${2:?usage: release-archive.sh <target> <dir>}
root="$(cd "$(dirname "$0")/.." && pwd)"
name="oakum-$target"

case $target in
*-windows-*) exe=oakum.exe archive="$name.zip" ;;
*) exe=oakum archive="$name.tar.xz" ;;
esac

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/$name"
cp "$root/target/$target/release/$exe" "$root/crates/oakum/CHANGELOG.md" "$root/LICENSE" \
  "$root/README.md" "$root/crates/oakum/schema.json" "$stage/$name/"
mkdir "$stage/$name/schemas"
cp "$root"/crates/oakum/schemas/*.json "$stage/$name/schemas/"

mkdir -p "$dir"
dir="$(cd "$dir" && pwd)"
rm -f "$dir/$archive"
case $archive in
*.zip)
  # The Windows runners carry 7-Zip and no `zip`.
  if command -v 7z >/dev/null; then
    (cd "$stage/$name" && 7z a -tzip -bd "$dir/$archive" . >/dev/null)
  else
    (cd "$stage/$name" && zip -q -r "$dir/$archive" .)
  fi
  ;;
# macOS tar would otherwise add a `._` member per file (COPYFILE_DISABLE) and
# store each file's extended attributes (--no-xattrs).
*) (cd "$stage" && COPYFILE_DISABLE=1 tar --no-xattrs -cJf "$dir/$archive" "$name") ;;
esac

"$root/scripts/release-sha256.sh" "$dir/$archive"
