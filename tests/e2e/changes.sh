#!/usr/bin/env bash
# Changes view, phone API flow, with the fake Claude (tests/fake-agent/claude) in tmux working in a synthetic
# repository under /tmp: view changes → one file's diff → comment on a line (sent to the agent) → the phone can't
# allow itself; `kl devices allow-commit` on the computer does → a failing pre-commit hook blocks the commit and its output comes back → commit the
# chosen file (hooks run, the agent's login environment is used) → push to a local bare remote.
# No account, no network, no cost. Run: tests/e2e/changes.sh   (needs: node, tmux, git, python3, target/debug/kl)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
W=$(mktemp -d /tmp/kl-e2e-changes.XXXXXX)
W=$(cd "$W" && pwd -P)
mkdir -p "$W/home" "$W/repo"
# Git sees none of this machine's config; kl and the agent get the same throwaway HOME.
export HOME="$W/home" GIT_CONFIG_NOSYSTEM=1 KITELINE_HOME="$W/data" KITELINE_AGENT_HOME="$W/home"
R="$W/repo"; BARE="$W/remote.git"
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; JAR="$W/jar"
T="tmux -L klchanges"
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
api(){ curl -s -b "$JAR" -c "$JAR" -H "Origin: $B" "$@"; }
post(){ api -H 'Content-Type: application/json' -d "$2" "$B$1"; }
put(){ api -X PUT -H 'Content-Type: application/json' -d "$2" "$B$1"; }
code(){ api -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' -d "$2" "$B$1"; }
getcode(){ api -o /dev/null -w '%{http_code}' "$B$1"; }
js(){ python3 -c "import json,sys; d=json.load(sys.stdin); print($1)"; }
g(){ git -C "$R" "$@"; }
cap(){ $T capture-pane -p -t a | grep -v '^\s*$' | tail -${1:-8} | sed 's/^/      | /'; }
cleanup(){ $T kill-server 2>/dev/null; kill $KLPID 2>/dev/null; wait $KLPID 2>/dev/null; rm -rf "$W"; }
trap cleanup EXIT

# A repository with one commit on main, pushed to a bare origin.
g init -q -b main && g config user.email alice@example.com && g config user.name alice && g config commit.gpgsign false
printf 'one\ntwo\nthree\n' > "$R/a.txt"
g add a.txt && g commit -q -m init
git init -q --bare -b main "$BARE" && g remote add origin "$BARE" && g push -q -u origin main

echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
printf 'codex_server = false\nscan_interval_secs = 1\n' > "$W/data/config.toml"
"$KL" serve --port $PORT >"$W/serve.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
PC=$("$KL" pair --url "$B" | grep -o 'pair=[A-Za-z0-9_-]*' | cut -d= -f2)
post /api/auth "{\"password\":\"\",\"pairCode\":\"$PC\"}" | grep -q approved && ok "phone signed in" || { bad "sign-in"; exit 1; }

# The agent's own environment carries an author name the server does not have: commits must use it.
$T kill-server 2>/dev/null
$T new-session -d -s a -x 120 -y 30 -c "$R" "env HOME=$W/home GIT_AUTHOR_NAME=agent-login-env node $ROOT/tests/fake-agent/claude"
SID=""
for _ in $(seq 1 30); do
  SID=$(api "$B/api/sessions" | python3 -c "
import json,sys
for s in json.load(sys.stdin)['sessions']:
    if s['liveState']!='history': print(s['id']); break")
  [ -n "$SID" ] && break; sleep 0.5
done
[ -n "$SID" ] && ok "fake agent live in the repository ($SID)" || { bad "not listed"; cap; exit 1; }
ENC=$(python3 -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=''))" "$SID")
S="/api/sessions/$ENC"

# The agent changes files.
printf 'one\nTWO\nthree\nfour\n' > "$R/a.txt"
printf 'new\n' > "$R/b.txt"

C=$(api "$B$S/changes")
echo "$C" | js "(d['branch'],d['upstream'],d['ahead'],d['mayCommit'])" | grep -q "('main', 'origin/main', 0, False)" \
  && ok "summary: branch, upstream, permission off" || bad "summary: $C"
echo "$C" | js "sorted((f['path'],f['status'],f.get('added'),f.get('removed')) for f in d['files'])" \
  | grep -q "\[('a.txt', 'modified', 2, 1), ('b.txt', 'untracked', 1, 0)\]" && ok "files with +/- counts" || bad "files: $C"
D=$(api "$B$S/changes/file?path=a.txt")
echo "$D" | js "d['diff']" | grep -q '^+TWO$' && ok "one file's diff" || bad "diff: $D"
[ "$(getcode "$S/changes/file?path=..%2F..%2Fetc%2Fpasswd")" = 400 ] && ok "traversal refused" || bad "traversal"
ln -s "$W/home" "$R/escape"
[ "$(getcode "$S/changes/file?path=escape%2Fx")" = 400 ] && ok "symlink escape refused" || bad "symlink escape"
rm "$R/escape"

# Comment on a line: the normal send path, as "In path:line — note".
r=$(post "$S/send" '{"text":"In a.txt:2 — call it two, not TWO","deliveryId":"changes-comment-1"}')
[[ "$r" == *delivered* ]] && ok "comment delivered: $r" || bad "comment: $r"
sleep 0.5; $T capture-pane -p -t a | grep -q 'echo: In a.txt:2 — call it two, not TWO' && ok "agent got the comment" || { bad "agent screen"; cap; }

COMMIT='{"message":"Spell out four","paths":["a.txt"],"confirm":true}'
[ "$(code "$S/commit" "$COMMIT")" = 403 ] && ok "commit refused while the permission is off" || bad "commit without permission"
[ "$(code "$S/push" '{"confirm":true}')" = 403 ] && ok "push refused while the permission is off" || bad "push without permission"
DEV=$("$KL" devices | awk 'NR==1{print $1}')
r=$(put /api/device/permissions '{"mayCommit":true}')
[[ "$r" == *on_computer* && "$r" == *"kl devices allow-commit $DEV"* ]] && ok "the phone can't allow itself; it is told the command" || bad "permission: $r"
"$KL" devices allow-commit "$DEV" >/dev/null && ok "allowed on the computer (kl devices allow-commit)" || bad "allow-commit"
"$KL" devices | grep -q 'may commit and push' && ok "kl devices shows it" || bad "kl devices: $("$KL" devices)"
for _ in $(seq 1 20); do api "$B$S/changes" | js "d['mayCommit']" | grep -qx True && break; sleep 0.2; done
api "$B$S/changes" | js "d['mayCommit']" | grep -qx True && ok "the server sees it" || bad "mayCommit still off"

printf '#!/bin/sh\necho "pre-commit: refusing, TODO left in a.txt" >&2\nexit 1\n' > "$R/.git/hooks/pre-commit"; chmod +x "$R/.git/hooks/pre-commit"
HEAD0=$(g rev-parse HEAD)
r=$(post "$S/commit" '{"message":"Spell out four","paths":["a.txt","b.txt"],"confirm":true}')
[[ "$r" == *commit_failed* && "$r" == *'pre-commit: refusing, TODO left in a.txt'* ]] && ok "failing hook blocks the commit, output returned" || bad "hook: $r"
[ "$(g rev-parse HEAD)" = "$HEAD0" ] && ok "nothing committed" || bad "HEAD moved"
[ "$(g status --porcelain | sort | tr '\n' ' ')" = " M a.txt ?? b.txt " ] && ok "nothing left staged (the new file is untracked again)" || bad "status: $(g status --porcelain)"

printf '#!/bin/sh\ntouch "%s/hook-ran"\n' "$W" > "$R/.git/hooks/pre-commit"
r=$(post "$S/commit" "$COMMIT")
[[ "$r" == *'"ok":true'* ]] && ok "committed: $r" || bad "commit: $r"
[ -f "$W/hook-ran" ] && ok "hook ran" || bad "hook did not run"
[ "$(g show --name-only --format= HEAD)" = "a.txt" ] && ok "only the chosen file" || bad "files: $(g show --name-only --format= HEAD)"
[ "$(g log -1 --format=%an)" = "agent-login-env" ] && ok "git ran with the agent's login environment" || bad "author: $(g log -1 --format=%an)"
[ "$(g status --porcelain)" = "?? b.txt" ] && ok "the other change is left as it was" || bad "status: $(g status --porcelain)"
api "$B$S/changes" | js "d['ahead']" | grep -qx 1 && ok "1 ahead" || bad "ahead"

[ "$(code "$S/push" '{}')" = 400 ] && ok "push needs the confirm step" || bad "push without confirm"
r=$(post "$S/push" '{"confirm":true}')
[[ "$r" == *'"upstream":"origin/main"'* ]] && ok "pushed: $r" || bad "push: $r"
[ "$(git -C "$BARE" rev-parse main)" = "$(g rev-parse HEAD)" ] && ok "bare remote has the commit" || bad "remote"

g checkout -q -b topic
r=$(post "$S/push" '{"confirm":true}')
[[ "$r" == *no_upstream* ]] && ok "no upstream → refused" || bad "no upstream: $r"
g branch -q --set-upstream-to=origin/main
r=$(post "$S/push" '{"confirm":true}')
[[ "$r" == *upstream_name* ]] && ok "upstream with another name → refused" || bad "upstream name: $r"

r=$(put /api/device/permissions '{"mayCommit":false}')
[[ "$r" == *'"mayCommit":false'* ]] && ok "the phone turns it off itself" || bad "turn off: $r"
[ "$(code "$S/push" '{"confirm":true}')" = 403 ] && ok "refused again once off" || bad "still allowed"
"$KL" devices allow-commit "$DEV" >/dev/null && "$KL" devices deny-commit "$DEV" >/dev/null && ok "kl devices deny-commit" || bad "deny-commit"
api "$B$S/changes" | js "d['mayCommit']" | grep -qx False && ok "off again after deny-commit" || bad "still on after deny-commit"
echo; echo "$PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]
