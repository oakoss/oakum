#!/usr/bin/env bash
# Refuses a release tag whose version is not oakum's: the archives would carry
# a binary that prints another version than the release names.
#
# Usage: scripts/release-version.sh <tag>
set -euo pipefail

tag=${1:?usage: release-version.sh <tag>}
manifest="$(dirname "$0")/../crates/oakum/Cargo.toml"
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$manifest" | head -1)
[ -n "$version" ] || { echo "release-version: no version line in $manifest" >&2; exit 1; }

if [ "${tag#v}" != "$version" ]; then
  echo "release-version: tag $tag is not crates/oakum's version $version" >&2
  exit 1
fi
echo "release-version: $tag is oakum $version"
