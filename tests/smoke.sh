#!/usr/bin/env bash
# Smoke test of the real binary over HTTP: auth, SSE live update, compression, LAN TLS, clean shutdown.
# Usage: tests/smoke.sh [path/to/kl]   (default target/debug/kl)
set -u
KL=${1:-target/debug/kl}
ROOT=$(mktemp -d "${TMPDIR:-/tmp}/kl-smoke.XXXXXX")
export KITELINE_HOME=$ROOT/data KITELINE_AGENT_HOME=$ROOT/home KL_LOG=warn
P=$((20000 + RANDOM % 20000)); LP=$((P + 1)); B=http://127.0.0.1:$P
fails=0; pass(){ echo "PASS  $*"; }; fail(){ echo "FAIL  $*"; fails=$((fails+1)); }
mkdir -p "$ROOT/home/.claude/projects/-w"
F=$ROOT/home/.claude/projects/-w/s1.jsonl
echo '{"type":"user","sessionId":"s1","cwd":"/w","message":{"content":"Smoke test session prompt"}}' > "$F"
printf 'correct horse\n' | "$KL" setup --password-stdin >/dev/null
printf 'lan = true\nlan_port = %s\nscan_interval_secs = 1\n' "$LP" > "$KITELINE_HOME/config.toml"
"$KL" serve --port "$P" & SRV=$!
for _ in $(seq 50); do curl -fs "$B/api/health" >/dev/null && break; sleep 0.1; done

J=$ROOT/jar
CODE=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
s=$(curl -s -o /dev/null -w '%{http_code}' -c "$J" -H "Origin: $B" -H 'content-type: application/json' -d "{\"password\":\"correct horse\",\"pairCode\":\"$CODE\"}" "$B/api/auth")
[ "$s" = 200 ] && pass "sign in with pair code" || fail "sign in: $s"
n=$(curl -s -b "$J" "$B/api/sessions" | grep -o '"id":"claude:s1"' | wc -l | tr -d ' ')
[ "$n" = 1 ] && pass "session listed" || fail "session list"

# SSE: connect, append to the transcript, expect a second `sessions` event within 5 s.
curl -sN -b "$J" "$B/api/events" > "$ROOT/sse" & SSE=$!
sleep 1.5
echo '{"type":"user","sessionId":"s1","message":{"content":"more"}}' >> "$F"
for _ in $(seq 50); do [ "$(grep -c '^event: sessions' "$ROOT/sse")" -ge 2 ] && break; sleep 0.1; done
[ "$(grep -c '^event: sessions' "$ROOT/sse")" -ge 2 ] && pass "SSE pushes a change" || fail "SSE: $(cat "$ROOT/sse")"
kill $SSE 2>/dev/null

enc=$(curl -s -o /dev/null -D - -H 'Accept-Encoding: br' "$B/app.js" | grep -i '^content-encoding' | tr -d '\r')
echo "$enc" | grep -qi br && pass "brotli for static assets" || fail "no compression: $enc"
csp=$(curl -s -D - -o /dev/null "$B/" | grep -ci '^content-security-policy')
[ "$csp" = 1 ] && pass "CSP on index" || fail "CSP missing"

t=$(curl -sk -o /dev/null -w '%{http_code}' "https://127.0.0.1:$LP/api/health")
[ "$t" = 200 ] && pass "LAN HTTPS listener (self-signed)" || fail "LAN HTTPS: $t"
x=$(curl -s -o /dev/null -w '%{http_code}' -H 'Origin: https://evil.example' -d '{}' -H 'content-type: application/json' "$B/api/auth")
[ "$x" = 403 ] && pass "cross-origin POST refused" || fail "cross-origin: $x"

"$KL" status | grep -q "is running" && pass "kl status sees the server" || fail "kl status"
kill -TERM $SRV; for _ in $(seq 30); do kill -0 $SRV 2>/dev/null || break; sleep 0.1; done
kill -0 $SRV 2>/dev/null && { fail "still running after SIGTERM"; kill -9 $SRV; } || pass "clean shutdown on SIGTERM"
[ -e "$KITELINE_HOME/runtime.json" ] && fail "runtime.json left behind" || pass "runtime.json removed"
mode=$(stat -c '%a' "$KITELINE_HOME" 2>/dev/null || stat -f '%Lp' "$KITELINE_HOME")
[ "$mode" = 700 ] && pass "data dir 0700" || fail "data dir mode $mode"
echo; [ $fails = 0 ] && echo "all passed" || echo "$fails FAILED"
exit $fails
