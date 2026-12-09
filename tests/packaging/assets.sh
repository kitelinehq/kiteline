#!/usr/bin/env bash
# Check the built release assets (every artifacts-* of a Release run, in one folder) on Linux x86_64:
#  - exactly the 4 archives, sha256.sum lists exactly them and verifies, every *.sha256 verifies;
#  - each archive holds kiteline-<target>/{kl,kiteline,LICENSE,NOTICE,README.md}, binaries for the right
#    OS/CPU (Linux ones static); the Linux x86_64 kl and kiteline report VERSION;
#  - the extras: install.sh, kiteline.rb, .deb and .rpm for amd64 and arm64; the formula is exactly what
#    gen-formula.sh makes from these archives; the release install.sh installs from these assets
#    (KITELINE_INSTALL_BASE=file://...), checking them against sha256.sum.
# Usage: tests/packaging/assets.sh ASSET_DIR VERSION [REPO]   (CI: .github/workflows/package-tests.yml)
set -u
[ $# -ge 2 ] || { echo "usage: $0 ASSET_DIR VERSION [REPO]" >&2; exit 2; }
A=$(cd "$1" && pwd) V=$2 REPO=${3:-}
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT
TARGETS="aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl"
ls -l "$A"

have=$(cd "$A" && ls kiteline-*.tar.gz | sort | tr '\n' ' ')
want=$(for t in $TARGETS; do echo "kiteline-$t.tar.gz"; done | sort | tr '\n' ' ')
[ "$have" = "$want" ] && ok "the 4 archives: $have" || bad "archives: $have (want $want)"
names=$(tr -d '\r' < "$A/sha256.sum" | awk 'NF { n = $2; sub(/^\*/, "", n); print n }' | sort | tr '\n' ' ')
[ "$names" = "$want" ] && ok "sha256.sum lists exactly the 4 archives" || bad "sha256.sum lists: $names"
(cd "$A" && sha256sum -c --strict sha256.sum) >"$W/sum.log" 2>&1 && ok "sha256.sum verifies" || bad "sha256.sum: $(cat "$W/sum.log")"
n=0 m=0
for s in "$A"/*.sha256; do n=$((n+1)); (cd "$A" && sha256sum -c --strict "$(basename "$s")") >/dev/null 2>&1 && m=$((m+1)) || echo "  bad: $s"; done
[ "$n" -ge 10 ] && [ "$n" = "$m" ] && ok "all $n *.sha256 files verify" || bad "*.sha256: $m of $n verify"

for t in $TARGETS; do
  a="$A/kiteline-$t.tar.gz"; [ -f "$a" ] || continue
  list=$(tar -tzf "$a" | sed 's#/$##' | sort | tr '\n' ' ')
  exp=$(printf '%s\n' "kiteline-$t" kiteline-$t/{LICENSE,NOTICE,README.md,kiteline,kl} | sort | tr '\n' ' ')
  [ "$list" = "$exp" ] && ok "$t: archive holds kiteline-$t/{kl,kiteline,LICENSE,NOTICE,README.md}" || bad "$t: archive lists $list"
  mkdir -p "$W/$t"; tar -xzf "$a" -C "$W/$t"
  case "$t" in
    aarch64-apple-darwin) pat='Mach-O 64-bit.*arm64' ;;
    x86_64-apple-darwin) pat='Mach-O 64-bit.*x86_64' ;;
    aarch64-unknown-linux-musl) pat='ELF 64-bit LSB .*ARM aarch64.*static' ;;
    x86_64-unknown-linux-musl) pat='ELF 64-bit LSB .*x86-64.*static' ;;
  esac
  for b in kl kiteline; do
    f=$(file -b "$W/$t/kiteline-$t/$b")
    echo "$f" | grep -Eq "$pat" && ok "$t/$b: $f" || bad "$t/$b is not /$pat/: $f"
  done
done
x="$W/x86_64-unknown-linux-musl/kiteline-x86_64-unknown-linux-musl"
for b in kl kiteline; do
  out=$("$x/$b" --version 2>&1); [ "$(echo "$out" | awk '{print $2}')" = "$V" ] && ok "linux x86_64 $b --version: $out" || bad "$b --version: $out (want $V)"
done

for f in install.sh kiteline.rb kiteline_*_amd64.deb kiteline_*_arm64.deb kiteline-*.x86_64.rpm kiteline-*.aarch64.rpm; do
  set -- "$A"/$f; [ $# = 1 ] && [ -s "$1" ] && ok "extra: $(basename "$1")" || bad "extra $f: $*"
done
n=$(cd "$A" && ls | grep -c '[~ ]'); [ "$n" = 0 ] && ok "no asset name has ~ or a space (GitHub renames those)" || bad "asset names with ~ or space: $(cd "$A" && ls | grep '[~ ]')"
base=$(sed -n 's#^ *url "\(.*\)/kiteline-x86_64-apple-darwin\.tar\.gz"$#\1#p' "$A/kiteline.rb")
"$ROOT/packaging/homebrew/gen-formula.sh" "$V" "$base" "$A" > "$W/kiteline.rb" && diff -u "$W/kiteline.rb" "$A/kiteline.rb" \
  && ok "kiteline.rb = gen-formula.sh on these archives (base $base)" || bad "released kiteline.rb differs from the archives"
case "$base" in */releases/download/v"$V") ok "formula URLs use tag v$V" ;; *) bad "formula base URL $base" ;; esac
if [ -n "$REPO" ]; then
  grep -qx "DEFAULT_REPO=\"$REPO\"" "$A/install.sh" && ok "install.sh defaults to $REPO" || bad "install.sh DEFAULT_REPO: $(grep ^DEFAULT_REPO= "$A/install.sh")"
fi
mkdir -p "$W/home"
env -i PATH=/usr/bin:/bin HOME="$W/home" KITELINE_INSTALL_BASE="file://$A" KITELINE_INSTALL_DIR="$W/bin" sh "$A/install.sh" >"$W/inst.log" 2>&1 \
  && [ "$("$W/bin/kl" --version | awk '{print $2}')" = "$V" ] && grep -q "checksum ok" "$W/inst.log" \
  && ok "release install.sh installs these assets (checksum ok, kl $V)" || bad "install.sh from the assets: $(cat "$W/inst.log")"

echo; echo "$PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]
