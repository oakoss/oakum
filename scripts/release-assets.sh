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
# A listing tool's stderr, rewritten for each archive; one file per run, so an
# interrupted run leaves nothing behind. The trap goes in before `mktemp`, so
# a signal between the two still removes the file.
errors=
trap '[ -z "$errors" ] || rm -f "$errors"' EXIT
errors=$(mktemp "${TMPDIR:-/tmp}/release-assets.XXXXXX") || {
  echo "release-assets: no temporary file to list archives with" >&2
  exit 1
}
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
  local file=$1 line hash name named=() wanted sum
  if [ ! -r "$dir/$file" ]; then
    fail "$file cannot be read"
    return
  fi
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
    elif ! sum=$(sha256_of "$dir/$name"); then
      fail "$file: $name cannot be read to hash"
    elif [ "$sum" != "$hash" ]; then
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
  # `${named[@]+…}`: bash 3.2 reads an empty array as unset under `set -u`.
  if [ "$(printf '%s\n' ${named[@]+"${named[@]}"} | sort)" != "$wanted" ]; then
    fail "$file names"$'\n'"$(printf '%s\n' ${named[@]+"${named[@]}"})"$'\n'"not"$'\n'"$wanted"
  fi
}

# Lists an archive into `listing`, or names one that cannot be listed: a failed
# listing inside `$(…)` would otherwise end the run before the summary. Stderr
# stays out of `listing`, so a warning (GNU tar on a pax header) is never read
# as a member.
#
# A failure is reported with everything the tool said, indented beneath it:
# GNU tar warns before its error, and unzip wraps one across lines.
list_archive() {
  local status=0 said
  listing=$("$@" 2>"$errors") || status=$?
  if [ "$status" -eq 0 ]; then
    cat "$errors" >&2
    return 0
  fi
  # unzip opens its stderr with a `[<file>]` line.
  said=$(sed -e '/^\[.*\]$/d' -e '/^[[:space:]]*$/d' -e 's/^[[:space:]]*/  /' "$errors")
  if [ "$status" -gt 128 ]; then
    status="killed by signal $((status - 128))"
  else
    # unzip reports an empty zip on stdout; a killed tool's stdout is a partial
    # listing, so it is never read as the reason.
    [ -n "$said" ] || said=$(sed -e '/^[[:space:]]*$/d' -e 's/^[[:space:]]*/  /' <<<"$listing")
    status="exit $status"
  fi
  fail "$name cannot be listed ($status)${said:+$'\n'$said}"
  return 1
}

# Homebrew and npm unpack these names, so a renamed or moved member breaks
# them.
check_archive() {
  local name=$1 expected actual stem listing
  case $name in
  source.tar.gz)
    list_archive tar -tzf "$dir/$name" || return 0
    actual=$listing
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
    list_archive tar -tJf "$dir/$name" || return 0
    actual=$(sort <<<"$listing")
    ;;
  *.zip)
    # Directory entries are left out: zip and 7-Zip differ on writing them.
    expected=$(printf '%s\n' CHANGELOG.md LICENSE README.md oakum.exe schema.json \
      "${schemas[@]/#/schemas/}" | sort)
    list_archive unzip -Z1 "$dir/$name" || return 0
    actual=$(sed '/\/$/d' <<<"$listing" | sort)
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
