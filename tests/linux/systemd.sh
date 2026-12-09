#!/usr/bin/env bash
# The real background service under systemd --user, on this Linux machine (CI: the Ubuntu runner, with
# lingering turned on by the workflow). Installs an OLD release with install/install.sh, runs `kl install`,
# checks the unit, kill -9 restart, then upgrades: install.sh with the NEW release + `kl install` must restart the
# service on the new version at the same stable path, and leave config, sign-in files and Claude hook settings
# byte-for-byte untouched. Ends with `kl uninstall`. (tests/linux/systemd-docker.sh adds linger-off and reboot.)
#
# Writes ~/.config/systemd/user/kiteline.service, so it only runs where that is safe: CI (CI=true) or
# KL_SYSTEMD_HOST=1, and never over an existing kiteline.service. Without systemd --user, or over an existing unit,
# it skips (exit 0), except under CI=true, where both are failures (exit 1) so a broken runner cannot pass silently.
# Run: tests/linux/systemd.sh   (needs: Linux, systemd --user, target/debug/kl, python3, curl)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
skip(){ echo "SKIP  $*"; exit 0; }
# In CI the job exists to run this test, so a missing user manager or a leftover unit is a failure, not a skip.
need(){ if [ "${CI:-}" = true ]; then echo "FAIL  $* (CI=true: this job must run the test)"; exit 1; fi; skip "$@"; }
[ "$(uname -s)" = Linux ] || skip "not Linux"
[ "${CI:-}" = true ] || [ "${KL_SYSTEMD_HOST:-}" = 1 ] || skip "writes a real user unit; set KL_SYSTEMD_HOST=1 to run outside CI"
systemctl --user show-environment >/dev/null 2>&1 || need "systemd --user is not available (no user manager / XDG_RUNTIME_DIR)"
UNIT="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/kiteline.service"
[ -e "$UNIT" ] && need "$UNIT already exists; not touching a real install"
[ -x "$KL" ] || { echo "no $KL (cargo build -p kiteline)"; exit 1; }

. "$ROOT/tests/e2e/release-lib.sh"
W=$(mktemp -d "${TMPDIR:-/tmp}/kl-systemd.XXXXXX")
export KITELINE_HOME="$W/data"                # the unit gets KITELINE_HOME too, so nothing lands in ~/.local/share
PORT=$((32000 + RANDOM % 8000)); H="http://127.0.0.1:$PORT/api/health"
fails=0; pass(){ echo "PASS  $*"; }; fail(){ echo "FAIL  $*"; fails=$((fails+1)); }
cleanup(){ "$W/bin/kl" uninstall >/dev/null 2>&1; [ -n "${SERVE_PID:-}" ] && kill "$SERVE_PID" 2>/dev/null; rm -rf "$W"; }
trap cleanup EXIT
main_pid(){ systemctl --user show kiteline.service -p MainPID --value; }
# Which binary the service runs, by content: the exe of its main process (Linux /proc). Health versions can't tell
# the patched "old" fixture from the new build in optimized release binaries, so versions come from --version only.
exe_hash(){ p=$(main_pid); [ -n "$p" ] && [ "$p" != 0 ] && sha256_of "/proc/$p/exe" 2>/dev/null; }
wait_bin(){ for _ in $(seq 1 40); do curl -fs "$H" >/dev/null 2>&1 && [ "$(exe_hash)" = "$1" ] && return 0; sleep 0.5; done; return 1; }
hashes(){ (cd "$W" && find data home -type f ! -path 'data/bin/*' ! -path 'data/logs/*' ! -name '*.sock' ! -name 'runtime.json' ! -name '*.pid' | sort | while read -r f; do echo "$(sha256_of "$f") $f"; done); }

NEWVER=$("$KL" --version | awk '{print $2}')
OLDVER=$(make_old_binary "$KL" "$W/kl-old")
make_release "$W/rel/old" "$W/kl-old"; make_release "$W/rel/new" "$KL"
OLDH=$(sha256_of "$W/kl-old"); NEWH=$(sha256_of "$KL")
serve "$W/rel" || exit 1
inst(){ KITELINE_INSTALL_BASE="$SERVE_URL/$1" KITELINE_INSTALL_DIR="$W/bin" sh "$ROOT/install/install.sh" >"$W/install-$1.log" 2>&1; }

echo "--- install $OLDVER and start the service"
inst old && [ "$("$W/bin/kl" --version)" = "kl $OLDVER" ] && pass "install.sh: $OLDVER" || fail "install.sh old: $(cat "$W/install-old.log")"
echo 'correct horse' | "$W/bin/kl" setup --password-stdin >/dev/null
printf 'port = %s\ncodex_server = false\nscan_interval_secs = 5\n' "$PORT" > "$KITELINE_HOME/config.toml"
"$W/bin/kl" install >"$W/kl-install-1.log" 2>&1 && pass "kl install" || fail "kl install: $(cat "$W/kl-install-1.log")"
[ -f "$UNIT" ] && grep -q "ExecStart=\"$KITELINE_HOME/bin/kiteline\" serve" "$UNIT" && pass "unit runs the stable copy" || fail "unit: $(cat "$UNIT" 2>&1)"
systemctl --user is-enabled kiteline.service | grep -q enabled && pass "unit enabled" || fail "unit not enabled"
wait_bin "$OLDH" && pass "service answers, running the $OLDVER binary" || fail "service not up on the $OLDVER binary (exe $(exe_hash)): $(journalctl --user -u kiteline.service -n 20 --no-pager 2>&1)"
"$W/bin/kl" status >/dev/null && pass "kl status" || fail "kl status"
"$W/bin/kl" doctor 2>&1 | grep -q 'lingering on' && pass "doctor sees lingering on" || fail "doctor linger: $("$W/bin/kl" doctor 2>&1 | grep -i linger)"

# Claude hooks into a settings file of our own (with a hook of the user's), pointing at the stable copy.
mkdir -p "$W/home/.claude"
echo '{"theme":"dark","hooks":{"Stop":[{"matcher":"*","hooks":[{"type":"command","command":"say done"}]}]}}' > "$W/home/.claude/settings.json"
"$W/bin/kl" hooks install --settings "$W/home/.claude/settings.json" >/dev/null && grep -q "$KITELINE_HOME/bin/kiteline' hook # kiteline" "$W/home/.claude/settings.json" \
  && pass "hooks installed, command uses the stable copy" || fail "hooks: $(cat "$W/home/.claude/settings.json")"

echo "--- crash: kill -9 -> restart"
P1=$(main_pid); kill -9 "$P1"; sleep 4
P2=$(main_pid); [ "$P2" != "$P1" ] && [ "$P2" != 0 ] && wait_bin "$OLDH" && pass "restarted after kill -9" || fail "not restarted ($P1 -> $P2)"

echo "--- upgrade to $NEWVER"
hashes > "$W/before.txt"; cp "$UNIT" "$W/unit.before"
inst new && [ "$("$W/bin/kl" --version)" = "kl $NEWVER" ] && pass "install.sh: $NEWVER over $OLDVER" || fail "install.sh new: $(cat "$W/install-new.log")"
grep -q "restart it on this version with:  kl install" "$W/install-new.log" && pass "install.sh says to run kl install" || fail "no kl install hint"
P2b=$(main_pid); [ "$P2b" = "$P2" ] && [ "$(exe_hash)" = "$OLDH" ] && curl -fs "$H" >/dev/null && pass "service untouched until kl install" || fail "service changed by install.sh alone ($P2 -> $P2b)"
"$W/bin/kl" install >"$W/kl-install-2.log" 2>&1 && pass "kl install (upgrade)" || fail "kl install upgrade: $(cat "$W/kl-install-2.log")"
wait_bin "$NEWH" && pass "service restarted on the $NEWVER binary" || fail "service not on the new binary after upgrade (exe $(exe_hash))"
P3=$(main_pid); [ "$P3" != "$P2" ] && pass "new main process" || fail "same PID $P3 after upgrade"
[ "$(sha256_of "$KITELINE_HOME/bin/kiteline")" = "$(sha256_of "$KL")" ] && pass "stable copy replaced in place" || fail "stable copy not the new binary"
diff -u "$W/unit.before" "$UNIT" && pass "unit file unchanged" || fail "unit file changed"
hashes > "$W/after.txt"
diff -u "$W/before.txt" "$W/after.txt" && pass "config, sign-in files and hook settings untouched ($(wc -l < "$W/after.txt" | tr -d ' ') files)" || fail "files changed by the upgrade"
"$W/bin/kl" hooks status --settings "$W/home/.claude/settings.json" | grep -q '^Installed' && pass "hooks still installed (status)" || fail "hooks status after upgrade"
echo '{"hook_event_name":"Stop","session_id":"x"}' | "$KITELINE_HOME/bin/kiteline" hook && pass "hook command runs the new copy" || fail "hook command failed"

echo "--- uninstall"
"$W/bin/kl" uninstall >/dev/null 2>&1; sleep 1
[ ! -e "$UNIT" ] && ! systemctl --user is-active -q kiteline.service && pass "uninstall stops and removes the unit" || fail "still installed"
[ -f "$KITELINE_HOME/config.toml" ] && pass "settings kept after uninstall" || fail "settings removed"

echo; [ $fails = 0 ] && echo "all passed" || echo "$fails FAILED"; exit $fails
