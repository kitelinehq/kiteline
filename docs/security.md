# Security model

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
- Sign-in rate limit: 8 per minute per client IP, 60 per hour overall. Forwarded client addresses are believed
  only from Tailscale Serve, the quick tunnel or a name in `allowed_hosts`.
- **DNS-rebinding defence:** requests must name Kiteline by an address it serves (`127.0.0.1`, `localhost`,
  the machine's name on the LAN port, the Tailscale/tunnel name, `allowed_hosts`); any other Host gets 421.
- **Strict Origin check:** every state-changing request (POST/PUT/DELETE…) must carry an `Origin` equal to the
  address it was sent to, scheme included (`https://` over HTTPS, `http://` only on the local listener); a
  missing, `null` or foreign Origin gets 403, even with a valid cookie. The CLI never
  writes over HTTP and `kl hook` uses the owner-only Unix socket, so there is no exception for local tools.
- Strict CSP (no inline script), `frame-ancestors 'none'`, no transcript paths sent to the phone.
- **Take over does not carry approval-lowering flags:** a session moved into tmux from the phone restarts
  without `--dangerously-skip-permissions`, `--allowedTools`, a bypassing `--permission-mode`, Codex `--yolo`,
  `-a never`, `-s danger-full-access` or lowering `-c` overrides, and the phone says what was dropped. Flags
  Kiteline can't check (`--settings`, Codex `--profile` / `-c profile=…`, any flag it doesn't know) stop the
  take-over instead. The agent's own settings files still apply, as at the desk. The environment is handed
  over in a private file, not on the command line.
- Reporting a vulnerability: see [SECURITY.md](../SECURITY.md); threat model: [threat-model.md](threat-model.md).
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
