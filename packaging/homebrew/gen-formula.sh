#!/usr/bin/env bash
# Write the Homebrew formula for a release from packaging/homebrew/kiteline.rb.in.
# Usage: gen-formula.sh VERSION BASE_URL ARCHIVE_DIR > kiteline.rb
#   VERSION      e.g. 0.1.0 (no leading v)
#   BASE_URL     folder URL holding the archives, e.g. https://github.com/OWNER/REPO/releases/download/v0.1.0
#   ARCHIVE_DIR  folder with the four kiteline-<target>.tar.gz release archives (checksums are computed here)
set -euo pipefail
[ $# = 3 ] || { echo "usage: $0 VERSION BASE_URL ARCHIVE_DIR" >&2; exit 2; }
version=$1 base=${2%/} dir=$3
here=$(cd "$(dirname "$0")" && pwd)
case "$version" in v*) echo "VERSION must not start with v: $version" >&2; exit 2 ;; esac
sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }
args=(-e "s#@VERSION@#$version#g" -e "s#@BASE_URL@#$base#g")
for t in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
  f="$dir/kiteline-$t.tar.gz"
  [ -f "$f" ] || { echo "missing $f" >&2; exit 1; }
  key=$(echo "$t" | tr 'a-z-' 'A-Z_')
  args+=(-e "s#@SHA_${key}@#$(sha "$f")#g")
done
out=$(sed "${args[@]}" "$here/kiteline.rb.in")
if grep -q '@[A-Z0-9_]*@' <<<"$out"; then echo "unfilled placeholder in the formula" >&2; exit 1; fi
printf '%s\n' "$out"
