#!/usr/bin/env bash
# Never type into a remote terminal: the fake Claude shares a tmux pane with a foreground `ssh` (a copy of
# `sleep` named ssh, so nothing connects anywhere). The phone's send, key and screen are refused with
# code "remote"; once the ssh is gone the same session takes text again. Then a fake Claude that itself
# starts an `ssh` child (like `git push` over ssh, or a Docker MCP server): its own child does not make the
# session remote. No account, no network.
# Run: tests/e2e/remote-foreground.sh   (needs: node, tmux, python3, target/debug/kl)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
W="$ROOT/target/e2e-remote"
rm -rf "$W"; mkdir -p "$W/home" "$W/proj" "$W/bin"
export KITELINE_HOME="$W/data" KITELINE_AGENT_HOME="$W/home"
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; JAR="$W/jar"
T="tmux -L klremote"
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
post(){ api -H 'Content-Type: application/json' -d "$2" "$B$1"; }
cleanup(){ $T kill-server 2>/dev/null; kill $KLPID 2>/dev/null; pkill -f "^$W/bin/ssh 60" 2>/dev/null; }
trap cleanup EXIT

# A stand-in `ssh` that only waits: a copy of `sleep`, or, where `sleep` is a multi-call binary that picks its
# tool by name (as on some Linux images), a tiny compiled one.
cp "$(command -v sleep)" "$W/bin/ssh"
if ! "$W/bin/ssh" 0.01 2>/dev/null; then
  printf '#include <stdlib.h>\n#include <unistd.h>\nint main(int c, char **v) { sleep(c > 1 ? atoi(v[1]) : 1); return 0; }\n' > "$W/ssh.c"
  cc -o "$W/bin/ssh" "$W/ssh.c" || { bad "cannot make a stand-in ssh (no working sleep copy, no cc)"; exit 1; }
fi
echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
printf 'codex_server = false\nscan_interval_secs = 1\n' > "$W/data/config.toml"
"$KL" serve --port $PORT >"$W/serve.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
PC=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
post /api/auth "{\"password\":\"\",\"pairCode\":\"$PC\"}" | grep -q approved && ok "phone signed in" || { bad "sign-in"; exit 1; }

# No job control in `sh -c`: the agent and the "ssh" share the pane's foreground process group.
$T kill-server 2>/dev/null
$T new-session -d -s a -x 120 -y 30 -c "$W/proj" \
  "sh -c 't=\$(tty); env HOME=$W/home node $ROOT/tests/fake-agent/claude < \$t 2>>$W/pane.err & echo \$! > $W/agent.pid; $W/bin/ssh 600 2>>$W/pane.err; wait'"
SID=""
for _ in $(seq 1 30); do
  SID=$(api "$B/api/sessions" | python3 -c "
import json,sys
for s in json.load(sys.stdin)['sessions']:
    if s['liveState']!='history': print(s['id']); break")
  [ -n "$SID" ] && break; sleep 0.5
done
diag(){ echo "--- sessions:"; api "$B/api/sessions" | head -c 3000; echo; echo "--- serve.log:"; tail -40 "$W/serve.log"; echo "--- processes:"; ps -eo pid,ppid,pgid,tpgid,tty,stat,args | grep -E "fake-agent|bin/ssh|bin/claude|tmux" | grep -v grep; echo "--- pane:"; $T capture-pane -p -t a 2>/dev/null | tail -15; echo "--- pane errors:"; cat "$W/pane.err" 2>/dev/null; echo "--- fake ssh:"; ls -l "$W/bin/ssh"; ("$W/bin/ssh" 0.1; echo "exit $?") 2>&1 | head -3; }
[ -n "$SID" ] && ok "fake agent listed as live ($SID)" || { bad "not listed"; diag; exit 1; }
pgrep -f "^$W/bin/ssh 600" >/dev/null && ok "fake ssh running in the pane" || { bad "fake ssh not running"; diag; exit 1; }
ENC=$(python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$SID")
TR=$(ls "$W"/home/.claude/projects/*/"${SID#claude:}".jsonl 2>/dev/null)

TI=$(api "$B/api/sessions/$ENC" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['terminal']))")
[[ "$TI" == *'"canType": false'* && "$TI" == *'"code": "remote"'* && "$TI" == *ssh* ]] && ok "shown as remote, read-only: $TI" || bad "terminal info: $TI"
r=$(post "/api/sessions/$ENC/send" '{"text":"must not be typed","deliveryId":"remote-delivery-1"}')
[[ "$r" == *'"code":"remote"'* && "$r" == *'`ssh`'* ]] && ok "send refused: $r" || bad "send: $r"
c=$(api -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' -d '{"key":"enter"}' "$B/api/sessions/$ENC/key")
[ "$c" = 409 ] && ok "key refused (409)" || bad "key: $c"
c=$(api -o /dev/null -w '%{http_code}' "$B/api/sessions/$ENC/screen")
[ "$c" = 409 ] && ok "screen refused (409)" || bad "screen: $c"
sleep 1
grep -q 'must not be typed' "$TR" 2>/dev/null && bad "text reached the agent" || ok "nothing typed into the terminal"
$T capture-pane -p -t a | grep -q 'must not be typed' && bad "text on screen" || ok "nothing on screen"

# The ssh ends; the agent is alone in the foreground again and takes text.
pkill -f "^$W/bin/ssh 600"
for _ in $(seq 1 20); do
  TI=$(api "$B/api/sessions/$ENC" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['terminal']))")
  [[ "$TI" == *'"canType": true'* ]] && break; sleep 0.5
done
[[ "$TI" == *'"canType": true'* ]] && ok "after ssh exits: typeable again" || bad "after ssh: $TI"

# The agent's own child named ssh, in the same terminal and foreground group: still typeable.
$T kill-session -t a 2>/dev/null
cat > "$W/bin/claude" <<EOF
#!/usr/bin/env node
require('child_process').spawn('$W/bin/ssh', ['601'], { stdio: 'inherit' });
require('$ROOT/tests/fake-agent/claude');
EOF
chmod +x "$W/bin/claude"
$T new-session -d -s b -x 120 -y 30 -c "$W/proj" "env HOME=$W/home node $W/bin/claude"
SID2=""
for _ in $(seq 1 30); do
  SID2=$(api "$B/api/sessions" | python3 -c "
import json,sys
for s in json.load(sys.stdin)['sessions']:
    if s['liveState']!='history' and s['id']!='$SID': print(s['id']); break")
  [ -n "$SID2" ] && break; sleep 0.5
done
ENC2=$(python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$SID2")
pgrep -f "^$W/bin/ssh 601" >/dev/null && ok "agent started its own ssh child" || bad "no ssh child"
for _ in $(seq 1 20); do
  TI=$(api "$B/api/sessions/$ENC2" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['terminal']))")
  [[ "$TI" == *'"canType": true'* ]] && break; sleep 0.5
done
[[ -n "$SID2" && "$TI" == *'"canType": true'* ]] && ok "agent's own ssh child: still typeable: $TI" || bad "agent's own child made it remote: $SID2 $TI"
r=$(post "/api/sessions/$ENC2/send" '{"text":"own child is fine","deliveryId":"remote-delivery-2"}')
[[ "$r" == *delivered* ]] && ok "send delivered: $r" || bad "send with own child: $r"
pkill -f "^$W/bin/ssh 601"

echo; echo "$PASS passed, $FAIL failed"
[ $FAIL = 0 ]
