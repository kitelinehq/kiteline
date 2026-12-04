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
see its branch, its upstream branch and how many commits it is ahead or behind, then every changed file (staged,
unstaged and new) with the lines added and removed. Tap a file to read its diff. Very long diffs are cut, with a
note saying so. If git's answer was too long to read in full, or the line counts could not be read, the list says
it may be incomplete; files whose names are not UTF-8 or contain control characters are not listed, and the list
says how many there are. Look at those on the computer.

**Comment on a line.** Tap a line of a diff, write a note and tap **Send to agent**. The agent gets it as a
normal message, for example `In src/app.rs:42 — use the existing helper here`; a path with spaces or quotes is
put in double quotes. It goes the same way as a message from the composer: nothing is typed over text you are
writing at the computer, and a message is never typed twice.

**Commit and push** are off for every phone until you allow it **on the computer**:

```
kl devices                     # find the phone's id
kl devices allow-commit <id>   # this phone may commit and push
kl devices deny-commit <id>    # not any more
```

`<id>` is the full id or a prefix of at least 4 characters that matches one phone, and the phone must be
approved. The phone cannot turn this on for itself (it shows the command instead); it can turn it off in
Settings → **May commit and push**. Revoking a phone removes it too. For an allowed phone:

- New files start unticked; changed files start ticked. Choose the files, write a message and tap **Commit**. The
  confirm step lists the files by name. Only the chosen files are committed; anything else, staged or not, stays
  as it was. Your git hooks run as usual (Kiteline never skips them); if a hook stops the commit, its output is
  shown and the new files it had staged are unstaged again. A file with both staged and unstaged changes is
  refused: commit it on the computer.
- **Push** sends the current branch to the branch of the same name on its upstream remote, after you confirm. It
  never forces. It refuses, and tells you to push from the computer, when HEAD is detached, the branch has no
  upstream, its upstream has another name, or `branch.<name>.pushRemote` / `remote.pushDefault` points to another
  remote.
- If git takes too long it is stopped (3 minutes for a commit or push, hooks included): first asked to stop, so
  it removes its lock file and the new files are unstaged again, and killed if still running 2 seconds later. If a
  `.git/index.lock` is still left behind, the message says so; Kiteline does not delete it, because another git
  may still be running. Delete it on the computer once you are sure. If the commit itself was made before a hook
  was stopped (a slow post-commit hook), the message says the commit was made.

A commit or push runs git with your own git config and with only these variables from the login environment of
the agent's terminal: `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`, `LC_ALL`, `LC_CTYPE`, `TMPDIR`, `TERM`,
`SSH_AUTH_SOCK`, `SSH_AGENT_PID`, `SSH_ASKPASS`, `GPG_AGENT_INFO`, `GPG_TTY`, `GNUPGHOME`, `XDG_CONFIG_HOME`,
`XDG_DATA_HOME`, `XDG_CACHE_HOME`, `XDG_RUNTIME_DIR`, `DBUS_SESSION_BUS_ADDRESS`, `GH_CONFIG_DIR`, `GIT_ASKPASS`,
`GIT_SSH`, `GIT_SSH_COMMAND`, `GIT_SSH_VARIANT`, `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM`, `GIT_CONFIG_NOSYSTEM`,
`GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_NAME`, `GIT_COMMITTER_EMAIL`, `HTTPS_PROXY`, `HTTP_PROXY`,
`NO_PROXY` (also lower-case), `SSL_CERT_FILE` and `SSL_CERT_DIR`. Anything else, such as variables that would point
git at another repository, index or config, is dropped. Once the agent has stopped, git gets these variables from
Kiteline's server instead; when that runs as the background service it may lack your SSH agent or proxy, so a
push can fail then. Push from the computer in that case.

Just looking at changes never runs anything the repository's config asks for: no external diff tools, text
conversions, clean/smudge filters (also not a submodule's), fsmonitor or pager. A partial clone's missing files
are not downloaded: reads allow no git transport at all (even one the repository's config allows), so no ssh
command, transport helper or credential helper runs. Paths from the phone must
be inside the repository: `..`, absolute paths, paths through a symbolic link and paths with control characters
are refused.
