#!/usr/bin/env bash
# Web Push end to end against a local stand-in push service (tests/e2e/push-mock.js): real `kl serve` with the
# test-only KL_PUSH_TEST_ENDPOINT, a phone signed in with a pair code, a subscription with keys the mock made.
# Fake Claude hook events and a fake live record (a stand-in process) drive it; the mock decrypts every message
# (RFC 8291) and checks the VAPID JWT (RFC 8292). Node only, 127.0.0.1 only, no account, no network.
# Run: tests/e2e/push.sh   (needs: node, curl, target/debug/kl). Takes about a minute (real 15 s turn).
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
W="$ROOT/target/e2e-push"
rm -rf "$W"; mkdir -p "$W/home" "$W/mock"
export KITELINE_HOME="$W/data" KITELINE_AGENT_HOME="$W/home"
NODE=$(command -v node)
# Only the fixture's sessions: OpenCode is discovered through its CLI, so keep it off PATH.
PATH=$(printf '%s' "$PATH" | tr ':' '\n' | while read -r d; do [ -n "$d" ] && [ ! -e "$d/opencode" ] && printf '%s:' "$d"; done)
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; JAR="$W/jar"; M="$W/mock"
PASS=0; FAIL=0; KLPID=""; MOCKPID=""; AGENTPID=""; HOOKS=""
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" -H 'Content-Type: application/json' "$@"; }
cleanup(){ for p in $HOOKS $KLPID $MOCKPID $AGENTPID; do kill "$p" 2>/dev/null; done; }
trap cleanup EXIT
got(){ [ -f "$M/got.jsonl" ] && wc -l < "$M/got.jsonl" | tr -d ' ' || echo 0; }
wait_got(){ for _ in $(seq 1 ${2:-100}); do [ "$(got)" -ge "$1" ] && return 0; sleep 0.2; done; return 1; }
# js '<expression>': evaluated with r = the mock's records (last = r.at(-1)); prints the result.
js(){ "$NODE" -e 'const r=require("fs").readFileSync(process.argv[1],"utf8").trim().split("\n").map(JSON.parse); const last=r.at(-1); console.log(eval(process.argv[2]))' "$M/got.jsonl" "$1"; }
check(){ [ "$(js "$2")" = true ] && ok "$1" || { bad "$1"; js 'JSON.stringify(last)' | sed 's/^/      | /'; }; }
# A PermissionRequest as Claude Code's hook sends it; the connection stays open (closing it withdraws the card).
hook(){
  "$NODE" -e 'const s=require("net").createConnection(process.argv[1]); s.on("connect",()=>s.write(JSON.stringify({hook_event_name:"PermissionRequest",session_id:"abc",cwd:"/work/app",permission_mode:"default",tool_name:"Bash",tool_input:{command:process.argv[2]},transcript_path:"/secret/t.jsonl"})+"\n")); s.on("data",()=>{}); setInterval(()=>{},1e6)' "$W/data/kl.sock" "$1" &
  HOOK=$!; HOOKS="$HOOKS $HOOK"
}
live(){ printf '{"pid":%s,"sessionId":"abc","status":"%s","cwd":"/work/app"}' "$AGENTPID" "$1" > "$W/home/.claude/sessions/$AGENTPID.json"; }

# Fixture: one Claude session whose first prompt is the title.
mkdir -p "$W/home/.claude/projects/-work-app" "$W/home/.claude/sessions"
printf '{"type":"user","sessionId":"abc","cwd":"/work/app","timestamp":"%s","message":{"role":"user","content":"Fix flaky checkout test"}}\n' \
  "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$W/home/.claude/projects/-work-app/abc.jsonl"
# Stands in for the live Claude process its ~/.claude/sessions/<pid>.json names.
"$NODE" -e 'setInterval(()=>{},1e6)' & AGENTPID=$!
live idle

"$NODE" "$ROOT/tests/e2e/push-mock.js" "$M" & MOCKPID=$!
for _ in $(seq 1 50); do [ -s "$M/port" ] && break; sleep 0.1; done
MOCK="http://127.0.0.1:$(cat "$M/port")"

echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
printf 'codex_server = false\nscan_interval_secs = 1\n' > "$W/data/config.toml"
KL_PUSH_TEST_ENDPOINT="$MOCK" "$KL" serve --port $PORT >"$W/serve.log" 2>&1 & KLPID=$!
for _ in $(seq 1 100); do curl -s "$B/api/health" >/dev/null && break; sleep 0.1; done
grep -q "KL_PUSH_TEST_ENDPOINT is set" "$W/serve.log" && ok "the test-only endpoint is announced in the log" || bad "no warning for KL_PUSH_TEST_ENDPOINT"

PC=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
api -d "{\"password\":\"\",\"pairCode\":\"$PC\"}" "$B/api/auth" | grep -q approved && ok "phone signed in with a pair code" || { bad "sign-in"; exit 1; }
api "$B/api/push" > "$W/state.json"
"$NODE" -e 'process.stdout.write(require(process.argv[1]).publicKey)' "$W/state.json" > "$M/vapid.txt"
[ "$(api -o /dev/null -w '%{http_code}' -X PUT --data @"$M/sub.json" "$B/api/push/subscription")" = 200 ] && ok "subscribed with test-generated P-256 keys" || bad "subscribe"
api "$B/api/push" | grep -q '"subscribed":true' && ok "GET /api/push: subscribed" || bad "not subscribed"
# state(): the fixture session's live state as the server lists it.
state(){ api "$B/api/sessions" | "$NODE" -e 'let d="";process.stdin.on("data",c=>d+=c).on("end",()=>{const s=(JSON.parse(d).sessions||[]).find(s=>s.id==="claude:abc");console.log(s?s.liveState:"")})'; }
wait_state(){ for _ in $(seq 1 100); do [ "$(state)" = "$1" ] && return 0; sleep 0.2; done; return 1; }
wait_state open && ok "the server scanned the fixture (open)" || bad "fixture not listed"
live busy
wait_state working && ok "live record busy → working" || bad "never working"
T_BUSY=$(date +%s)

# 1. Approval → push, default privacy.
hook "npm run deploy -- --prod"; H1=$HOOK
wait_got 1 && ok "approval card → the push service got a message" || { bad "no push for the approval"; tail -5 "$W/serve.log"; exit 1; }
check "decrypted (aes128gcm, 86-byte header, rs 4096, padded to 256)" '!last.error && last.headerLen === 86 && last.rs === 4096 && last.paddedLen % 256 === 0'
check "VAPID JWT verifies with the server key: ES256, aud = push service origin, exp ≤ 24 h, sub" \
  "last.jwt.valid && last.jwt.keyMatches && last.jwt.header.alg === 'ES256' && last.jwt.aud === '$MOCK' && last.jwt.exp > Date.now()/1000 && last.jwt.exp <= Date.now()/1000 + 86400 && last.jwt.sub === 'https://kiteline.dev'"
check "headers: TTL 600, Urgency high, Content-Encoding aes128gcm, no Topic" \
  "last.headers.ttl === '600' && last.headers.urgency === 'high' && last.headers.contentEncoding === 'aes128gcm' && last.headers.topic === undefined"
check "payload: kind, session, agent and the session title" \
  "last.payload.v === 1 && last.payload.kind === 'approval' && last.payload.sessionId === 'claude:abc' && last.payload.agent === 'Claude Code' && last.payload.title === 'Fix flaky checkout test'"
check "payload: no command, no folder, no path by default" \
  "!JSON.stringify(last.payload).includes('npm run deploy') && !JSON.stringify(last.payload).includes('/work') && !JSON.stringify(last.payload).includes('secret') && last.payload.detail === undefined"

# 2. Show the command: on.
[ "$(api -o /dev/null -w '%{http_code}' -X PUT -d '{"showDetails":true}' "$B/api/push/settings")" = 200 ] && ok "show the command: on" || bad "settings"
hook "npm run deploy -- --prod"; H2=$HOOK
wait_got 2 && check "with show-details the tool and command are in the message" "last.payload.detail === 'Bash: npm run deploy -- --prod'" || bad "no second push"
kill $H1 $H2 2>/dev/null

# kl doctor: key, subscribed phones, the test-only endpoint, and a quick-tunnel address (runtime.json says so).
cp "$W/data/runtime.json" "$W/runtime.bak"
"$NODE" -e 'const f=process.argv[1]; const j=require(f); j.tunnelUrl="https://sample-words-here.trycloudflare.com"; require("fs").writeFileSync(f, JSON.stringify(j))' "$W/data/runtime.json"
KL_TAILSCALE_BIN="$W/none" "$KL" doctor > "$W/doctor.log" 2>&1 # never the real Tailscale CLI
cp "$W/runtime.bak" "$W/data/runtime.json"
grep -q "push signing key present (private)" "$W/doctor.log" && grep -q "1 phone(s) with notifications on" "$W/doctor.log" \
  && ok "doctor: key present, one phone subscribed" || { bad "doctor notifications"; sed -n '/^Notifications/,/^Agents/p' "$W/doctor.log"; }
grep -q "✗ the server runs with KL_PUSH_TEST_ENDPOINT" "$W/doctor.log" && ok "doctor: flags the test-only endpoint" || bad "doctor: test endpoint not flagged"
grep -q "quick tunnel" "$W/doctor.log" && grep -q "kl serve --tailscale" "$W/doctor.log" && ok "doctor: quick-tunnel warning with the fix" || bad "doctor: no quick-tunnel warning"

# 3. The app on screen holds the push; it goes once the app is away (the card still waits).
[ "$(api -o /dev/null -w '%{http_code}' -d '{"visible":true}' "$B/api/presence")" = 204 ] && ok "presence: visible" || bad "presence"
hook "make release"; H3=$HOOK
sleep 3
[ "$(got)" = 2 ] && ok "no push while the app is on screen" || bad "pushed while the app was on screen"
api -o /dev/null -d '{"visible":false}' "$B/api/presence"
wait_got 3 && check "held push sent once the app went away" "last.payload.kind === 'approval' && last.payload.detail === 'Bash: make release'" || bad "held push never sent"
kill $H3 2>/dev/null

# 4. A turn of 15 s or more ends (live record busy → idle) and stays ended: "finished". 20 s of work leaves room
# for scan timing.
now=$(date +%s); [ $((now - T_BUSY)) -lt 20 ] && sleep $((20 - (now - T_BUSY)))
live idle
wait_got 4 125 && check "finished turn → 'finished' push" "last.payload.kind === 'finished' && last.payload.title === 'Fix flaky checkout test' && last.payload.detail === undefined" \
  || { bad "no 'finished' push"; tail -5 "$W/serve.log"; }

# 5. Test notification: no computer name (it shows on the lock screen).
api "$B/api/push/test" -d '{}' | grep -q '"status":"sent"' && ok "test notification sent" || bad "test notification"
wait_got 5 && check "test notification: fixed text, no hostname" "last.payload.kind === 'test' && last.payload.title === 'Sent from Kiteline on your computer.'" || bad "no test push"

# 6. The push service says the subscription is gone (410): dropped, and it cannot be put back.
echo 410 > "$M/status"
hook "rm -rf build"; H5=$HOOK
wait_got 6 && check "the mock answered 410" "last.answered === 410" || bad "no push for the 410 case"
for _ in $(seq 1 50); do api "$B/api/push" | grep -q '"subscribed":false' && break; sleep 0.1; done
api "$B/api/push" | grep -q '"subscribed":false' && ok "410 → subscription removed" || bad "subscription kept after 410"
[ "$(api -o /dev/null -w '%{http_code}' -X PUT --data @"$M/sub.json" "$B/api/push/subscription")" = 409 ] && ok "the dead endpoint is refused afterwards (409)" || bad "dead endpoint accepted again"
kill $H5 2>/dev/null
! grep -q "push/phone-1" "$W/serve.log" && ok "the endpoint never appears in the log" || bad "endpoint logged"
! grep -q "phone-1" "$W/data/devices.json" && ok "devices.json no longer holds it" || bad "devices.json still has the endpoint"

echo
[ $FAIL = 0 ] && echo "all $PASS passed" || { echo "$FAIL FAILED, $PASS passed"; exit 1; }
