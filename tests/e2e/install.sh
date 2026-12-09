#!/usr/bin/env bash
# install/install.sh end to end against fake releases served on 127.0.0.1 (python3 -m http.server):
# fresh install, version check, PATH hint, tampered archive, missing checksum file / line, the `shasum -a 256`
# fallback (macOS <= 13 has no sha256sum), no checksum tool at all, an unwritable folder (never sudo),
# OS/CPU detection and the default download URLs (through fake uname/curl), and an upgrade over an existing
# install while the old version is still running. Runs the installer under every POSIX sh found (dash, sh).
# No network, no account. Run: tests/e2e/install.sh   (needs: target/debug/kl, python3, curl, tar)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
INSTALLER="$ROOT/install/install.sh"
. "$ROOT/tests/e2e/release-lib.sh"
W=$(mktemp -d "${TMPDIR:-/tmp}/kl-e2e-install.XXXXXX")
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
OLDPID=""
cleanup(){ [ -n "${SERVE_PID:-}" ] && kill "$SERVE_PID" 2>/dev/null; [ -n "$OLDPID" ] && kill "$OLDPID" 2>/dev/null; chmod -R u+w "$W" 2>/dev/null; rm -rf "$W"; }
trap cleanup EXIT

[ -x "$KL" ] || { echo "no $KL (cargo build -p kiteline)"; exit 1; }
TARGET=$(host_target)
VER=$("$KL" --version)                       # "kl 0.1.0-dev"
echo "target $TARGET, $VER"

# Release folders: good (current build), old (older version string), tampered, nosum, noline.
R="$W/rel"
make_release "$R/good" "$KL"
OLDVER=$(make_old_binary "$KL" "$W/kl-old")
"$W/kl-old" --version | grep -q "$OLDVER" && ok "old fixture binary reports $OLDVER" || bad "old fixture binary does not run"
make_release "$R/old" "$W/kl-old"
mkdir -p "$R/tampered" "$R/nosum" "$R/noline"
cp "$R/good/sha256.sum" "$R/tampered/"
cp "$R/old/kiteline-$TARGET.tar.gz" "$R/tampered/"        # a valid archive, but not the one the checksum is for
cp "$R/good/kiteline-$TARGET.tar.gz" "$R/nosum/"
cp "$R/good/kiteline-$TARGET.tar.gz" "$R/noline/"
printf '%s *kiteline-some-other-target.tar.gz\n' "$(sha256_of "$R/good/kiteline-$TARGET.tar.gz")" > "$R/noline/sha256.sum"
printf '#!/bin/sh\nexit 1\n' > "$W/kl-broken"; chmod 755 "$W/kl-broken"
make_release "$R/broken" "$W/kl-broken"                    # correct checksums, but kl does not run
# A GitHub-like host: releases/latest redirects to tag v1.2.3 (the current build). releases/latest/download/
# holds the OLD build, as if a newer release went live mid-install: the installer must not mix them.
GH="$R/gh/acme/kl/releases"; mkdir -p "$GH/download" "$GH/tag" "$GH/latest"
cp -R "$R/good" "$GH/download/v1.2.3"; cp -R "$R/old" "$GH/latest/download"; echo tag > "$GH/tag/v1.2.3"
echo "/gh/acme/kl/releases/tag/v1.2.3" > "$GH/latest.redirect"
serve "$R" || exit 1

# run SHELL LOG ENV... : the installer under SHELL, with a clean HOME and PATH that does not include the target.
run() {
  local shell=$1 log=$2; shift 2
  env -i PATH="$W/trap:${RUN_PATH:-/usr/bin:/bin:/usr/sbin:/sbin:$(dirname "$(command -v curl)")}" HOME="$W/home" SHELL=/bin/zsh \
    "$@" "$shell" "$INSTALLER" >"$log" 2>&1
}

mkdir -p "$W/trap"; printf '#!/bin/sh\necho "$*" >> "%s/sudo-called"; exit 1\n' "$W" > "$W/trap/sudo"; chmod +x "$W/trap/sudo"
SHELLS=""
for s in dash sh; do command -v "$s" >/dev/null 2>&1 && SHELLS="$SHELLS $(command -v "$s")"; done
for SH in $SHELLS; do
  n=$(basename "$SH"); D="$W/$n"; rm -rf "$W/home"; mkdir -p "$W/home"
  echo "--- installer under $SH"

  run "$SH" "$D.fresh.log" KITELINE_INSTALL_BASE="$SERVE_URL/good" KITELINE_INSTALL_DIR="$D/bin"
  [ $? = 0 ] && [ "$("$D/bin/kl" --version 2>/dev/null)" = "$VER" ] && ok "$n: fresh install, kl --version = $VER" || bad "$n: fresh install: $(tail -3 "$D.fresh.log")"
  [ -x "$D/bin/kiteline" ] && "$D/bin/kiteline" --version >/dev/null 2>&1 && ok "$n: kiteline installed too" || bad "$n: no kiteline"
  grep -q "checksum ok" "$D.fresh.log" && ok "$n: checksum verified" || bad "$n: no checksum line"
  grep -q "is not on your PATH" "$D.fresh.log" && grep -qF "export PATH=\"$D/bin:\$PATH\"' >> ~/.zshrc" "$D.fresh.log" \
    && ok "$n: PATH hint for zsh" || bad "$n: PATH hint: $(cat "$D.fresh.log")"
  grep -q "next: kl setup" "$D.fresh.log" && ok "$n: next step printed" || bad "$n: next step"
  ls -a "$D/bin" | grep -q '\.new\.' && bad "$n: temp file left behind" || ok "$n: no temp files left in the install folder"

  RUN_PATH="$D/bin:/usr/bin:/bin:$(dirname "$(command -v curl)")" run "$SH" "$D.onpath.log" KITELINE_INSTALL_BASE="$SERVE_URL/good" KITELINE_INSTALL_DIR="$D/bin"
  grep -q "is not on your PATH" "$D.onpath.log" && bad "$n: PATH hint although on PATH" || ok "$n: no PATH hint when already on PATH"

  rm -rf "$W/home"; mkdir -p "$W/home"
  run "$SH" "$D.default.log" KITELINE_INSTALL_BASE="$SERVE_URL/good/"
  [ "$("$W/home/.local/bin/kl" --version 2>/dev/null)" = "$VER" ] && ok "$n: default folder ~/.local/bin (base URL with trailing /)" || bad "$n: default dir: $(tail -3 "$D.default.log")"

  # Tampered archive over an existing install: refused, the installed version is left alone.
  run "$SH" "$D.tampered.log" KITELINE_INSTALL_BASE="$SERVE_URL/tampered" KITELINE_INSTALL_DIR="$D/bin"; rc=$?
  [ $rc != 0 ] && grep -q "checksum mismatch" "$D.tampered.log" && ok "$n: tampered archive rejected" || bad "$n: tampered (rc $rc): $(cat "$D.tampered.log")"
  [ "$("$D/bin/kl" --version)" = "$VER" ] && ok "$n: existing install untouched after rejection" || bad "$n: install changed by a rejected download"
  run "$SH" "$D.tampered2.log" KITELINE_INSTALL_BASE="$SERVE_URL/tampered" KITELINE_INSTALL_DIR="$D/fresh-tampered"
  [ ! -e "$D/fresh-tampered/kl" ] && ok "$n: tampered: nothing installed" || bad "$n: tampered binary installed"

  run "$SH" "$D.nosum.log" KITELINE_INSTALL_BASE="$SERVE_URL/nosum" KITELINE_INSTALL_DIR="$D/nosum"; rc=$?
  [ $rc != 0 ] && [ ! -e "$D/nosum/kl" ] && grep -q "refusing to install without checksums" "$D.nosum.log" && ok "$n: missing sha256.sum rejected" || bad "$n: nosum (rc $rc): $(cat "$D.nosum.log")"
  run "$SH" "$D.noline.log" KITELINE_INSTALL_BASE="$SERVE_URL/noline" KITELINE_INSTALL_DIR="$D/noline"; rc=$?
  [ $rc != 0 ] && [ ! -e "$D/noline/kl" ] && grep -q "no checksum for kiteline-$TARGET.tar.gz" "$D.noline.log" && ok "$n: checksum line missing rejected" || bad "$n: noline (rc $rc): $(cat "$D.noline.log")"
  run "$SH" "$D.404.log" KITELINE_INSTALL_BASE="$SERVE_URL/does-not-exist" KITELINE_INSTALL_DIR="$D/404"; rc=$?
  [ $rc != 0 ] && grep -q "download failed" "$D.404.log" && ok "$n: missing release reported" || bad "$n: 404 (rc $rc): $(cat "$D.404.log")"
done
SH=$(echo $SHELLS | awk '{print $1}')   # the first shell found (dash when there is one) for the rest

# A PATH with only the tools the installer needs, built from links: with sha256sum, without (shasum
# fallback, as on macOS <= 13), and with neither.
mkbin() { # wrappers, not links: macOS's shasum finds its Perl variant through its own path
  local d=$1; shift; mkdir -p "$d"
  for t in "$@"; do p=$(command -v "$t" 2>/dev/null) && printf '#!/bin/sh\nexec %s "$@"\n' "$p" > "$d/$t" && chmod +x "$d/$t"; done
}
TOOLS="sh dash uname curl mktemp rm awk cut tr tar gzip mkdir cp chmod mv cat sysctl perl"
mkbin "$W/tools-shasum" $TOOLS shasum
mkbin "$W/tools-none" $TOOLS
if [ -e "$W/tools-shasum/shasum" ]; then
  RUN_PATH="$W/tools-shasum" run "$SH" "$W/shasum.log" KITELINE_INSTALL_BASE="$SERVE_URL/good" KITELINE_INSTALL_DIR="$W/shasum-bin"
  [ ! -e "$W/tools-shasum/sha256sum" ] && grep -q "checksum ok" "$W/shasum.log" && [ "$("$W/shasum-bin/kl" --version)" = "$VER" ] \
    && ok "shasum -a 256 fallback (no sha256sum on PATH) verifies and installs" || bad "shasum fallback: $(cat "$W/shasum.log")"
  RUN_PATH="$W/tools-shasum" run "$SH" "$W/shasum-bad.log" KITELINE_INSTALL_BASE="$SERVE_URL/tampered" KITELINE_INSTALL_DIR="$W/shasum-bad"
  grep -q "checksum mismatch" "$W/shasum-bad.log" && [ ! -e "$W/shasum-bad/kl" ] && ok "shasum fallback rejects a tampered archive" || bad "shasum tampered: $(cat "$W/shasum-bad.log")"
else
  echo "SKIP  shasum fallback (no shasum on this machine)"
fi
RUN_PATH="$W/tools-none" run "$SH" "$W/notool.log" KITELINE_INSTALL_BASE="$SERVE_URL/good" KITELINE_INSTALL_DIR="$W/notool"; rc=$?
[ $rc != 0 ] && [ ! -e "$W/notool/kl" ] && grep -q "cannot verify the download" "$W/notool.log" && ok "no checksum tool: refuses to install" || bad "no tool (rc $rc): $(cat "$W/notool.log")"

# "latest" is resolved to a tag once, and both files come from that tag.
run "$SH" "$W/latest.log" KITELINE_RELEASES_HOST="$SERVE_URL/gh" KITELINE_REPO=acme/kl KITELINE_INSTALL_DIR="$W/latest"; rc=$?
[ $rc = 0 ] && [ "$("$W/latest/kl" --version 2>/dev/null)" = "$VER" ] && grep -q "release v1.2.3 from $SERVE_URL/gh/acme/kl" "$W/latest.log" \
  && ok "latest: follows the releases/latest redirect to v1.2.3 and installs that tag" || bad "latest redirect (rc $rc): $(cat "$W/latest.log")"
run "$SH" "$W/latest404.log" KITELINE_RELEASES_HOST="$SERVE_URL/gh" KITELINE_REPO=acme/none KITELINE_INSTALL_DIR="$W/latest404"; rc=$?
[ $rc != 0 ] && grep -q "could not find the latest release of acme/none" "$W/latest404.log" && ok "latest: no release -> clear error" || bad "latest 404 (rc $rc): $(cat "$W/latest404.log")"

# A new kl that does not run: refused before anything is replaced; the old install keeps working.
B="$W/broken-bin"; run "$SH" "$W/b0.log" KITELINE_INSTALL_BASE="$SERVE_URL/good" KITELINE_INSTALL_DIR="$B"
before=$(sha256_of "$B/kiteline")
run "$SH" "$W/b1.log" KITELINE_INSTALL_BASE="$SERVE_URL/broken" KITELINE_INSTALL_DIR="$B"; rc=$?
[ $rc != 0 ] && grep -q "the downloaded kl does not run on this computer; nothing was changed" "$W/b1.log" && ok "broken new binary refused" || bad "broken (rc $rc): $(cat "$W/b1.log")"
[ "$("$B/kl" --version 2>/dev/null)" = "$VER" ] && [ "$(sha256_of "$B/kiteline")" = "$before" ] && ok "broken new binary: old kl and kiteline intact" || bad "old install damaged by a broken download"
ls -a "$B" | grep -q '\.new\.' && bad "staged files left after a failed install: $(ls -a "$B")" || ok "failed install leaves no staged .new files"

# mktemp failing: a clear error.
mkdir -p "$W/nomktemp"; printf '#!/bin/sh\nexit 1\n' > "$W/nomktemp/mktemp"; chmod +x "$W/nomktemp/mktemp"
RUN_PATH="$W/nomktemp:/usr/bin:/bin:$(dirname "$(command -v curl)")" run "$SH" "$W/mktemp.log" KITELINE_INSTALL_BASE="$SERVE_URL/good" KITELINE_INSTALL_DIR="$W/mk"; rc=$?
[ $rc != 0 ] && grep -q "cannot create a temp folder" "$W/mktemp.log" && ok "mktemp failure: clear error" || bad "mktemp (rc $rc): $(cat "$W/mktemp.log")"

# wget instead of curl: GNU wget gets --https-only for https; a wget without it (busybox) and file:// URLs are refused.
mkbin "$W/tools-wget" $(echo " $TOOLS " | sed 's/ curl / /') shasum sha256sum grep tail
printf '#!/bin/sh\n[ "$1" = --help ] && { [ -n "$FAKE_GNU" ] && echo "  --https-only  only follow secure HTTPS links"; exit 0; }\necho "$*" >> "%s/wget.log"; exit 4\n' "$W" > "$W/tools-wget/wget"
chmod +x "$W/tools-wget/wget"
[ ! -e "$W/tools-wget/curl" ] || bad "tools-wget has curl"
: > "$W/wget.log"; RUN_PATH="$W/tools-wget" run "$SH" "$W/wget1.log" FAKE_GNU=1 KITELINE_VERSION=v1.0.0 KITELINE_INSTALL_DIR="$W/wg"
grep -q -- "--https-only -O .*https://github.com/kitelinehq/kiteline/releases/download/v1.0.0/" "$W/wget.log" && ok "wget: downloads with --https-only" || bad "wget https-only: $(cat "$W/wget.log" "$W/wget1.log")"
: > "$W/wget.log"; RUN_PATH="$W/tools-wget" run "$SH" "$W/wget2.log" KITELINE_VERSION=v1.0.0 KITELINE_INSTALL_DIR="$W/wg"; rc=$?
[ $rc != 0 ] && [ ! -s "$W/wget.log" ] && grep -q "install curl" "$W/wget2.log" && ok "wget without --https-only (busybox): refused, asks for curl" || bad "busybox wget (rc $rc): $(cat "$W/wget2.log")"
RUN_PATH="$W/tools-wget" run "$SH" "$W/wget3.log" FAKE_GNU=1 KITELINE_INSTALL_BASE="file://$R/good" KITELINE_INSTALL_DIR="$W/wg"; rc=$?
[ $rc != 0 ] && grep -q "file:// URLs need curl" "$W/wget3.log" && ok "wget: file:// refused" || bad "wget file (rc $rc): $(cat "$W/wget3.log")"

# Unwritable folder: a clear error, no sudo.
mkdir -p "$W/ro"; chmod 555 "$W/ro"
run "$SH" "$W/ro.log" KITELINE_INSTALL_BASE="$SERVE_URL/good" KITELINE_INSTALL_DIR="$W/ro"; rc=$?
[ $rc != 0 ] && grep -q "not writable" "$W/ro.log" && ok "unwritable folder: clear error" || bad "unwritable (rc $rc): $(cat "$W/ro.log")"
chmod 755 "$W/ro"
[ -e "$W/sudo-called" ] && bad "installer ran sudo: $(cat "$W/sudo-called")" || ok "installer never ran sudo (a logging sudo was first on PATH in every run)"

# OS/CPU detection and default URLs, through a fake uname and a fake curl that only logs its URL.
mkdir -p "$W/fake"
cat > "$W/fake/uname" <<'EOF'
#!/bin/sh
case "$1" in -s) echo "$FAKE_OS" ;; -m) echo "$FAKE_ARCH" ;; *) echo "$FAKE_OS" ;; esac
EOF
cat > "$W/fake/curl" <<'EOF'
#!/bin/sh
for a; do last=$a; done; echo "URL $last" >> "$FAKE_LOG"; exit 22
EOF
cat > "$W/fake/sysctl" <<'EOF'
#!/bin/sh
echo "${FAKE_ROSETTA:-0}"
EOF
chmod +x "$W/fake/"*
detect() { # OS ARCH [ROSETTA] -> archive name the installer asks for
  : > "$W/fake.log"
  RUN_PATH="$W/fake:/usr/bin:/bin" run "$SH" "$W/detect.log" FAKE_OS="$1" FAKE_ARCH="$2" FAKE_ROSETTA="${3:-0}" FAKE_LOG="$W/fake.log" KITELINE_VERSION=v1.0.0 KITELINE_INSTALL_DIR="$W/detect"
  sed -n 's#^URL .*/##p' "$W/fake.log" | head -1
}
[ "$(detect Darwin arm64)" = kiteline-aarch64-apple-darwin.tar.gz ] && ok "detect macOS arm64" || bad "macOS arm64: $(detect Darwin arm64)"
[ "$(detect Darwin x86_64)" = kiteline-x86_64-apple-darwin.tar.gz ] && ok "detect macOS x86_64" || bad "macOS x86_64"
[ "$(detect Darwin x86_64 1)" = kiteline-aarch64-apple-darwin.tar.gz ] && ok "detect Rosetta shell on Apple silicon -> arm64 build" || bad "Rosetta"
[ "$(detect Linux x86_64)" = kiteline-x86_64-unknown-linux-musl.tar.gz ] && ok "detect Linux x86_64 (static musl)" || bad "Linux x86_64"
[ "$(detect Linux aarch64)" = kiteline-aarch64-unknown-linux-musl.tar.gz ] && ok "detect Linux aarch64 (static musl)" || bad "Linux aarch64"
detect FreeBSD amd64 >/dev/null; grep -q "unsupported OS: FreeBSD" "$W/detect.log" && ok "unsupported OS refused" || bad "FreeBSD: $(cat "$W/detect.log")"
detect Linux riscv64 >/dev/null; grep -q "unsupported CPU: riscv64" "$W/detect.log" && ok "unsupported CPU refused" || bad "riscv64: $(cat "$W/detect.log")"
: > "$W/fake.log"; RUN_PATH="$W/fake:/usr/bin:/bin" run "$SH" "$W/detect.log" FAKE_OS=Linux FAKE_ARCH=x86_64 FAKE_LOG="$W/fake.log" KITELINE_INSTALL_DIR="$W/detect"
[ "$(head -1 "$W/fake.log")" = "URL https://github.com/kitelinehq/kiteline/releases/latest" ] && [ "$(wc -l < "$W/fake.log" | tr -d ' ')" = 1 ] \
  && grep -q "could not find the latest release of kitelinehq/kiteline" "$W/detect.log" \
  && ok "default: resolves kitelinehq/kiteline releases/latest to a tag first (no latest/download URLs)" || bad "default URL: $(cat "$W/fake.log" "$W/detect.log")"
: > "$W/fake.log"; RUN_PATH="$W/fake:/usr/bin:/bin" run "$SH" "$W/detect.log" FAKE_OS=Linux FAKE_ARCH=x86_64 FAKE_LOG="$W/fake.log" KITELINE_REPO=example/kl-fork KITELINE_VERSION=v1.0.0 KITELINE_INSTALL_DIR="$W/detect"
grep -q "^URL https://github.com/example/kl-fork/releases/download/v1.0.0/kiteline-x86_64-unknown-linux-musl.tar.gz" "$W/fake.log" && grep -q "release v1.0.0 from https://github.com/example/kl-fork" "$W/detect.log" \
  && ok "KITELINE_REPO overrides the repository, which is printed" || bad "KITELINE_REPO: $(cat "$W/fake.log" "$W/detect.log")"
RUN_PATH="$W/fake:/usr/bin:/bin" run "$SH" "$W/detect.log" FAKE_OS=Linux FAKE_ARCH=x86_64 FAKE_LOG="$W/fake.log" KITELINE_REPO='bad repo' KITELINE_INSTALL_DIR="$W/detect"
grep -q "KITELINE_REPO must look like owner/name" "$W/detect.log" && ok "malformed KITELINE_REPO refused" || bad "bad repo: $(cat "$W/detect.log")"
: > "$W/fake.log"; RUN_PATH="$W/fake:/usr/bin:/bin" run "$SH" "$W/detect.log" FAKE_OS=Linux FAKE_ARCH=x86_64 FAKE_LOG="$W/fake.log" KITELINE_VERSION=v9.8.7 KITELINE_INSTALL_DIR="$W/detect"
grep -q "^URL https://github.com/kitelinehq/kiteline/releases/download/v9.8.7/" "$W/fake.log" && ok "KITELINE_VERSION picks that release" || bad "KITELINE_VERSION: $(cat "$W/fake.log")"

# Upgrade over an existing install while the old version runs (a `kl serve` started from the installed copy).
U="$W/up"; mkdir -p "$U/home"
run "$SH" "$U/old.log" KITELINE_INSTALL_BASE="$SERVE_URL/old" KITELINE_INSTALL_DIR="$U/bin"
[ "$("$U/bin/kl" --version)" = "kl $OLDVER" ] && ok "upgrade: old version installed ($OLDVER)" || bad "upgrade: old install: $(cat "$U/old.log")"
export KITELINE_HOME="$U/data" KITELINE_AGENT_HOME="$U/home"
echo 'correct horse' | "$U/bin/kl" setup --password-stdin >/dev/null
printf 'codex_server = false\nscan_interval_secs = 5\n' > "$U/data/config.toml"
P=$((31000 + RANDOM % 9000))
"$U/bin/kl" serve --port "$P" >"$U/serve.log" 2>&1 & OLDPID=$!
for _ in $(seq 1 50); do curl -fs "http://127.0.0.1:$P/api/health" >/dev/null && break; sleep 0.2; done
# The health version comes from the same patched binary; compare against what it reports, not a re-derived string
# (optimized release builds may lay the version out differently from --version).
H1=$(curl -fs "http://127.0.0.1:$P/api/health" || true)
echo "$H1" | grep -q '"ok":true' && ok "upgrade: old kl serve running ($H1)" || bad "upgrade: old serve: health=[$H1] $(tail -3 "$U/serve.log")"
run "$SH" "$U/new.log" KITELINE_INSTALL_BASE="$SERVE_URL/good" KITELINE_INSTALL_DIR="$U/bin"; rc=$?
[ $rc = 0 ] && [ "$("$U/bin/kl" --version)" = "$VER" ] && "$U/bin/kiteline" --version | grep -qF "${VER#kl }" && ok "upgrade: new version installed over the old one" || bad "upgrade: new install (rc $rc): $(cat "$U/new.log")"
H2=$(curl -fs "http://127.0.0.1:$P/api/health" || true)
[ -n "$H1" ] && [ "$H2" = "$H1" ] && kill -0 "$OLDPID" 2>/dev/null && ok "upgrade: the running old process kept working (atomic replace)" || bad "upgrade: old process broke: before=[$H1] after=[$H2]"
kill "$OLDPID" 2>/dev/null; wait "$OLDPID" 2>/dev/null; OLDPID=""
grep -q "next: kl setup" "$U/new.log" && ok "upgrade: no service installed -> setup hint" || bad "upgrade: hint: $(cat "$U/new.log")"
mkdir -p "$U/data/bin"; cp "$W/kl-old" "$U/data/bin/kiteline"       # what `kl install` leaves behind
run "$SH" "$U/svc.log" KITELINE_INSTALL_BASE="$SERVE_URL/good" KITELINE_INSTALL_DIR="$U/bin" KITELINE_HOME="$U/data"
grep -q "restart it on this version with:  kl install" "$U/svc.log" && ok "upgrade: service installed -> tells to run kl install" || bad "upgrade: service hint: $(cat "$U/svc.log")"
unset KITELINE_HOME KITELINE_AGENT_HOME

echo; echo "$PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]
