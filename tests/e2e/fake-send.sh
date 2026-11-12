#!/usr/bin/env bash
# Send path with the fake Claude (tests/fake-agent/claude) in tmux. No account, no network, no cost, so it
# runs in CI on Linux and macOS. Confirms delivery through the transcript (no hooks installed).
# Run: tests/e2e/fake-send.sh   (needs: node, tmux, target/debug/kl)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
W="$ROOT/target/e2e-fake"
rm -rf "$W"; mkdir -p "$W/home" "$W/proj"
export KITELINE_HOME="$W/data" KITELINE_AGENT_HOME="$W/home"
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; JAR="$W/jar"
T="tmux -L klfake"
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
post(){ api -H 'Content-Type: application/json' -d "$2" "$B$1"; }
code(){ api -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' -d "$2" "$B$1"; }
cap(){ $T capture-pane -p -t a | grep -v '^\s*$' | tail -${1:-8} | sed 's/^/      | /'; }
cleanup(){ $T kill-server 2>/dev/null; kill $KLPID 2>/dev/null; }
trap cleanup EXIT

echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
printf 'codex_server = false\nscan_interval_secs = 1\n' > "$W/data/config.toml"
"$KL" serve --port $PORT >"$W/serve.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
PC=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
post /api/auth "{\"password\":\"\",\"pairCode\":\"$PC\"}" | grep -q approved && ok "phone signed in" || { bad "sign-in"; exit 1; }

$T kill-server 2>/dev/null
$T new-session -d -s a -x 120 -y 30 -c "$W/proj" "env HOME=$W/home node $ROOT/tests/fake-agent/claude"
sleep 1.5
SID=""
for _ in $(seq 1 20); do
  SID=$(api "$B/api/sessions" | python3 -c "
import json,sys
for s in json.load(sys.stdin)['sessions']:
    if s['liveState']!='history': print(s['id']); break")
  [ -n "$SID" ] && break; sleep 0.5
done
[ -n "$SID" ] && ok "fake agent listed as live ($SID)" || { bad "not listed"; "$KL" sessions --all 2>&1 | head; cap; exit 1; }
ENC=$(python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$SID")
TI=$(api "$B/api/sessions/$ENC" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['terminal']))")
[[ "$TI" == *'"canType": true'* && "$TI" == *tmux* ]] && ok "terminal: $TI" || bad "terminal info: $TI"

r=$(post "/api/sessions/$ENC/send" '{"text":"hello from the phone","deliveryId":"fake-delivery-1"}')
[[ "$r" == *delivered* ]] && ok "delivered (confirmed from the transcript): $r" || bad "send: $r"
sleep 1; $T capture-pane -p -t a | grep -q 'echo: hello from the phone' && ok "agent got it" || { bad "agent screen"; cap; }
r2=$(post "/api/sessions/$ENC/send" '{"text":"hello from the phone","deliveryId":"fake-delivery-1"}')
[ "$r2" = "$r" ] && ok "same deliveryId: same result" || bad "repeat: $r2"
TR=$(ls "$W"/home/.claude/projects/*/*.jsonl)
N=$(grep -c '"type":"user".*"hello from the phone"' "$TR")
[ "$N" = 1 ] && ok "typed exactly once" || bad "user message count $N"

$T send-keys -t a -l "desk typing"; sleep 0.5
r=$(post "/api/sessions/$ENC/send" '{"text":"must not appear","deliveryId":"fake-delivery-2"}')
[[ "$r" == *desk_typing* ]] && ok "desk typing → refused" || bad "desk: $r"
$T send-keys -t a C-u; sleep 0.5

BODY=$(python3 -c "import json;print(json.dumps({'text':'line one\x1b[201~\nline two','deliveryId':'fake-delivery-3'}))")
r=$(post "/api/sessions/$ENC/send" "$BODY")
[[ "$r" == *delivered* ]] && ok "multi-line delivered" || bad "multi: $r"
sleep 0.8
python3 - "$TR" <<'EOF' && ok "one message, two lines, ESC stripped" || bad "transcript: $(tail -2 "$TR")"
import json,sys
users=[json.loads(l)['message']['content'] for l in open(sys.argv[1]) if '"type": "user"' in l or '"type":"user"' in l]
sys.exit(0 if users[-1]=='line one[201~\nline two' else 1)
EOF

s=$(api "$B/api/sessions/$ENC/screen")
[[ "$s" == *'echo: line one'* ]] && ok "screen read" || bad "screen: ${s:0:200}"
[ "$(code "/api/sessions/$ENC/key" '{"key":"escape"}')" = 200 ] && ok "key" || bad "key"
$T copy-mode -t a
r=$(post "/api/sessions/$ENC/send" '{"text":"after copy mode","deliveryId":"fake-delivery-4"}')
[[ "$r" == *delivered* ]] && ok "copy mode cancelled, then delivered" || bad "copy mode: $r"

$T kill-server; sleep 1.5
c=$(code "/api/sessions/$ENC/send" '{"text":"gone","deliveryId":"fake-delivery-5"}')
if [ "$c" = 409 ] || [ "$c" = 404 ]; then ok "agent gone → $c"; else bad "agent gone → $c"; fi
echo; echo "$PASS passed, $FAIL failed"
[ $FAIL = 0 ]
