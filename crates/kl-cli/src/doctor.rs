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
        Ok(v) => r.pass(&format!("running on 127.0.0.1:{port} (version {v})")),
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
        Some(false) => r.warn(
            "lingering off: the service stops at logout",
            &format!("sudo loginctl enable-linger {}", std::env::var("USER").unwrap_or_default()),
        ),
        None => r.info("could not check lingering (no loginctl)"),
    }

    println!("\nPhone connection (needs HTTPS for install + notifications)");
    let cf = kl_parsers::which("cloudflared");
    let ts = kl_parsers::which("tailscale");
    if cf {
        r.pass("cloudflared found: `kl serve --tunnel` gives an HTTPS link");
    }
    if ts {
        r.pass(&format!("tailscale found: `tailscale serve --bg {}` gives an HTTPS name on your tailnet", config.port));
    }
    if !cf && !ts {
        r.warn("no tunnel tool found", "install cloudflared (brew install cloudflared) or Tailscale");
    }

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
