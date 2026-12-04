//! `kl doctor`: check the setup and say exactly what to do about each problem.

use kl_core::{Config, Harness, LiveState, Paths};
use kl_server::auth::AuthFiles;

struct Report {
    ok: bool,
}

impl Report {
    fn pass(&self, what: &str) {
        println!("  ✓ {what}");
    }
    fn info(&self, what: &str) {
        println!("  • {what}");
    }
    fn fail(&mut self, what: &str, fix: &str) {
        self.ok = false;
        println!("  ✗ {what}\n      fix: {fix}");
    }
    fn warn(&self, what: &str, fix: &str) {
        println!("  ! {what}\n      tip: {fix}");
    }
}

/// Tailscale checks. Returns whether the CLI was found.
fn tailscale(r: &mut Report, port: u16) -> bool {
    use crate::tailscale as ts;
    let Some(bin) = ts::find() else {
        r.info(
            "Tailscale not installed (optional, gives a fixed https://<machine>.<tailnet>.ts.net address): https://tailscale.com/download",
        );
        return false;
    };
    let version = ts::run(&bin, &["version"], std::time::Duration::from_secs(5))
        .ok()
        .and_then(|o| o.stdout.lines().next().map(str::to_string))
        .unwrap_or_default();
    r.pass(&format!("Tailscale CLI {} {}", bin.display(), version.trim()));
    let st = match ts::status(&bin) {
        Ok(st) => st,
        Err(e) => {
            r.warn(&format!("Tailscale status unavailable: {e:#}"), "open the Tailscale app");
            return true;
        }
    };
    if st.backend == "Running" {
        r.pass(&format!("signed in; this machine is \"{}\" on tailnet {}", st.machine, st.tailnet));
    }
    if let Some(why) = ts::not_ready(&st) {
        r.warn(&why, "then run `kl doctor` again");
        return true;
    }
    r.pass(&format!("MagicDNS and HTTPS certificates on ({})", st.dns_name));
    let (user, real) = ts::current_user();
    let hints = ts::personal_name_hints(&st.machine, &user, &real);
    if hints.is_empty() {
        r.pass(&format!("machine name \"{}\" looks neutral", st.machine));
    } else {
        r.warn(&format!("machine name \"{}\" {}; it becomes public in certificate logs", st.machine, hints.join("; ")), &ts::rename_tip());
    }
    r.info(ts::CT_NOTE);
    match ts::serve_state(&bin, &st, port) {
        Ok(ts::Serve::Ours { url, funnel: false }) => {
            r.pass(&format!("Tailscale Serve: {url} → 127.0.0.1:{port}"));
            // A first HTTPS request makes Tailscale issue the certificate; don't do that for a personal name.
            let check = if hints.is_empty() { https_health(&url) } else { Some(Err("skipped: rename the machine first".into())) };
            match check {
                Some(Ok(code)) if code == "200" => r.pass(&format!("HTTPS certificate valid and Kiteline answers at {url}")),
                Some(Ok(code)) => r.warn(&format!("{url} answered HTTP {code}"), "is `kl serve` running? see Server above"),
                Some(Err(e)) => r.warn(
                    &format!("could not reach {url} over HTTPS: {e}"),
                    "check the Tailscale app is connected; the first certificate can take a minute",
                ),
                None => r.info("curl not found: HTTPS certificate not checked"),
            }
        }
        Ok(ts::Serve::Ours { url, funnel: true }) => r.fail(
            &format!("Tailscale Funnel is ON for {url}: Kiteline's sign-in page is on the public internet"),
            "tailscale funnel --https=443 off",
        ),
        Ok(ts::Serve::Other { what }) => r.warn(
            &format!("Tailscale Serve already uses {what}"),
            "free it (`tailscale serve --https=443 off`) to use `kl serve --tailscale`, or keep using `kl serve --tunnel`",
        ),
        Ok(ts::Serve::None) => r.info("Tailscale Serve not set up for Kiteline yet: kl serve --tailscale"),
        Err(e) => r.warn(&format!("could not read Tailscale Serve: {e:#}"), "tailscale serve status"),
    }
    true
}

/// `GET <url>/api/health` over HTTPS with the system's curl, which checks the certificate. `None` without curl.
fn https_health(url: &str) -> Option<Result<String, String>> {
    let curl = kl_platform::term::find_program("curl")?;
    let out = std::process::Command::new(curl)
        .args(["-sS", "--max-time", "8", "-o", "/dev/null", "-w", "%{http_code}", &format!("{url}/api/health")])
        .output()
        .ok()?;
    Some(if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    })
}

/// Web Push: the signing key, which phones are subscribed, the last result per phone, and whether the phone's
/// address lasts (a subscription belongs to the address it was made on).
fn notifications(r: &mut Report, paths: &Paths) {
    let key = paths.push_key_file();
    match std::fs::read_to_string(&key) {
        Ok(text) => match kl_server::webpush::Vapid::parse(&text) {
            Ok(_) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    match std::fs::metadata(&key).map(|m| m.permissions().mode() & 0o777) {
                        Ok(0o600) => r.pass("push signing key present (private)"),
                        Ok(m) => {
                            r.fail(&format!("push signing key is mode {m:o}, should be 600"), &format!("chmod 600 '{}'", key.display()))
                        }
                        Err(e) => r.fail(&format!("push signing key: {e}"), "check the data folder"),
                    }
                }
            }
            Err(e) => r.fail(
                &format!("push signing key {} is damaged ({e}): notifications are off", key.display()),
                "move the file away and restart `kl serve` to make a new key; every phone must then turn notifications on again",
            ),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => r.info("no push signing key yet (`kl serve` makes one)"),
        Err(e) => r.fail(&format!("push signing key: {e}"), "check the data folder"),
    }
    let devices = AuthFiles::new(paths).devices().unwrap_or_default();
    let subscribed: Vec<_> = devices.iter().filter(|d| d.push.is_some()).collect();
    if subscribed.is_empty() {
        r.info("no phone has notifications on (in the app: Settings → Notifications → Turn on)");
    } else {
        r.pass(&format!("{} phone(s) with notifications on", subscribed.len()));
    }
    let running = crate::client::Runtime::read(paths);
    let status: serde_json::Value = kl_core::store::read_json(&paths.push_status_file()).unwrap_or_default();
    if running.is_some() {
        for d in &subscribed {
            if let Some(why) = status.pointer(&format!("/devices/{}/lastError", d.id)).and_then(|v| v.as_str()) {
                r.warn(
                    &format!("the last notification to {} ({}) failed: {why}", d.name, d.id),
                    "on that phone: Settings → Notifications → Send test notification",
                );
            }
        }
        if status["testEndpoint"] == true {
            r.fail("the server runs with KL_PUSH_TEST_ENDPOINT (for tests only)", "restart `kl serve` without it");
        }
    }
    if std::env::var_os(kl_server::push::TEST_ENDPOINT_ENV).is_some() {
        r.warn(&format!("{} is set in this shell (for tests only)", kl_server::push::TEST_ENDPOINT_ENV), "unset it before `kl serve`");
    }
    if let Some(rt) = running.filter(|rt| rt.tailscale_url.is_none()) {
        if let Some(url) = rt.tunnel_url {
            r.warn(
                &format!("the phone uses a quick tunnel ({url}): its address changes on every restart, and notifications stop with it"),
                "kl serve --tailscale   (a fixed address; turn notifications on again once there)",
            );
        }
    }
}

/// After `brew upgrade`, a package upgrade or the installer, the background service keeps running the
/// version `kl install` copied until `kl install` runs again; say so when it differs from this `kl`.
fn service_version_mismatch(running: &str, cli: &str) -> Option<String> {
    (running != cli).then(|| format!("the server on this port runs version {running}, but this kl is {cli}"))
}

pub fn run(paths: &Paths, config: &Config) -> bool {
    let mut r = Report { ok: true };
    println!("Kiteline {} doctor\n", kl_core::VERSION);

    println!("Setup");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&paths.data).map(|m| m.permissions().mode() & 0o777) {
            Ok(0o700) => r.pass(&format!("data folder {} (private)", paths.data.display())),
            Ok(m) => r.fail(&format!("data folder is mode {m:o}, should be 700"), &format!("chmod 700 '{}'", paths.data.display())),
            Err(e) => r.fail(&format!("data folder: {e}"), "run `kl setup`"),
        }
    }
    match AuthFiles::new(paths).password_set() {
        Ok(true) => r.pass("phone password set"),
        Ok(false) => r.fail("no phone password", "kl setup"),
        Err(e) => r.fail(&format!("settings unreadable: {e}"), "check settings.json in the data folder"),
    }
    match AuthFiles::new(paths).devices() {
        Ok(d) => {
            let pending = d.iter().filter(|d| d.status == kl_server::auth::DeviceStatus::Pending).count();
            r.info(&format!("{} device(s), {pending} pending", d.len()));
            if pending > 0 {
                r.warn("a device is waiting for approval", "kl devices   then   kl devices approve <id>");
            }
        }
        Err(e) => r.fail(&format!("devices.json unreadable: {e}"), "move it aside and pair again"),
    }

    println!("\nServer");
    let port = crate::client::Runtime::read(paths).map(|r| r.port).unwrap_or(config.port);
    match crate::client::health(port) {
        Ok(v) => match service_version_mismatch(&v, kl_core::VERSION) {
            None => r.pass(&format!("running on 127.0.0.1:{port} (version {v})")),
            Some(what) => r.warn(&what, "kl install   (restarts the background service on this version)"),
        },
        Err(e) => r.warn(&format!("not running on port {port} ({e})"), "kl serve   (foreground)   or   kl install   (background)"),
    }
    if crate::service::installed(paths) {
        r.pass("background service installed");
    } else {
        r.info("background service not installed (optional): kl install");
    }
    #[cfg(target_os = "linux")]
    match crate::service::linger_enabled() {
        Some(true) => r.pass("lingering on (service runs without a login session)"),
        Some(false) => {
            r.warn("lingering off: the service stops at logout", &format!("sudo loginctl enable-linger {}", crate::service::username()))
        }
        None => r.info("could not check lingering (no loginctl)"),
    }

    println!("\nPhone connection (needs HTTPS for install + notifications)");
    let cf = kl_parsers::which("cloudflared");
    if cf {
        r.pass("cloudflared found: `kl serve --tunnel` gives an HTTPS link (new address each run)");
    }
    let ts = tailscale(&mut r, port);
    if !cf && !ts {
        r.warn("no tunnel tool found", "install Tailscale (fixed address) or cloudflared (brew install cloudflared)");
    }

    println!("\nNotifications");
    notifications(&mut r, paths);

    println!("\nAgents");
    let app = kl_server::App::new(paths.clone(), config.clone());
    app.rescan_settled();
    let snap = app.snapshot.read().unwrap();
    for h in Harness::ALL {
        let all = snap.sessions.iter().filter(|s| s.harness == h).count();
        let live = snap.sessions.iter().filter(|s| s.harness == h && s.live_state != LiveState::History).count();
        let installed = kl_parsers::which(h.as_str());
        let line = format!(
            "{:<12} {} · {all} recent session(s), {live} running",
            h.display_name(),
            if installed { "installed" } else { "not on PATH" }
        );
        if all > 0 || installed {
            r.pass(&line)
        } else {
            r.info(&line)
        }
    }
    let running = kl_platform::agent_processes().len();
    r.info(&format!("{running} agent process(es) running now"));
    if cfg!(target_os = "linux") && running == 0 {
        r.info("agents started in another user's session or a container are not visible");
    }

    println!("\n{}", if r.ok { "No problems found." } else { "Fix the ✗ items above, then run `kl doctor` again." });
    r.ok
}

#[cfg(test)]
mod tests {
    use super::service_version_mismatch;

    #[test]
    fn service_version_mismatch_only_when_versions_differ() {
        assert_eq!(service_version_mismatch("0.1.0", "0.1.0"), None);
        let m = service_version_mismatch("0.1.0", "0.2.0").unwrap();
        assert!(m.contains("runs version 0.1.0") && m.contains("this kl is 0.2.0"), "{m}");
    }
}
