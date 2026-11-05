#!/usr/bin/env bash
# Runs INSIDE a Debian container with tmux + npm-installed claude/codex (spike 1 image).
# Checks Linux process discovery, tty mapping and live state against fixture transcripts.
set -u
KL=${KL:-/src/target-linux/x86_64-unknown-linux-musl/release/kl}
export KITELINE_HOME=/tmp/kl-data
fails=0; pass(){ echo "PASS  $*"; }; fail(){ echo "FAIL  $*"; fails=$((fails+1)); }
mkdir -p /work/api /work/app
tmux new-session -d -s w -x 200 -y 50 -c /work/api codex
tmux new-window -t w -c /work/app claude
sleep 4
# Transcripts written after the processes started (as a real session would be).
mkdir -p ~/.codex/sessions/2026/11/06 ~/.claude/projects/-work-app
printf '%s\n' '{"type":"session_meta","payload":{"cwd":"/work/api"}}' \
  '{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Linux codex fixture prompt"}]}}' \
  > ~/.codex/sessions/2026/11/06/rollout-2026-11-06T00-00-00-019a0c3e-1111-7222-8333-444455556666.jsonl
printf '%s\n' '{"type":"user","sessionId":"lin1","cwd":"/work/app","message":{"content":"Linux claude fixture prompt"}}' > ~/.claude/projects/-work-app/lin1.jsonl
echo "--- processes seen by kl doctor:"
"$KL" doctor 2>&1 | sed -n '/^Agents/,$p'
echo "--- kl sessions --all:"
OUT=$("$KL" sessions --all); echo "$OUT"
echo "$OUT" | grep -E '^open +codex .*Linux codex fixture prompt.*\[pts/' >/dev/null && pass "npm Codex in tmux: live (open) with pts tty" || fail "codex not live"
echo "$OUT" | grep -E '^(open|working|ASKING) +claude .*Linux claude fixture prompt.*\[pts/' >/dev/null && pass "npm Claude in tmux: live with pts tty" || fail "claude not live"
J=$("$KL" sessions --json); n=$(echo "$J" | grep -c '"liveState"'); [ "$n" = 2 ] && pass "2 running sessions" || fail "running sessions: $n"
tmux kill-server; sleep 1
OUT=$("$KL" sessions); echo "$OUT" | grep -q 'No running agent sessions' && pass "after exit: no running sessions" || fail "still live after exit: $OUT"
echo; [ $fails = 0 ] && echo "all passed" || echo "$fails FAILED"; exit $fails
