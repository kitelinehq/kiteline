# Starting a new agent session

**New session** on the phone (or `kl new` in a terminal) starts Claude Code or Codex on the computer, in a
new tmux session that Kiteline names `kl-new-<agent>-<id>`. Once it shows up in the session list, the phone
opens its conversation; from then on it is an ordinary tmux session: send, Screen and keys all work, and at
the computer `tmux attach -t <name>` follows it.

A Codex started this way is a plain `codex` in tmux, not on Kiteline's shared Codex server (`kl codex`): the
phone sends to it by typing, like any tmux session, and its approval questions appear only on the Screen view,
not as approval cards. For approval cards, start Codex with `kl codex` at the computer.

## What the phone can ask for

`POST /api/sessions` with `{"agent": "claude" | "codex", "folder": "<path>", "prompt": "<first message>",
"startId": "<id>"}` (`prompt` and `startId` optional). Only from a signed-in, approved phone, with the same
cookie, Host, Origin and CSRF rules as every other write.

- **Agent:** `claude` or `codex` only. It must be installed: the program is found the same way the rest of
  Kiteline finds programs (your `PATH`, then the usual Homebrew, `/usr/local/bin`, `~/.local/bin` and Nix
  places). `KL_AGENT_BIN_CLAUDE` / `KL_AGENT_BIN_CODEX` in the server's environment point at another program
  (the tests use this to run `tests/fake-agent/claude` and `tests/fake-agent/codex`).
- **Folder:** a full path (`/…`), `~` or a path starting with `~/`. It must be inside your home folder or one
  of the `new_session_roots` folders in config.toml (checked once, when Kiteline starts). A path outside them
  is refused before anything about it is looked up, so the answer never says whether it exists. Inside them,
  symlinks are resolved and the real folder must exist and stay inside; a symlink that points outside is
  refused.
- **First message:** control characters are removed (as for every message from the phone), 100 KB at most. It
  is never put on any command line: Kiteline waits until the agent shows its input line (up to 25 s) and types
  it through the normal send path, which refuses to type over anything and never types twice.
- **startId:** 8–64 letters, digits, `-` or `_`, chosen by the phone. Asking again with the same id (after a
  lost connection) returns that start's result and never starts a second agent. The phone keeps the id while
  the form is unchanged.

The start runs on the computer on its own: if the phone's connection drops, it carries on. The reply comes as
soon as the session is in the session list (30 s at most):
`201 {"id", "tmux", "attach", "startId", "prompt": {"status": "pending"}}` (no `prompt` without a first
message). When the first message went in, or could not, the event stream (`/api/events`) sends a `start`
event `{"startId", "id", "prompt": {"status"} | {"error", "code"}}`, and `GET /api/starts/<startId>` returns
the start's latest result (it never starts anything; 404 once the server has forgotten it, e.g. after a
restart). If the message could not go in, the phone keeps it in that session's message box (never over a
draft already there) with the reason, until you edit or send it. If you left the New session page meanwhile,
a notice at the bottom of the screen says how it went and opens the session.

If the agent first asks a question with numbered choices (for example whether to trust the folder), the first
message is not typed: the code is `needs_answer`. Answer the question on the Screen view (the number keys),
then send the message from the conversation. Every send, not only the first message, refuses to type into such
a menu with the same code.

Before an agent has written its transcript (Codex writes none until the first message), it is listed as
"New session" under an id made from its process (`codex:new-<pid>-<start>`); once the transcript exists, the
session takes the agent's own id, and the earlier id keeps opening it on that server (it remembers the last
64 of these, until it restarts). A start never takes an agent for a session that was already listed before
it started (for example an older Codex session in the same folder), unless the agent itself says it runs
that session (an older session resumed in the new pane).

| Error code | Status | Meaning |
|---|---|---|
| `bad_agent` | 400 | Not `claude` or `codex` |
| `bad_request` | 400 | `startId` is not 8–64 letters, digits, `-` or `_` |
| `no_folder`, `bad_folder`, `not_a_folder` | 404 / 400 | The folder doesn't exist, isn't a full path, or is a file |
| `folder_refused` | 403 | Outside your home folder and `new_session_roots` |
| `not_installed` | 409 | That agent isn't installed on the computer |
| `no_tmux` | 409 | tmux isn't installed |
| `too_many` | 429 | 8 `kl-new-*` tmux sessions are already running: close one first |
| `rate_limited` | 429 | More than 6 starts, or more than 30 refused requests, in a minute |
| `exited` | 502 | The agent quit right away (run it in that folder at the computer to see why) |
| `not_listed` | 504 | Started, but not in the session list after 30 s |

Every failure after tmux started (`exited`, `not_listed`, an internal error, `kl new` interrupted with Ctrl-C
before the agent was listed) closes that `kl-new-*` tmux session, so nothing is left running. Each request,
start and refusal is logged with the device id; requests also with the folder (its first 200 characters),
starts with the tmux session name. Refusals and first-message failures are logged by code and status only,
never their text (it can quote what was typed at the desk).

`GET /api/folders` gives the phone's folder picker: up to 20 folders of your sessions, most recent first,
without repeats, only folders that would be accepted (`{"folders": [{"path", "label"}], "agents": [{"id",
"name"}]}`, where `agents` lists the installed ones).

## How the agent is started

    tmux -u new-session -d -s kl-new-<agent>-<id> -x 160 -y 45 -c <folder> \
      <kl> takeover-exec <environment file> -- <login shell> -l -i -c 'exec "$0"' <agent program>

- **Environment:** the server's own environment without terminal markers (`TMUX`, `TERM`, `TERM_PROGRAM`,
  `ITERM_*`, `VSCODE_*`…) and without inherited `CLAUDE_CODE_*`, `CLAUDECODE` and `CLAUDE_PID`, as for
  **Move to tmux**; the agent program's folder at the front of `PATH` (an npm-installed agent finds `node` next
  to it). It goes to the pane in a new `0600` file in Kiteline's data folder, never on a command line (`ps`
  and tmux's `#{pane_start_command}` show those to other local users). Kiteline's hidden `takeover-exec`
  helper, the same one **Move to tmux** uses, reads the file, deletes it and starts the shell with exactly
  that environment plus the pane's own `TMUX`, `TMUX_PANE` and `TERM` from tmux (`TERM` is tmux's
  `default-terminal`, which matches what tmux draws; it is not forced).
- **Login shell:** your shell from `$SHELL` (or the account database) when it is sh, bash, zsh, ksh or dash.
  zsh and bash start as interactive login shells, so they read the same files as a new terminal window (zsh:
  `.zprofile` and `.zshrc`; bash: `.bash_profile`, which usually reads `.bashrc`), and your `PATH`, keys and
  variables from them apply. Anything those files print shows briefly in the pane before the agent draws. A
  file that waits for input (an update prompt, for example) holds the start until `not_listed`. sh, ksh and
  dash start as login shells (profile only); other shells: the agent is started directly.
- **Command line:** the agent program alone. Kiteline never adds flags, so your own permission mode and
  settings apply; it never passes the first message.

## From the terminal

    kl new [--agent claude|codex] [--folder DIR] [message]

Defaults: the first installed agent, the current folder (a relative `--folder` is taken from the current
folder, `~` is your home folder). Prints the tmux session name and the session id, and whether the first
message was delivered. Ctrl-C before the agent is listed closes its tmux session.

With Kiteline's server running separately (`kl serve` or the background service), the server lists a Codex
started by `kl new` only once it has a transcript, that is after its first message: the server didn't start
that pane, so it has no placeholder for it.

## What is tested

The model-free tests (`crates/kl-server/tests/new_session.rs`, `tests/e2e/new-session.sh`, the New session
cases in `web/test/ui.test.js`) cover the start paths described here with the fake agents and a stand-in tmux
(the log contents are not tested): both agents,
the environment the agent gets (checked from inside the agent), a bash login shell with a noisy `.bashrc`,
the trust question, Codex before its transcript exists, closing tmux after failures, the limits and `kl new`.
Not yet run with the real Claude Code and Codex: their own first-run screens (the real trust question and
anything else they show) and how soon real Codex writes its transcript. The zsh path is covered by the unit
test of the command line only.
