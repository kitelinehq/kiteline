#!/bin/sh
# Kiteline installer.
#
#   curl -fsSL https://kiteline.dev/install | sh
#
# Downloads the release archive for this computer (macOS or Linux, x86_64 or arm64), checks it against the
# release's sha256.sum, and puts `kl` and `kiteline` in ~/.local/bin. Never uses sudo, never edits your
# shell profile. Running it again upgrades in place.
#
# Settings (environment variables):
#   KITELINE_VERSION       release tag to install, e.g. v0.1.0 (default: the latest release)
#   KITELINE_INSTALL_DIR   where the binaries go (default: ~/.local/bin)
#   KITELINE_REPO          GitHub repository (owner/name) to install from (default: below)
#   KITELINE_RELEASES_HOST where that repository lives (default: https://github.com; mirrors and tests)
#   KITELINE_INSTALL_BASE  URL of a folder holding the release files (kiteline-<target>.tar.gz and sha256.sum);
#                          for private release candidates, mirrors and tests. Overrides KITELINE_VERSION.
#
# "Latest" is resolved to a tag once (GitHub's releases/latest redirect), and both the archive and sha256.sum
# come from that tag, so a release published in between cannot mix files from two versions.
#
# POSIX sh only (runs under dash, busybox ash, bash and zsh's sh mode).
set -eu

DEFAULT_REPO="kitelinehq/kiteline"
REPO=${KITELINE_REPO:-$DEFAULT_REPO}
HOST=${KITELINE_RELEASES_HOST:-https://github.com}
HOST=${HOST%/}
APP="kiteline"
BINS="kl kiteline"

say() { printf 'kiteline: %s\n' "$*"; }
die() { printf 'kiteline: error: %s\n' "$*" >&2; exit 1; }
has() { command -v "$1" >/dev/null 2>&1; }

detect_target() {
  os=$(uname -s)
  arch=$(uname -m)
  case "$os" in
    Darwin) os_part=apple-darwin
      # An x86_64 shell under Rosetta on Apple silicon: install the native arm64 build.
      if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then arch=arm64; fi ;;
    Linux) os_part=unknown-linux-musl ;;
    *) die "unsupported OS: $os (Kiteline runs on macOS and Linux)" ;;
  esac
  case "$arch" in
    x86_64 | amd64) arch_part=x86_64 ;;
    arm64 | aarch64 | armv8*) arch_part=aarch64 ;;
    *) die "unsupported CPU: $arch (Kiteline ships x86_64 and arm64 builds)" ;;
  esac
  echo "$arch_part-$os_part"
}

# fetch URL FILE. HTTPS only (redirects too), unless the URL itself is http:// or file:// (tests, mirrors).
fetch() {
  case "$1" in http://*) proto='=http,https' ;; file://*) proto='=file' ;; *) proto='=https' ;; esac
  if has curl; then
    curl --proto "$proto" --tlsv1.2 -fsSL --retry 2 -o "$2" "$1"
  elif has wget; then
    wget_check "$1"
    case "$1" in https://*) wget -q --https-only -O "$2" "$1" ;; *) wget -q -O "$2" "$1" ;; esac
  else
    die "need curl or wget to download"
  fi
}

# wget can only be trusted with --https-only (GNU wget; busybox wget has no such option) and cannot read file://.
wget_check() {
  case "$1" in
    file://*) die "file:// URLs need curl; install curl and run this again" ;;
    https://*) wget --help 2>&1 | grep -q -- '--https-only' || die "this wget cannot be limited to HTTPS (busybox?); install curl and run this again" ;;
  esac
}

# latest_tag -> the tag GitHub's releases/latest redirects to (e.g. v0.1.0).
latest_tag() {
  url="$HOST/$REPO/releases/latest"
  case "$url" in http://*) proto='=http,https' ;; *) proto='=https' ;; esac
  if has curl; then
    final=$(curl --proto "$proto" --tlsv1.2 -fsSL --retry 2 -o /dev/null -w '%{url_effective}' "$url") || return 1
  elif has wget; then
    wget_check "$url"
    case "$url" in https://*) hs=--https-only ;; *) hs= ;; esac
    final=$(wget $hs -S --max-redirect=0 -O /dev/null "$url" 2>&1 | awk 'tolower($1) == "location:" { print $2 }' | tr -d '\r' | tail -n 1)
  else
    die "need curl or wget to download"
  fi
  tag=${final##*/releases/tag/}
  [ -n "$final" ] && [ "$tag" != "$final" ] || return 1
  case "$tag" in "" | *[!A-Za-z0-9._+-]*) return 1 ;; esac
  echo "$tag"
}

# sha256 FILE -> lowercase hex digest. sha256sum (Linux, macOS 14+), else shasum (every macOS, Perl).
sha256() {
  if has sha256sum; then
    out=$(sha256sum "$1") || out=""
  elif has shasum; then
    out=$(shasum -a 256 "$1") || out=""
  else
    die "cannot verify the download: neither sha256sum nor shasum is installed"
  fi
  out=${out%% *}
  case "$out" in *[!0-9a-f]* | "") die "could not compute the checksum of $1" ;; esac
  [ ${#out} -eq 64 ] || die "could not compute the checksum of $1"
  echo "$out"
}

path_has() {
  case ":${PATH:-}:" in *":$1:"*) return 0 ;; *) return 1 ;; esac
}

# Remove the download folder and any staged binaries (on success they have already been renamed).
cleanup() {
  [ -n "${tmp:-}" ] && rm -rf "$tmp"
  if [ -n "${dir:-}" ]; then for b in $BINS; do rm -f "$dir/.$b.new.$$"; done; fi
}

main() {
  target=$(detect_target)
  archive="$APP-$target.tar.gz"
  [ -n "${HOME:-}" ] || die "HOME is not set"
  dir=""
  tmp=""
  trap cleanup EXIT
  trap 'cleanup; exit 130' INT TERM
  if [ -n "${KITELINE_INSTALL_BASE:-}" ]; then
    base=${KITELINE_INSTALL_BASE%/}
  else
    case "$REPO" in */*) ;; *) die "KITELINE_REPO must look like owner/name, not: $REPO" ;; esac
    case "$REPO" in *[!A-Za-z0-9._/-]* | */*/*) die "KITELINE_REPO must look like owner/name, not: $REPO" ;; esac
    if [ -n "${KITELINE_VERSION:-}" ]; then
      tag=$KITELINE_VERSION
    else
      say "finding the latest release of $REPO"
      tag=$(latest_tag) || die "could not find the latest release of $REPO at $HOST/$REPO/releases/latest"
    fi
    say "release $tag from $HOST/$REPO"
    base="$HOST/$REPO/releases/download/$tag"
  fi
  dir=${KITELINE_INSTALL_DIR:-$HOME/.local/bin}

  tmp=$(mktemp -d 2>/dev/null || mktemp -d -t kiteline 2>/dev/null) || die "cannot create a temp folder"
  [ -n "$tmp" ] && [ -d "$tmp" ] || die "cannot create a temp folder"

  say "downloading $archive from $base"
  fetch "$base/$archive" "$tmp/$archive" || die "download failed: $base/$archive"
  fetch "$base/sha256.sum" "$tmp/sha256.sum" || die "download failed: $base/sha256.sum (refusing to install without checksums)"

  # sha256.sum lines: "<64 hex> *<file>" (dist) or "<64 hex>  <file>" (sha256sum).
  want=$(awk -v f="$archive" '{ n = $2; sub(/^\*/, "", n); if (n == f) { print $1; exit } }' "$tmp/sha256.sum")
  case "$want" in
    "") die "no checksum for $archive in sha256.sum (refusing to install)" ;;
    *[!0-9a-fA-F]*) die "bad checksum line for $archive in sha256.sum (refusing to install)" ;;
  esac
  [ ${#want} -eq 64 ] || die "bad checksum line for $archive in sha256.sum (refusing to install)"
  got=$(sha256 "$tmp/$archive")
  want=$(printf '%s' "$want" | tr 'A-F' 'a-f')
  if [ "$got" != "$want" ]; then
    die "checksum mismatch for $archive (expected $want, got $got); nothing was installed"
  fi
  say "checksum ok ($got)"

  mkdir "$tmp/x"
  tar -xzf "$tmp/$archive" -C "$tmp/x" || die "could not unpack $archive"
  src="$tmp/x/$APP-$target"
  [ -d "$src" ] || src="$tmp/x"
  for b in $BINS; do
    [ -f "$src/$b" ] || die "$archive has no $b binary"
  done

  mkdir -p "$dir" 2>/dev/null || die "cannot create $dir (set KITELINE_INSTALL_DIR to a folder you own)"
  [ -w "$dir" ] || die "$dir is not writable (set KITELINE_INSTALL_DIR to a folder you own; this installer never uses sudo)"
  # Stage both next to the target and check the new kl runs here before touching the installed copies; then
  # rename (atomic, and a running kl, e.g. the old version, keeps working). On any failure the old install stays.
  for b in $BINS; do
    cp "$src/$b" "$dir/.$b.new.$$" || die "cannot write to $dir"
    chmod 755 "$dir/.$b.new.$$"
  done
  version=$("$dir/.kl.new.$$" --version 2>/dev/null) || die "the downloaded kl does not run on this computer; nothing was changed in $dir"
  case "$version" in kl\ *) ;; *) die "the downloaded kl does not run on this computer; nothing was changed in $dir" ;; esac
  for b in $BINS; do
    mv -f "$dir/.$b.new.$$" "$dir/$b" || die "could not replace $dir/$b"
  done
  say "installed $version to $dir (kl, kiteline)"

  if ! path_has "$dir"; then
    say "$dir is not on your PATH. Add it, then open a new terminal:"
    case "${SHELL:-}" in
      */zsh) rc="~/.zshrc" ;;
      */bash) rc="~/.bashrc" ;;
      *) rc="~/.profile" ;;
    esac
    case "${SHELL:-}" in
      */fish) say "  fish_add_path $dir" ;;
      *) say "  echo 'export PATH=\"$dir:\$PATH\"' >> $rc" ;;
    esac
  fi

  # The background service runs its own copy of the binary (stable path, see `kl install`);
  # an upgrade only reaches it after `kl install` copies the new one over and restarts it.
  if [ -n "${KITELINE_HOME:-}" ]; then data=$KITELINE_HOME
  elif [ "$(uname -s)" = Darwin ]; then data="$HOME/Library/Application Support/Kiteline"
  else data="${XDG_DATA_HOME:-$HOME/.local/share}/kiteline"; fi
  if [ -x "$data/bin/kiteline" ]; then
    say "the background service still runs the previous copy; restart it on this version with:  kl install"
  else
    say "next: kl setup   (then kl install to run it in the background)"
  fi
}

main "$@"
