#!/usr/bin/env bash
# `kl serve --tailscale`, `kl pair`, `kl status` and `kl doctor` against a fake `tailscale` CLI
# (tests/fake-tailscale/tailscale): not installed, daemon down, logged out, stopped, waiting for approval,
# MagicDNS off, HTTPS off, a personal-looking machine name, Serve already used, Funnel on, Serve not enabled
# (link, and a CLI that blocks), and the working path. The working path then signs a phone in through
# requests shaped like Tailscale Serve's (Host kept, X-Forwarded-*, tailnet IP) and checks the cookie,
# the Origin check and that sign-in and the Serve setup survive restarts. No account, no network.
# Run: tests/e2e/tailscale.sh   (needs: target/debug/kl, curl, python3)
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
KL="${KL:-$ROOT/target/debug/kl}"
W="$ROOT/target/e2e-tailscale"
rm -rf "$W"; mkdir -p "$W/home"
export KITELINE_HOME="$W/data" KITELINE_AGENT_HOME="$W/home" FAKE_TS_DIR="$W/ts"
export KL_TAILSCALE_BIN="$ROOT/tests/fake-tailscale/tailscale"
PORT=$((21000 + RANDOM % 9000)); B="http://127.0.0.1:$PORT"; 
TS_HOST=kiteline-mac.tail1234.ts.net; TS_URL="https://$TS_HOST"
PASS=0; FAIL=0; KLPID=""
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
has(){ grep -qF -- "$2" "$1"; }
stop(){ [ -n "$KLPID" ] && kill $KLPID 2>/dev/null && wait $KLPID 2>/dev/null; KLPID=""; }
trap stop EXIT
# Requests as Tailscale Serve forwards them to 127.0.0.1.
ts(){ curl -s ${COOKIE:+-H "Cookie: $COOKIE"} -H "Host: $TS_HOST" -H "X-Forwarded-Host: $TS_HOST" -H "X-Forwarded-Proto: https" \
  -H "X-Forwarded-For: 100.101.102.103" -H "Tailscale-User-Login: fake%40example.com" "$@"; }

echo 'correct horse' | "$KL" setup --password-stdin >/dev/null
printf 'codex_server = false\nscan_interval_secs = 1\n' > "$W/data/config.toml"

# run <scenario> [kl serve args...]: fresh fake state, start the server, wait until it answers.
run(){
  local sc=$1; shift
  stop; rm -rf "$FAKE_TS_DIR"; mkdir -p "$FAKE_TS_DIR"; [ -n "${PRESERVE:-}" ] && printf '%s' "$PRESERVE" > "$FAKE_TS_DIR/serve.json"
  FAKE_TS_SCENARIO=$sc "$KL" serve --port $PORT "$@" > "$W/serve.log" 2>&1 & KLPID=$!
  for _ in $(seq 1 150); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
  wait_ts "$W/serve.log"
}
# Tailscale setup runs in the background after the listener is up: wait for its outcome in the log.
wait_ts(){ for _ in $(seq 1 150); do grep -qE 'tailscale: |Tailscale: ' "$1" 2>/dev/null && break; sleep 0.2; done; sleep 0.3; }
no_serve_call(){ ! grep -q -- '--bg' "$FAKE_TS_DIR/calls.log" 2>/dev/null; }

# --- problems: each one explained, the local server still runs, Tailscale Serve untouched ---
KL_TAILSCALE_BIN="$W/none" run ok --tailscale
has "$W/serve.log" "Tailscale is not installed" && curl -s "$B/api/health" | grep -q version && ok "not installed: explained, server still up" || bad "not installed: $(tail -3 "$W/serve.log")"
KL_TAILSCALE_BIN="$W/none" "$KL" doctor > "$W/doctor.log" 2>&1
has "$W/doctor.log" "Tailscale not installed (optional" && ok "doctor: not installed is optional" || bad "doctor not installed"

for case in "daemon_down|installed but not running" "logged_out|not signed in" "stopped|turned off" \
            "needs_approval|waiting for approval" "magicdns_off|MagicDNS is off" "https_off|HTTPS certificates are off"; do
  sc=${case%%|*}; want=${case#*|}
  run "$sc" --tailscale
  has "$W/serve.log" "$want" && no_serve_call && ok "$sc: \"$want\", no serve change" || bad "$sc: $(grep -i tailscale "$W/serve.log" | tail -2)"
done
FAKE_TS_SCENARIO=https_off "$KL" doctor > "$W/doctor.log" 2>&1
has "$W/doctor.log" "HTTPS certificates are off" && has "$W/doctor.log" "admin/dns" && ok "doctor: HTTPS off, with the admin link" || bad "doctor https_off"

FAKE_TS_MACHINE=johns-macbook-pro run ok --tailscale
has "$W/serve.log" "johns-macbook-pro" && has "$W/serve.log" "Certificate Transparency" && has "$W/serve.log" "tailscale set --hostname" && no_serve_call \
  && ok "personal machine name: stopped before any certificate, rename explained" || bad "personal name: $(tail -4 "$W/serve.log")"
FAKE_TS_MACHINE=johns-macbook-pro "$KL" doctor > "$W/doctor.log" 2>&1
has "$W/doctor.log" "becomes public in certificate logs" && ok "doctor: warns about the personal name" || bad "doctor personal name"
FAKE_TS_MACHINE=johns-macbook-pro run ok --tailscale --tailscale-name-ok
grep -q -- "serve --bg --https=443 http://127.0.0.1:$PORT" "$FAKE_TS_DIR/calls.log" && has "$W/serve.log" "https://johns-macbook-pro.tail1234.ts.net/#pair=" \
  && ok "--tailscale-name-ok: proceeds with the warning" || bad "name-ok: $(tail -3 "$W/serve.log")"

run serve_other --tailscale
before=$(cat "$FAKE_TS_DIR/serve.json")
has "$W/serve.log" "already uses https://$TS_HOST (/ → http://127.0.0.1:3000)" && no_serve_call && [ "$(cat "$FAKE_TS_DIR/serve.json")" = "$before" ] \
  && ok "Serve already used by something else: left alone, explained" || bad "serve_other: $(tail -3 "$W/serve.log")"

FUNNEL_CFG="{\"TCP\":{\"443\":{\"HTTPS\":true}},\"Web\":{\"$TS_HOST:443\":{\"Handlers\":{\"/\":{\"Proxy\":\"http://127.0.0.1:$PORT\"}}}},\"AllowFunnel\":{\"$TS_HOST:443\":true}}"
PRESERVE=$FUNNEL_CFG run ok --tailscale
has "$W/serve.log" "Funnel is on" && ! has "$W/serve.log" "#pair=" && ok "Funnel on: refused (public internet), no pairing link" || bad "funnel: $(tail -3 "$W/serve.log")"
mkdir -p "$FAKE_TS_DIR"; printf '%s' "$FUNNEL_CFG" > "$FAKE_TS_DIR/serve.json"
FAKE_TS_SCENARIO=ok "$KL" doctor > "$W/doctor.log" 2>&1
has "$W/doctor.log" "✗ Tailscale Funnel is ON" && ok "doctor: Funnel is a ✗" || bad "doctor funnel"

run enable_link --tailscale
has "$W/serve.log" "Serve is not enabled for your tailnet yet" && has "$W/serve.log" "https://login.tailscale.com/f/serve?node=fake123" \
  && ok "Serve not enabled: prints the enable link" || bad "enable_link: $(tail -3 "$W/serve.log")"
t0=$(date +%s); run enable_wait --tailscale; t1=$(date +%s)
has "$W/serve.log" "https://login.tailscale.com/f/serve?node=fake123" && [ $((t1 - t0)) -lt 40 ] \
  && ok "Serve waiting for the browser: gives up after 20 s with the link ($((t1 - t0)) s)" || bad "enable_wait ($((t1 - t0)) s): $(tail -3 "$W/serve.log")"

# --- working path ---
run ok --tailscale
grep -q -- "serve --bg --https=443 http://127.0.0.1:$PORT" "$FAKE_TS_DIR/calls.log" && ok "runs tailscale serve --bg --https=443 http://127.0.0.1:$PORT" || bad "serve call: $(cat "$FAKE_TS_DIR/calls.log")"
has "$W/serve.log" "$TS_URL/#pair=" && ok "pairing QR/link uses $TS_URL" || bad "serve QR: $(tail -5 "$W/serve.log")"
"$KL" status | grep -qF "Tailscale: $TS_URL" && ok "kl status shows the Tailscale address" || bad "status: $("$KL" status)"
PAIR=$("$KL" pair); [[ "$PAIR" == *"$TS_URL/#pair="* ]] && ok "kl pair defaults to the ts.net URL" || bad "pair: $PAIR"
PC=$(printf '%s' "$PAIR" | grep -o 'pair=[A-Za-z0-9_-]*' | head -1 | cut -d= -f2)

H=$(ts -D - -o "$W/auth.json" -H "Origin: $TS_URL" -H 'Content-Type: application/json' -d "{\"password\":\"\",\"pairCode\":\"$PC\"}" "$B/api/auth")
grep -q approved "$W/auth.json" && ok "phone signed in through the Tailscale origin" || bad "sign-in: $(cat "$W/auth.json")"
CK=$(printf '%s' "$H" | tr -d '\r' | grep -i '^set-cookie: kl_session=')
# curl's cookie jar never sends a Secure cookie to an http:// URL, so send it by hand, as the phone would over HTTPS.
COOKIE=$(printf '%s' "$CK" | sed -E 's/^[Ss]et-[Cc]ookie: ([^;]*);.*/\1/')
[[ "$CK" == *"; Secure"* && "$CK" == *HttpOnly* && "$CK" == *"SameSite=Strict"* && "$CK" == *"Max-Age=2592000"* ]] \
  && ok "cookie: Secure, HttpOnly, SameSite=Strict, 30 days" || bad "cookie: $CK"
[ "$(ts -o /dev/null -w '%{http_code}' "$B/api/sessions")" = 200 ] && ok "signed-in API call" || bad "api"
[ "$(ts -o /dev/null -w '%{http_code}' -H 'Origin: https://evil.example' -H 'Content-Type: application/json' -d '{}' "$B/api/auth/logout")" = 403 ] \
  && ok "other origins refused" || bad "cross-origin"
[ "$(ts -o /dev/null -w '%{http_code}' -H 'Origin: https://other-mac.tail1234.ts.net' -H 'Content-Type: application/json' -d '{}' "$B/api/auth/logout")" = 403 ] \
  && ok "another machine on the same tailnet refused as an origin" || bad "same-tailnet other origin"
[ "$(curl -s -o /dev/null -w '%{http_code}' -H "Host: rebound.example:$PORT" "$B/api/health")" = 421 ] \
  && ok "unknown Host (DNS rebinding) refused with 421" || bad "unknown Host accepted"
[ "$(ts -o /dev/null -w '%{http_code}' -H "Origin: http://$TS_HOST" -H 'Content-Type: application/json' -d '{}' "$B/api/auth/logout")" = 403 ] \
  && ok "http:// Origin for the https ts.net address refused" || bad "http Origin via Tailscale"
"$KL" devices | grep -q "100.101.102.103" && ok "device's address is the tailnet IP (X-Forwarded-For)" || bad "devices: $("$KL" devices)"
for p in / /sw.js /manifest.webmanifest /app.js; do
  c=$(ts -o /dev/null -w '%{http_code}' "$B$p"); [ "$c" = 200 ] || bad "$p via ts.net Host: $c"
done
ts -D - -o /dev/null "$B/sw.js" | tr -d '\r' | grep -qi '^cache-control: no-cache' && ok "app shell and service worker served on the ts.net origin (sw.js revalidates)" || bad "sw headers"
FAKE_TS_SCENARIO=ok "$KL" doctor > "$W/doctor.log" 2>&1
has "$W/doctor.log" "✓ Tailscale Serve: $TS_URL → 127.0.0.1:$PORT" && has "$W/doctor.log" "looks neutral" && has "$W/doctor.log" "Certificate Transparency" \
  && ok "doctor: serve active, neutral name, certificate-log note" || bad "doctor ok: $(grep -A1 -i tailscale "$W/doctor.log" | head -20)"

# Restart: Tailscale Serve is reused (not set up again) and the phone's sign-in still works.
stop; FAKE_TS_SCENARIO=ok "$KL" serve --port $PORT --tailscale > "$W/serve2.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done; wait_ts "$W/serve2.log"
[ "$(grep -c -- '--bg' "$FAKE_TS_DIR/calls.log")" = 1 ] && has "$W/serve2.log" "$TS_URL/#pair=" && ok "restart: same address, Serve reused" || bad "restart: $(grep -c -- '--bg' "$FAKE_TS_DIR/calls.log") serve calls"
[ "$(ts -o /dev/null -w '%{http_code}' "$B/api/sessions")" = 200 ] && ok "restart: the phone is still signed in" || bad "cookie after restart"
# Plain `kl serve` (Serve still configured in tailscaled): `kl pair` still finds the ts.net address.
stop; FAKE_TS_SCENARIO=ok "$KL" serve --port $PORT > "$W/serve3.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
for _ in $(seq 1 50); do grep -q "accepting requests for host $TS_HOST" "$W/serve3.log" && break; sleep 0.2; done
[ "$(ts -o /dev/null -w '%{http_code}' "$B/api/sessions")" = 200 ] && ok "plain kl serve accepts the ts.net Host of an existing Serve" || bad "ts.net Host after plain serve: $(tail -3 "$W/serve3.log")"
P2=$(FAKE_TS_SCENARIO=ok "$KL" pair); [[ "$P2" == *"$TS_URL/#pair="* ]] && ok "kl pair finds an active Tailscale Serve by itself" || bad "pair detect: $P2"
P3=$(FAKE_TS_SCENARIO=logged_out "$KL" pair 2>&1); [[ "$P3" == *"http://localhost:$PORT/#pair="* ]] && ok "kl pair falls back to localhost when Tailscale is logged out (Serve still configured)" || bad "pair fallback: $P3"
# A stale address in the runtime file is not used: `kl serve --tailscale` running, then Tailscale logged out.
stop; FAKE_TS_SCENARIO=ok "$KL" serve --port $PORT --tailscale > "$W/serve5.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done; wait_ts "$W/serve5.log"
P4=$(FAKE_TS_SCENARIO=logged_out "$KL" pair 2>&1); [[ "$P4" == *"http://localhost:$PORT/#pair="* ]] && ok "kl pair re-checks Tailscale instead of trusting the address saved at start" || bad "stale pair: $P4"
# config.toml `tailscale = true` (what the background service uses): address logged, no pairing code in the log.
stop; printf 'codex_server = false\nscan_interval_secs = 1\ntailscale = true\n' > "$W/data/config.toml"
FAKE_TS_SCENARIO=ok "$KL" serve --port $PORT > "$W/serve4.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done; wait_ts "$W/serve4.log"
has "$W/serve4.log" "Tailscale: $TS_URL" && ! has "$W/serve4.log" "#pair=" && has "$W/serve4.log" "kl pair" \
  && ok "config tailscale = true (service): address logged, no pairing code in the log" || bad "config: $(tail -3 "$W/serve4.log")"
# Tailscale still starting at boot: Kiteline answers locally at once and sets up Serve once Tailscale is up.
stop; rm -rf "$FAKE_TS_DIR"; mkdir -p "$FAKE_TS_DIR"
FAKE_TS_SCENARIO=starting "$KL" serve --port $PORT > "$W/serve6.log" 2>&1 & KLPID=$!
for _ in $(seq 1 50); do curl -s "$B/api/health" >/dev/null && break; sleep 0.2; done
curl -s "$B/api/health" | grep -q version && ok "boot: local server up while Tailscale is starting" || bad "boot: not answering"
wait_ts "$W/serve6.log"
has "$W/serve6.log" "Tailscale: $TS_URL" && ok "boot: Serve set up once Tailscale is running" || bad "boot: $(tail -3 "$W/serve6.log")"
stop
echo; echo "$PASS passed, $FAIL failed"
[ $FAIL = 0 ]
