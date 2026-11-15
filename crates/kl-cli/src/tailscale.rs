//! Tailscale as the phone's connection: a fixed `https://<machine>.<tailnet>.ts.net` address, so the installed
//! phone app and its sign-in survive restarts. Kiteline only drives the `tailscale` CLI: it never signs in,
//! never installs anything, and never turns on Funnel (public internet).
//!
//! `tailscale serve --bg --https=443 http://127.0.0.1:<port>` makes tailscaled terminate HTTPS with a Let's
//! Encrypt certificate for the machine's MagicDNS name and proxy to Kiteline's local listener. The setting
//! persists in tailscaled, so the address keeps working across `kl serve` restarts and reboots.
//!
//! Privacy: certificates for ts.net names are published in public Certificate Transparency logs, so the
//! machine name and the tailnet name become public once the first certificate is issued.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

const MAC_APP_CLI: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";
pub const ADMIN_DNS: &str = "https://login.tailscale.com/admin/dns";
pub const ADMIN_MACHINES: &str = "https://login.tailscale.com/admin/machines";

/// The `tailscale` CLI: `$KL_TAILSCALE_BIN` (tests), else PATH and the usual dirs, else the macOS app.
pub fn find() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("KL_TAILSCALE_BIN") {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    kl_platform::term::find_program("tailscale").or_else(|| {
        let app = PathBuf::from(MAC_APP_CLI);
        (cfg!(target_os = "macos") && app.is_file()).then_some(app)
    })
}

pub struct Output {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Run the CLI with a deadline (some subcommands wait for the user, e.g. to enable Serve in the browser).
pub fn run(bin: &Path, args: &[&str], timeout: Duration) -> anyhow::Result<Output> {
    use std::os::unix::process::CommandExt;
    use std::sync::mpsc;
    // Own process group, so a wrapper script's children die with it and can't hold the pipes open.
    let mut child =
        Command::new(bin).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0).spawn()?;
    let pgid = child.id() as i32;
    let (tx, rx) = mpsc::channel::<(bool, String)>();
    for (is_out, mut pipe) in
        [(true, Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>), (false, Box::new(child.stderr.take().unwrap()))]
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = pipe.read_to_string(&mut s);
            let _ = tx.send((is_out, s));
        });
    }
    drop(tx);
    let deadline = Instant::now() + timeout;
    let kill = |child: &mut std::process::Child| {
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
        let _ = child.kill();
        let _ = child.wait();
    };
    let (ok, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(st)) => break (st.success(), false),
            Ok(None) if Instant::now() >= deadline => {
                kill(&mut child);
                break (false, true);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                kill(&mut child);
                return Err(e.into());
            }
        }
    };
    let (mut stdout, mut stderr) = (String::new(), String::new());
    for _ in 0..2 {
        // Pipes normally close at exit; never wait more than a moment past the deadline for them.
        let wait = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(500));
        match rx.recv_timeout(wait) {
            Ok((true, s)) => stdout = s,
            Ok((false, s)) => stderr = s,
            Err(_) => break,
        }
    }
    Ok(Output { ok, stdout, stderr, timed_out })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    /// "Running", "NeedsLogin", "Stopped", "NeedsMachineAuth", "Starting", "NoState".
    pub backend: String,
    /// MagicDNS name without the trailing dot, e.g. `kl-mac.tail1234.ts.net`.
    pub dns_name: String,
    /// First label of `dns_name` (the machine name the certificate will carry).
    pub machine: String,
    /// e.g. `tail1234.ts.net`.
    pub tailnet: String,
    pub magic_dns: bool,
    /// Names this machine can get certificates for; empty when HTTPS is off for the tailnet.
    pub cert_domains: Vec<String>,
}

pub fn parse_status(json: &str) -> anyhow::Result<Status> {
    let v: Value = serde_json::from_str(json).map_err(|e| anyhow::anyhow!("unexpected `tailscale status --json` output: {e}"))?;
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let dns_name = s(&v["Self"]["DNSName"]).trim_end_matches('.').to_string();
    let machine = dns_name.split('.').next().unwrap_or("").to_string();
    let tailnet = {
        let t = s(&v["CurrentTailnet"]["MagicDNSSuffix"]);
        let t = if t.is_empty() { s(&v["MagicDNSSuffix"]) } else { t };
        if t.is_empty() {
            dns_name.split_once('.').map(|(_, r)| r.to_string()).unwrap_or_default()
        } else {
            t.trim_end_matches('.').to_string()
        }
    };
    let magic_dns = v["CurrentTailnet"]["MagicDNSEnabled"].as_bool().unwrap_or(!dns_name.is_empty());
    let cert_domains = v["CertDomains"]
        .as_array()
        .map(|a| a.iter().filter_map(|d| d.as_str()).map(|d| d.trim_end_matches('.').to_string()).collect())
        .unwrap_or_default();
    Ok(Status { backend: s(&v["BackendState"]), dns_name, machine, tailnet, magic_dns, cert_domains })
}

pub fn status(bin: &Path) -> anyhow::Result<Status> {
    let o = run(bin, &["status", "--json"], Duration::from_secs(10))?;
    // `status --json` prints JSON even when logged out (exit code may be non-zero); parse whatever came back.
    if o.stdout.trim_start().starts_with('{') {
        return parse_status(&o.stdout);
    }
    let msg = format!("{} {}", o.stdout.trim(), o.stderr.trim());
    if msg.contains("failed to connect") || msg.contains("is Tailscale running") || msg.contains("connection refused") {
        anyhow::bail!("Tailscale is installed but not running. Open the Tailscale app (or start tailscaled), then try again.");
    }
    anyhow::bail!("`tailscale status` failed: {}", msg.trim())
}

/// Why this machine can't serve HTTPS on its tailnet yet, with the fix. `None` = ready.
pub fn not_ready(st: &Status) -> Option<String> {
    match st.backend.as_str() {
        "Running" => {}
        "NeedsLogin" => {
            return Some("Tailscale is not signed in. Open the Tailscale app and sign in (or run `tailscale up`).".into());
        }
        "NoState" | "Starting" => {
            return Some("Tailscale is still starting (or not signed in). Wait a moment, or open the Tailscale app.".into());
        }
        "Stopped" => return Some("Tailscale is turned off. Turn it on in the Tailscale app (or run `tailscale up`).".into()),
        "NeedsMachineAuth" => {
            return Some(format!("This machine is waiting for approval on your tailnet. Approve it in the admin console: {ADMIN_MACHINES}"))
        }
        other => return Some(format!("Tailscale is not ready (state: {other}). Check the Tailscale app.")),
    }
    if !st.magic_dns || st.dns_name.is_empty() {
        return Some(format!("MagicDNS is off for your tailnet, so there is no ts.net name. Turn on MagicDNS: {ADMIN_DNS}"));
    }
    if !st.cert_domains.iter().any(|d| d == &st.dns_name) {
        return Some(format!("HTTPS certificates are off for your tailnet. Turn on \"HTTPS Certificates\" under DNS: {ADMIN_DNS}"));
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
pub enum Serve {
    /// HTTPS on this machine's name proxies to Kiteline's port.
    Ours {
        url: String,
        funnel: bool,
    },
    /// Something else already uses `/` on that HTTPS port.
    Other {
        what: String,
    },
    None,
}

fn norm_proxy(p: &str) -> String {
    let p = p.trim().trim_end_matches('/');
    let p = p.strip_prefix("http://").unwrap_or(p);
    let p = p.replace("localhost:", "127.0.0.1:");
    if p.chars().all(|c| c.is_ascii_digit()) {
        format!("127.0.0.1:{p}")
    } else {
        p
    }
}

/// Read `tailscale serve status --json` (the ServeConfig) for this machine's name and Kiteline's port.
pub fn parse_serve(json: &str, dns_name: &str, port: u16) -> Serve {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return Serve::None };
    let want = format!("127.0.0.1:{port}");
    let Some(web) = v["Web"].as_object() else { return Serve::None };
    let mut other = None;
    for (hostport, cfg) in web {
        let (host, hport) = hostport.rsplit_once(':').unwrap_or((hostport, "443"));
        if !dns_name.is_empty() && host.trim_end_matches('.') != dns_name {
            continue;
        }
        let handlers = cfg["Handlers"].as_object();
        let root = cfg["Handlers"]["/"]["Proxy"].as_str();
        if root.is_some_and(|p| norm_proxy(p) == want) {
            let url = if hport == "443" { format!("https://{host}") } else { format!("https://{host}:{hport}") };
            let funnel = v["AllowFunnel"][hostport.as_str()].as_bool().unwrap_or(false);
            return Serve::Ours { url, funnel };
        }
        // Kiteline takes `/` on 443. Anything already there, on any path, stays untouched.
        if hport == "443" && handlers.is_some_and(|h| !h.is_empty()) {
            let paths: Vec<String> = handlers
                .unwrap()
                .iter()
                .map(|(path, h)| match h["Proxy"].as_str() {
                    Some(p) => format!("{path} → {p}"),
                    None => format!("{path} (not a proxy)"),
                })
                .collect();
            other = Some(format!("https://{host} ({})", paths.join(", ")));
        }
    }
    other.map(|what| Serve::Other { what }).unwrap_or(Serve::None)
}

pub fn serve_state(bin: &Path, st: &Status, port: u16) -> anyhow::Result<Serve> {
    let o = run(bin, &["serve", "status", "--json"], Duration::from_secs(10))?;
    anyhow::ensure!(o.ok || o.stdout.trim_start().starts_with('{'), "`tailscale serve status` failed: {}", o.stderr.trim());
    Ok(parse_serve(&o.stdout, &st.dns_name, port))
}

/// First URL in CLI output (Tailscale prints an "enable Serve" link when the tailnet doesn't allow it yet).
fn first_url(s: &str) -> Option<String> {
    let i = s.find("https://")?;
    let rest = &s[i..];
    Some(rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())].to_string())
}

/// Make sure HTTPS on this machine's ts.net name proxies to Kiteline; return the URL. Never touches a
/// configuration that serves something else, and never enables Funnel.
pub fn ensure_serve(bin: &Path, st: &Status, port: u16) -> anyhow::Result<String> {
    if let Some(why) = not_ready(st) {
        anyhow::bail!(why);
    }
    match serve_state(bin, st, port)? {
        Serve::Ours { url, funnel: false } => return Ok(url),
        Serve::Ours { url, funnel: true } => anyhow::bail!(
            "Tailscale Funnel is on for {url}, which puts Kiteline's sign-in page on the public internet. \
             Turn it off with `tailscale funnel --https=443 off`, then run this again."
        ),
        Serve::Other { what } => anyhow::bail!(
            "Tailscale Serve already uses {what} on this machine. Kiteline won't replace it. Free it with \
             `tailscale serve --https=443 off` (or `tailscale serve reset`), or keep it and use `kl serve --tunnel`."
        ),
        Serve::None => {}
    }
    let target = format!("http://127.0.0.1:{port}");
    let o = run(bin, &["serve", "--bg", "--https=443", &target], Duration::from_secs(20))?;
    let said = format!("{}\n{}", o.stdout, o.stderr);
    if let Serve::Ours { url, .. } = serve_state(bin, st, port)? {
        return Ok(url);
    }
    if let Some(link) = first_url(&said).filter(|u| u.starts_with("https://login.tailscale.com/")) {
        anyhow::bail!("Tailscale Serve is not enabled for your tailnet yet. Enable it here, then run this again: {link}");
    }
    if o.timed_out {
        anyhow::bail!("`tailscale serve` did not finish within 20 s. Run `tailscale serve --bg --https=443 {target}` yourself to see why.");
    }
    anyhow::bail!("`tailscale serve` failed: {}", said.trim())
}

/// Reasons a machine name looks personal. It ends up in public Certificate Transparency logs.
pub fn personal_name_hints(machine: &str, user: &str, real_name: &str) -> Vec<String> {
    const DEVICES: &[&str] = &[
        "macbook", "mbp", "mba", "imac", "mac", "mini", "studio", "air", "pro", "laptop", "desktop", "pc", "iphone", "ipad", "thinkpad",
        "xps", "book",
    ];
    const NEUTRAL: &[&str] =
        &["my", "the", "work", "home", "dev", "office", "kiteline", "kl", "new", "old", "build", "test", "server", "box", "main"];
    // Login names that say nothing about a person.
    const GENERIC_USERS: &[&str] = &["root", "admin", "user", "ubuntu", "debian", "pi", "mac", "dev", "ec2-user", "runner", "guest"];
    const PREPOSITIONS: &[&str] = &["of", "de", "von", "van", "di", "du", "da"];
    let m = machine.to_ascii_lowercase();
    let tokens: Vec<&str> = m.split(['-', '.', '_']).filter(|t| !t.is_empty()).collect();
    // A token "is" a word when equal, possessive ("adas") or numbered ("ada2").
    let is = |t: &str, w: &str| {
        t == w || t.strip_prefix(w).is_some_and(|r| r == "s" || (!r.is_empty() && r.chars().all(|c| c.is_ascii_digit())))
    };
    let mut hints = vec![];
    let user = user.to_ascii_lowercase();
    if user.len() >= 3 && !GENERIC_USERS.contains(&user.as_str()) && tokens.iter().any(|t| is(t, &user)) {
        hints.push(format!("contains your username \"{user}\""));
    }
    for part in real_name.split(|c: char| !c.is_alphanumeric()).filter(|p| p.chars().count() >= 3) {
        let p = part.to_lowercase();
        if tokens.iter().any(|t| is(t, &p)) && !hints.iter().any(|h| h.contains(&format!("\"{p}\""))) {
            hints.push(format!("contains your name \"{p}\""));
        }
    }
    if tokens.iter().any(|t| PREPOSITIONS.contains(t)) && tokens.iter().any(|t| DEVICES.contains(t)) {
        hints.push("reads like \"<device> of <person>\"".into());
    }
    for w in tokens.windows(2) {
        let first_is_name = !DEVICES.contains(&w[0]) && !NEUTRAL.contains(&w[0]) && !PREPOSITIONS.contains(&w[0]) && w[0].len() >= 3;
        let possessive = w[0].ends_with('s') && w[0].chars().all(|c| c.is_ascii_alphabetic());
        let numbered = w[0].chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && w[0].chars().any(|c| c.is_ascii_digit());
        if DEVICES.contains(&w[1])
            && first_is_name
            && (possessive || numbered || ["macbook", "imac", "iphone", "ipad", "mbp", "mba", "thinkpad"].contains(&w[1]))
        {
            hints.push(format!("reads like a person's device (\"{}-{}\")", w[0], w[1]));
            break;
        }
    }
    hints
}

/// Login name and full name (GECOS) of the current user.
pub fn current_user() -> (String, String) {
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() {
            return (std::env::var("USER").unwrap_or_default(), String::new());
        }
        let c = |p: *const libc::c_char| {
            if p.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        (c((*pw).pw_name), c((*pw).pw_gecos).split(',').next().unwrap_or("").to_string())
    }
}

pub fn rename_tip() -> String {
    format!(
        "rename the machine before its first certificate: `tailscale set --hostname=<neutral-name>` (e.g. kiteline-mac), \
         or Machines → ⋯ → Edit machine name in the admin console ({ADMIN_MACHINES})"
    )
}

pub const CT_NOTE: &str = "HTTPS certificates for ts.net names are public: the machine name and the tailnet name \
appear in Certificate Transparency logs (e.g. crt.sh) once a certificate is issued. Your tailnet stays private.";

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &str = r#"{"BackendState":"Running","Self":{"DNSName":"kiteline-mac.tail1234.ts.net.","HostName":"kiteline-mac"},
        "MagicDNSSuffix":"tail1234.ts.net","CurrentTailnet":{"Name":"user@example.com","MagicDNSSuffix":"tail1234.ts.net","MagicDNSEnabled":true},
        "CertDomains":["kiteline-mac.tail1234.ts.net"]}"#;

    #[test]
    fn status_running_with_https() {
        let st = parse_status(RUNNING).unwrap();
        assert_eq!(st.dns_name, "kiteline-mac.tail1234.ts.net");
        assert_eq!(st.machine, "kiteline-mac");
        assert_eq!(st.tailnet, "tail1234.ts.net");
        assert!(st.magic_dns);
        assert_eq!(not_ready(&st), None);
    }

    #[test]
    fn status_problems_have_fixes() {
        let logged_out = parse_status(r#"{"BackendState":"NeedsLogin","Self":{"DNSName":""},"CertDomains":null}"#).unwrap();
        assert!(not_ready(&logged_out).unwrap().contains("not signed in"));
        let stopped = parse_status(r#"{"BackendState":"Stopped","Self":{"DNSName":""}}"#).unwrap();
        assert!(not_ready(&stopped).unwrap().contains("turned off"));
        let no_https = RUNNING.replace(r#""CertDomains":["kiteline-mac.tail1234.ts.net"]"#, r#""CertDomains":null"#);
        assert!(not_ready(&parse_status(&no_https).unwrap()).unwrap().contains("HTTPS certificates are off"));
        let no_dns = RUNNING.replace(r#""MagicDNSEnabled":true"#, r#""MagicDNSEnabled":false"#);
        assert!(not_ready(&parse_status(&no_dns).unwrap()).unwrap().contains("MagicDNS is off"));
        assert!(parse_status("not json").is_err());
    }

    #[test]
    fn serve_config_is_read_for_our_port_only() {
        let ours = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"kiteline-mac.tail1234.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:4390"}}}}}"#;
        let n = "kiteline-mac.tail1234.ts.net";
        assert_eq!(parse_serve(ours, n, 4390), Serve::Ours { url: "https://kiteline-mac.tail1234.ts.net".into(), funnel: false });
        assert!(matches!(parse_serve(ours, n, 5000), Serve::Other { .. }), "443 taken by another port");
        let local = ours.replace("http://127.0.0.1:4390", "http://localhost:4390/");
        assert!(matches!(parse_serve(&local, n, 4390), Serve::Ours { .. }));
        let bare = ours.replace("http://127.0.0.1:4390", "4390");
        assert!(matches!(parse_serve(&bare, n, 4390), Serve::Ours { .. }));
        let static_8443 = r#"{"Web":{"kiteline-mac.tail1234.ts.net:8443":{"Handlers":{"/":{"Path":"/srv"}}}}}"#;
        assert_eq!(parse_serve(static_8443, n, 4390), Serve::None, "other ports don't block 443");
        let api_only = r#"{"Web":{"kiteline-mac.tail1234.ts.net:443":{"Handlers":{"/api":{"Proxy":"http://127.0.0.1:9000"}}}}}"#;
        assert!(matches!(parse_serve(api_only, n, 4390), Serve::Other { .. }), "a handler on another path of 443 is left alone");
        let funnel = ours.replace(r#"}}}}}"#, r#"}}}},"AllowFunnel":{"kiteline-mac.tail1234.ts.net:443":true}}"#);
        assert_eq!(parse_serve(&funnel, n, 4390), Serve::Ours { url: "https://kiteline-mac.tail1234.ts.net".into(), funnel: true });
        let other_port = ours.replace(":443\"", ":8443\"");
        assert_eq!(
            parse_serve(&other_port, n, 4390),
            Serve::Ours { url: "https://kiteline-mac.tail1234.ts.net:8443".into(), funnel: false }
        );
        assert_eq!(parse_serve("{}", n, 4390), Serve::None);
        assert_eq!(parse_serve("", n, 4390), Serve::None);
    }

    #[test]
    fn personal_machine_names_are_flagged() {
        assert!(personal_name_hints("kiteline-mac", "mac", "").is_empty(), "generic user, whole-token match");
        assert!(personal_name_hints("ubuntu-server", "ubuntu", "").is_empty());
        assert!(personal_name_hints("nevada", "ada", "").is_empty(), "no substring matches");
        assert!(!personal_name_hints("janes-air", "x", "").is_empty(), "possessive + air");
        assert!(!personal_name_hints("macbook-pro-de-jane", "x", "").is_empty(), "localized default");
        assert!(!personal_name_hints("john2-macbook", "x", "").is_empty(), "digits");
        assert!(personal_name_hints("work-mac", "x", "").is_empty());
        assert!(personal_name_hints("build-box-2", "x", "").is_empty());
        assert!(personal_name_hints("kiteline-mac", "ada", "Ada Lovelace").is_empty());
        assert!(personal_name_hints("dev-box-3", "ada", "Ada Lovelace").is_empty());
        assert!(personal_name_hints("macbook-pro", "ada", "").is_empty());
        assert!(!personal_name_hints("adas-macbook-pro", "ada", "").is_empty());
        assert!(!personal_name_hints("johns-macbook-pro", "ada", "").is_empty(), "possessive device name");
        assert!(!personal_name_hints("macbook-pro-of-ada", "x", "").is_empty());
        assert!(personal_name_hints("lovelace-studio", "ada", "Ada Lovelace").iter().any(|h| h.contains("lovelace")));
        assert!(personal_name_hints("ada-dev", "ada", "").iter().any(|h| h.contains("username")));
    }

    #[test]
    fn enable_link_is_found_in_cli_output() {
        let s = "Serve is not enabled on your tailnet.\nTo enable, visit:\n\n         https://login.tailscale.com/f/serve?node=abc\n";
        assert_eq!(first_url(s).as_deref(), Some("https://login.tailscale.com/f/serve?node=abc"));
    }

    #[test]
    fn run_times_out_even_when_a_grandchild_holds_the_pipe() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("wrapper");
        std::fs::write(&script, "#!/bin/sh\necho started\nsleep 30 &\nsleep 30\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t = Instant::now();
        let o = run(&script, &[], Duration::from_millis(500)).unwrap();
        assert!(o.timed_out && !o.ok);
        assert!(t.elapsed() < Duration::from_secs(5), "took {:?}", t.elapsed());
    }
}
