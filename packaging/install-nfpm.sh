#!/usr/bin/env bash
# Install the pinned nfpm release (Linux x86_64) into DIR after checking its sha256; prints the binary path.
# Used by the release-packages workflow (real packages) and the package tests (older packages to upgrade from).
# Usage: packaging/install-nfpm.sh DIR
set -euo pipefail
NFPM_VERSION=2.41.1
# sha256 of nfpm_2.41.1_Linux_x86_64.tar.gz, from that release's checksums.txt
NFPM_SHA256=b3cf95aa6dabed836d09ad7f0c190a13c74c5b1304db60846f0f702ee407f430
[ $# = 1 ] || { echo "usage: $0 DIR" >&2; exit 2; }
[ "$(uname -s)/$(uname -m)" = Linux/x86_64 ] || { echo "nfpm is pinned for Linux x86_64 only" >&2; exit 1; }
dir=$1; mkdir -p "$dir"
f="nfpm_${NFPM_VERSION}_Linux_x86_64.tar.gz"
curl --proto '=https' --tlsv1.2 -fsSL --retry 2 -o "$dir/$f" "https://github.com/goreleaser/nfpm/releases/download/v${NFPM_VERSION}/$f"
echo "$NFPM_SHA256  $dir/$f" | sha256sum -c - >&2
tar -xzf "$dir/$f" -C "$dir" nfpm
rm -f "$dir/$f"
"$dir/nfpm" --version >&2
echo "$dir/nfpm"
