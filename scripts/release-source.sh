#!/usr/bin/env bash
# Writes the release's source archive and sum file into <dir> (ADR-0042):
# `source.tar.gz`, HEAD's tracked files under `oakum-<version>/`, with its
# `.sha256`, then `sha256.sum`, every archive's line and the source's, sorted
# by name. Run after every target's archive is in <dir>.
#
# Usage: scripts/release-source.sh <version> <dir>
set -euo pipefail

version=${1:?usage: release-source.sh <version> <dir>}
dir=${2:?usage: release-source.sh <version> <dir>}
here="$(cd "$(dirname "$0")" && pwd)"

git -C "$here/.." archive --format=tar.gz --prefix="oakum-$version/" -o "$dir/source.tar.gz" HEAD
"$here/release-sha256.sh" "$dir/source.tar.gz"

shopt -s nullglob
sums=("$dir"/oakum-*.tar.xz.sha256 "$dir"/oakum-*.zip.sha256 "$dir"/source.tar.gz.sha256)
[ "${#sums[@]}" -gt 1 ] || { echo "release-source: no archive sums in $dir" >&2; exit 1; }
lines=()
for sum in "${sums[@]}"; do
  line=$(head -n 1 "$sum")
  [[ $line =~ ^[0-9a-f]{64}\ \*[^/]+$ ]] || { echo "release-source: $sum holds no sum line" >&2; exit 1; }
  lines+=("$line")
done
{
  printf '%s\n' "${lines[@]}" | LC_ALL=C sort -k 2
  echo
} >"$dir/sha256.sum"
