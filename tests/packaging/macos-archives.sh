#!/usr/bin/env bash
# The two macOS release archives, checked on a Mac: kl and kiteline are single-architecture Mach-O binaries
# of the right CPU (`lipo -archs`: arm64 / x86_64). The Apple silicon archive is cross-built on the Intel
# runner (dist-workspace.toml, github-custom-runners), so its binaries must carry a valid (ad hoc) code
# signature (`codesign -v`), which Apple silicon requires to run them at all. Binaries of this Mac's CPU are
# run: `--version` reports VERSION.
# Usage: tests/packaging/macos-archives.sh ASSET_DIR VERSION   (CI: package-tests.yml, both macOS runners)
set -u
[ $# = 2 ] || { echo "usage: $0 ASSET_DIR VERSION" >&2; exit 2; }
A=$(cd "$1" && pwd) V=$2
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
[ "$(uname -s)" = Darwin ] || { echo "macOS only" >&2; exit 2; }
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT
here=$(uname -m)   # arm64 or x86_64
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  case "$t" in aarch64-*) arch=arm64 ;; *) arch=x86_64 ;; esac
  mkdir -p "$W/$t" && tar -xzf "$A/kiteline-$t.tar.gz" -C "$W/$t" || { bad "$t: cannot unpack"; continue; }
  for b in kl kiteline; do
    f="$W/$t/kiteline-$t/$b"
    got=$(lipo -archs "$f" 2>&1)
    [ "$got" = "$arch" ] && ok "$t/$b: lipo -archs = $got" || bad "$t/$b: lipo -archs = $got (want $arch)"
    if [ "$arch" = arm64 ]; then
      codesign -v "$f" 2>"$W/cs" && ok "$t/$b: codesign -v (signature: $(codesign -dv "$f" 2>&1 | sed -n 's/^Signature=//p'))" \
        || bad "$t/$b: codesign -v: $(cat "$W/cs")"
    fi
    if [ "$arch" = "$here" ]; then
      out=$("$f" --version 2>&1)
      [ "$(echo "$out" | awk '{print $2}')" = "$V" ] && ok "$t/$b runs here ($here): $out" || bad "$t/$b --version: $out (want $V)"
    fi
  done
done
echo; echo "$PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]
