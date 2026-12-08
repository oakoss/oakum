#!/usr/bin/env bash
# Checks a directory of release assets against the contract ADR-0042 keeps:
# every asset `scripts/release-assets.txt` names is there, each archive holds
# what Homebrew and npm unpack, and every checksum matches the file it names.
#
# Usage: scripts/release-assets.sh <dir>
set -euo pipefail

dir=${1:?usage: release-assets.sh <dir>}
list="$(dirname "$0")/release-assets.txt"
failures=0
# The schema files each archive carries, as `release-archive.sh` copies them.
schemas=()
for schema in "$(dirname "$0")"/../crates/oakum/schemas/*.json; do
  [ -e "$schema" ] && schemas+=("${schema##*/}")
done
if [ ${#schemas[@]} -eq 0 ]; then
  echo "release-assets: no schemas in crates/oakum/schemas to check the archives against" >&2
  exit 1
fi

fail() {
  echo "release-assets: $*" >&2
  failures=$((failures + 1))
}

sha256_of() {
  if command -v sha256sum >/dev/null; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

# `<sha256> *<name>` lines and a closing blank line. `<asset>.sha256` names
# its asset alone; `sha256.sum` names every archive and the source tarball.
check_sums() {
  local file=$1 line hash name named=() wanted
  while IFS= read -r line; do
    [ -z "$line" ] && continue
    if [[ ! $line =~ ^([0-9a-f]{64})\ \*(.+)$ ]]; then
      fail "$file: not a \`<sha256> *<name>\` line: $line"
      continue
    fi
    hash=${BASH_REMATCH[1]}
    name=${BASH_REMATCH[2]}
    named+=("$name")
    if [ ! -f "$dir/$name" ]; then
      fail "$file names $name, which is not here"
    elif [ "$(sha256_of "$dir/$name")" != "$hash" ]; then
      fail "$file: $name does not match its sha256"
    fi
  done <"$dir/$file"
  if [ "$(tail -c 2 "$dir/$file" | od -An -c | tr -d ' ')" != '\n\n' ]; then
    fail "$file does not end in a blank line"
  fi
  if [ "$file" = sha256.sum ]; then
    wanted=$(grep -E '\.(tar\.xz|zip)$|^source\.tar\.gz$' "$list" | sort)
  else
    wanted=${file%.sha256}
  fi
  if [ "$(printf '%s\n' "${named[@]}" | sort)" != "$wanted" ]; then
    fail "$file names"$'\n'"$(printf '%s\n' "${named[@]}")"$'\n'"not"$'\n'"$wanted"
  fi
}

# Homebrew and npm unpack these names, so a renamed or moved member breaks
# them.
check_archive() {
  local name=$1 expected actual stem
  case $name in
  source.tar.gz)
    actual=$(tar -tzf "$dir/$name")
    stem=$(cut -d/ -f1 <<<"$actual" | sort -u)
    if [[ ! $stem =~ ^oakum-[0-9][^/[:space:]]*$ ]] || ! grep -qxF "$stem/crates/oakum/Cargo.toml" <<<"$actual"; then
      fail "$name holds top-level"$'\n'"$stem"$'\n'"not one oakum-<version>/ holding crates/oakum/Cargo.toml"
    fi
    return
    ;;
  *.tar.xz)
    stem=${name%.tar.xz}
    expected=$(printf '%s\n' "$stem/" "$stem/CHANGELOG.md" "$stem/LICENSE" "$stem/README.md" \
      "$stem/oakum" "$stem/schema.json" "$stem/schemas/" "${schemas[@]/#/$stem/schemas/}" | sort)
    actual=$(tar -tJf "$dir/$name" | sort)
    ;;
  *.zip)
    # Directory entries are left out: zip and 7-Zip differ on writing them.
    expected=$(printf '%s\n' CHANGELOG.md LICENSE README.md oakum.exe schema.json \
      "${schemas[@]/#/schemas/}" | sort)
    actual=$(unzip -Z1 "$dir/$name" | sed '/\/$/d' | sort)
    ;;
  *) return ;;
  esac
  if [ "$actual" != "$expected" ]; then
    fail "$name holds"$'\n'"$actual"$'\n'"not"$'\n'"$expected"
  fi
}

while IFS= read -r name; do
  case $name in '' | '#'*) continue ;; esac
  if [ ! -f "$dir/$name" ]; then
    fail "missing $name"
    continue
  fi
  case $name in
  *.sha256 | sha256.sum) check_sums "$name" ;;
  *) check_archive "$name" ;;
  esac
done <"$list"

if [ "$failures" -gt 0 ]; then
  echo "release-assets: $failures problem(s) in $dir" >&2
  exit 1
fi
echo "release-assets: $dir holds every pinned asset"
