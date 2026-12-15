#!/usr/bin/env bash
# Writes oakum's Homebrew formula for <version> to stdout, each archive's
# sha256 read from its `<archive>.sha256` in <dir> (ADR-0042). The tap's
# publish job commits it as `Formula/oakum.rb`.
#
# Usage: scripts/homebrew-formula.sh <version> <dir>
set -euo pipefail

version=${1:?usage: homebrew-formula.sh <version> <dir>}
dir=${2:?usage: homebrew-formula.sh <version> <dir>}
manifest="$(dirname "$0")/../crates/oakum/Cargo.toml"
root_manifest="$(dirname "$0")/../Cargo.toml"

field() {
  sed -n "s/^$1 = \"\(.*\)\"$/\1/p" "$2" | head -1
}
desc=$(field description "$manifest")
# The formula's homepage is the repository: cargo warns that a `homepage`
# equal to `repository` is redundant, so the manifests carry only the latter.
repository=$(field repository "$root_manifest")
license=$(field license "$root_manifest")
for value in desc repository license; do
  [ -n "${!value}" ] || { echo "homebrew-formula: no $value in the manifests" >&2; exit 1; }
done

# One `url`/`sha256` pair, its hash read from the archive's .sha256 file.
archive() {
  local target=$1 name sum
  name="oakum-$target.tar.xz"
  sum=$(cut -d' ' -f1 "$dir/$name.sha256")
  [[ $sum =~ ^[0-9a-f]{64}$ ]] || { echo "homebrew-formula: no sha256 in $name.sha256" >&2; exit 1; }
  printf '      url "%s/releases/download/v%s/%s"\n      sha256 "%s"\n' \
    "$repository" "$version" "$name" "$sum"
}

# Assigned here, not inside the heredoc: a failure in `$(…)` there would only
# end its subshell, and the formula would be written without the platform.
mac_arm=$(archive aarch64-apple-darwin)
mac_intel=$(archive x86_64-apple-darwin)
linux_arm=$(archive aarch64-unknown-linux-gnu)
linux_intel=$(archive x86_64-unknown-linux-gnu)

cat <<EOF
class Oakum < Formula
  desc "$desc"
  homepage "$repository"
  version "$version"
  if OS.mac?
    if Hardware::CPU.arm?
$mac_arm
    end
    if Hardware::CPU.intel?
$mac_intel
    end
  end
  if OS.linux?
    if Hardware::CPU.arm?
$linux_arm
    end
    if Hardware::CPU.intel?
$linux_intel
    end
  end
  license "$license"

  def install
    bin.install "oakum"

    # Homebrew installs these itself.
    doc_files = Dir["README.*", "readme.*", "LICENSE", "LICENSE.*", "CHANGELOG.*"]
    leftover_contents = Dir["*"] - doc_files

    # schema.json, for a \`#:schema\` line that points at the install.
    pkgshare.install(*leftover_contents) unless leftover_contents.empty?
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/oakum --version")
  end
end
EOF
