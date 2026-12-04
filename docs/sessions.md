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
