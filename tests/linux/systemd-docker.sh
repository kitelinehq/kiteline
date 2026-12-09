#!/usr/bin/env bash
# Docker variant (local only): `kl install` inside a systemd container (spike 7 image, user `dev`), incl. linger-off
# warning and a container restart as a reboot. CI runs tests/linux/systemd.sh on the runner itself instead.
set -u
C=kl-p1-systemd; IMG=${IMG:-kiteline-spike7s}
BIN=${BIN:-$(cd "$(dirname "$0")/../.." && pwd)/target-linux/x86_64-unknown-linux-musl/release/kl}
fails=0; pass(){ echo "PASS  $*"; }; fail(){ echo "FAIL  $*"; fails=$((fails+1)); }
X(){ docker exec $C bash -c "$1"; }
D(){ docker exec -u dev -e XDG_RUNTIME_DIR=/run/user/1000 -e DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus $C bash -lc "$1"; }
docker rm -f $C >/dev/null 2>&1
docker run -d --name $C --privileged --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw --tmpfs /run --tmpfs /run/lock "$IMG" >/dev/null
for i in $(seq 30); do X 'systemctl is-system-running 2>/dev/null' | grep -qE 'running|degraded' && break; sleep 1; done
docker cp "$BIN" $C:/usr/local/bin/kl && X 'chmod 755 /usr/local/bin/kl'
[ "$(X 'id -u dev')" = 1000 ] || { echo "user dev must be uid 1000"; exit 1; }
echo "--- linger off: kl install must warn"
X 'loginctl enable-linger dev'; sleep 2   # user manager needed for systemctl --user; turned off again below
D 'printf "correct horse\n" | kl setup --password-stdin >/dev/null'
X 'loginctl disable-linger dev'; X 'systemctl start user@1000.service'; sleep 1
OUT=$(D 'kl install' 2>&1); echo "$OUT" | sed 's/^/    /'
echo "$OUT" | grep -q 'enable-linger' && pass "install warns when lingering is off" || fail "no linger warning"
X 'loginctl enable-linger dev'; sleep 2
sleep 3; D 'kl status' && pass "service running after install" || fail "kl status"
X 'test -x /home/dev/.local/share/kiteline/bin/kiteline' && pass "binary copied to stable path" || fail "no stable binary"
D 'systemctl --user is-enabled kiteline.service' | grep -q enabled && pass "unit enabled" || fail "unit not enabled"
D 'kl doctor' | grep -q 'lingering on' && pass "doctor sees linger on" || fail "doctor linger"
echo "--- crash: kill -9 → restart"
PID=$(D 'systemctl --user show kiteline.service -p MainPID --value'); X "kill -9 $PID"; sleep 4
D 'kl status' >/dev/null && pass "restarted after kill -9" || fail "not restarted"
echo "--- reboot (container restart), nobody logged in"
docker restart $C >/dev/null; for i in $(seq 30); do X 'systemctl is-system-running 2>/dev/null' | grep -qE 'running|degraded' && break; sleep 1; done; sleep 5
D 'kl status' >/dev/null && pass "running after reboot without login" || fail "not running after reboot"
D 'kl uninstall' >/dev/null 2>&1; sleep 1
D 'kl status' >/dev/null 2>&1 && fail "still running after uninstall" || pass "uninstall stops it"
docker rm -f $C >/dev/null
echo; [ $fails = 0 ] && echo "all passed" || echo "$fails FAILED"; exit $fails
