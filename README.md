# Kiteline

**Answer your coding agents from your phone.**

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/demo-dark.gif">
    <img src="docs/images/demo.gif" width="720" alt="A coding session asks for permission. The request appears on the phone. A tap on Allow approves it, and the prompt on the computer closes.">
  </picture>
  <br><sub>Staged demo with sample data.</sub>
</p>

Coding agents like Claude Code and Codex often stop and wait for you. They ask before they run a command, or
they finish and wait for your next message. When you are away from your computer, the work just sits there.

Kiteline puts those questions on your phone. You tap an answer, and the agent carries on. It runs on your own
Mac or Linux computer, with no Kiteline account and nothing to install from an app store.

## What you can do

- **Allow or Deny** a command Claude Code wants to run, from wherever you are.
- **Reply** to an agent with a new message.
- **Get a notification** when an agent needs you or has finished.
- **See the live screen** of a session.

## Install

Kiteline works on macOS and Linux. Pick one way:

### One-line install

```sh
curl -fsSL https://kiteline.dev/install | sh
```

It puts `kl` and `kiteline` in `~/.local/bin`, never uses sudo, never edits your shell profile, and checks the
download against the release checksums. Run it again to upgrade.

### Homebrew (macOS)

```sh
brew install kitelinehq/tap/kiteline
```

### Linux packages

Download the package for your computer from the
[latest release](https://github.com/kitelinehq/kiteline/releases/latest), then install it from that folder:

```sh
sudo apt install ./kiteline_<version>_amd64.deb      # Debian, Ubuntu (or _arm64.deb)
sudo dnf install ./kiteline-<version>-1.x86_64.rpm   # Fedora (or .aarch64.rpm)
```

### Build from source

With a current Rust toolchain ([rustup.rs](https://rustup.rs)):

```sh
git clone https://github.com/kitelinehq/kiteline
cd kiteline
cargo install --locked --path crates/kl-cli   # puts kl and kiteline in ~/.cargo/bin
```

### After installing

Check it worked with `kl --version`. To keep Kiteline running in the background, run `kl install`. See
[docs/configuration.md](docs/configuration.md) for upgrades and service details.

## Get started

1. [Install Kiteline](#install) on the computer where your agents run.
2. Pick a phone password, turn on approvals for Claude Code, and start it:

   ```sh
   kl setup
   kl hooks install
   kl serve --tunnel
   ```

3. Scan the QR code with your phone's camera and add the page to your Home Screen. Your sessions show up there.

---

## For developers

### How the phone connects

Kiteline only listens on `127.0.0.1:4390`. The phone needs HTTPS (for install to Home Screen and for
notifications), so pick one:

| Option | Command | Notes |
|---|---|---|
| Cloudflare quick tunnel | `kl serve --tunnel` | Needs `cloudflared`. Random URL each run. |
| Tailscale | `kl serve --tailscale` | Fixed `https://<machine>.<tailnet>.ts.net`, only devices on your tailnet; the installed app and its sign-in survive restarts. Needs the Tailscale app signed in, with MagicDNS and HTTPS certificates on. See [docs/tailscale.md](docs/tailscale.md). |
| LAN, self-signed | `kl serve --lan` | Port 4391; the phone warns about the certificate and cannot install the app. Quick checks only. |

### Commands

| Command | What it does |
|---|---|
| `kl` / `kl sessions [--all] [--json]` | List running (and recent) agent sessions |
| `kl setup`, `kl password` | Set / change the phone password |
| `kl serve [--port N] [--lan] [--tunnel \| --tailscale]` | Run the server in the foreground (`tailscale = true` in config.toml does the same for the background service) |
| `kl pair [--url URL]` | One-time pairing QR code / link (10 minutes); uses the Tailscale address when Tailscale Serve points at Kiteline, else the quick tunnel |
| `kl devices`, `kl devices approve ID`, `kl devices revoke ID`, `kl devices allow-commit ID`, `kl devices deny-commit ID` | Manage phones, and which may commit and push from the Changes view |
| `kl install [--dry-run]`, `kl uninstall` | Background service |
| `kl status`, `kl doctor` | Is it running; what's wrong |
| `kl hooks install [--settings FILE]`, `kl hooks uninstall`, `kl hooks` | Claude Code hooks: approvals on the phone, instant "arrived/done" (merges into `~/.claude/settings.json`, keeps a backup) |
| `kl codex [args]` | Start Codex on Kiteline's shared Codex server, so the phone can send to it and answer its command and file-edit approvals |

### More details

- **Controlling sessions and notifications.** Send messages, keys and live screen work in tmux, iTerm2 and
  Terminal.app. Run `kl hooks install` once for Claude Code approvals. To reply to Codex and answer its approvals from the phone, start it with `kl codex`.
  See [docs/sessions.md](docs/sessions.md).
- **Security model.** Pairing, device approval, hashed passwords, rate limits, strict Origin checks and what
  notifications reveal. See [docs/security.md](docs/security.md), the [threat model](docs/threat-model.md) and
  [SECURITY.md](SECURITY.md) for reporting a vulnerability.
- **Configuration.** Where data, config and the background service live, and the `config.toml` options.
  See [docs/configuration.md](docs/configuration.md).

### Development

```sh
cargo test --workspace                       # unit + API tests
tests/smoke.sh                               # real binary over HTTP (auth, SSE, TLS, shutdown)
(cd web/test && npm install && node ui.test.js)   # phone UI end to end (jsdom)
```

Crates: `kl-core` (types, paths, config), `kl-parsers` (transcripts), `kl-platform` (processes,
live state), `kl-server` (HTTP, auth, web app), `kl-cli` (the `kl` / `kiteline` binaries).
The phone app is plain HTML/CSS/JS in `web/`, embedded into the binary.

## License

Apache-2.0. Includes code ported from [Shed](https://github.com/IAmUnbounded/shed) (MIT); see `NOTICE`.
