#!/usr/bin/env bash
# Install the pinned cargo-dist release binary into ~/.cargo/bin after checking its sha256 (no `curl | sh`).
# Used by release.yml (plan and build jobs, patched in by packaging/dist-generate.sh) and ci.yml.
# Usage: packaging/install-dist.sh
set -euo pipefail
DIST_VERSION=0.34.0
case "$(uname -s)/$(uname -m)" in
  Linux/x86_64) t=x86_64-unknown-linux-gnu sum=7fee44ff3ff71ed0064b32d4ec62fee6b58bd37c5887b12a86aedddc5af0c7b5 ;;
  Linux/aarch64) t=aarch64-unknown-linux-gnu sum=58efb33edf01342875bfd0c3ce2befa9d73075579ca1b3e5dd75b98c88f92e83 ;;
  Darwin/x86_64) t=x86_64-apple-darwin sum=6aa89bb1e7c18f51ae8b148ce2fc6ab00ac46ed8173d4f2ed9afa12101218773 ;;
  Darwin/arm64) t=aarch64-apple-darwin sum=d1eec30e63eed23e5a5bd48fe96eae314799811bffca254ec1d2264638ba1890 ;;
  *) echo "no pinned dist for $(uname -s)/$(uname -m)" >&2; exit 1 ;;
esac
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
f="cargo-dist-$t.tar.xz"
curl --proto '=https' --tlsv1.2 -fsSL --retry 2 -o "$tmp/$f" "https://github.com/axodotdev/cargo-dist/releases/download/v$DIST_VERSION/$f"
if command -v sha256sum >/dev/null 2>&1; then got=$(sha256sum "$tmp/$f"); else got=$(shasum -a 256 "$tmp/$f"); fi
[ "${got%% *}" = "$sum" ] || { echo "dist $f: sha256 ${got%% *}, expected $sum" >&2; exit 1; }
tar -xJf "$tmp/$f" -C "$tmp"
mkdir -p "$HOME/.cargo/bin"
mv "$tmp/cargo-dist-$t/dist" "$HOME/.cargo/bin/dist"
[ -z "${GITHUB_PATH:-}" ] || echo "$HOME/.cargo/bin" >> "$GITHUB_PATH"
"$HOME/.cargo/bin/dist" --version
