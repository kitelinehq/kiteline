# Security policy

Kiteline lets a phone type into, and answer permission prompts for, coding agents running on your computer.
A bug here can mean someone else driving your agent, so we take reports seriously and want to hear about them.

## Reporting a vulnerability

Please **do not open a public issue, discussion or pull request** for a security problem. Use either:

- **GitHub private vulnerability reporting:** on the repository page, *Security* → *Report a vulnerability*
  (https://github.com/kitelinehq/kiteline/security/advisories/new). This keeps the report, our discussion and
  the fix private until we publish an advisory.
- **Email:** security@kiteline.dev.

Please include what you can of:

- the Kiteline version (`kl --version`), operating system and how the phone connects (local only, LAN HTTPS,
  `kl serve --tailscale`, `kl serve --tunnel`);
- the component: the daemon (`kl serve`), the phone app, the hook (`kl hook`), the CLI, or the installer and
  release packages;
- steps to reproduce, or a proof of concept, and what an attacker gains (for example: send text to an agent,
  answer an approval, sign a device in without approval, read transcripts);
- what the attacker needs first (a device on your LAN or tailnet, a web page the phone opens, a local account or
  process on the computer, a stolen phone, …);
- whether you want to be credited, and under what name.

Please test only against your own installation. Don't access other people's data, and give us a reasonable time
to fix the problem before you talk about it publicly.

## What we will do

- We aim to **acknowledge** your report within **72 hours**.
- We aim to share a fix or a plan (our assessment, the fix we intend, and a target date) within **14 days**.
- Keep you updated until it is fixed, publish a GitHub security advisory with the release that fixes it, and credit
  you there and in the release notes if you want to be credited.

Kiteline is a small open-source project, so these are targets, not guarantees. There is no bug bounty.

## Supported versions

Kiteline is pre-1.0. Security fixes go into the **latest 0.x release** only; please upgrade to it
(`kl --version`, then the install command or your package manager) before reporting. Older releases do not get
backports.

| Version            | Supported |
| ------------------ | --------- |
| latest 0.x release | yes       |
| older releases     | no        |

## Scope

In scope:

- **The daemon** (`kl serve`, the `kiteline` / `kl` binaries): the HTTP API, sign-in, pairing codes, device
  approval and revocation, the Origin check, the hook socket and `kl hook`, sending text and keys into terminals,
  take-over into tmux, Web Push, the Codex app-server bridge, and the files it keeps in its data folder.
- **The phone app** (the web app the daemon serves from `web/`, and its service worker).
- **The installer and release packages**: `install/install.sh`, the release archives and `sha256.sum`, the
  Homebrew formula and the `.deb`/`.rpm` packages built from this repository.

Out of scope:

- Bugs in the agents themselves (Claude Code, Codex, Gemini CLI, OpenCode, pi), in tmux or terminal apps, in
  Tailscale, `cloudflared`, browsers or push services. Report those to their maintainers; tell us too if Kiteline
  makes them worse.
- Anything that needs an attacker who can already run code as your user on the computer, or read your data folder:
  that account already controls your agents without Kiteline. (A *different* local user, or a sandboxed agent
  reaching Kiteline, is in scope.)
- What an agent you approve does with that approval. Kiteline passes your answer on; it does not sandbox agents.
- Text an agent shows you being misleading (prompt injection in a transcript), unless Kiteline itself acts on it
  without you.
- A phone that is unlocked and in someone else's hands while its session is valid: revoke it with
  `kl devices revoke <id>`.
- Denial of service that needs a device already signed in and approved, missing hardening headers without a
  concrete attack, and reports from automated scanners without a proof of concept.
- Forks, mirrors and third-party packages we don't publish.

How Kiteline is meant to resist attacks, and its known limits, are in
[docs/threat-model.md](docs/threat-model.md).
