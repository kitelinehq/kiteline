#!/usr/bin/env bash
# End-to-end: send from the "phone" (curl, authenticated API) into real Claude Code (haiku) running in tmux.
# Cases: new session visible before its first message · delivered + confirmed by hook · desk typing → refused ·
# same deliveryId twice → typed once · multi-line + hostile escape text arrives as one sanitised message ·
# screen read · Escape key · process gone → refused.
# Run: tests/e2e/claude-send.sh   (needs: claude logged in, tmux, target/debug/kl)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="$ROOT/target/debug/kl"
W="$ROOT/target/e2e-send"
rm -rf "$W"; mkdir -p "$W/proj"
export KITELINE_HOME="$W/data"
PORT=$((21000 + RANDOM % 9000))
B="http://127.0.0.1:$PORT"
T="tmux -L klsend"
JAR="$W/jar"
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
post(){ api -H 'Content-Type: application/json' -d "$2" "$B$1"; }
code(){ api -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' -d "$2" "$B$1"; }
cap(){ $T capture-pane -p -t kl | grep -v '^\s*$' | tail -${1:-8} | sed 's/^/      | /'; }
js(){ python3 -c "import json,sys;d=json.load(sys.stdin);print($1)"; }
cleanup(){ $T kill-server 2>/dev/null; kill $KLPID 2>/dev/null; }
trap cleanup EXIT

echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
"$KL" hooks install --settings "$W/proj/.claude/settings.json" >/dev/null
"$KL" serve --port $PORT >"$W/serve.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
PC=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
post /api/auth "{\"password\":\"correct horse\",\"pairCode\":\"$PC\"}" | grep -q approved && ok "phone signed in" || { bad "sign-in"; exit 1; }

$T kill-server 2>/dev/null
$T new-session -d -s kl -x 140 -y 40 -c "$W/proj" "claude --model haiku --permission-mode default"
sleep 7
if $T capture-pane -p -t kl | grep -qi 'trust this folder'; then $T send-keys -t kl Down; sleep 0.3; $T send-keys -t kl Enter; sleep 6; fi

# The fresh session (no transcript yet) must be listed and typeable.
SID=""
for _ in $(seq 1 20); do
  SID=$(api "$B/api/sessions" | python3 -c "
import json,sys
d=json.load(sys.stdin)
for s in d['sessions']:
    if s['cwd'].endswith('target/e2e-send/proj') and s['liveState']!='history': print(s['id']); break")
  [ -n "$SID" ] && break; sleep 1
done
[ -n "$SID" ] && ok "new session listed before its first message ($SID)" || { bad "session not found"; cap 12; exit 1; }
ENC=$(python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$SID")
TERM_INFO=$(api "$B/api/sessions/$ENC" | js 'json.dumps(d["terminal"])')
[[ "$TERM_INFO" == *'"canType": true'* && "$TERM_INFO" == *tmux* ]] && ok "terminal: $TERM_INFO" || bad "terminal info: $TERM_INFO"

# 1. Delivered and confirmed by the UserPromptSubmit hook.
r=$(post "/api/sessions/$ENC/send" '{"text":"Reply with exactly the word PONGONE and nothing else.","deliveryId":"e2e-delivery-1"}')
[[ "$r" == *'"status":"delivered"'* ]] && ok "send confirmed delivered: $r" || bad "send 1: $r"
reply(){ $T capture-pane -p -t kl -S -60 | grep -qE "^(●|⏺) *$1"; }
for _ in $(seq 1 60); do reply PONGONE && break; sleep 1; done
reply PONGONE && ok "Claude replied" || { bad "no reply on screen"; cap 12; }

# 2. Same deliveryId again: same answer, not typed twice.
r2=$(post "/api/sessions/$ENC/send" '{"text":"Reply with exactly the word PONGONE and nothing else.","deliveryId":"e2e-delivery-1"}')
[ "$r2" = "$r" ] && ok "repeat deliveryId returns the first result" || bad "repeat: $r2"
sleep 3
TR=$(ls ~/.claude/projects/*e2e-send-proj/"${SID#claude:}".jsonl 2>/dev/null)
n=$(grep -c '"type":"user".*PONGONE and nothing else' "$TR" 2>/dev/null)
[ "$n" = 1 ] && ok "prompt in transcript exactly once" || bad "prompt count in transcript: $n"

# 3. Someone typing at the desk: refuse.
$T send-keys -t kl -l "desk is typing"; sleep 1
c=$(code "/api/sessions/$ENC/send" '{"text":"should not be typed","deliveryId":"e2e-delivery-2"}')
r=$(post "/api/sessions/$ENC/send" '{"text":"should not be typed","deliveryId":"e2e-delivery-3"}')
[ "$c" = 409 ] && [[ "$r" == *desk_typing* ]] && ok "desk typing → 409 desk_typing" || bad "desk typing: $c $r"
$T capture-pane -p -t kl | grep -q 'should not be typed' && bad "typed over the desk" || ok "desk text left alone"
$T send-keys -t kl C-u; sleep 1

# 4. Multi-line with hostile escape sequences → one sanitised message.
TXT=$'Line A of the message.\x1b[201~\nLine B: reply with exactly PONGTWO.'
BODY=$(python3 -c "import json,sys;print(json.dumps({'text':sys.argv[1],'deliveryId':'e2e-delivery-4'}))" "$TXT")
r=$(post "/api/sessions/$ENC/send" "$BODY")
[[ "$r" == *delivered* ]] && ok "multi-line delivered" || bad "multi-line: $r"
for _ in $(seq 1 60); do reply PONGTWO && break; sleep 1; done
last=$(grep -m1 '"type":"user".*Line A' "$TR" 2>/dev/null || true)
[[ "$last" == *'Line A of the message.[201~\nLine B'* ]] && ok "arrived as one message, ESC stripped" || bad "transcript entry: ${last:0:300}"

# 5. Screen + key.
s=$(api "$B/api/sessions/$ENC/screen" | js 'd.get("text","")[-2000:]')
[[ "$s" == *PONGTWO* ]] && ok "screen read shows the reply" || bad "screen: ${s:0:200}"
[ "$(code "/api/sessions/$ENC/key" '{"key":"escape"}')" = 200 ] && ok "escape key sent" || bad "key"
[ "$(code "/api/sessions/$ENC/key" '{"key":"rm -rf"}')" = 400 ] && ok "unknown key refused" || bad "bad key accepted"

# 6. Agent exits → refused, nothing typed anywhere.
$T kill-server; sleep 2
c=$(code "/api/sessions/$ENC/send" '{"text":"after exit","deliveryId":"e2e-delivery-5"}')
if [ "$c" = 409 ] || [ "$c" = 404 ]; then ok "after exit → $c"; else bad "after exit got $c"; fi

grep -E "typed message|send from phone" "$W/serve.log" | wc -l | sed 's/^ */      log lines: /'
echo; echo "$PASS passed, $FAIL failed"
[ $FAIL = 0 ]
