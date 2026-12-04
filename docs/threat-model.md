# Kiteline threat model (v0.1)

What Kiteline protects, from whom, how, and where it stops. Every mitigation below names the code that does it,
as of the v0.1 branch; line numbers drift, the function names don't. Items marked **(not built)** are planned,
not present. Report problems as described in [SECURITY.md](../SECURITY.md).

## What Kiteline is, in one paragraph

`kl serve` runs as your user on the computer where your coding agents (Claude Code, Codex, Gemini CLI, OpenCode,
pi) run. It reads their transcripts, and a signed-in phone can: read sessions, type a message or a key into an
agent's terminal (tmux, Terminal.app, iTerm2), move an idle session into tmux ("take over"), answer an agent's
permission prompt, and receive Web Push notifications. The phone app is a web app served by the daemon itself.
It listens on `127.0.0.1` over HTTP (local browser; Tailscale Serve and the Cloudflare quick tunnel forward
here), and optionally on the LAN over HTTPS with a self-signed certificate (`lan = true`).

## Assets

| Asset | Why it matters |
| --- | --- |
| The ability to type into an agent, press keys, take over a session | It is the ability to run commands on the computer through the agent. |
| The ability to answer a permission prompt | "Allow" lets the agent run a tool call it was not trusted to run alone. |
| Transcripts and live screens | Source code, secrets an agent printed, prompts. |
| Device cookies (`kl_session`) | Bearer credential for all of the above, 30 days. |
| Password hash, pairing codes | Ways to mint a new device. |
| Push subscriptions and the VAPID key (`push-vapid.key`) | Let someone send notifications to your phone as Kiteline. |
| The release binaries and installer | Run as you, with all of the above. |

## Actors

1. **Network attacker on the LAN or tailnet**: can reach the LAN HTTPS port (when `lan = true`) or the `ts.net`
   address (tailnet members your ACLs allow), sniff the LAN, guess passwords, replay requests.
2. **Malicious website open in the phone's browser** (or any other site in any browser that also has a Kiteline
   cookie): can make the browser send requests to the Kiteline address with your cookie (CSRF), frame it, or try
   to read responses.
3. **Malicious local process or agent on the computer**: (a) running as *another* user; (b) running as *you*
   (including an agent that was prompt-injected into running something).
4. **Prompt injection via agent output**: text in a transcript, tool output or approval card written to make you
   or Kiteline do something.
5. **Lost or stolen phone**: unlocked or locked, online or offline.
6. **Compromised release or download**: a tampered archive, a hijacked download URL, a malicious dependency.

## Trust boundaries

```
 phone browser ──HTTPS (Tailscale / tunnel / LAN TLS)──▶ kl serve ──tmux / AppleScript──▶ agent terminals
   (untrusted until                                     │   ▲
    device approved)                                    │   └── 0600 Unix socket ◀── kl hook (inside the agent)
                                                        └── files 0600 in a 0700 data folder ◀── kl CLI (you)
```

- **HTTP API**: everything arriving over HTTP is untrusted, including requests from `127.0.0.1` (tunnels, Tailscale
  Serve and other local users all arrive there). Only an approved device cookie authorizes anything.
- **CLI ↔ data folder**: the CLI, running as you, is the only thing that sets the password, mints pairing codes,
  approves and revokes devices. It edits files directly; the daemon has no HTTP route for any of this.
- **Hook socket**: `kl hook` writes events to a Unix socket; it can only *report*, never *decide*.
- **Terminal adapters**: Kiteline types only into the exact agent process it identified, in a terminal it can
  address.

## Mitigations by actor

### 1. Network attacker (LAN / tailnet)

| Threat | Mitigation | Code |
| --- | --- | --- |
| Use the API without signing in | The app's static files are public. Every API route except health, auth status, sign-in and sign-out needs an approved device cookie (extractor `Authed`; pending devices get 403). | `crates/kl-server/src/api.rs:45` (`impl FromRequestParts for Authed`), routes in `crates/kl-server/src/lib.rs:30` |
| Sign in with a guessed password | Argon2id hash (`hash_password`), 8–128 chars; 8 attempts/minute per client IP and 60/hour overall (pairing codes count too); password body capped at 1 KB; Argon2 off the async workers. The client IP is the socket address, or the forwarded address only behind a recognised proxy (see next rows). | `crates/kl-server/src/auth.rs` (`RateLimiter`, `sign_in_with`), `crates/kl-server/src/api.rs` (`sign_in`); tests `auth.rs` `rate_limit_per_ip`, `tests/api.rs` `rate_limit_kicks_in`, `forged_forwarded_for_does_not_dodge_the_rate_limit` |
| A correct password is enough | A password-only sign-in creates a **pending** device that can do nothing until `kl devices approve <id>` on the computer. A pairing code (single use, 10 minutes, stored hashed, shown only on the computer's screen) approves at once. | `crates/kl-server/src/auth.rs:348` (`sign_in_with`), `auth.rs:197` (`new_pair_code`), `auth.rs:208` (`take_pair_code`) |
| Steal or forge a cookie | 256-bit random secret, only its SHA-256 stored, constant-time compare; `HttpOnly; SameSite=Strict`, `Secure` over HTTPS; expires 30 days after last use. | `crates/kl-server/src/auth.rs:375`, `auth.rs:124` (`ct_eq`), `auth.rs:393` (`device`), `crates/kl-server/src/api.rs:37` (`set_cookie`) |
| Spoof the client IP / "local" status | `X-Forwarded-For` / `CF-Connecting-IP` are believed only from a loopback socket whose `Host` (or `X-Forwarded-Host`) is a recognised proxy name: the Tailscale Serve name, the quick-tunnel name or `allowed_hosts` in config.toml. Anything else, including a local process that adds its own `X-Forwarded-For`, is keyed by its socket address. Nothing is trusted for being local. | `crates/kl-server/src/security.rs` (`allowed_host` sets `Proxied`, `client_ip`) |
| DNS rebinding: a web page whose name now resolves to this computer (127.0.0.1 or its LAN address) talks to Kiteline as its own origin | **Host allow-list**: the plain-HTTP listener answers only `127.0.0.1`, `localhost` and `[::1]` on its own port; the LAN HTTPS listener also its machine name, `<name>.local` and IP addresses on its port; both answer the Tailscale Serve name (set up by `kl serve --tailscale`, or found at start when Serve already points at Kiteline), the quick-tunnel name and `allowed_hosts`. Any other `Host` → 421, on every path. Browsers don't let pages set `Host`. | `crates/kl-server/src/security.rs` (`Hosts`, `host_allowed`, `allowed_host`), `crates/kl-cli/src/lib.rs` (`serve`: `app.hosts.allow`); tests `security.rs` `host_allow_list`, `router_refuses_unknown_hosts_and_wrong_schemes`, `tests/e2e/tailscale.sh` |
| Sniff the LAN | The LAN listener is HTTPS only (self-signed, fingerprint printed); Tailscale and the tunnel are HTTPS. The plain-HTTP listener binds `127.0.0.1` only. | `crates/kl-server/src/lib.rs:91`, `lib.rs:103`, `crates/kl-server/src/tls.rs:20` |
| Reach Kiteline from the internet via Tailscale | Kiteline never turns on Funnel and refuses to set up (and `kl doctor` fails) while Funnel is on for its address. | `crates/kl-cli/src/tailscale.rs:250` |

### 2. Malicious website in the phone's browser

| Threat | Mitigation | Code |
| --- | --- | --- |
| CSRF: make the browser POST to Kiteline with your cookie | **Strict Origin check**: every request other than GET/HEAD, on any path, must carry an `Origin` whose `host[:port]` equals `Host` (or `:authority` on HTTP/2, or `X-Forwarded-Host` from a loopback proxy) **and whose scheme matches how the page was served**: `https` on the LAN HTTPS listener and behind Tailscale Serve / the tunnel (`X-Forwarded-Proto: https` from loopback, or a recognised proxy name), `http` on the plain loopback listener otherwise. Missing, `null`, another scheme, a path, userinfo or another port → 403, even with a valid cookie. API reads carrying a foreign Origin are refused too. Plus `SameSite=Strict` cookies. | `crates/kl-server/src/security.rs` (`same_origin`, `origin_parts`); tests in `security.rs` (`writes_need_a_matching_origin`, `router_refuses_unknown_hosts_and_wrong_schemes`) and `crates/kl-server/tests/api.rs` (`strict_origin_on_every_state_changing_route`), `tests/smoke.sh`, `tests/e2e/tailscale.sh` |
| Read API responses cross-origin | No CORS headers are ever sent, so browsers block cross-origin reads. | `crates/kl-server/src/security.rs:65` (`harden`: no `Access-Control-*`) |
| Clickjacking / framing | `frame-ancestors 'none'` and `X-Frame-Options: DENY`. | `crates/kl-server/src/security.rs:61`, `security.rs:65` |
| XSS through transcript text | CSP `script-src 'self'` (no inline script); the app builds DOM nodes and never assigns `innerHTML` with data; Markdown links only for `http(s)://` and open with `noopener noreferrer`. | `crates/kl-server/src/security.rs:61`, `web/app.js:44`, `web/app.js:134` (`inline`) |
| Cached API data | API responses are `Cache-Control: no-store`; the service worker never handles `/api/`. | `crates/kl-server/src/security.rs:65`, `web/sw.js:25` |

### 3. Malicious local process or agent

| Threat | Mitigation | Code |
| --- | --- | --- |
| Another local user reads secrets or impersonates the CLI | Data folder and its `logs/` `0700` (re-applied at every start), every file written `0600` (atomic write), hook socket `0600`, TLS dir `0700`, VAPID key `0600`. | `crates/kl-core/src/paths.rs:36` (`ensure`), `crates/kl-core/src/store.rs:26` (`write_atomic`), `crates/kl-server/src/hooks.rs:291` (`bind`), `crates/kl-server/src/tls.rs:20` |
| Another local user uses the HTTP API from `127.0.0.1` | Being local grants nothing: same cookie + Origin rules as everyone. | `crates/kl-server/src/api.rs:45`, `crates/kl-server/src/security.rs:125` |
| An agent answers its own approval | The hook socket only receives events; decisions come only from an approved device over the API (`decide` requires `Authed`). If nobody answers in time, or the daemon is down, the hook prints nothing and the agent's own desk dialog decides; nothing is auto-allowed. | `crates/kl-server/src/hooks.rs:324` (`handle`), `hooks.rs:364`, `crates/kl-server/src/api.rs:290` (`decide`), `crates/kl-cli/src/hooks.rs:25` (`try_hook`) |
| Flood the phone with fake approval cards via the socket | At most 64 pending; more go straight to the desk. A forged card's answer only goes back to the forger's own connection. | `crates/kl-server/src/hooks.rs:32` |
| A local tool needs to change state over HTTP | There is no such path: the CLI only sends `GET /api/health` over HTTP; `kl hook` uses the socket. | `crates/kl-cli/src/client.rs:37`, `crates/kl-cli/src/hooks.rs:25` |

A process running **as you** can read the data folder, the agents' own files and their terminals directly;
Kiteline does not try to defend against it (see Known limits).

### 4. Prompt injection via agent output

| Threat | Mitigation | Code |
| --- | --- | --- |
| Text from the phone breaks out of bracketed paste or sends control keys | Control characters (ESC, CR, Ctrl-C…) are stripped before typing; 100 KB cap. | `crates/kl-platform/src/term/mod.rs:182` (`sanitize`), `term/mod.rs:22` |
| Typing lands in the wrong program (a shell, `ssh`, a menu) or on another machine | Kiteline types only when the exact agent process `(pid, start time)` is in the foreground of its terminal and the input line is empty, and (tmux, iTerm2) re-checks right before Return. Text at the desk → 409, never typed over. One of the **known remote clients** (`ssh`, `mosh`, `docker exec`, `kubectl exec`, `nsenter` and similar; the list is in security-findings.md R5) in the foreground of that terminal, unless it is the agent's own child (a `git push` over ssh, a Docker MCP server), makes the session read-only (`remote`), including for take-over; so does an agent running under a container shim or, on Linux, in another PID or mount namespace than `kl serve`. | `crates/kl-server/src/send.rs` (`live_target`, `check_target`, `remote_reason`, `type_into`, `still_same`), `crates/kl-platform/src/lib.rs` (`other_namespace`) |
| Double delivery after a retry | Each send carries a `deliveryId`; a repeat returns the first result, never types twice. | `crates/kl-server/src/send.rs:246` |
| A take-over from the phone restarts the agent with weaker permissions | Take-over drops `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions`, `--allowedTools`, any Claude `--permission-mode` other than `default`/`plan`, Codex `--yolo`/`--dangerously-bypass-approvals-and-sandbox`/`--full-auto`, `-a`/`--ask-for-approval` other than `untrusted`/`on-request`, `-s`/`--sandbox` other than `read-only`/`workspace-write`, and `-c` values of `approval_policy`, `sandbox_mode` and `sandbox_workspace_write.network_access` outside those safe values; the phone is told which were dropped. Restricting flags (`--disallowedTools`, `--tools`, `--strict-mcp-config`, `--setting-sources`) are kept. It **refuses** (409 `flags`) instead of guessing when the agent was started with `--settings`, a Codex profile (`-p`/`--profile`, `-c profile=…`), any other `-c` key about approvals, sandbox, permissions, trust or profiles, or any flag it doesn't know. Only idle sessions with no pending approval are moved. | `crates/kl-server/src/takeover.rs` (`flag_kind`, `check`, `resume_args`, `take_over`) |
| Secrets in the agent's environment leak through the take-over command line | The environment goes into a new `0600` file in the data folder; tmux runs `kl takeover-exec <file> -- <agent>`, which checks the file is a private regular file of this user, deletes it, and execs the agent with exactly that environment. Nothing from the environment is in tmux's pane command or `ps`. | `crates/kl-server/src/takeover.rs` (`write_env_file`, `tmux_args`, `take_env_file`, `exec_with_env_file`); test `environment_is_not_on_the_tmux_command_line`, `tests/e2e/takeover.sh` |
| Notifications leak secrets to the lock screen / push service | By default a push says only agent, kind and title; command details only when that phone turns on "Show the command" (160 chars). Payloads are encrypted for the phone (RFC 8291). | `crates/kl-server/src/push.rs:184` (`payload`) |
| SSRF via a push subscription endpoint | Only known push-service hosts, HTTPS on 443, no IPs, no userinfo, checked again before every send; redirects are not followed. | `crates/kl-server/src/push.rs:64` (`check_endpoint`), `push.rs:610` (`post`) |

Kiteline shows agent output as text; it never acts on it by itself. What an injected agent then does with a
permission you grant is up to the agent's own permission system.

### 5. Lost or stolen phone

| Threat | Mitigation | Code |
| --- | --- | --- |
| Use the stolen phone's session | `kl devices revoke <id>` deletes the device (and its push subscription) under the devices lock; the daemon re-reads the file and the cookie stops working on the next request. Unused sessions expire after 30 days. | `crates/kl-server/src/auth.rs:250` (`revoke`), `auth.rs:150` (`DevicesLock`), `auth.rs:393` |
| Use it to approve more devices | The API has no route to approve devices or set the password; only the CLI on the computer can. | routes in `crates/kl-server/src/lib.rs:30` |
| Pushes keep going to a revoked phone | Every send checks the device is still approved and signed in within 30 days. | `crates/kl-server/src/auth.rs:432` (`push_target`) |

### 6. Compromised release or download

| Threat | Mitigation | Code |
| --- | --- | --- |
| Tampered or truncated archive | `install.sh` downloads `sha256.sum` from the same release and refuses to install on a mismatch or if it cannot verify; HTTPS only (`curl --proto =https`, `wget --https-only`). | `install/install.sh:94`, `install/install.sh:147` |
| Malicious or vulnerable dependency | `Cargo.lock` is committed; `cargo deny check` (RustSec advisories, licences, crates.io only) runs in CI. Two advisories are accepted with a reason (see [security-findings.md](security-findings.md), D1–D2). | `deny.toml`, `.github/workflows/ci.yml` |

## Known limits

- **A process running as you is trusted.** It can read transcripts, the data folder and the hook socket, type into
  your terminals, or run `kl devices approve` itself. Kiteline cannot protect against your own account.
- **An offline revoked phone keeps what it has.** Revocation is enforced on the server; a phone that is offline
  is not wiped. It keeps the app shell, the draft messages in `localStorage` and whatever the page last showed
  until it reconnects (then it gets 401 and shows the sign-in screen). **No remote wipe (not built).**
- **An open event stream survives a revoke until it reconnects.** `/api/events` checks the device when it
  connects; a revoked phone already connected keeps receiving change notifications (version strings only, no
  content) until the stream drops. Every API call it then makes is refused.
- **Checksums, not signatures.** `sha256.sum` comes from the same GitHub release as the archive, so it detects
  corruption and a swapped download URL, not a compromised release or GitHub account. **Signed releases
  (minisign/cosign) and macOS notarization are not built.**
- **Anyone who sees the pairing QR/link within 10 minutes can sign in** without the password (when
  `pair_without_password = true`, the default). Keep it off shared screens; set it to `false` to also require the
  password.
- **The LAN certificate is self-signed**; you must compare the fingerprint on first use. Prefer Tailscale.
- **Config files still apply on take-over.** Kiteline drops lowering *flags* and refuses flags it can't check;
  the agent's own settings files (`~/.claude/settings.json`, project settings, Codex `config.toml`) apply as
  they would at the desk.
- **Remote detection is a list of known clients.** A remote or container client Kiteline doesn't know (a
  custom wrapper script, a renamed binary) in the agent's terminal is not detected, and the phone can type into
  it. Namespace checks run on Linux only, and namespace links Kiteline can't read count as unknown, not remote.
  If `kl serve` itself runs in a sandbox with its own mount namespace, every Linux session shows as remote.
- **Terminal.app does not re-check before Return.** tmux and iTerm2 re-check the foreground process right before
  pressing Return; Terminal.app checks only before typing.
- **No second factor on the phone.** Approve/allow does not ask for Face ID / WebAuthn **(not built)**.
- **No secret redaction.** Transcript text, including secrets an agent printed, is shown to approved phones as is
  **(not built)**.
- **Sign-in attempts are rate limited, not locked out**, and there is no push alert on repeated failures
  **(not built)**.
- **The overall sign-in limit can lock everyone out for up to an hour.** 60 attempts per hour count across all
  clients, so anyone who can reach the sign-in route (a LAN device when `lan = true`, a tailnet member your ACLs
  allow, anyone with the quick-tunnel URL) can use them up; then nobody, including you with a fresh pairing
  code, can sign in until the oldest attempts are an hour old. Phones already signed in keep working. The
  counters live in memory: restarting `kl serve` clears them.
- **Behind a proxy Kiteline doesn't know, all clients share one rate-limit budget.** A reverse proxy of your
  own that is not in `allowed_hosts` is keyed by its loopback address. A local process that sends a recognised
  proxy name as `Host` can still pick its own `X-Forwarded-For`; the overall limit still applies to it.
- **A Tailscale Serve set up after `kl serve` starts is refused (421)** until `kl serve` restarts or you add
  its name to `allowed_hosts`; the same for a renamed machine on the LAN listener.
- **A known timing weakness in a crypto dependency** (`crypto-bigint` 0.5 under `p256`, used for Web Push) has no
  fixed release on that line; accepted until `p256` 0.14 ships (security-findings.md D1).
- **Agent-to-agent messaging, automations and Kiteline Cloud do not exist yet**; their threats are not covered here.
