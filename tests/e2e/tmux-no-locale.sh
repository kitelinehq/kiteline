#!/usr/bin/env bash
# D21 regression: phone → tmux send with NO locale at all (LANG, LC_ALL and LC_CTYPE unset), as under a
# launchd/systemd service that only sets PATH. Without a UTF-8 locale tmux rewrites control characters in
# `-F` output (a tab becomes `_`), which used to break pane lookup. Everything runs under `env -i` on a
# throwaway tmux socket dir (TMUX_TMPDIR), so neither tmux nor kl sees the user's own tmux sessions.
# Fake Claude only: no account, no network, no cost.
# Run: tests/e2e/tmux-no-locale.sh   (needs: node, tmux, target/debug/kl; KL=<path> to test another build)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
W="$ROOT/target/e2e-nolocale"
rm -rf "$W"; mkdir -p "$W/home" "$W/proj" "$W/tmux"
chmod 700 "$W/tmux"
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; JAR="$W/jar"
TMUXBIN=$(command -v tmux); NODEBIN=$(command -v node)
# The whole environment for kl, tmux and the agent: no LANG, no LC_*.
CLEAN=(env -i "PATH=$(dirname "$NODEBIN"):$(dirname "$TMUXBIN"):/usr/bin:/bin" "HOME=$W/home" "TMUX_TMPDIR=$W/tmux"
  "KITELINE_HOME=$W/data" "KITELINE_AGENT_HOME=$W/home")
T=("${CLEAN[@]}" "$TMUXBIN" -L klnoloc)
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
post(){ api -H 'Content-Type: application/json' -d "$2" "$B$1"; }
cleanup(){ "${T[@]}" kill-server 2>/dev/null; kill $KLPID 2>/dev/null; }
trap cleanup EXIT

[ -z "$("${CLEAN[@]}" sh -c 'echo $LANG$LC_ALL$LC_CTYPE')" ] && ok "environment has no LANG/LC_ALL/LC_CTYPE" || bad "locale leaked into env -i"

"${T[@]}" new-session -d -s a -x 120 -y 30 -c "$W/proj" "node $ROOT/tests/fake-agent/claude"
sleep 1.5
# Precondition: this tmux really does mangle a tab-separated format without a locale (the D21 trigger).
raw=$("${T[@]}" list-panes -a -F $'#{pane_tty}\t#{pane_id}' | head -1)
if [[ "$raw" == *_%* ]]; then ok "precondition: tmux rewrites tab as '_' without a locale ($raw)"
else echo "NOTE  this tmux keeps tabs without a locale ($(printf %q "$raw")); the test still checks the send path"; fi

echo 'correct horse' | "${CLEAN[@]}" "$KL" setup --password-stdin >/dev/null
printf 'codex_server = false\nscan_interval_secs = 1\n' > "$W/data/config.toml"
"${CLEAN[@]}" "$KL" serve --port $PORT >"$W/serve.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
PC=$("${CLEAN[@]}" "$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
post /api/auth "{\"password\":\"\",\"pairCode\":\"$PC\"}" | grep -q approved && ok "phone signed in" || { bad "sign-in"; exit 1; }

SID=""
for _ in $(seq 1 20); do
  SID=$(api "$B/api/sessions" | python3 -c "
import json,sys
for s in json.load(sys.stdin)['sessions']:
    if s['liveState']!='history': print(s['id']); break")
  [ -n "$SID" ] && break; sleep 0.5
done
[ -n "$SID" ] && ok "fake agent listed as live" || { bad "not listed"; exit 1; }
ENC=$(python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$SID")
TI=$(api "$B/api/sessions/$ENC" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['terminal']))")
[[ "$TI" == *'"canType": true'* && "$TI" == *tmux* ]] && ok "tmux pane found, can type: $TI" || bad "terminal info: $TI"

r=$(post "/api/sessions/$ENC/send" '{"text":"héllo from the phone 🚀","deliveryId":"noloc-0001"}')
[[ "$r" == *delivered* ]] && ok "send delivered: $r" || bad "send: $r"
sleep 1
TR=$(ls "$W"/home/.claude/projects/*/*.jsonl 2>/dev/null | head -1)
python3 - "$TR" <<'EOF' && ok "agent got the exact text, once (UTF-8 intact)" || bad "transcript: $(tail -2 "$TR" 2>/dev/null)"
import json,sys
users=[json.loads(l)['message']['content'] for l in open(sys.argv[1]) if json.loads(l).get('type')=='user']
sys.exit(0 if users.count('héllo from the phone 🚀')==1 else 1)
EOF
s=$(api "$B/api/sessions/$ENC/screen")
[[ "$s" == *'echo: héllo from the phone'* ]] && ok "screen read" || bad "screen: ${s:0:200}"
"${T[@]}" copy-mode -t a
r=$(post "/api/sessions/$ENC/send" '{"text":"after copy mode","deliveryId":"noloc-0002"}')
[[ "$r" == *delivered* ]] && ok "copy mode detected and left, then delivered" || bad "copy mode: $r"
echo; echo "$PASS passed, $FAIL failed"
[ $FAIL = 0 ]
