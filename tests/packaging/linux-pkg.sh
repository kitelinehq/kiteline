#!/usr/bin/env bash
# Install, upgrade and remove the real .deb (Debian/Ubuntu: apt + dpkg) or .rpm (Fedora: dnf + rpm) on this
# machine's CPU, as a user would:
#  1. package metadata and file list;
#  2. fresh install of NEW (apt-get install ./x.deb | dnf install ./x.rpm): kl/kiteline in /usr/bin report
#     VERSION, `kl doctor` fails before `kl setup` and passes after it (throwaway KITELINE_HOME);
#  3. remove (apt-get remove | dnf remove): every packaged file is gone;
#  4. upgrade: install OLD (dpkg -i | dnf install), then NEW over it (apt-get install | dnf upgrade): one package,
#     VERSION (the packages are unsigned: rpm 6 refuses plain `rpm -i/-U` of them, dnf installs local files);
#     the package scripts print "run `kl install` again" on upgrade only and "run `kl uninstall`" on removal only;
#  5. purge (apt-get purge | rpm -e): every packaged file and /usr/share/doc/kiteline are gone, nothing registered.
# Needs root or sudo; changes the system, so CI only (.github/workflows/package-tests.yml).
# Usage: tests/packaging/linux-pkg.sh deb|rpm NEW_DIR VERSION OLD_DIR OLD_VERSION
#   *_DIR hold the packages (kiteline_<v>_<arch>.deb / kiteline-<v>-1.<arch>.rpm); *VERSION = `kl --version`.
set -u
[ $# = 5 ] || { echo "usage: $0 deb|rpm NEW_DIR VERSION OLD_DIR OLD_VERSION" >&2; exit 2; }
KIND=$1 NEW_DIR=$(cd "$2" && pwd) V=$3 OLD_DIR=$(cd "$4" && pwd) OLDV=$5
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
step(){ echo; echo "== $1"; }
SUDO=; [ "$(id -u)" = 0 ] || SUDO=sudo
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT
one() { set -- $1; [ $# = 1 ] && [ -f "$1" ] && echo "$1"; }

case "$KIND" in
  deb)
    arch=$(dpkg --print-architecture)
    new=$(one "$NEW_DIR/kiteline_*_$arch.deb") || { bad "no single $arch .deb in $NEW_DIR"; exit 1; }
    old=$(one "$OLD_DIR/kiteline_*_$arch.deb") || { bad "no single $arch .deb in $OLD_DIR"; exit 1; }
    NAMETAG=Package
    meta() { dpkg-deb -f "$1" "$2"; }
    files() { dpkg-deb -c "$1" | awk '$1 !~ /^d/ { sub(/^\./, "", $6); print $6 }'; }
    installed() { dpkg-query -W -f '${Status} ${Version}' kiteline 2>/dev/null; }
    fresh() { $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$1"; }
    remove() { $SUDO apt-get remove -y kiteline; }
    install_old() { $SUDO dpkg -i "$1"; }
    upgrade() { $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$1"; }
    purge() { $SUDO apt-get purge -y kiteline; }
    pkgver() { meta "$1" Version; }
    gone() { s=$(installed); [ -z "$s" ] || [[ "$s" == *not-installed* ]] || [[ "$s" == "deinstall ok config-files"* && "$1" = remove ]]; }
    ;;
  rpm)
    arch=$(rpm --eval '%{_arch}')
    new=$(one "$NEW_DIR/kiteline-*.$arch.rpm") || { bad "no single $arch .rpm in $NEW_DIR"; exit 1; }
    old=$(one "$OLD_DIR/kiteline-*.$arch.rpm") || { bad "no single $arch .rpm in $OLD_DIR"; exit 1; }
    NAMETAG=NAME
    meta() { rpm -qp --qf "%{$2}" "$1"; }
    files() { rpm -qp --qf '[%{FILEMODES:perms} %{FILENAMES}\n]' "$1" | awk '$1 !~ /^d/ { print $2 }'; }
    installed() { rpm -q --qf '%{NAME} %{VERSION}-%{RELEASE}\n' kiteline 2>/dev/null; }
    fresh() { $SUDO dnf install -y "$1"; }
    remove() { $SUDO dnf remove -y kiteline; }
    install_old() { $SUDO dnf install -y "$1"; }
    upgrade() { $SUDO dnf upgrade -y "$1"; }
    purge() { $SUDO rpm -e kiteline; }
    pkgver() { rpm -qp --qf '%{VERSION}-%{RELEASE}' "$1"; }
    gone() { ! rpm -q kiteline >/dev/null 2>&1; }
    ;;
  *) echo "kind must be deb or rpm" >&2; exit 2 ;;
esac
echo "$KIND on $arch: new $(basename "$new") ($V), old $(basename "$old") ($OLDV)"
NEWPV=$(pkgver "$new") OLDPV=$(pkgver "$old")

step "1. metadata"
files "$new" | sort > "$W/files"; cat "$W/files"
[ "$(meta "$new" "$NAMETAG")" = kiteline ] && ok "package name kiteline" || bad "package name"
for f in /usr/bin/kl /usr/bin/kiteline /usr/share/doc/kiteline/LICENSE /usr/share/doc/kiteline/NOTICE; do
  grep -qx "$f" "$W/files" || bad "package lacks $f"
done
if [ "$KIND" = deb ]; then dirs=$(dpkg-deb -c "$new" | awk '$1 ~ /^d/ { print $6 }'); else dirs=$(rpm -qp --qf '[%{FILEMODES:perms} %{FILENAMES}\n]' "$new" | awk '$1 ~ /^d/ { print $2 }'); fi
echo "$dirs" | grep -Eq '^\.?/usr/share/doc/kiteline/?$' && ok "the package owns /usr/share/doc/kiteline" || bad "/usr/share/doc/kiteline not owned: $dirs"
[ "$(grep -c . "$W/files")" = 4 ] && ok "files: kl, kiteline, LICENSE, NOTICE" || bad "file list: $(tr '\n' ' ' < "$W/files")"
if [ "$KIND" = deb ]; then
  [ "$(meta "$new" Architecture)" = "$arch" ] && ok "Architecture $arch" || bad "Architecture $(meta "$new" Architecture)"
  meta "$new" Recommends | grep -qw tmux && ok "Recommends tmux" || bad "Recommends: $(meta "$new" Recommends)"
else
  [ "$(meta "$new" ARCH)" = "$arch" ] && ok "Arch $arch" || bad "Arch $(meta "$new" ARCH)"
fi
gone && [ ! -e /usr/bin/kl ] && ok "not installed before the test" || { bad "kiteline already installed: $(installed)"; exit 1; }

check_bins() { # VERSION LABEL
  local b out
  for b in kl kiteline; do
    out=$("/usr/bin/$b" --version 2>&1)
    [ "$(echo "$out" | awk '{print $2}')" = "$1" ] && [ "$(stat -c %a "/usr/bin/$b")" = 755 ] && ok "$2: /usr/bin/$b --version: $out (mode 755)" || bad "$2: /usr/bin/$b: $out (want $1)"
  done
}
check_gone() { # LABEL
  local f left=""
  while read -r f; do [ -e "$f" ] && left="$left $f"; done < "$W/files"
  [ -z "$left" ] && ok "$1: every packaged file is gone" || bad "$1: left behind:$left"
}

step "2. fresh install"
fresh "$new" >"$W/fresh.log" 2>&1 && ok "fresh install of $(basename "$new")" || bad "install: $(tail -20 "$W/fresh.log")"
[[ "$(installed)" == *"$NEWPV"* ]] && ok "registered: $(installed)" || bad "registered: $(installed) (want $NEWPV)"
check_bins "$V" fresh
! grep -q 'kl install` again' "$W/fresh.log" && ok "fresh install: no upgrade note" || bad "fresh install printed the upgrade note"
hash -r; [ "$(readlink -f "$(command -v kl)")" = /usr/bin/kl ] && ok "kl on PATH ($(command -v kl))" || bad "command -v kl: $(command -v kl)"
H="$W/data"
KITELINE_HOME=$H kl doctor >"$W/doc0.log" 2>&1; rc=$?
[ $rc != 0 ] && grep -q "no phone password" "$W/doc0.log" && ok "kl doctor before setup: fails with 'no phone password'" || bad "doctor before setup (rc $rc): $(cat "$W/doc0.log")"
echo 'correct horse' | KITELINE_HOME=$H kl setup --password-stdin >"$W/setup.log" 2>&1 && ok "kl setup" || bad "setup: $(cat "$W/setup.log")"
KITELINE_HOME=$H kl doctor >"$W/doc.log" 2>&1; rc=$?
cat "$W/doc.log"
[ $rc = 0 ] && grep -q "Kiteline $V doctor" "$W/doc.log" && grep -q "phone password set" "$W/doc.log" && ok "kl doctor after setup passes" || bad "doctor (rc $rc)"

step "3. remove"
remove >"$W/rm.log" 2>&1 && ok "remove" || bad "remove: $(tail -20 "$W/rm.log")"
check_gone remove
grep -q 'run `kl uninstall`' "$W/rm.log" && ok "remove: note to run kl uninstall for the background service" || bad "remove: no kl uninstall note: $(tail -5 "$W/rm.log")"
[ ! -e /usr/share/doc/kiteline ] && ok "remove: /usr/share/doc/kiteline gone" || bad "remove: /usr/share/doc/kiteline left: $(ls -la /usr/share/doc/kiteline)"
gone remove && ok "not installed after remove: '$(installed)'" || bad "after remove: $(installed)"
[ "$KIND" = deb ] && $SUDO dpkg --purge kiteline >/dev/null 2>&1

step "4. upgrade $OLDV -> $V"
install_old "$old" >"$W/old.log" 2>&1 && ok "install old $(basename "$old")" || bad "old install: $(tail -20 "$W/old.log")"
[[ "$(installed)" == *"$OLDPV"* ]] && ok "registered: $(installed)" || bad "registered: $(installed) (want $OLDPV)"
check_bins "$OLDV" old
upgrade "$new" >"$W/up.log" 2>&1 && ok "upgrade to $(basename "$new")" || bad "upgrade: $(tail -20 "$W/up.log")"
[ "$(installed | grep -c .)" = 1 ] && [[ "$(installed)" == *"$NEWPV"* ]] && ok "one package registered: $(installed)" || bad "after upgrade: $(installed)"
check_bins "$V" upgraded
grep -q 'run `kl install` again' "$W/up.log" && ! grep -q 'kl uninstall' "$W/up.log" && ok "upgrade: note to run kl install again (no removal note)" || bad "upgrade notes: $(tail -8 "$W/up.log")"
KITELINE_HOME=$H kl doctor >/dev/null 2>&1 && ok "kl doctor after upgrade (same data folder)" || bad "doctor after upgrade"

step "5. purge"
purge >"$W/purge.log" 2>&1 && ok "purge" || bad "purge: $(tail -20 "$W/purge.log")"
check_gone purge
[ ! -e /usr/share/doc/kiteline ] && ok "/usr/share/doc/kiteline gone" || bad "/usr/share/doc/kiteline left: $(ls -la /usr/share/doc/kiteline)"
gone purge && ok "nothing registered: '$(installed)'" || bad "after purge: $(installed)"
hash -r; [ -z "$(command -v kl)" ] && ok "kl no longer on PATH" || bad "kl still at $(command -v kl)"

echo; echo "$PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]
