#!/usr/bin/env bash
# Packs the release build for <target> into <dir> as dist laid it out
# (ADR-0042): `oakum-<target>.tar.xz` holding `oakum-<target>/`, or a flat
# `oakum-<target>.zip` on Windows, beside its `.sha256`. Reads the binary from
# `target/<target>/release/`.
#
# Usage: scripts/release-archive.sh <target> <dir> [<glibc>]
#   <glibc>: the build host's glibc as major.minor, for a gnu target.
set -euo pipefail

target=${1:?usage: release-archive.sh <target> <dir> [<glibc>]}
dir=${2:?usage: release-archive.sh <target> <dir> [<glibc>]}
glibc=${3:-}
root="$(cd "$(dirname "$0")/.." && pwd)"
name="oakum-$target"

case $target in
*-windows-*) exe=oakum.exe archive="$name.zip" ;;
*) exe=oakum archive="$name.tar.xz" ;;
esac
case $target in
*-linux-gnu)
  [[ $glibc =~ ^[1-9][0-9]*\.(0|[1-9][0-9]*)$ ]] ||
    { echo "release-archive: $target needs the build host's glibc as major.minor, not '$glibc'" >&2; exit 1; }
  ;;
esac

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/$name"
cp "$root/target/$target/release/$exe" "$root/crates/oakum/CHANGELOG.md" "$root/LICENSE" \
  "$root/README.md" "$root/crates/oakum/schema.json" "$stage/$name/"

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

if command -v sha256sum >/dev/null; then
  sum=$(sha256sum "$dir/$archive" | cut -d' ' -f1)
else
  sum=$(shasum -a 256 "$dir/$archive" | cut -d' ' -f1)
fi
[[ $sum =~ ^[0-9a-f]{64}$ ]] || { echo "release-archive: no sha256 for $archive" >&2; exit 1; }
printf '%s *%s\n\n' "$sum" "$archive" >"$dir/$archive.sha256"

# dist's global build reads the archive's checksum and the build host's glibc
# from this file, for the installers' checksums and glibc floor; it goes with
# the installers (okm-orpr.6).
id="$name-exe-oakum"
system="build:local:$target"
if [ -n "$glibc" ]; then
  environment=$(jq -n --argjson major "${glibc%%.*}" --argjson series "${glibc#*.}" \
    '{linux: {glibc_version: {major: $major, series: $series}}}')
  linkage='{"system": [{"path": "libc.so.6"}]}'
else
  environment='"indeterminate"'
  linkage='{}'
fi
# The executable's path and the checksum file are the plan's: dist lists a
# second executable when the path disagrees, and can drop `checksum` when it
# is missing.
jq -n --arg archive "$archive" --arg target "$target" --arg sum "$sum" --arg id "$id" \
  --arg exe "$exe" --arg system "$system" --argjson environment "$environment" \
  --argjson linkage "$linkage" '{
  artifacts: {($archive): {name: $archive, kind: "executable-zip", target_triples: [$target],
    checksum: ($archive + ".sha256"), checksums: {sha256: $sum}, assets: [{id: $id, name: "oakum", path: $exe, kind: "executable"}]}},
  assets: {($id): ({id: $id, name: "oakum", system: $system, target_triples: [$target]}
    + (if $linkage == {} then {} else {linkage: $linkage} end))},
  systems: {($system): {id: $system, build_environment: $environment}}
}' >"$dir/$target-dist-manifest.json"
