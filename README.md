# Kiteline

**Answer your coding agents from your phone.**

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/phone-approval-dark.png">
    <img src="docs/images/phone-approval-light.png" width="300" alt="The Kiteline phone app showing a command that Claude Code wants to run, with Allow and Deny buttons">
  </picture>
  <br><sub>The phone app, with sample data.</sub>
</p>

Coding agents like Claude Code and Codex often stop and wait. They ask before they run a command, or they
finish a task and wait for your next message. If you're away from your computer, the work just sits there.

Kiteline puts those questions on your phone. You answer with a tap, and the agent carries on.

## What you can do

- **Allow or Deny** a command an agent wants to run, from wherever you are.
- **Reply** to an agent with a new message, as if you were at the keyboard.
- **Get a notification** when an agent needs you or has finished.
- **See the live screen** of a session, or move a session into tmux so you can control it from the phone.

Kiteline runs on your own Mac or Linux computer and works with the agent sessions you already have open.
Your phone connects to it directly: over Tailscale, a Cloudflare tunnel or your local network. There is no
Kiteline account and no app to download from an app store; the phone app is a page you add to your Home Screen.

## Get started

1. [Install Kiteline](#install) on the computer where your agents run.
2. Choose a phone password and start Kiteline:

   ```sh
   kl setup
   kl serve --tunnel
   ```

3. A QR code appears. Scan it with your phone's camera, then add the page to your Home Screen.

That's it: open sessions show up on your phone, and questions from your agents appear as cards you can answer.

To keep Kiteline running in the background, and to start it when you log in:

```sh
kl install            # launchd on macOS, systemd --user on Linux
kl status
kl doctor             # explains any problem and how to fix it
```

On a headless Linux server, `kl install` also tells you to turn on lingering once
(`sudo loginctl enable-linger $USER`) so the service survives logout and reboot.

To see questions that Claude Code asks before it runs a command, run `kl hooks install` once. For Codex, start
it with `kl codex`. Details are under [Controlling sessions from the phone](#controlling-sessions-from-the-phone).

## Install

Build from source with a current Rust toolchain ([rustup.rs](https://rustup.rs)):

```sh
git clone https://github.com/kitelinehq/kiteline
cd kiteline
cargo install --locked --path crates/kl-cli   # puts kl and kiteline in ~/.cargo/bin
```

macOS or Linux. To upgrade, pull and run the same `cargo install` again, then `kl install` to restart the
background service on the new version.

## How the phone connects

Kiteline only listens on `127.0.0.1:4390`. The phone needs HTTPS (for install to Home Screen and for
notifications), so pick one:

| Option | Command | Notes |
|---|---|---|
| Cloudflare quick tunnel | `kl serve --tunnel` | Needs `cloudflared`. Random URL each run. |
| Tailscale | `kl serve --tailscale` | Fixed `https://<machine>.<tailnet>.ts.net`, only devices on your tailnet; the installed app and its sign-in survive restarts. Needs the Tailscale app signed in, with MagicDNS and HTTPS certificates on. See [docs/tailscale.md](docs/tailscale.md). |
| LAN, self-signed | `kl serve --lan` | Port 4391; the phone warns about the certificate and cannot install the app. Quick checks only. |

## Commands

| Command | What it does |
|---|---|
| `kl` / `kl sessions [--all] [--json]` | List running (and recent) agent sessions |
| `kl setup`, `kl password` | Set / change the phone password |
| `kl serve [--port N] [--lan] [--tunnel \| --tailscale]` | Run the server in the foreground (`tailscale = true` in config.toml does the same for the background service) |
| `kl pair [--url URL]` | One-time pairing QR code / link (10 minutes); uses the Tailscale address when Tailscale Serve points at Kiteline, else the quick tunnel |
| `kl devices`, `kl devices approve ID`, `kl devices revoke ID` | Manage phones |
| `kl install [--dry-run]`, `kl uninstall` | Background service |
| `kl status`, `kl doctor` | Is it running; what's wrong |
| `kl hooks install [--settings FILE]`, `kl hooks uninstall`, `kl hooks` | Claude Code hooks: approvals on the phone, instant "arrived/done" (merges into `~/.claude/settings.json`, keeps a backup) |
| `kl codex [args]` | Start Codex on Kiteline's shared Codex server: phone approvals + sending without typing |

## Controlling sessions from the phone

| Where the agent runs | Send | Keys (menus, Esc) | Live screen |
|---|---|---|---|
| tmux (macOS, Linux) | ✓ | ✓ | ✓ |
| iTerm2 (macOS) | ✓ | ✓ | ✓ |
| Terminal.app (macOS) | ✓ | Esc only | ✓ |
| `kl codex` (any terminal) | ✓ via the Codex server | — | terminal adapter if any |
| Other terminals (VS Code, Ghostty, Alacritty…) | **Move to tmux** button (idle sessions): restarts the same session in tmux | | |

Kiteline never types over you: if something is in the agent's input box at the computer, the phone is told so
and nothing is typed. A message is never typed twice (each send carries a delivery id). Approvals: Claude
(with `kl hooks install`, when Claude asks rather than auto mode) and Codex (`kl codex`); first answer wins,
desk or phone; if Kiteline is down the desk dialog works as normal and nothing is auto-approved.

**Notifications.** In the app: Settings → Notifications → Turn on. The phone then gets a system notification when
an agent needs you (an approval card, or a question with no card for 3 s) or finishes a turn of 15 s or more
(Claude Code and Codex, whose state comes from the agent itself), also with the app closed; tapping it opens that
session. Nothing comes while the app is on screen and in front; a held notification goes once you look away, if it
is still true. On iPhone this works only in the Home Screen app. The subscription belongs to the address the app
was opened on, so use the fixed Tailscale address: a quick tunnel's address, and the notifications with it, end
at the next restart.

## Security model

- **Pairing QR or password + device approval.** The one-time QR/link from `kl pair` / `kl serve --tunnel`
  signs a phone in without the password (single use, 10 minutes, shown only on your screen: keep it private;
  `pair_without_password = false` in config.toml also asks for the password). Signing in with only the
  password leaves the phone waiting until you run `kl devices approve <id>` on the computer.
- **Approvals come only from signed-in phones.** The local hook socket only receives events; nothing local
  can answer an approval.
- **Nothing is trusted for coming from 127.0.0.1.** Tunnels and other users on the same machine
  arrive there too. Only the CLI, running as you, can set the password, create pairing codes or
  approve devices (files are `0600` in a `0700` folder).
- Password hashed with Argon2id; device cookies are random 256-bit secrets stored as SHA-256 hashes;
  `HttpOnly; SameSite=Strict` (and `Secure` over HTTPS); 30-day expiry.
- Sign-in rate limit: 8 per minute per IP, 60 per hour overall.
- Strict CSP (no inline script), `frame-ancestors 'none'`, same-origin check on the API,
  no transcript paths sent to the phone.
- **Web Push** (notifications) goes through your browser's push service: Google (Chrome, Android), Apple
  (Safari, iPhone), Mozilla (Firefox) or Microsoft (Edge on Windows). Each message is encrypted for the phone
  (RFC 8291) and signed with this install's key (VAPID, RFC 8292); the service sees when a message arrives, how
  big it is (padded to a multiple of 256 bytes) and the phone's subscription, not what it says.
  By default a message says only the agent, the kind ("needs you", "is waiting", "finished") and the session
  title, which is the start of your first message (a title that is only the folder name is sent as "a session").
  Never a command, file path, folder or tool input, unless that phone turns on **Show the command**: then
  approvals add "<tool>: <command>" (one line, up to 160 characters), which can show on the lock screen.
- The server POSTs only to the known push services (`fcm.googleapis.com`, `jmt17.google.com`, `*.push.apple.com`,
  `*.push.services.mozilla.com`, `*.notify.windows.com`, plus any `push_extra_hosts` in config.toml): HTTPS on
  port 443, no IP addresses, no redirects followed, the address checked again before every send. The
  subscription is stored on the device record, never returned by the API or logged (only the host), and goes
  with the device on sign-out or `kl devices revoke`; every send also checks that the device is still approved and
  signed in within 30 days. The CLI and the server change devices only under one lock (`devices.lock`), so a revoke
  always sticks.
  A subscription the push service calls gone (404/410) is deleted and not accepted again.
- The signing key is `push-vapid.key` in the data folder (`0600`), made on the first `kl serve`. If it is ever
  damaged, Kiteline turns notifications off rather than replace it (`kl doctor` explains); a new key means
  every phone turns notifications on again. `KL_PUSH_TEST_ENDPOINT` lets a local mock push service through
  and is for tests only (logged at start, flagged by `kl doctor`).
- Kiteline **reads** agent transcripts in your home folder (such as `~/.claude` and `~/.codex`) and types only into
  live sessions you send to from an approved phone; prompts are stripped of control characters first.

## Where things live

| | macOS | Linux |
|---|---|---|
| Data (password hash, devices, push key, logs) | `~/Library/Application Support/Kiteline` | `~/.local/share/kiteline` |
| Config | `<data>/config.toml` | same |
| Service | `~/Library/LaunchAgents/dev.kiteline.agent.plist` | `~/.config/systemd/user/kiteline.service` |

Override the data folder with `KITELINE_HOME`.

`config.toml` (all optional):

```toml
port = 4390              # 127.0.0.1 listener
lan = false              # also serve HTTPS on the LAN
lan_port = 4391
scan_interval_secs = 3
history_days = 30        # hide older history (0 = all)
push_extra_hosts = []    # extra Web Push service hosts the server may send to (matched on a dot boundary)
```

## Development

```sh
cargo test --workspace                       # unit + API tests
tests/smoke.sh                               # real binary over HTTP (auth, SSE, TLS, shutdown)
(cd web/test && npm install && node ui.test.js)   # phone UI end to end (jsdom)
```

Contributing: [CONTRIBUTING.md](CONTRIBUTING.md). Releases and rollback: [docs/release.md](docs/release.md).

Crates: `kl-core` (types, paths, config), `kl-parsers` (transcripts), `kl-platform` (processes,
live state), `kl-server` (HTTP, auth, web app), `kl-cli` (the `kl` / `kiteline` binaries).
The phone app is plain HTML/CSS/JS in `web/`, embedded into the binary.

## License

Apache-2.0. Includes code ported from [Shed](https://github.com/IAmUnbounded/shed) (MIT); see `NOTICE`.
