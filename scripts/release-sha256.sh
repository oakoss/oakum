#!/usr/bin/env bash
# Writes `<file>.sha256` beside <file>: `<sha256> *<name>` and a blank line,
# the form `scripts/release-assets.sh` checks.
#
# Usage: scripts/release-sha256.sh <file>
set -euo pipefail

file=${1:?usage: release-sha256.sh <file>}
if command -v sha256sum >/dev/null; then
  sum=$(sha256sum "$file" | cut -d' ' -f1)
else
  sum=$(shasum -a 256 "$file" | cut -d' ' -f1)
fi
[[ $sum =~ ^[0-9a-f]{64}$ ]] || { echo "release-sha256: no sha256 for $file" >&2; exit 1; }
printf '%s *%s\n\n' "$sum" "$(basename "$file")" >"$file.sha256"
