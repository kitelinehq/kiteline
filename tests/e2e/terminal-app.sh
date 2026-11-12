#!/usr/bin/env bash
# macOS only. Real Claude (haiku) in a new Terminal.app window; the "phone" (curl) sends into it through the
# Terminal.app adapter (JXA). Opens a window for ~1 minute and closes only that window.
# Reuses target/e2e/proj (already trusted by tests/e2e/claude-approvals.sh).
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="$ROOT/target/debug/kl"
W="$ROOT/target/e2e"
[ -d "$W/proj" ] || { echo "run tests/e2e/claude-approvals.sh first (it creates and trusts $W/proj)"; exit 1; }
rm -rf "$W/data"
export KITELINE_HOME="$W/data"
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; JAR="$W/jar-term"; rm -f "$JAR"
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
post(){ api -H 'Content-Type: application/json' -d "$2" "$B$1"; }
TTY=""
screen(){ osascript -l JavaScript -e "const T=Application('Terminal');let s='';for(const w of T.windows())for(const t of w.tabs())if(t.tty()==='$TTY')s=t.contents();s"; }
cleanup(){
  kill $KLPID 2>/dev/null
  [ -n "$TTY" ] && osascript -l JavaScript -e "const T=Application('Terminal');for(const w of T.windows())if(w.tabs().some(t=>t.tty()==='$TTY')){T.doScript('/exit',{in:w.tabs()[0]});delay(2);w.close();}" >/dev/null 2>&1
}
trap cleanup EXIT

echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
"$KL" hooks install --settings "$W/proj/.claude/settings.json" >/dev/null
"$KL" serve --port $PORT >"$W/serve-term.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
PC=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
post /api/auth "{\"password\":\"correct horse\",\"pairCode\":\"$PC\"}" | grep -q approved && ok "phone signed in" || { bad "sign-in"; exit 1; }

TTY=$(osascript -l JavaScript -e "Application('Terminal').doScript('for v in \$(env | grep -o \"^CLAUDE[A-Z_]*\"); do unset \$v; done; cd $W/proj && claude --model haiku --permission-mode default').tty()")
[ -n "$TTY" ] && ok "Terminal tab opened on $TTY" || { bad "no Terminal tab"; exit 1; }
for _ in $(seq 1 30); do screen | grep -q '❯' && break; sleep 1; done

SID=""
for _ in $(seq 1 20); do
  SID=$(api "$B/api/sessions" | python3 -c "
import json,sys
d=json.load(sys.stdin)
for s in d['sessions']:
    if s.get('tty')=='${TTY#/dev/}': print(s['id']); break")
  [ -n "$SID" ] && break; sleep 1
done
[ -n "$SID" ] && ok "session found on ${TTY#/dev/}" || { bad "session not found"; screen | tail -5; exit 1; }
ENC=$(python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$SID")
TI=$(api "$B/api/sessions/$ENC" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['terminal']))")
[[ "$TI" == *Terminal.app* && "$TI" == *'"canType": true'* ]] && ok "terminal: $TI" || bad "terminal info: $TI"

r=$(post "/api/sessions/$ENC/send" '{"text":"Reply with exactly the word PONGTERM and nothing else.","deliveryId":"e2e-term-0001"}')
[[ "$r" == *delivered* ]] && ok "send via Terminal.app delivered: $r" || bad "send: $r"
for _ in $(seq 1 60); do screen | grep -qE '^(●|⏺) *PONGTERM' && break; sleep 1; done
screen | grep -qE '^(●|⏺) *PONGTERM' && ok "Claude replied in Terminal" || { bad "no reply"; screen | grep -v '^\s*$' | tail -8; }

# Desk-typing refusal needs single keys, which Terminal.app can't send; the tmux test covers it.

echo; echo "$PASS passed, $FAIL failed"
[ $FAIL = 0 ]
