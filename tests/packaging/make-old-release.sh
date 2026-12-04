#!/usr/bin/env bash
# Make "the previous release" from real release archives, to test upgrades: a copy of every
# kiteline-<target>.tar.gz in SRC_DIR whose kl and kiteline report an older version (the version string is
# replaced in place by an older one of the same length; on macOS the Mach-O binaries are re-signed ad hoc,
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
import sys
path, cur, old = sys.argv[1:]
b = open(path, "rb").read()
assert b.count(cur.encode()) > 0, f"{path}: version {cur} not found"
open(path, "wb").write(b.replace(cur.encode(), old.encode()))' "$d/$b" "$version" "$old"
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
