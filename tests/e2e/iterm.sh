#!/usr/bin/env bash
# macOS only. Real Claude (haiku) in a new iTerm2 window; the "phone" (curl) sends into it through the
# iTerm2 adapter (JXA). Opens a window for ~1 minute and closes only that window (matched by tty).
# Reuses target/e2e/proj (already trusted by tests/e2e/claude-approvals.sh).
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="$ROOT/target/debug/kl"
W="$ROOT/target/e2e"
[ -d "$W/proj" ] || { echo "run tests/e2e/claude-approvals.sh first (it creates and trusts $W/proj)"; exit 1; }
rm -rf "$W/data"
export KITELINE_HOME="$W/data"
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; JAR="$W/jar-iterm"; rm -f "$JAR"
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
post(){ api -H 'Content-Type: application/json' -d "$2" "$B$1"; }
TTY=""
IT="Application('com.googlecode.iterm2')"
screen(){ osascript -l JavaScript -e "const I=$IT;let s='';for(const w of I.windows())for(const t of w.tabs())for(const x of t.sessions())if(x.tty()==='$TTY')s=x.contents();s"; }
desk(){ osascript -l JavaScript -e "const I=$IT;for(const w of I.windows())for(const t of w.tabs())for(const x of t.sessions())if(x.tty()==='$TTY')x.write({text:'$1',newline:false})" >/dev/null; }
cleanup(){
  kill $KLPID 2>/dev/null
  [ -n "$TTY" ] && osascript -l JavaScript -e "const I=$IT;for(const w of I.windows())if(w.tabs().some(t=>t.sessions().some(x=>x.tty()==='$TTY'))){w.currentSession().write({text:'/exit'});delay(2);try{w.close()}catch(e){}}" >/dev/null 2>&1
}
trap cleanup EXIT

echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
"$KL" hooks install --settings "$W/proj/.claude/settings.json" >/dev/null
"$KL" serve --port $PORT >"$W/serve-iterm.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
PC=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
post /api/auth "{\"password\":\"correct horse\",\"pairCode\":\"$PC\"}" | grep -q approved && ok "phone signed in" || { bad "sign-in"; exit 1; }

TTY=$(osascript -l JavaScript -e "const I=$IT;const w=I.createWindowWithDefaultProfile();const x=w.currentSession();delay(1.5);x.write({text:'for v in \$(env | grep -o \"^CLAUDE[A-Z_]*\"); do unset \$v; done; cd $W/proj && claude --model haiku --permission-mode default'});x.tty()")
[ -n "$TTY" ] && ok "iTerm2 window opened on $TTY" || { bad "no iTerm2 window"; exit 1; }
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
[[ "$TI" == *iTerm2* && "$TI" == *'"keys": true'* ]] && ok "terminal: $TI" || bad "terminal info: $TI"

r=$(post "/api/sessions/$ENC/send" '{"text":"Reply with exactly the word PONGITERM and nothing else.","deliveryId":"e2e-iterm-0001"}')
[[ "$r" == *delivered* ]] && ok "send via iTerm2 delivered: $r" || bad "send: $r"
for _ in $(seq 1 60); do screen | grep -qE '^(●|⏺) *PONGITERM' && break; sleep 1; done
screen | grep -qE '^(●|⏺) *PONGITERM' && ok "Claude replied in iTerm2" || { bad "no reply"; screen | grep -v '^\s*$' | tail -8; }

sleep 2
desk 'desk is typing'; sleep 1
r=$(post "/api/sessions/$ENC/send" '{"text":"must not be typed","deliveryId":"e2e-iterm-0002"}')
[[ "$r" == *desk_typing* ]] && ok "desk typing in iTerm2 → refused" || bad "desk typing: $r"
screen | grep -q 'must not be typed' && bad "typed over the desk" || ok "desk text left alone"
desk '\u0015'; sleep 1   # Ctrl-U clears the desk text
c=$(api -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' -d '{"key":"escape"}' "$B/api/sessions/$ENC/key")
[ "$c" = 200 ] && ok "key sent via iTerm2" || bad "key: $c"

echo; echo "$PASS passed, $FAIL failed"
[ $FAIL = 0 ]
