#!/usr/bin/env bash
# Make "the previous release" from real release archives, to test upgrades: a copy of every
# kiteline-<target>.tar.gz in SRC_DIR whose kl and kiteline report an older version (only the version record
# `KITELINE_VERSION=<v>;` of kl_core is replaced, by an older version of the same length; at least one must be
# found; on macOS the Mach-O binaries are re-signed ad hoc,
# which Apple silicon requires). Writes the archives and a sha256.sum to OUT_DIR, prints the old version.
# Usage: tests/packaging/make-old-release.sh SRC_DIR OUT_DIR VERSION
set -euo pipefail
[ $# = 3 ] || { echo "usage: $0 SRC_DIR OUT_DIR VERSION" >&2; exit 2; }
src=$1 out=$2 version=$3
old=$(python3 -I -c '
import sys
v = sys.argv[1]
old = "0.0.0" if len(v) == 5 else "0.0.10" if len(v) == 6 else "0.0.0-" + "o" * (len(v) - 6)
assert len(old) == len(v) and old != v, (v, old)
print(old)' "$version")
mkdir -p "$out"; out=$(cd "$out" && pwd)
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
n=0
for a in "$src"/kiteline-*.tar.gz; do
  name=$(basename "$a"); t=${name#kiteline-}; t=${t%.tar.gz}
  rm -rf "$work/x"; mkdir "$work/x"
  tar -xzf "$a" -C "$work/x"
  d="$work/x/kiteline-$t"; [ -d "$d" ] || { echo "$name has no kiteline-$t/ folder" >&2; exit 1; }
  for b in kl kiteline; do
    python3 -I -c '
import os, sys
path, cur, old = sys.argv[1:]
rec = lambda v: f"KITELINE_VERSION={v};".encode()   # kl_core::VERSION_RECORD; VERSION is a slice of it
b = open(path, "rb").read()
n = b.count(rec(cur))
assert n > 0, f"{path}: no version record {rec(cur)}"
b = b.replace(rec(cur), rec(old))
assert b.count(rec(old)) == n and b.count(rec(cur)) == 0, path
open(path, "wb").write(b)
name = os.path.join(os.path.basename(os.path.dirname(path)), os.path.basename(path))
print(f"{name}: {n} version record(s) {cur} -> {old}", file=sys.stderr)' "$d/$b" "$version" "$old"
    if [ "$(uname -s)" = Darwin ] && [[ "$t" == *-apple-darwin ]]; then codesign -f -s - "$d/$b" 2>/dev/null; fi
  done
  tar -czf "$out/$name" -C "$work/x" "kiteline-$t"
  n=$((n + 1))
done
[ "$n" -gt 0 ] || { echo "no kiteline-*.tar.gz in $src" >&2; exit 1; }
(cd "$out" && for f in kiteline-*.tar.gz; do
  if command -v sha256sum >/dev/null 2>&1; then h=$(sha256sum "$f"); else h=$(shasum -a 256 "$f"); fi
  printf '%s *%s\n' "${h%% *}" "$f"
done > sha256.sum)
echo "$old"
