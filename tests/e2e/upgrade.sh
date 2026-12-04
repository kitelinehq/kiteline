#!/usr/bin/env bash
# Upgrade path, model-free and without touching the real service manager: an OLD release installed with
# install/install.sh, then the NEW release over it, with `kl install --dry-run` before and after. The plan must
# keep the same stable service path and unit/plist, copy the NEW binary there, and restart the service
# (launchd: bootout + bootstrap; systemd: restart, because `enable --now` leaves an old process running).
# launchctl/systemctl are fakes that record any call: a dry run must call none of them.
# The real launchd/systemd upgrade runs in CI only (tests/linux/systemd.sh).
# Run: tests/e2e/upgrade.sh   (needs: target/debug/kl, python3, curl, tar)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
. "$ROOT/tests/e2e/release-lib.sh"
W=$(mktemp -d "${TMPDIR:-/tmp}/kl-e2e-upgrade.XXXXXX"); W=$(cd -P "$W" && pwd)
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
cleanup(){ [ -n "${SERVE_PID:-}" ] && kill "$SERVE_PID" 2>/dev/null; rm -rf "$W"; }
trap cleanup EXIT
[ -x "$KL" ] || { echo "no $KL (cargo build -p kiteline)"; exit 1; }

NEWVER=$("$KL" --version | awk '{print $2}')
OLDVER=$(make_old_binary "$KL" "$W/kl-old")
make_release "$W/rel/old" "$W/kl-old"; make_release "$W/rel/new" "$KL"
serve "$W/rel" || exit 1

mkdir -p "$W/fake" "$W/home"
for t in launchctl systemctl; do   # (loginctl is only read, for the linger hint)
  printf '#!/bin/sh\necho "%s $*" >> "%s/service-calls"; exit 1\n' "$t" "$W" > "$W/fake/$t"; chmod +x "$W/fake/$t"
done
CURL_DIR=$(dirname "$(command -v curl)")
# k ARGS...: run with a clean environment: throwaway HOME and KITELINE_HOME, fakes first on PATH.
k(){ env -i PATH="$W/fake:/usr/bin:/bin:/usr/sbin:/sbin:$CURL_DIR" HOME="$W/home" KITELINE_HOME="$W/data" SHELL=/bin/sh LANG=C "$@"; }
inst(){ k KITELINE_INSTALL_BASE="$SERVE_URL/$1" KITELINE_INSTALL_DIR="$W/bin" sh "$ROOT/install/install.sh" >"$W/install-$1.log" 2>&1; }
STABLE="$W/data/bin/kiteline"

inst old && [ "$("$W/bin/kl" --version)" = "kl $OLDVER" ] && ok "old release $OLDVER installed" || bad "old install: $(cat "$W/install-old.log")"
k "$W/bin/kl" install --dry-run >"$W/plan-old.txt" 2>&1 && ok "kl install --dry-run (old)" || bad "dry run old: $(cat "$W/plan-old.txt")"
grep -qF "copy $W/bin/kl -> $STABLE" "$W/plan-old.txt" && ok "old plan copies the installed kl to the stable path" || bad "old plan copy: $(grep copy "$W/plan-old.txt")"
[ ! -e "$W/data/bin" ] && [ ! -e "$W/home/Library/LaunchAgents" ] && [ ! -e "$W/home/.config/systemd" ] \
  && ok "dry run wrote nothing" || bad "dry run wrote files: $(find "$W/data" "$W/home" -type f 2>/dev/null)"

# What a real `kl install` of the old version leaves behind: its copy at the stable path.
mkdir -p "$W/data/bin"; cp "$W/kl-old" "$STABLE"
inst new && [ "$("$W/bin/kl" --version)" = "kl $NEWVER" ] && ok "new release $NEWVER installed over $OLDVER" || bad "new install: $(cat "$W/install-new.log")"
grep -q "restart it on this version with:  kl install" "$W/install-new.log" && ok "installer says the service still runs the old copy" || bad "no restart hint: $(cat "$W/install-new.log")"
k "$W/bin/kl" install --dry-run >"$W/plan-new.txt" 2>&1 && ok "kl install --dry-run (new)" || bad "dry run new: $(cat "$W/plan-new.txt")"
grep -qF "copy $W/bin/kl -> $STABLE" "$W/plan-new.txt" && ok "new plan copies the new kl to the same stable path" || bad "new plan copy: $(grep copy "$W/plan-new.txt")"
diff <(grep '^    | ' "$W/plan-old.txt") <(grep '^    | ' "$W/plan-new.txt") >/dev/null && grep -qF "$STABLE" <(grep '^    | ' "$W/plan-new.txt") \
  && ok "service definition unchanged and points at the stable path" || bad "service definition changed between versions"
if [ "$(uname -s)" = Darwin ]; then
  b=$(grep -n '\$ launchctl bootout' "$W/plan-new.txt" | cut -d: -f1); s=$(grep -n '\$ launchctl bootstrap' "$W/plan-new.txt" | cut -d: -f1)
  [ -n "$b" ] && [ -n "$s" ] && [ "$b" -lt "$s" ] && ok "launchd: bootout then bootstrap (restarts on the new copy)" || bad "launchd restart: $(cat "$W/plan-new.txt")"
else
  grep -q '\$ systemctl --user restart kiteline.service' "$W/plan-new.txt" && ok "systemd: restart (an upgrade replaces the running process)" || bad "systemd restart: $(grep systemctl "$W/plan-new.txt")"
fi
"$STABLE" --version | grep -qF " $OLDVER" && ok "dry run left the service copy alone" || bad "stable copy changed by a dry run"
[ ! -e "$W/service-calls" ] && ok "no launchctl/systemctl call in any dry run" || bad "service manager called: $(cat "$W/service-calls")"

echo; echo "$PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]
