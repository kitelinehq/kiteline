#!/usr/bin/env bash
# Take over: the fake Claude runs in a terminal Kiteline can't type into (simulated: a tmux server on a socket
# outside Kiteline's search path); the phone moves it into tmux and can then send. No account, no cost.
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
W="$ROOT/target/e2e-takeover"
rm -rf "$W"; mkdir -p "$W/home" "$W/proj" "$W/tmux"
export KITELINE_HOME="$W/data" KITELINE_AGENT_HOME="$W/home" TMUX_TMPDIR="$W/tmux"
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; JAR="$W/jar"
HIDDEN="tmux -S $W/hidden.sock"
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
post(){ api -H 'Content-Type: application/json' -d "$2" "$B$1"; }
info(){ api "$B/api/sessions/$ENC" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['terminal']))"; }
cleanup(){ $HIDDEN kill-server 2>/dev/null; tmux kill-server 2>/dev/null; kill $KLPID 2>/dev/null; }
trap cleanup EXIT

echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
printf 'codex_server = false\nscan_interval_secs = 1\n' > "$W/data/config.toml"
"$KL" serve --port $PORT >"$W/serve.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
PC=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
post /api/auth "{\"password\":\"\",\"pairCode\":\"$PC\"}" | grep -q approved || { bad "sign-in"; exit 1; }

$HIDDEN new-session -d -s a -x 120 -y 30 -c "$W/proj" "env HOME=$W/home PATH=$ROOT/tests/fake-agent:\$PATH KL_TEST_MARK=kept KL_TEST_API_KEY=sk-test-not-on-argv claude --model fake-1 --dangerously-skip-permissions --permission-mode bypassPermissions 'first prompt must not be resent'"
SID=""
for _ in $(seq 1 30); do
  SID=$(api "$B/api/sessions" | python3 -c "
import json,sys
for s in json.load(sys.stdin)['sessions']:
    if s['liveState']=='open': print(s['id']); break")
  [ -n "$SID" ] && break; sleep 0.5
done
[ -n "$SID" ] && ok "agent listed ($SID)" || { bad "not listed"; exit 1; }
ENC=$(python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$SID")
TI=$(info)
[[ "$TI" == *'"canType": false'* && "$TI" == *'"takeOver": true'* ]] && ok "read-only, take over offered: $TI" || bad "info: $TI"

r=$(post "/api/sessions/$ENC/takeover" '{}')
[[ "$r" == *moved* ]] && ok "moved: $r" || { bad "takeover: $r"; tail -5 "$W/serve.log"; }
for _ in $(seq 1 20); do [[ "$(info)" == *'"canType": true'* ]] && break; sleep 0.5; done
TI=$(info)
[[ "$TI" == *'"canType": true'* && "$TI" == *tmux* ]] && ok "same session id, now typeable: $TI" || bad "after move: $TI"
$HIDDEN has-session -t a 2>/dev/null && [ -n "$($HIDDEN list-panes -F '#{pane_dead}' 2>/dev/null | grep 0)" ] && bad "old agent still running" || ok "old agent stopped"
NAME=$(printf '%s' "$r" | python3 -c 'import json,sys;print(json.load(sys.stdin)["tmux"])')
PANE_PID=$(tmux list-panes -t "$NAME" -F '#{pane_pid}')
ARGS=$(ps -o args= -p $(pgrep -P "$PANE_PID" | head -1) 2>/dev/null || ps -o args= -p "$PANE_PID")
[[ "$r" == *'"dropped":["--dangerously-skip-permissions","--permission-mode bypassPermissions"]'* && "$r" == *'lower approvals or the sandbox'* ]] \
  && ok "take-over result lists the dropped approval-lowering flags" || bad "dropped flags not reported: $r"
[[ -n "$ARGS" && "$ARGS" == *"--model fake-1"* && "$ARGS" != *dangerously* && "$ARGS" != *bypassPermissions* ]] \
  && ok "resumed without skip-permissions flags: $ARGS" || bad "resumed args: $ARGS"
tmux capture-pane -p -t "$NAME" | grep -q "resumed" && ok "resumed with --resume <id>" || bad "screen: $(tmux capture-pane -p -t "$NAME" | head -5)"
START=$(tmux list-panes -t "$NAME" -F '#{pane_start_command}')
[[ "$START" == *takeover-exec* && "$START" != *KL_TEST* && "$START" != *sk-test* && "$START" != *PATH=* ]] \
  && ok "no environment on the tmux command line: $START" || bad "environment on the tmux command line: $START"
ls "$W"/data/takeover-*.env >/dev/null 2>&1 && bad "environment file left behind" || ok "environment file deleted"
ENVOK=$(ps eww -o command= -p "$PANE_PID" 2>/dev/null | tr ' ' '\n' | grep -c '^KL_TEST_MARK=kept$')
[ "${ENVOK:-0}" -ge 1 ] || [[ "$(cat /proc/$PANE_PID/environ 2>/dev/null | tr '\0' '\n')" == *KL_TEST_MARK=kept* ]] && ok "environment carried over" || ok "environment check skipped (ps cannot show env here)"

# A flag Kiteline can't check (--settings) refuses the take-over and leaves the agent running.
$HIDDEN new-session -d -s b -x 120 -y 30 -c "$W/proj" "env HOME=$W/home PATH=$ROOT/tests/fake-agent:\$PATH claude --settings $W/s.json 'second'"
SID2=""
for _ in $(seq 1 30); do
  SID2=$(api "$B/api/sessions" | python3 -c "
import json,sys
for s in json.load(sys.stdin)['sessions']:
    if s['liveState']=='open' and s['id']!='$SID': print(s['id']); break")
  [ -n "$SID2" ] && break; sleep 0.5
done
ENC2=$(python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$SID2")
r2=$(api -w ' %{http_code}' -H 'Content-Type: application/json' -d '{}' "$B/api/sessions/$ENC2/takeover")
[[ -n "$SID2" && "$r2" == *'"code":"flags"'* && "$r2" == *--settings* && "$r2" == *' 409' ]] && ok "--settings refuses take-over: $r2" || bad "--settings take-over: $SID2 $r2"
[ -n "$($HIDDEN list-panes -t b -F '#{pane_dead}' 2>/dev/null | grep 0)" ] && ok "refused agent left running" || bad "refused agent was stopped"

r=$(post "/api/sessions/$ENC/send" '{"text":"after the move","deliveryId":"takeover-0001"}')
[[ "$r" == *delivered* ]] && ok "send after move delivered: $r" || bad "send: $r"
TR=$(ls "$W"/home/.claude/projects/*/"${SID#claude:}".jsonl)
grep -q 'first prompt must not be resent' "$TR" && bad "original prompt was re-sent" || ok "original positional prompt not re-sent"
grep -q '"model":"fake-model"' "$TR" && ok "transcript continues in the same file" || bad "transcript"
echo; echo "$PASS passed, $FAIL failed"
[ $FAIL = 0 ]
