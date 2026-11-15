# Phone connection over Tailscale

`kl serve --tailscale` serves the phone app on a fixed address, `https://<machine>.<tailnet>.ts.net`. The address
stays the same across restarts and reboots, so the app you add to the Home Screen and its sign-in keep working
(the Cloudflare quick tunnel gets a new address every run). Only devices on your tailnet can reach it: your own
devices, plus any other users or shared machines your tailnet's access rules allow. Each still needs Kiteline's
pairing code or password and an approved device.

What happens under the hood: Kiteline runs `tailscale serve --bg --https=443 http://127.0.0.1:<port>`. The
Tailscale app on the computer then gets a Let's Encrypt certificate for the machine's name, ends HTTPS there, and
passes requests to Kiteline. Traffic between the phone and the computer goes over Tailscale's encrypted
WireGuard connection. If it has to pass through a Tailscale relay, the relay cannot read it. Kiteline never
turns on Funnel (public internet). If Funnel is already on for its address, Kiteline won't set up or print a
pairing code, and `kl doctor` marks it ✗; turn Funnel off (`tailscale funnel --https=443 off`), because
while it is on the address is reachable from the internet.

## One-time setup

1. **Install Tailscale on the computer.** macOS: the app from https://tailscale.com/download (or
   `brew install --cask tailscale`). Linux: `curl -fsSL https://tailscale.com/install.sh | sh`. Sign in.
2. **Install Tailscale on the phone** (App Store / Play Store) and sign in with the **same account**.
3. **Turn on MagicDNS and HTTPS certificates** for the tailnet: admin console → DNS
   (https://login.tailscale.com/admin/dns). Both are needed for the `ts.net` address.
4. **Give the computer a neutral name before the first certificate.** Certificates are published in public
   Certificate Transparency logs (for example crt.sh), so the machine name and the tailnet name become public
   once a certificate is issued. A default like `janes-macbook-pro` would be published forever. Rename it with
   `tailscale set --hostname=kiteline-mac`, or in the admin console (Machines → ⋯ → Edit machine name).
   New tailnets get a random name (`tailXXXX.ts.net`); keep it.
5. **Check:** `kl doctor`. The "Phone connection" section lists Tailscale: signed in, MagicDNS and HTTPS on,
   the machine name check, and later the Serve address and a live HTTPS check.

## Run

```
kl serve --tailscale
```

It prints the `https://….ts.net` address and a one-time QR code. On the phone, with Tailscale connected, scan
the code and the phone is signed in. Then use Share → Add to Home Screen (iPhone) or Install app (Android).

- `kl pair` prints a fresh QR code for the same address whenever Tailscale Serve points at Kiteline.
- In the background: add `tailscale = true` to `config.toml` in the data folder, then `kl install`.
- Stop using it: remove `tailscale = true` from `config.toml` if you added it, then `tailscale serve --https=443 off`
  (`kl pair` then falls back to the quick tunnel or local).

If the machine name looks personal, `kl serve --tailscale` stops before Serve is set up, so no certificate is
issued, and `kl doctor` skips its HTTPS check. Rename the machine, or pass `--tailscale-name-ok` once in the
foreground to use the name as it is (the background service then reuses that setup).

A background service (`tailscale = true`) logs only the address, never a pairing code. Run `kl pair` for a code.

## Messages and fixes

| Message | Fix |
|---|---|
| Tailscale is not installed | Step 1 |
| installed but not running | Open the Tailscale app (Linux: `sudo systemctl start tailscaled`) |
| not signed in / turned off | Sign in or turn it on in the app (`tailscale up`) |
| waiting for approval | Approve the machine in the admin console (Machines) |
| MagicDNS is off / HTTPS certificates are off | Step 3 |
| Serve is not enabled for your tailnet yet + a link | Open the link, enable, run again |
| Serve already uses … | Something else uses HTTPS on this machine. Kiteline leaves it alone; free it with `tailscale serve --https=443 off` or keep using `kl serve --tunnel` |
| Funnel is on | `tailscale funnel --https=443 off` |
