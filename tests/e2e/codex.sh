#!/usr/bin/env bash
# End-to-end: Codex through Kiteline's shared app-server. Zero cost: a fake model (codex-mock.js), a temp
# CODEX_HOME (the user's ~/.codex is not touched), real `codex` desk TUI in tmux started with `kl codex`,
# real `kl serve`, phone simulated with curl.
# Cases: desk prompt → approval card on phone → phone allows → command runs · phone sends a prompt (turn/start)
# → it shows on the desk → phone denies its approval → nothing runs · desk answers first → card withdrawn.
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="$ROOT/target/debug/kl"
W="$ROOT/target/e2e-codex"
rm -rf "$W"; mkdir -p "$W/proj" "$W/agent-home/.codex" "$W/mock"
export KITELINE_HOME="$W/data" KITELINE_AGENT_HOME="$W/agent-home" CODEX_HOME="$W/agent-home/.codex" OPENAI_API_KEY=mock
MPORT=$((18000 + RANDOM % 1000))
cat > "$CODEX_HOME/config.toml" <<EOF
model = "mock-model"
model_provider = "mock"
[model_providers.mock]
name = "mock"
base_url = "http://127.0.0.1:$MPORT/v1"
wire_api = "responses"
[tui]
screen_reader_detection_done = true
[projects."$W/proj"]
trust_level = "trusted"
EOF
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; JAR="$W/jar"
T="tmux -L klcodex"
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
post(){ api -H 'Content-Type: application/json' -d "$2" "$B$1"; }
cap(){ $T capture-pane -p -t desk | grep -v '^\s*$' | tail -${1:-8} | sed 's/^/      | /'; }
say(){ printf '%s' "$1" | $T load-buffer -b k - && $T paste-buffer -p -d -b k -t desk && sleep 0.8 && $T send-keys -t desk Enter; }
codex_cards(){ api "$B/api/approvals" | python3 -c "import json,sys;print(json.dumps([a for a in json.load(sys.stdin)['approvals'] if a['harness']=='codex']))"; }
wait_card(){ for _ in $(seq 1 30); do c=$(codex_cards); [ "$c" != "[]" ] && { printf '%s' "$c"; return 0; }; sleep 1; done; return 1; }
cleanup(){ $T kill-server 2>/dev/null; kill $KLPID $MOCKPID 2>/dev/null; wait $KLPID 2>/dev/null; }
trap cleanup EXIT

node "$ROOT/tests/e2e/codex-mock.js" $MPORT "$W/mock" & MOCKPID=$!
echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
"$KL" serve --port $PORT >"$W/serve.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
PC=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
post /api/auth "{\"password\":\"\",\"pairCode\":\"$PC\"}" | grep -q approved && ok "phone signed in with the QR code alone" || { bad "sign-in"; exit 1; }
for _ in $(seq 1 50); do [ -S "$W/data/codex.sock" ] && break; sleep 0.2; done
[ -S "$W/data/codex.sock" ] && ok "kl serve started the shared Codex server" || { bad "no codex.sock"; tail "$W/serve.log"; exit 1; }
sleep 2; grep -q "connected to the Codex server" "$W/serve.log" && ok "Kiteline connected to it" || bad "not connected: $(tail -3 "$W/serve.log")"

$T kill-server 2>/dev/null
$T new-session -d -s desk -x 150 -y 40 -c "$W/proj" "$KL codex -a on-request -s workspace-write"
sleep 6
for _ in 1 2 3; do $T capture-pane -p -t desk | grep -qiE 'trust|Continue|Press enter' && { $T send-keys -t desk Enter; sleep 2.5; }; done

# 1. Desk prompt → card on the phone → phone allows.
echo "touch f-allow.txt" > "$W/mock/cmd"
say "make the file"
if c=$(wait_card); then
  [[ "$c" == *'touch f-allow.txt'* ]] && ok "Codex approval card shows the command" || bad "card: $c"
  id=$(printf '%s' "$c" | python3 -c 'import json,sys;print(json.load(sys.stdin)[0]["id"])')
  post "/api/approvals/$id" '{"decision":"allow"}' | grep -q '"ok":true' && ok "phone allowed" || bad "allow failed"
  for _ in $(seq 1 15); do [ -f "$W/proj/f-allow.txt" ] && break; sleep 1; done
  [ -f "$W/proj/f-allow.txt" ] && ok "command ran in the project folder" || { bad "file not created"; cap 12; }
  sleep 2; [ "$(codex_cards)" = "[]" ] && ok "card cleared" || bad "card left: $(codex_cards)"
else bad "no Codex approval card"; cap 15; tail -5 "$W/serve.log"; fi
sleep 2

# 2. Phone sends a prompt into the desk thread; phone denies the approval it causes.
SID=$(api "$B/api/sessions" | python3 -c "
import json,sys
for s in json.load(sys.stdin)['sessions']:
    if s['harness']=='codex': print(s['id']); break")
ENC=$(python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$SID")
TI=$(api "$B/api/sessions/$ENC" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['terminal']))")
[[ "$TI" == *'Codex server'* ]] && ok "session $SID: $TI" || bad "session info: $TI"
echo "touch f-deny.txt" > "$W/mock/cmd"
r=$(post "/api/sessions/$ENC/send" '{"text":"prompt from the phone","deliveryId":"codex-e2e-0001"}')
[[ "$r" == *'"via":"Codex server"'* ]] && ok "phone send via Codex server: $r" || bad "send: $r"
sleep 2; $T capture-pane -p -t desk -S -40 | grep -q 'prompt from the phone' && ok "phone prompt shows on the desk" || { bad "not on desk"; cap 12; }
if c=$(wait_card); then
  id=$(printf '%s' "$c" | python3 -c 'import json,sys;print(json.load(sys.stdin)[0]["id"])')
  post "/api/approvals/$id" '{"decision":"deny"}' >/dev/null
  sleep 4; [ -f "$W/proj/f-deny.txt" ] && bad "ran despite deny" || ok "phone deny: command not run"
else bad "no card for the phone's prompt"; cap 12; fi
sleep 3

# 3. Desk answers first → card withdrawn.
echo "touch f-desk.txt" > "$W/mock/cmd"
say "make another file"
if wait_card >/dev/null; then
  sleep 1; $T send-keys -t desk Enter
  for _ in $(seq 1 15); do [ -f "$W/proj/f-desk.txt" ] && break; sleep 1; done
  [ -f "$W/proj/f-desk.txt" ] && ok "desk answer ran the command" || bad "desk answer did not run"
  for _ in $(seq 1 10); do [ "$(codex_cards)" = "[]" ] && break; sleep 1; done
  [ "$(codex_cards)" = "[]" ] && ok "card withdrawn after the desk answered" || bad "card still there"
else bad "no card for desk case"; cap 12; fi

kill $KLPID; wait $KLPID 2>/dev/null
sleep 1; pgrep -f "listen unix://$W/data/codex.sock" >/dev/null && bad "Codex server left running after kl stopped" || ok "Codex server stopped with kl"
echo; echo "$PASS passed, $FAIL failed"
[ $FAIL = 0 ]
