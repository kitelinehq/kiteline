# Security findings: status in Kiteline v0.1

Two sources, checked against the code of the v0.1 branch:

- **Common weaknesses** — weaknesses that are common in this class of tool (a daemon that lets a phone drive
  coding agents on a computer), each mapped to how Kiteline handles it.
- **Review** — the security items of our internal design review (critical, high, medium).

Status: **done** (in the code, with a test), **partial**, **missing**, or **n/a** (the feature does not exist in
Kiteline). The threat model is in [threat-model.md](threat-model.md).

## Common weaknesses in this class of tool

| # | Weakness | Kiteline status | Evidence | Planned fix | Test |
| --- | --- | --- | --- | --- | --- |
| W1 | Agents started or restarted for the phone carry approval-bypass flags (for example `--allow-dangerously-skip-permissions`), so any signed-in device can switch a session into a no-approval mode. | **done** | Kiteline never starts agents with lowering flags. Take-over (the only place it restarts one) drops `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions`, `--settings`, lowering `--permission-mode`, Codex `--yolo`, `-a never`, `-s danger-full-access`, `-c` approval/sandbox overrides, and tells the phone: `crates/kl-server/src/takeover.rs:51`, `takeover.rs:83`, `web/app.js:782` | — | `takeover.rs` `lowering_flags_are_dropped_and_reported` (25 cases); `tests/e2e/takeover.sh` |
| W2 | Git actions from the phone run `git commit --no-verify`, skipping the project's pre-commit hooks. | **n/a** | Kiteline has no git/commit feature (no `commit` or `--no-verify` anywhere in `crates/` or `web/`). | When git actions are added: never `--no-verify`. | — |
| W3 | The Origin check accepts a request with no `Origin`, so the CSRF defence rests on `SameSite` cookies alone. | **done** | Every non-GET/HEAD request needs an `Origin` equal to the host; missing/`null`/foreign → 403: `crates/kl-server/src/security.rs:100`, `security.rs:77`. Cookies also `SameSite=Strict`: `crates/kl-server/src/api.rs:37`. | — | `security.rs` `writes_need_a_matching_origin`, `origin_authority_only_accepts_serialized_http_origins`; `tests/api.rs` `strict_origin_on_every_state_changing_route`; `tests/smoke.sh` |
| W4 | Text is typed into a terminal whenever a broadly matched program (any `node`, a login shell) is in the foreground. | **done** | No login-terminal feature. Text is typed only when the exact agent process `(pid, start)` is the terminal's foreground and the input line is empty: `crates/kl-server/src/send.rs:67`, `send.rs:164`; re-checked before Return on tmux/iTerm2: `send.rs:159`. | — | `send.rs` `history_sessions_are_refused`; `tests/e2e/fake-send.sh` (desk typing → 409, agent gone → 409) |
| W5 | The public tunnel URL is treated as the main barrier in front of sign-in. | **done** | The URL is not treated as a secret: sign-in needs the password or a single-use 10-minute pairing code, and a password-only device stays pending until `kl devices approve`: `crates/kl-server/src/auth.rs:348`, `auth.rs:208`. Rate limit `auth.rs:442`. | — | `auth.rs` `sign_in_pending_then_cli_approve`, `pair_code_approves_once`, `rate_limit_per_ip`; `tests/api.rs` `full_pairing_and_session_flow`, `rate_limit_kicks_in` |
| W6 | A bearer key in a file any local process can read unlocks a local-only HTTP API that can act on agents. | **done** | No local bearer key and no local-only HTTP API. The hook path is a `0600` socket that can only report events, never decide: `crates/kl-server/src/hooks.rs:291`, `hooks.rs:324`; decisions only via `Authed`: `crates/kl-server/src/api.rs:283`. | — | `hooks.rs` `first_answer_wins`, `desk_answer_withdraws_only_matching_card`; `tests/smoke.sh` (kl hook → socket → phone answer; no-Origin answer refused) |
| W7 | A master token is kept outside the private data folder (for example in the project folder). | **done** | No master token. All state is in the data folder (`0700`), files written `0600`: `crates/kl-core/src/paths.rs:36`, `crates/kl-core/src/store.rs:26`. | — | `paths.rs` `ensure_creates_private_dir`; `store.rs` `round_trip_and_default` (mode 0600); `tests/smoke.sh` (every data file 0600, every folder 0700, socket 0600) |

## Review items (security)

| # | Item | Kiteline status | Evidence | Planned fix | Test |
| --- | --- | --- | --- | --- | --- |
| R1 | Process identity: PIDs recycle; use `(pid, start)` on every type/key/stop, re-check the foreground right before Return. | **partial** | `(pid, start)` + foreground checked before every type/key/screen: `crates/kl-server/src/send.rs:67`; re-checked before Return for tmux and iTerm2 (`send.rs:159`, `crates/kl-platform/src/term/mod.rs:130`). Terminal.app checks only before typing. | Re-check before Return on Terminal.app too. | `send.rs` `history_sessions_are_refused`; `tests/e2e/fake-send.sh` |
| R2 | Hook decision path must not be answerable locally; hook→daemon one-way; timeout/daemon down → desk dialog, never auto-allow. | **done** | `crates/kl-server/src/hooks.rs:324` (`handle`: socket only receives; timeout withdraws), `crates/kl-cli/src/hooks.rs:25` (`try_hook`: any failure prints nothing), `crates/kl-server/src/api.rs:283`. | — | `hooks.rs` tests; `tests/smoke.sh` hook section |
| R3 | Idempotent delivery (`delivery_id`), never re-send automatically. | **done** | `crates/kl-server/src/send.rs:191` | — | `tests/e2e/fake-send.sh` (same deliveryId → same result, typed once) |
| R4 | Concurrent desk + phone typing: refuse if the input line is not empty (409); one delivery per session. | **done** | `crates/kl-server/src/send.rs:176` (`desk_typing`), busy set in `send.rs` (`Deliveries`) | — | `tests/e2e/fake-send.sh` (desk typing → refused) |
| R5 | SSH / devcontainer sessions: a tab whose foreground is `ssh`/`mosh`/`docker exec` is remote, read-only; never type into it. | **done** (no remote *model* yet) | Send, key, screen and take-over refuse with code `remote` when `ssh`, `mosh`, `autossh`, `et`, `telnet`, `docker`/`podman`/`nerdctl`/`lxc`/`incus` `exec\|attach\|run`, `kubectl`/`oc` `exec\|attach\|debug\|run` or `vagrant ssh` is in the foreground of the agent's terminal, or when the agent runs under a container shim (`containerd-shim*`, `conmon`): `crates/kl-server/src/send.rs` (`remote_program`, `remote_reason`, `live_target`), `crates/kl-server/src/takeover.rs`. The session shows as read-only with the reason. | A `runs_on` host model for sessions on other machines (not built). | `send.rs` `remote_foreground_and_containers_are_never_typed_into`; `tests/e2e/remote-foreground.sh` |
| R6 | TLS in the free tier (service workers, push, WebCrypto need HTTPS). | **done** | Tailscale Serve (`crates/kl-cli/src/tailscale.rs`), Cloudflare quick tunnel (`crates/kl-cli/src/tunnel.rs`), LAN HTTPS with a self-signed cert (`crates/kl-server/src/tls.rs:20`). Plain HTTP only on `127.0.0.1` (`crates/kl-server/src/lib.rs:88`). | — | `tests/smoke.sh` (LAN HTTPS, HTTP/1.1 and HTTP/2); `tests/e2e/tailscale.sh` |
| R7 | Device rate limits and alerts. | **partial** | Limits: 8/min per IP, 60/h overall (`crates/kl-server/src/auth.rs:442`). No push alert on repeated failures. | Push "repeated failed sign-ins" alert to approved phones. | `auth.rs` `rate_limit_per_ip`; `tests/api.rs` `rate_limit_kicks_in` |
| R8 | Multi-user Linux: per-user socket, no fixed port; refuse root unless the agents run as root. | **partial** | Per-user socket in the user's `0700` data folder (`crates/kl-core/src/paths.rs:72`); HTTP never trusts loopback. Fixed default port (`crates/kl-core/src/config.rs:42`): if your `kl serve` is stopped, another local user can bind that port and receive what Tailscale Serve/the tunnel forwards there. No root check. | Per-user port, or a check of the listener's owner before setting up Serve; refuse root. | — |
| R9 | Redact secrets (key patterns) before sending to the phone. | **missing** | Transcript text is sent as is. | Redact common key patterns in messages and approval details. | — |
| R10 | Don't cache conversation text unencrypted on the phone; wipe on revoke. | **partial** | API responses are `no-store` and never cached by the service worker (`crates/kl-server/src/security.rs:58`, `web/sw.js:25`). Drafts are kept in `localStorage` (cleared on sign-out, `web/app.js:303`). No wipe of an offline revoked phone. | Clear drafts on 401; document. | `tests/api.rs` `cross_origin_and_headers` (no-store) |
| R11 | WebAuthn / biometric gate on the phone for approve, mode change. | **missing** | — | Optional WebAuthn step-up for allow/take-over. | — |
| R12 | Signed releases (minisign/cosign), sha256-pinned downloads. | **partial** | `install/install.sh` verifies `sha256.sum` and refuses without it (`install/install.sh:147`); CI pins nfpm by sha256 (`.github/workflows/release-packages.yml`). No signatures. | Sign `sha256.sum` (minisign or cosign/GitHub attestations); verify in `install.sh`. | `tests/e2e/install.sh` (tampered archive, missing checksum file refused) |
| R13 | Hooks installer merges `~/.claude/settings.json` (never overwrites). | **done** | `crates/kl-cli/src/hooks.rs:97` (`merge`), backup before writing (`hooks.rs:129`). | — | `hooks.rs` `merge_keeps_user_hooks_and_is_idempotent`, `install_writes_backup_and_refuses_bad_json` |
| R14 | macOS Developer ID signing + notarization. | **missing** | Not in the release workflow. | Sign and notarize the macOS binaries. | — |
| R15 | `cargo-deny` from phase 1. | **done** | `deny.toml`; `cargo deny check` in CI (`.github/workflows/ci.yml`, Ubuntu job). | — | CI step |
| R16 | Security disclosure policy. | **done** | [`SECURITY.md`](../SECURITY.md) | — | — |
| R17 | Agent-to-agent messages are a prompt-injection channel; CI logs/automations are untrusted; E2E relay spec. | **n/a** | Agent-to-agent, automations and the relay are not built. | Design with these rules when built. | — |
| R18 | External audit before Cloud GA. | **n/a** | Cloud not built. | — | — |
| R19 | Take-over must not lower approvals/sandbox (see W1). | **done** | See W1. | — | See W1 |

## Dependency findings (`cargo deny check`)

`deny.toml` denies RustSec advisories (vulnerable, unmaintained, unsound, yanked), allows only Apache-2.0, MIT,
BSD-2/3-Clause, ISC, Unicode-3.0/Unicode-DFS-2016, Zlib, MPL-2.0 and CC0-1.0 licences, crates.io only, and warns
on duplicate versions. It runs in CI (Ubuntu job). Exceptions, each with a reason in `deny.toml`:

| # | Finding | Status | Why accepted for now | Planned fix |
| --- | --- | --- | --- | --- |
| D1 | RUSTSEC-2026-0387: `crypto-bigint` 0.5.5 (via `p256` 0.13) has operations that may branch on secrets. | **ignored, documented** | No fixed 0.5 release; the fix (0.7.6) is used by no released `p256`. Kiteline uses `p256` only for Web Push: VAPID signatures with the install's key and ECDH with a fresh key per message. Exploiting it needs precise timing of many operations on this computer. | Move to `p256` 0.14 when released. |
| D2 | RUSTSEC-2026-0543: `chrono` is unmaintained. | **ignored, documented** | No vulnerability; used for timestamps and JSON dates. | Migrate to `jiff` or `time`. |
| D3 | `webpki-roots` is under CDLA-Permissive-2.0 (not in the allow-list). | **exception for this crate** | It is Mozilla's root certificate list as data, under a permissive data licence; used for TLS to push services. | — |
| D4 | Duplicate versions (`rand`, `getrandom`, `digest`, `sha2`, `syn`, …: two each). | **warning** | Older crypto crates (`p256`/`argon2` 0.x lines) and `tokio-tungstenite` pull older versions. Build size only. | Fold away as those dependencies update. |
