#!/usr/bin/env bash
# New session from the phone with the fake agents (tests/fake-agent/claude and codex): start → listed → first
# message delivered (reported on the event stream) → reply appears → the session takes messages, screen
# reads and keys like any tmux session. Also: the start environment (interactive login shell with a noisy
# rc file, the pane's own tmux variables), Codex before it has a transcript, a folder-trust question, kl new.
# No account, no network, no cost. Run: tests/e2e/new-session.sh   (needs: node, tmux, python3, target/debug/kl)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
W="$ROOT/target/e2e-new"
rm -rf "$W"; mkdir -p "$W/home/proj" "$W/home/trusty" "$W/home/rcbin" "$W/outside" "$W/tmux"
ln -s "$W/outside" "$W/home/escape"
touch "$W/home/trusty/.fake-agent-ask-trust"
# The server's home is the test home: folders are checked against it and the fake agents write there.
export HOME="$W/home" KITELINE_HOME="$W/data" KITELINE_AGENT_HOME="$W/home" TMUX_TMPDIR="$W/tmux"
export KL_AGENT_BIN_CLAUDE="$ROOT/tests/fake-agent/claude" KL_AGENT_BIN_CODEX="$ROOT/tests/fake-agent/codex"
export FAKE_AGENT_ENV_DIR="$W/envs"
# A login shell whose rc file is noisy and only runs in interactive shells (as a terminal window's does).
export SHELL=/bin/bash
cat > "$HOME/.bash_profile" <<'EOF'
[ -f "$HOME/.bashrc" ] && . "$HOME/.bashrc"
EOF
cat > "$HOME/.bashrc" <<'EOF'
case $- in *i*) ;; *) return ;; esac
echo "rc noise: welcome back"
printf 'more \033[1mnoise\033[0m\n'
export KL_RC_MARK=from-rc PATH="$HOME/rcbin:$PATH"
EOF
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; JAR="$W/jar"
PASS=0; FAIL=0; SKIP=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
skip(){ echo "SKIP  $1"; SKIP=$((SKIP+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
post(){ api -H 'Content-Type: application/json' -d "$2" "$B$1"; }
code(){ api -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' -d "$2" "$B$1"; }
field(){ python3 -c "import json,sys
v=json.load(sys.stdin)
for k in sys.argv[1].split('.'): v=(v or {}).get(k) if isinstance(v,dict) else None
print('' if v is None else (json.dumps(v) if isinstance(v,(dict,list)) else v))" "$1"; }
enc(){ python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$1"; }
# The `start` event for a startId from the event stream log: its prompt outcome as JSON.
start_event(){ python3 - "$W/events.log" "$1" <<'EOF'
import json,sys
for line in open(sys.argv[1], errors='replace'):
    if line.startswith('data: {'):
        v = json.loads(line[6:])
        if v.get('startId') == sys.argv[2]: print(json.dumps(v['prompt'])); break
EOF
}
wait_event(){ for _ in $(seq 1 100); do E=$(start_event "$1"); [ -n "$E" ] && break; sleep 0.3; done; echo "$E"; }
cleanup(){ tmux kill-server 2>/dev/null; kill $KLPID $ESPID 2>/dev/null; }
trap cleanup EXIT

echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
printf 'codex_server = false\nscan_interval_secs = 1\n' > "$W/data/config.toml"
# Inherited agent markers must not reach the new agent; ordinary variables must.
CLAUDE_CODE_E2E_MARK=leaked KL_TEST_MARK=kept "$KL" serve --port $PORT >"$W/serve.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
PC=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
[ "$(code /api/sessions '{"agent":"claude","folder":"~/proj"}')" = 401 ] && ok "not signed in → 401" || bad "unauthenticated start allowed"
post /api/auth "{\"password\":\"\",\"pairCode\":\"$PC\"}" | grep -q approved && ok "phone signed in" || { bad "sign-in"; exit 1; }
# Reads the cookie jar only: a second writer of the jar could race the requests below.
curl -s -N -b "$JAR" "$B/api/events" > "$W/events.log" 2>/dev/null & ESPID=$!

F=$(api "$B/api/folders")
[ "$(printf '%s' "$F" | field agents)" = '[{"id": "claude", "name": "Claude Code"}, {"id": "codex", "name": "Codex"}]' ] && ok "installed agents offered" || bad "folders: $F"
c=$(curl -s -b "$JAR" -o /dev/null -w '%{http_code}' -H 'Host: rebind.example' "$B/api/folders")
[ "$c" = 421 ] && ok "foreign Host → 421" || bad "foreign Host → $c"

c=$(code /api/sessions '{"agent":"claude","folder":"~/escape"}')
[ "$c" = 403 ] && ok "symlink out of home → 403" || bad "escape → $c"
c=$(code /api/sessions '{"agent":"claude","folder":"~/nope"}')
[ "$c" = 404 ] && ok "missing folder in home → 404" || bad "missing → $c"
r=$(post /api/sessions '{"agent":"claude","folder":"/no/such/folder"}')
[[ "$r" == *folder_refused* ]] && ok "missing folder outside home → folder_refused (nothing said about it)" || bad "outside: $r"

# --- Claude Code, with a first message ---
PROMPT='hello from a new session'
r=$(post /api/sessions "{\"agent\":\"claude\",\"folder\":\"~/proj\",\"prompt\":\"$PROMPT\",\"startId\":\"e2e-start-claude-1\"}")
SID=$(printf '%s' "$r" | field id); NAME=$(printf '%s' "$r" | field tmux)
[[ "$SID" == claude:* && "$NAME" == kl-new-claude-* ]] && ok "started: $SID in tmux $NAME" || { bad "start: $r"; tail -20 "$W/serve.log"; exit 1; }
[ "$(printf '%s' "$r" | field prompt.status)" = pending ] && ok "answered once listed; first message pending" || bad "prompt: $(printf '%s' "$r" | field prompt)"
E=$(wait_event e2e-start-claude-1)
[[ "$E" == *'"status": "delivered"'* ]] && ok "event stream: first message delivered" || bad "start event: ${E:-none}"
r=$(post /api/sessions "{\"agent\":\"claude\",\"folder\":\"~/proj\",\"prompt\":\"$PROMPT\",\"startId\":\"e2e-start-claude-1\"}")
[ "$(printf '%s' "$r" | field id)" = "$SID" ] && [ "$(printf '%s' "$r" | field prompt.status)" = delivered ] && ok "same startId → same session, final outcome" || bad "repeat: $r"
S=$(api "$B/api/starts/e2e-start-claude-1")
[ "$(printf '%s' "$S" | field prompt.status)" = delivered ] && ok "start outcome readable at /api/starts/<startId>" || bad "start status: $S"
N=$(tmux ls -F '#{session_name}' | grep -c '^kl-new-claude-')
[ "$N" = 1 ] && ok "one tmux session for one startId" || bad "$N kl-new-claude sessions"
ENC=$(enc "$SID")
# The phone may have the placeholder id; the conversation is the agent's real session.
RID=$(api "$B/api/sessions/$ENC" | field session.id)

L=$(api "$B/api/sessions" | python3 -c "
import json,sys
for s in json.load(sys.stdin)['sessions']:
    if s['id']==sys.argv[1]: print(s['liveState'], s['cwd'])" "$RID")
[[ "$L" != history* && "$L" == *"/proj" ]] && ok "listed as live in the folder ($L)" || bad "listing: $L"

TR=$(ls "$W"/home/.claude/projects/*/"${RID#claude:}".jsonl 2>/dev/null)
N=$(grep -c "\"type\":\"user\".*\"$PROMPT\"" "$TR" 2>/dev/null)
[ "$N" = 1 ] && ok "first message typed exactly once (despite the noisy rc file)" || bad "user message count ${N:-0}"
for _ in $(seq 1 20); do
  M=$(api "$B/api/sessions/$ENC" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['messages']))")
  [[ "$M" == *"echo: $PROMPT"* ]] && break; sleep 0.3
done
[[ "$M" == *"echo: $PROMPT"* ]] && ok "reply appears in the conversation" || bad "messages: ${M:0:300}"

PANE_PID=$(tmux list-panes -t "$NAME" -F '#{pane_pid}')
ARGS=$(ps -o args= -p "$PANE_PID")
[[ "$ARGS" == *fake-agent/claude* && "$ARGS" != *"$PROMPT"* && "$ARGS" != *--* ]] && ok "command line is the agent alone: $ARGS" || bad "args: $ARGS"
START_CMD=$(tmux list-panes -t "$NAME" -F '#{pane_start_command}')
[[ "$START_CMD" == *takeover-exec* && "$START_CMD" != *KL_TEST_MARK* && "$START_CMD" != *HOME=* ]] && ok "no environment in tmux's start command" || bad "start command: $START_CMD"
ls "$W"/data/takeover-*.env >/dev/null 2>&1 && bad "environment file left behind" || ok "environment file deleted"

# The agent's environment, as the fake agent recorded it.
EJ="$FAKE_AGENT_ENV_DIR/$PANE_PID.json"
envv(){ python3 -c "import json,sys;print(json.load(open(sys.argv[1])).get(sys.argv[2],''))" "$EJ" "$1"; }
if [ -f "$EJ" ]; then
  [ "$(envv KL_TEST_MARK)" = kept ] && [ -z "$(envv CLAUDE_CODE_E2E_MARK)" ] && ok "environment carried over, CLAUDE_CODE_* dropped" || bad "env: mark=$(envv KL_TEST_MARK) leaked=$(envv CLAUDE_CODE_E2E_MARK)"
  [ "$(envv KL_RC_MARK)" = from-rc ] && [[ "$(envv PATH)" == "$HOME/rcbin:"* ]] && ok "interactive login shell: .bashrc ran (PATH and variables)" || bad "rc: mark=$(envv KL_RC_MARK) PATH=$(envv PATH)"
  [ -n "$(envv TMUX)" ] && [[ "$(envv TMUX_PANE)" == %* ]] && ok "the pane's own TMUX and TMUX_PANE" || bad "TMUX=$(envv TMUX) TMUX_PANE=$(envv TMUX_PANE)"
  T=$(envv TERM); TD=$(tmux show-options -gv default-terminal)
  [ "$T" = "$TD" ] && ok "TERM is tmux's own ($T)" || bad "TERM=$T, tmux default-terminal=$TD"
else
  skip "environment checks: the fake agent wrote no environment file"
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

# --- Codex: no transcript until the first message. An older Codex session in the same folder, written just
# before the start, must not be taken for the new one. ---
OLD=019a0c3e-1111-7222-8333-444455556666
mkdir -p "$HOME/.codex/sessions/2026/11/05"
python3 - "$HOME/.codex/sessions/2026/11/05/rollout-2026-11-05T09-00-00-$OLD.jsonl" "$(cd "$HOME/proj" && pwd -P)" <<'EOF'
import json,sys
rows=[{"type":"session_meta","payload":{"id":"x","cwd":sys.argv[2]}},
      {"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"an older task"}]}}]
open(sys.argv[1],"w").write("".join(json.dumps(r)+"\n" for r in rows))
EOF
sleep 1.2 # the scan lists it
r=$(post /api/sessions '{"agent":"codex","folder":"~/proj","prompt":"hello codex","startId":"e2e-start-codex-1"}')
CID=$(printf '%s' "$r" | field id); CNAME=$(printf '%s' "$r" | field tmux)
[[ "$CID" == codex:new-* && "$CNAME" == kl-new-codex-* ]] && ok "Codex listed before it has a transcript: $CID" || { bad "codex start: $r"; tail -20 "$W/serve.log"; }
E=$(wait_event e2e-start-codex-1)
[[ "$E" == *'"status": "delivered"'* ]] && ok "Codex: first message delivered" || bad "codex start event: ${E:-none}"
D=$(api "$B/api/sessions/$(enc "$CID")")
RID=$(printf '%s' "$D" | field session.id)
[[ "$RID" == codex:* && "$RID" != "$CID" && "$RID" != "codex:$OLD" ]] && ok "the placeholder id now opens the real session ($RID)" || bad "codex detail: ${D:0:300}"
for _ in $(seq 1 20); do
  M=$(api "$B/api/sessions/$(enc "$CID")" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin).get('messages')))")
  [[ "$M" == *"echo: hello codex"* ]] && break; sleep 0.3
done
[[ "$M" == *"echo: hello codex"* ]] && ok "Codex reply appears" || bad "codex messages: ${M:0:300}"
OS=$(api "$B/api/sessions/$(enc "codex:$OLD")" | field session.liveState)
[ "$OS" = history ] && ok "the older Codex session in the folder stays history" || bad "older session: $OS"

# --- A folder the agent asks about first: the start says to answer on the Screen view. ---
r=$(post /api/sessions '{"agent":"claude","folder":"~/trusty","prompt":"after the question","startId":"e2e-start-trust-1"}')
TID=$(printf '%s' "$r" | field id)
[[ "$TID" == claude:* ]] && ok "started in a folder with a trust question" || bad "trust start: $r"
E=$(wait_event e2e-start-trust-1)
[[ "$E" == *'"code": "needs_answer"'* && "$E" == *"Screen view"* ]] && ok "first message held: needs_answer" || bad "trust event: ${E:-none}"
TENC=$(enc "$TID")
s=$(api "$B/api/sessions/$TENC/screen")
[[ "$s" == *'Do you trust the files in this folder?'* ]] && ok "the question is on the Screen view" || bad "screen: ${s:0:200}"
[ "$(code "/api/sessions/$TENC/key" '{"key":"1"}')" = 200 ] && ok "answered from the phone" || bad "key 1"
for _ in $(seq 1 10); do
  r=$(post "/api/sessions/$TENC/send" '{"text":"after the question","deliveryId":"new-e2e-trust-01"}')
  [[ "$r" == *delivered* ]] && break; sleep 0.5
done
[[ "$r" == *delivered* ]] && ok "then the message goes in" || bad "send after answer: $r"
TRID=$(api "$B/api/sessions/$TENC" | field session.id)
grep -q '"content":"after the question"' "$W"/home/.claude/projects/*/"${TRID#claude:}".jsonl 2>/dev/null && ok "typed once the question was answered" || bad "not in the transcript"

# --- The same from the terminal: kl new. ---
OUT=$(cd "$W/home/proj" && "$KL" new 'hello from kl new' 2>&1)
[[ "$OUT" == *"Claude Code started in tmux session kl-new-claude-"* && "$OUT" == *"First message delivered."* ]] && ok "kl new: $(printf '%s' "$OUT" | head -1)" || bad "kl new: $OUT"
grep -lq '"hello from kl new"' "$W"/home/.claude/projects/*/*.jsonl && ok "kl new: first message in the transcript" || bad "kl new transcript"
OUT=$("$KL" new --folder "$W/outside" 2>&1) && bad "kl new outside home accepted: $OUT" || ok "kl new outside home refused: $OUT"
OUT=$(cd "$W/home" && "$KL" new --agent codex --folder proj 'relative folder' 2>&1)
# On a slow machine the arrival can be confirmed after kl new returns ("typed (not confirmed yet)"); then the
# message must still reach the Codex transcript.
if [[ "$OUT" == *"Codex started in tmux session kl-new-codex-"* && ( "$OUT" == *"First message delivered."* || "$OUT" == *"First message typed (not confirmed yet)."* ) ]]; then
  for _ in $(seq 1 40); do grep -rlq '"relative folder"' "$HOME/.codex/sessions" 2>/dev/null && break; sleep 0.5; done
  grep -rlq '"relative folder"' "$HOME/.codex/sessions" 2>/dev/null && ok "kl new --agent codex, relative folder: message reached the transcript" || bad "kl new codex: not in the transcript: $OUT"
else
  bad "kl new codex: $OUT"
fi

tmux kill-session -t "$NAME"; sleep 1.5
c=$(code "/api/sessions/$ENC/send" '{"text":"gone","deliveryId":"new-e2e-0003"}')
if [ "$c" = 409 ] || [ "$c" = 404 ]; then ok "agent gone → $c"; else bad "agent gone → $c"; fi
echo; echo "$PASS passed, $FAIL failed, $SKIP skipped"
[ $FAIL = 0 ]
