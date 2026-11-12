#!/usr/bin/env bash
# End-to-end: real Claude Code (haiku, a few cents) in a private tmux server, hooks installed into a
# throwaway project's .claude/settings.json (the user's global settings are not touched), real `kl serve`,
# and the phone simulated with curl through the authenticated API.
#
# Cases: phone allows · phone denies with a message · desk answers first (card withdrawn) · Kiteline down
# (desk dialog still works, nothing auto-allowed).
#
# Run: tests/e2e/claude-approvals.sh   (needs: claude logged in, tmux, target/debug/kl)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="$ROOT/target/debug/kl"
W="$ROOT/target/e2e"           # short path: the hook socket lives here (Unix socket paths max ~104 bytes)
rm -rf "$W"; mkdir -p "$W/proj"
export KITELINE_HOME="$W/data"
PORT=$((21000 + RANDOM % 9000))
B="http://127.0.0.1:$PORT"
T="tmux -L kle2e"
JAR="$W/jar"
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
cap(){ $T capture-pane -p -t kl | grep -v '^\s*$' | tail -${1:-8} | sed 's/^/      | /'; }
say(){ printf '%s' "$1" | $T load-buffer -b kl - && $T paste-buffer -p -d -b kl -t kl && sleep 0.8 && $T send-keys -t kl Enter; }
approvals(){ api "$B/api/approvals"; }
wait_approval(){ for _ in $(seq 1 60); do a=$(approvals); n=$(printf '%s' "$a" | python3 -c 'import json,sys;print(len(json.load(sys.stdin)["approvals"]))' 2>/dev/null); [ "${n:-0}" -ge 1 ] && { printf '%s' "$a"; return 0; }; sleep 1; done; return 1; }
first_id(){ python3 -c 'import json,sys;print(json.load(sys.stdin)["approvals"][0]["id"])'; }
start_kl(){ "$KL" serve --port $PORT >"$W/serve.log" 2>&1 & KLPID=$!; for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && return 0; sleep 0.2; done; return 1; }
cleanup(){ $T kill-server 2>/dev/null; kill $KLPID 2>/dev/null; }
trap cleanup EXIT

echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
start_kl || { echo "kl serve did not start"; cat "$W/serve.log"; exit 1; }
CODE=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
st=$(api -H 'Content-Type: application/json' -d "{\"password\":\"correct horse\",\"pairCode\":\"$CODE\",\"name\":\"e2e phone\"}" "$B/api/auth")
[[ "$st" == *approved* ]] && ok "phone signed in via pair code" || { bad "sign-in: $st"; exit 1; }

"$KL" hooks install --settings "$W/proj/.claude/settings.json" >/dev/null && ok "hooks installed into the project settings only"
grep -q "kiteline" ~/.claude/settings.json && bad "global settings mention kiteline" || ok "global ~/.claude/settings.json untouched"

$T kill-server 2>/dev/null
$T new-session -d -s kl -x 150 -y 45 -c "$W/proj" "claude --model haiku --permission-mode default"
sleep 7
# Trust dialog for this throwaway folder: the default is now "No, exit", so pick "Yes, I trust this folder".
if $T capture-pane -p -t kl | grep -qi 'trust this folder'; then $T send-keys -t kl Down; sleep 0.3; $T send-keys -t kl Enter; sleep 6; fi
$T capture-pane -p -t kl | grep -q '❯' || { bad "Claude did not start"; cap 15; exit 1; }

# 1. Phone allows.
say "Use the Bash tool to run exactly this command and nothing else: touch f-allow.txt"$'\n'"Then reply done."
if a=$(wait_approval); then
  ok "approval reached the phone API"
  [[ "$a" == *'touch f-allow.txt'* ]] && ok "card shows the command" || bad "card text: $a"
  [[ "$a" == *transcript* ]] && bad "card leaks transcript path" || ok "no transcript path in card"
  id=$(printf '%s' "$a" | first_id)
  r=$(api -H 'Content-Type: application/json' -d '{"decision":"allow"}' "$B/api/approvals/$id")
  [[ "$r" == *'"ok":true'* ]] && ok "phone allow accepted" || bad "allow: $r"
  r2=$(api -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' -d '{"decision":"deny"}' "$B/api/approvals/$id")
  [ "$r2" = 410 ] && ok "second answer refused (410, first answer wins)" || bad "second answer got $r2"
  for _ in $(seq 1 30); do [ -f "$W/proj/f-allow.txt" ] && break; sleep 1; done
  [ -f "$W/proj/f-allow.txt" ] && ok "tool ran after phone allow" || { bad "file not created after allow"; cap; }
else bad "no approval arrived"; cap 15; fi
sleep 8

# 2. Phone denies with a message.
say "Use the Bash tool to run exactly this command and nothing else: touch f-deny.txt"$'\n'"If it is denied, reply with the exact denial reason."
if a=$(wait_approval); then
  id=$(printf '%s' "$a" | first_id)
  api -H 'Content-Type: application/json' -d '{"decision":"deny","message":"Not now: phone says no (e2e)"}' "$B/api/approvals/$id" >/dev/null
  sleep 15
  [ -f "$W/proj/f-deny.txt" ] && bad "file created despite deny" || ok "tool blocked after phone deny"
  $T capture-pane -p -t kl -S -60 | grep -q "phone says no" && ok "Claude saw the deny message" || { bad "deny message not on screen"; cap 12; }
else bad "no approval for deny case"; cap 15; fi
sleep 3

# 3. Desk answers first: card must disappear from the phone.
say "Use the Bash tool to run exactly this command and nothing else: touch f-desk.txt"$'\n'"Then reply done."
if a=$(wait_approval); then
  sleep 2
  $T send-keys -t kl Enter   # desk picks the highlighted "Yes"
  for _ in $(seq 1 30); do [ -f "$W/proj/f-desk.txt" ] && break; sleep 1; done
  [ -f "$W/proj/f-desk.txt" ] && ok "desk answer ran the tool" || { bad "desk answer did not run tool"; cap 12; }
  for _ in $(seq 1 20); do [[ "$(approvals)" == *'"approvals":[]'* ]] && break; sleep 1; done
  [[ "$(approvals)" == *'"approvals":[]'* ]] && ok "phone card withdrawn after desk answer" || bad "card still pending: $(approvals)"
else bad "no approval for desk case"; cap 15; fi
sleep 8

# 4. Kiteline down: the desk dialog must still appear, nothing auto-allowed.
kill $KLPID; wait $KLPID 2>/dev/null
say "Use the Bash tool to run exactly this command and nothing else: touch f-down.txt"$'\n'"Then reply done."
seen=0; for _ in $(seq 1 40); do $T capture-pane -p -t kl | grep -qiE 'do you want|proceed\?' && { seen=1; break; }; sleep 1; done
[ $seen = 1 ] && ok "desk dialog shown while Kiteline is down" || { bad "no desk dialog"; cap 15; }
sleep 3
[ -f "$W/proj/f-down.txt" ] && bad "auto-allowed while down" || ok "nothing auto-allowed while down"
$T send-keys -t kl Escape

grep -E "approval|hook went away|timed out" "$W/serve.log" | sed 's/^/      log: /' | tail -8
echo; echo "$PASS passed, $FAIL failed"
[ $FAIL = 0 ]
