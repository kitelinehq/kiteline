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

# Strict Origin: a state-changing request needs an Origin equal to the host, even with a valid cookie.
code(){ curl -s -o /dev/null -w '%{http_code}' -b "$J" -H 'content-type: application/json' "$@"; }
[ "$(code -d '{}' "$B/api/auth/logout")" = 403 ] && pass "POST without Origin refused (signed in)" || fail "no-Origin POST accepted"
[ "$(code -H 'Origin: null' -d '{}' "$B/api/auth/logout")" = 403 ] && pass "Origin: null refused" || fail "Origin null accepted"
[ "$(code -H 'Sec-Fetch-Site: same-origin' -d '{}' "$B/api/auth/logout")" = 403 ] && pass "Sec-Fetch-Site alone is not enough" || fail "Sec-Fetch-Site accepted"
[ "$(code -X PUT -d '{}' "$B/api/push/settings")" = 403 ] && pass "PUT without Origin refused" || fail "no-Origin PUT accepted"
[ "$(code -X DELETE "$B/api/push/subscription")" = 403 ] && pass "DELETE without Origin refused" || fail "no-Origin DELETE accepted"
[ "$(code -H "Origin: http://127.0.0.1:$LP" -d '{}' "$B/api/auth/logout")" = 403 ] && pass "another port is another origin" || fail "port mismatch accepted"
[ "$(code "$B/api/sessions")" = 200 ] && pass "the refused requests left the phone signed in" || fail "cookie lost"
[ "$(curl -sk -o /dev/null -w '%{http_code}' -H 'content-type: application/json' -d '{"password":"x"}' "https://127.0.0.1:$LP/api/auth")" = 403 ] \
  && pass "LAN HTTPS: POST without Origin refused" || fail "LAN no-Origin"
for v in --http1.1 --http2; do # phones use HTTP/2 over TLS: no Host header, only :authority
  [ "$(curl -sk $v -o /dev/null -w '%{http_code}' -H "Origin: https://127.0.0.1:$LP" -H 'content-type: application/json' -d '{"password":"wrong horse"}' "https://127.0.0.1:$LP/api/auth")" = 401 ] \
    && pass "LAN HTTPS $v: same-origin POST reaches sign-in" || fail "LAN same-origin $v"
done

# The hook path never uses HTTP: `kl hook` talks to the owner-only Unix socket; only a signed-in phone
# with the right Origin can answer the approval it waits for.
smode=$(stat -c '%a' "$KITELINE_HOME/kl.sock" 2>/dev/null || stat -f '%Lp' "$KITELINE_HOME/kl.sock")
[ "$smode" = 600 ] && pass "hook socket 0600" || fail "hook socket mode $smode"
printf '{"hook_event_name":"PermissionRequest","session_id":"s1","cwd":"/w","permission_mode":"default","tool_name":"Bash","tool_input":{"command":"make test"}}' \
  | "$KL" hook > "$ROOT/hook.out" & HOOK=$!
AID=""
for _ in $(seq 50); do AID=$(curl -s -b "$J" "$B/api/approvals" | grep -o '"id":"[^"]*"' | head -1 | cut -d'"' -f4); [ -n "$AID" ] && break; sleep 0.1; done
[ -n "$AID" ] && pass "kl hook → socket → approval card on the phone" || fail "no approval card"
[ "$(code -d '{"decision":"allow"}' "$B/api/approvals/$AID")" = 403 ] && pass "approval answer without Origin refused" || fail "no-Origin approval accepted"
kill -0 $HOOK 2>/dev/null && pass "hook still waiting after the refused answer" || fail "hook ended early: $(cat "$ROOT/hook.out")"
[ "$(code -H "Origin: $B" -d '{"decision":"allow"}' "$B/api/approvals/$AID")" = 200 ] && pass "same-origin answer accepted" || fail "same-origin answer"
for _ in $(seq 50); do kill -0 $HOOK 2>/dev/null || break; sleep 0.1; done
grep -q '"behavior":"allow"' "$ROOT/hook.out" && pass "kl hook printed the phone's answer" || fail "hook output: $(cat "$ROOT/hook.out")"

# Secrets at rest: every file Kiteline wrote is 0600, every folder 0700 (config.toml here is the test's own).
perm(){ stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1"; }
for f in settings.json devices.json pairing.json devices.lock push-vapid.key runtime.json tls/key.pem; do
  [ -f "$KITELINE_HOME/$f" ] || fail "$f missing"
done
loose=$(find "$KITELINE_HOME" -type f ! -path "$KITELINE_HOME/config.toml" | while read -r f; do [ "$(perm "$f")" = 600 ] || echo "$f $(perm "$f")"; done)
[ -z "$loose" ] && pass "data files 0600 ($(find "$KITELINE_HOME" -type f | wc -l | tr -d ' ') files)" || fail "not 0600: $loose"
loose=$(find "$KITELINE_HOME" -type d | while read -r d; do [ "$(perm "$d")" = 700 ] || echo "$d $(perm "$d")"; done)
[ -z "$loose" ] && pass "data folders 0700" || fail "not 0700: $loose"

"$KL" status | grep -q "is running" && pass "kl status sees the server" || fail "kl status"
kill -TERM $SRV; for _ in $(seq 30); do kill -0 $SRV 2>/dev/null || break; sleep 0.1; done
kill -0 $SRV 2>/dev/null && { fail "still running after SIGTERM"; kill -9 $SRV; } || pass "clean shutdown on SIGTERM"
[ -e "$KITELINE_HOME/runtime.json" ] && fail "runtime.json left behind" || pass "runtime.json removed"
mode=$(stat -c '%a' "$KITELINE_HOME" 2>/dev/null || stat -f '%Lp' "$KITELINE_HOME")
[ "$mode" = 700 ] && pass "data dir 0700" || fail "data dir mode $mode"
echo; [ $fails = 0 ] && echo "all passed" || echo "$fails FAILED"
exit $fails
