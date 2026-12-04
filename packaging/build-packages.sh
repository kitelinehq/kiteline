#!/usr/bin/env bash
# Build the release extras from the cargo-dist archives (no rebuild): install.sh pointed at this repo's
# releases, the Homebrew formula, and .deb/.rpm for both Linux CPUs (nfpm, packaging/nfpm.yaml).
# Runs in .github/workflows/release-packages.yml; tests/e2e/release-config.sh runs it with a fake nfpm.
# Usage: build-packages.sh ARCHIVE_DIR OUT_DIR VERSION REPO    (VERSION without v, REPO = owner/name)
# NFPM=path overrides the nfpm binary.
set -euo pipefail
[ $# = 4 ] || { echo "usage: $0 ARCHIVE_DIR OUT_DIR VERSION REPO" >&2; exit 2; }
src=$(cd "$1" && pwd) out=$2 version=$3 repo=$4
ROOT=$(cd "$(dirname "$0")/.." && pwd)
NFPM=${NFPM:-nfpm}
case "$repo" in */*) ;; *) echo "REPO must be owner/name: $repo" >&2; exit 2 ;; esac
mkdir -p "$out"; out=$(cd "$out" && pwd)

# install.sh: the same script, with the release repo of the build (forks and the final org both work).
sed "s#^REPO=\".*\"#REPO=\"$repo\"#" "$ROOT/install/install.sh" > "$out/install.sh"
grep -q "^REPO=\"$repo\"$" "$out/install.sh" || { echo "could not set REPO in install.sh" >&2; exit 1; }

"$ROOT/packaging/homebrew/gen-formula.sh" "$version" "https://github.com/$repo/releases/download/v$version" "$src" > "$out/kiteline.rb"

work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
for pair in x86_64:amd64 aarch64:arm64; do
  t="${pair%%:*}-unknown-linux-musl" arch=${pair##*:}
  rm -rf "$work/x" "$work/stage"; mkdir -p "$work/x" "$work/stage"
  tar -xzf "$src/kiteline-$t.tar.gz" -C "$work/x"
  d="$work/x/kiteline-$t"; [ -d "$d" ] || d="$work/x"
  for f in kl kiteline LICENSE NOTICE; do
    [ -f "$d/$f" ] || { echo "kiteline-$t.tar.gz has no $f" >&2; exit 1; }
    cp "$d/$f" "$work/stage/"
  done
  cp "$ROOT/packaging/nfpm.yaml" "$work/nfpm.yaml"
  for p in deb rpm; do
    (cd "$work" && VERSION=$version ARCH=$arch "$NFPM" package --config nfpm.yaml --packager "$p" --target "$out/")
  done
done

(cd "$out" && for f in *; do
  case "$f" in *.sha256) continue ;; esac
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$f"; else shasum -a 256 "$f"; fi > "$f.sha256"
done)
ls -1 "$out"
