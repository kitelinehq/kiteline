#!/usr/bin/env bash
# Build the release extras from the cargo-dist archives (no rebuild): install.sh pointed at this repo's
# releases, the Homebrew formula, and .deb/.rpm for both Linux CPUs (nfpm, packaging/nfpm.yaml).
# Runs in .github/workflows/release-packages.yml; tests/e2e/release-config.sh runs it with a fake nfpm.
# Usage: build-packages.sh ARCHIVE_DIR OUT_DIR VERSION TAG REPO
#   VERSION without v (plan app_version), TAG = the release tag (plan announcement_tag, must be vVERSION),
#   REPO = owner/name
# NFPM=path overrides the nfpm binary.
set -euo pipefail
[ $# = 5 ] || { echo "usage: $0 ARCHIVE_DIR OUT_DIR VERSION TAG REPO" >&2; exit 2; }
src=$(cd "$1" && pwd) out=$2 version=$3 tag=$4 repo=$5
ROOT=$(cd "$(dirname "$0")/.." && pwd)
NFPM=${NFPM:-nfpm}
case "$repo" in */*) ;; *) echo "REPO must be owner/name: $repo" >&2; exit 2 ;; esac
# The download URLs use the real tag; a tag that is not exactly v<version> would give dead URLs, so stop.
[ "$tag" = "v$version" ] || { echo "release tag $tag does not match version $version (expected v$version)" >&2; exit 1; }
mkdir -p "$out"; out=$(cd "$out" && pwd)

# install.sh: the same script, defaulting to the release repo of the build (forks and the final org both work).
sed "s#^DEFAULT_REPO=\".*\"#DEFAULT_REPO=\"$repo\"#" "$ROOT/install/install.sh" > "$out/install.sh"
grep -q "^DEFAULT_REPO=\"$repo\"$" "$out/install.sh" || { echo "could not set DEFAULT_REPO in install.sh" >&2; exit 1; }

"$ROOT/packaging/homebrew/gen-formula.sh" "$version" "https://github.com/$repo/releases/download/$tag" "$src" > "$out/kiteline.rb"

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
  cp "$ROOT/packaging/nfpm.yaml" "$ROOT/packaging/postinstall.sh" "$ROOT/packaging/preremove.sh" "$work/"
  for p in deb rpm; do
    (cd "$work" && VERSION=$version ARCH=$arch "$NFPM" package --config nfpm.yaml --packager "$p" --target "$out/")
  done
done
# nfpm names pre-release packages with the package version (kiteline_0.1.0~rc.1_amd64.deb), but GitHub
# renames "~" in release asset names to ".", which would break the names inside the .sha256 files. Name the
# files with the release version instead (kiteline_0.1.0-rc.1_amd64.deb); the version inside keeps "~", so
# a pre-release still sorts before the release.
for f in "$out"/*~*; do if [ -e "$f" ]; then n=$(basename "$f"); mv "$f" "$out/${n//\~/-}"; fi; done

(cd "$out" && for f in *; do
  case "$f" in *.sha256) continue ;; esac
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$f"; else shasum -a 256 "$f"; fi > "$f.sha256"
done)
ls -1 "$out"
