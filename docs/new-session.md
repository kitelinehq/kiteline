# Starting a new agent session

**New session** on the phone (or `kl new` in a terminal) starts Claude Code or Codex on the computer, in a
new tmux session that Kiteline names `kl-new-<agent>-<id>`. Once it shows up in the session list, the phone
opens its conversation; from then on it is an ordinary tmux session: send, Screen and keys all work, and at
the computer `tmux attach -t <name>` follows it.

## What the phone can ask for

`POST /api/sessions` with `{"agent": "claude" | "codex", "folder": "<path>", "prompt": "<first message>"}`
(`prompt` optional). Only from a signed-in, approved phone, with the same cookie, same-origin and CSRF rules
as every other write. At most 6 starts a minute; each start and refusal is logged with the device id.

- **Agent:** `claude` or `codex` only. It must be installed: the program is found the same way the rest of
  Kiteline finds programs (your `PATH`, then the usual Homebrew, `/usr/local/bin`, `~/.local/bin` and Nix
  places). `KL_AGENT_BIN_CLAUDE` / `KL_AGENT_BIN_CODEX` in the server's environment point at another program
  (the tests use this to run `tests/fake-agent/claude`).
- **Folder:** a full path (`/…`) or one starting with `~/`. Symlinks are resolved first; the real folder must
  exist and be inside your home folder or one of the `new_session_roots` folders in config.toml. Anything
  else is refused, including a symlink inside your home folder that points outside it.
- **First message:** control characters are removed (as for every message from the phone), 100 KB at most. It
  is never put on the agent's command line: Kiteline waits until the agent shows its input line (up to 25 s)
  and types it through the normal send path, which refuses to type over anything and never types twice. If it
  can't (for example the agent is asking whether to trust the folder), the session still starts and the
  message waits in the phone's message box, with the reason.

The reply is `201 {"id", "tmux", "attach", "prompt": {"status"} | {"error", "code"}}` once the session is in
the session list (30 s at most).

| Error code | Status | Meaning |
|---|---|---|
| `bad_agent` | 400 | Not `claude` or `codex` |
| `no_folder`, `bad_folder`, `not_a_folder` | 404 / 400 | The folder doesn't exist, isn't a full path, or is a file |
| `folder_refused` | 403 | Outside your home folder and `new_session_roots` |
| `not_installed` | 409 | That agent isn't installed on the computer |
| `no_tmux` | 409 | tmux isn't installed |
| `rate_limited` | 429 | More than 6 starts in a minute |
| `exited` | 502 | The agent quit right away (run it in that folder at the computer to see why) |
| `not_listed` | 504 | Started, but not in the session list after 30 s (still running in tmux) |

`GET /api/folders` gives the phone's folder picker: up to 20 folders of your sessions, most recent first,
without repeats, only folders that would be accepted (`{"folders": [{"path", "label"}], "agents": [{"id",
"name"}]}`, where `agents` lists the installed ones).

## How the agent is started

    tmux -u new-session -d -s kl-new-<agent>-<id> -x 160 -y 45 -c <folder> \
      /usr/bin/env -i <environment> <login shell> -l -c 'exec "$0"' <agent program>

- **Environment:** the server's own environment without terminal markers (`TMUX`, `TERM_PROGRAM`, `ITERM_*`,
  `VSCODE_*`…) and without inherited `CLAUDE_CODE_*`, `CLAUDECODE` and `CLAUDE_PID`, as for **Move to tmux**;
  `TERM=xterm-256color`; the agent program's folder at the front of `PATH` (an npm-installed agent finds `node`
  next to it).
- **Login shell:** your shell from `$SHELL` (or the account database) when it is sh, bash, zsh, ksh or dash, as
  a login shell, so your profile's `PATH` and variables apply as in a new terminal window. Other shells: the
  agent is started directly.
- **Command line:** the agent program alone. Kiteline never adds flags, so your own permission mode and
  settings apply; it never passes the first message.

## From the terminal

    kl new [--agent claude|codex] [--folder DIR] [message]

Defaults: the first installed agent, the current folder. Prints the tmux session name and the session id, and
whether the first message was delivered.
