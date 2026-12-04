# Controlling sessions from the phone

| Where the agent runs | Send | Keys (menus, Esc) | Live screen |
|---|---|---|---|
| tmux (macOS, Linux) | ✓ | ✓ | ✓ |
| iTerm2 (macOS) | ✓ | ✓ | ✓ |
| Terminal.app (macOS) | ✓ | Esc only | ✓ |
| `kl codex` (any terminal) | ✓ via the Codex server | — | terminal adapter if any |
| Other terminals (VS Code, Ghostty, Alacritty…) | **Move to tmux** button (idle sessions): restarts the same session in tmux | | |

Kiteline never types over you: if something is in the agent's input box at the computer, the phone is told so
and nothing is typed. A message is never typed twice (each send carries a delivery id). Approvals: Claude Code
(with `kl hooks install`, when Claude asks rather than auto mode); first answer wins,
desk or phone; if Kiteline is down the desk dialog works as normal and nothing is auto-approved.

To see questions that Claude Code asks before it runs a command, run `kl hooks install` once. To send to Codex
from the phone, start it with `kl codex`.

To start a new Claude Code or Codex session from the phone (**New session** on the session list), see
[new-session.md](new-session.md).

## Notifications

In the app: Settings → Notifications → Turn on. The phone then gets a system notification when
an agent needs you (an approval card, or a question with no card for 3 s) or finishes a turn of 15 s or more
(Claude Code and Codex, whose state comes from the agent itself), also with the app closed; tapping it opens that
session. Nothing comes while the app is on screen and in front; a held notification goes once you look away, if it
is still true. On iPhone this works only in the Home Screen app. The subscription belongs to the address the app
was opened on, so use the fixed Tailscale address: a quick tunnel's address, and the notifications with it, end
at the next restart.

## See and commit changes

Open a session and tap **Changes** (next to Conversation). If the session's folder is in a git repository, you
see its branch, the branch it pushes to (its upstream) and how many commits it is ahead or behind, then every
changed file (staged, unstaged and new) with the lines added and removed. Tap a file to read its diff.

**Comment on a line.** Tap any line of a diff, write a note and tap **Send to agent**. The agent gets it as a
normal message, for example `In src/app.rs:42 — use the existing helper here`. It goes the same way as a message
from the composer: nothing is typed over text you are writing at the computer, and a message is never typed twice.

**Commit and push** are off until you turn them on for a phone: Settings → **May commit and push**. Each phone
decides for itself (the setting is stored with the phone on the computer; `kl devices` lists the phones that have
it on, and revoking a phone removes it). With it on:

- Choose the files to include, write a message and tap **Commit**, then confirm. Only the chosen files are
  committed; anything else, staged or not, stays as it was. Your git hooks run as usual (Kiteline never skips them);
  if a hook stops the commit, its output is shown on the phone.
- **Push** sends the current branch to its upstream, after you confirm. It never forces, and it refuses when the
  branch has no upstream yet or HEAD is detached: push those once from the computer (`git push -u`).

git runs with your own settings and the environment of the agent's terminal (or Kiteline's when the agent has
stopped), so your SSH agent and credential helpers work, also from the background service. Just looking at changes
never runs anything the repository's config asks for (no external diff tools, text conversions, filters or
fsmonitor), so a repository can't run code on your computer because you opened its diff. Paths from the phone must
be inside the repository: `..`, absolute paths and paths through a symbolic link are refused. Very long diffs are
cut, with a note saying so.
