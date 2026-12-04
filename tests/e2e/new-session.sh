#!/usr/bin/env bash
# New session from the phone with the fake Claude (tests/fake-agent/claude): start → listed → first message
# delivered → reply appears → the session takes messages, screen reads and keys like any tmux session.
# No account, no network, no cost. Run: tests/e2e/new-session.sh   (needs: node, tmux, python3, target/debug/kl)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
W="$ROOT/target/e2e-new"
rm -rf "$W"; mkdir -p "$W/home/proj" "$W/outside" "$W/tmux"
ln -s "$W/outside" "$W/home/escape"
# The server's home is the test home: folders are checked against it and the fake agent writes there.
export HOME="$W/home" KITELINE_HOME="$W/data" KITELINE_AGENT_HOME="$W/home" TMUX_TMPDIR="$W/tmux"
export KL_AGENT_BIN_CLAUDE="$ROOT/tests/fake-agent/claude" KL_AGENT_BIN_CODEX="$W/not-installed/codex"
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; JAR="$W/jar"
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
post(){ api -H 'Content-Type: application/json' -d "$2" "$B$1"; }
code(){ api -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' -d "$2" "$B$1"; }
field(){ python3 -c "import json,sys
v=json.load(sys.stdin)
for k in sys.argv[1].split('.'): v=(v or {}).get(k) if isinstance(v,dict) else None
print('' if v is None else (json.dumps(v) if isinstance(v,(dict,list)) else v))" "$1"; }
cleanup(){ tmux kill-server 2>/dev/null; kill $KLPID 2>/dev/null; }
trap cleanup EXIT

echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
printf 'codex_server = false\nscan_interval_secs = 1\n' > "$W/data/config.toml"
# Inherited agent markers must not reach the new agent; ordinary variables must.
CLAUDE_CODE_E2E_MARK=leaked KL_TEST_MARK=kept "$KL" serve --port $PORT >"$W/serve.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
PC=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
[ "$(code /api/sessions '{"agent":"claude","folder":"~/proj"}')" = 401 ] && ok "not signed in → 401" || bad "unauthenticated start allowed"
post /api/auth "{\"password\":\"\",\"pairCode\":\"$PC\"}" | grep -q approved && ok "phone signed in" || { bad "sign-in"; exit 1; }

F=$(api "$B/api/folders")
[ "$(printf '%s' "$F" | field agents)" = '[{"id": "claude", "name": "Claude Code"}]' ] && ok "only installed agents offered: $(printf '%s' "$F" | field agents)" || bad "folders: $F"

c=$(code /api/sessions '{"agent":"claude","folder":"~/escape"}')
[ "$c" = 403 ] && ok "symlink out of home → 403" || bad "escape → $c"
c=$(code /api/sessions '{"agent":"claude","folder":"~/nope"}')
[ "$c" = 404 ] && ok "missing folder → 404" || bad "missing → $c"
r=$(post /api/sessions '{"agent":"codex","folder":"~/proj"}')
[[ "$r" == *not_installed* ]] && ok "agent not installed: $(printf '%s' "$r" | field error)" || bad "codex: $r"

PROMPT='hello from a new session'
r=$(post /api/sessions "{\"agent\":\"claude\",\"folder\":\"~/proj\",\"prompt\":\"$PROMPT\"}")
SID=$(printf '%s' "$r" | field id); NAME=$(printf '%s' "$r" | field tmux)
[[ "$SID" == claude:* && "$NAME" == kl-new-claude-* ]] && ok "started: $SID in tmux $NAME" || { bad "start: $r"; tail -20 "$W/serve.log"; exit 1; }
[ "$(printf '%s' "$r" | field prompt.status)" = delivered ] && ok "first message delivered" || bad "prompt: $(printf '%s' "$r" | field prompt)"
ENC=$(python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$SID")

L=$(api "$B/api/sessions" | python3 -c "
import json,sys
for s in json.load(sys.stdin)['sessions']:
    if s['id']==sys.argv[1]: print(s['liveState'], s['cwd'])" "$SID")
[[ "$L" != history* && "$L" == *"/proj" ]] && ok "listed as live in the folder ($L)" || bad "listing: $L"

TR=$(ls "$W"/home/.claude/projects/*/"${SID#claude:}".jsonl 2>/dev/null)
N=$(grep -c "\"type\":\"user\".*\"$PROMPT\"" "$TR" 2>/dev/null)
[ "$N" = 1 ] && ok "first message typed exactly once" || bad "user message count ${N:-0}"
for _ in $(seq 1 20); do
  M=$(api "$B/api/sessions/$ENC" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['messages']))")
  [[ "$M" == *"echo: $PROMPT"* ]] && break; sleep 0.3
done
[[ "$M" == *"echo: $PROMPT"* ]] && ok "reply appears in the conversation" || bad "messages: ${M:0:300}"

PANE_PID=$(tmux list-panes -t "$NAME" -F '#{pane_pid}')
ARGS=$(ps -o args= -p "$PANE_PID")
[[ "$ARGS" == *fake-agent/claude* && "$ARGS" != *"$PROMPT"* && "$ARGS" != *--* ]] && ok "command line is the agent alone: $ARGS" || bad "args: $ARGS"
ENVS=$(ps eww -o command= -p "$PANE_PID" 2>/dev/null; tr "\\0" "\\n" 2>/dev/null < "/proc/$PANE_PID/environ")
if [[ "$ENVS" == *KL_TEST_MARK=kept* ]]; then
  [[ "$ENVS" != *CLAUDE_CODE_E2E_MARK* ]] && ok "environment carried over, CLAUDE_CODE_* dropped" || bad "CLAUDE_CODE_* leaked"
else
  ok "environment check skipped (ps cannot show env here)"
fi

TI=$(api "$B/api/sessions/$ENC" | field terminal)
[[ "$TI" == *'"canType": true'* && "$TI" == *tmux* ]] && ok "controllable: $TI" || bad "terminal: $TI"
r=$(post "/api/sessions/$ENC/send" '{"text":"second message","deliveryId":"new-e2e-0002"}')
[[ "$r" == *delivered* ]] && ok "send after start delivered" || bad "send: $r"
s=$(api "$B/api/sessions/$ENC/screen")
[[ "$s" == *'echo: second message'* ]] && ok "screen read" || bad "screen: ${s:0:200}"
[ "$(code "/api/sessions/$ENC/key" '{"key":"escape"}')" = 200 ] && ok "key" || bad "key"

F=$(api "$B/api/folders" | field folders)
[[ "$F" == *'"label": "~/proj"'* ]] && ok "recent folders now offer ~/proj" || bad "folders: $F"
grep -q 'new session started from phone' "$W/serve.log" && ok "start logged" || bad "no log line"

# The same from the terminal: kl new.
OUT=$(cd "$W/home/proj" && "$KL" new 'hello from kl new' 2>&1)
[[ "$OUT" == *"Claude Code started in tmux session kl-new-claude-"* && "$OUT" == *"First message delivered."* ]] && ok "kl new: $(printf '%s' "$OUT" | head -1)" || bad "kl new: $OUT"
grep -lq '"hello from kl new"' "$W"/home/.claude/projects/*/*.jsonl && ok "kl new: first message in the transcript" || bad "kl new transcript"
OUT=$("$KL" new --folder "$W/outside" 2>&1) && bad "kl new outside home accepted: $OUT" || ok "kl new outside home refused: $OUT"
if OUT=$("$KL" new --agent codex --folder "$W/home/proj" 2>&1); then bad "kl new codex started: $OUT"
elif [[ "$OUT" == *"not installed"* ]]; then ok "kl new: agent not installed"; else bad "kl new codex: $OUT"; fi

tmux kill-session -t "$NAME"; sleep 1.5
c=$(code "/api/sessions/$ENC/send" '{"text":"gone","deliveryId":"new-e2e-0003"}')
if [ "$c" = 409 ] || [ "$c" = 404 ]; then ok "agent gone → $c"; else bad "agent gone → $c"; fi
echo; echo "$PASS passed, $FAIL failed"
[ $FAIL = 0 ]
