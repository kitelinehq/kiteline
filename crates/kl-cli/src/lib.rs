//! `kl` / `kiteline` command line.

mod client;
mod doctor;
pub mod hooks;
mod qr;
pub mod service;
mod tailscale;
mod tunnel;

use std::io::{IsTerminal, Read};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use kl_core::{Config, LiveState, Paths};
use kl_server::auth::{AuthFiles, DeviceStatus};

#[derive(Parser)]
#[command(name = "kl", version = kl_core::VERSION, about = "Kiteline: drive your coding agents from your phone")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// First-time setup: set the phone password and show what to do next.
    Setup {
        /// Read the password from stdin instead of prompting.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Run the server in the foreground.
    Serve {
        #[arg(long)]
        port: Option<u16>,
        /// Also serve HTTPS on the LAN (self-signed certificate).
        #[arg(long)]
        lan: bool,
        /// Open a Cloudflare quick tunnel (needs `cloudflared`) and print a pairing QR code.
        #[arg(long)]
        tunnel: bool,
        /// Serve on this machine's fixed Tailscale address (https://<machine>.<tailnet>.ts.net) via
        /// `tailscale serve`, and print a pairing QR code. Needs Tailscale signed in, MagicDNS and HTTPS on.
        #[arg(long, conflicts_with = "tunnel")]
        tailscale: bool,
        /// Use Tailscale even though the machine name looks personal (it becomes public in certificate logs).
        #[arg(long, requires = "tailscale")]
        tailscale_name_ok: bool,
    },
    /// Pair a phone: print a one-time QR code / link (valid 10 minutes).
    Pair {
        /// Base URL the phone will open (default: the Tailscale address if Tailscale Serve points at Kiteline,
        /// else the running quick tunnel, else http://localhost:<port>).
        #[arg(long)]
        url: Option<String>,
    },
    /// List, approve or remove signed-in devices.
    Devices {
        #[command(subcommand)]
        action: Option<DeviceCmd>,
    },
    /// List agent sessions found on this computer.
    Sessions {
        /// Include history (not running) sessions.
        #[arg(long, short)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Start Claude Code or Codex in a new tmux session (the phone sees it at once), optionally with a
    /// first message. Same checks as New session on the phone.
    New {
        /// claude or codex (default: the first one installed).
        #[arg(long, value_parser = ["claude", "codex"])]
        agent: Option<String>,
        /// Folder to start in (default: the current folder). Must be inside your home folder or a
        /// `new_session_roots` folder.
        #[arg(long)]
        folder: Option<std::path::PathBuf>,
        /// First message, typed in once the agent is ready (never put on its command line).
        #[arg(trailing_var_arg = true)]
        message: Vec<String>,
    },
    /// Is the server running?
    Status,
    /// Check the setup and explain any problem.
    Doctor,
    /// Install and start the background service (launchd on macOS, systemd --user on Linux).
    Install {
        /// Print what would be written and run, change nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Stop and remove the background service.
    Uninstall {
        #[arg(long)]
        dry_run: bool,
    },
    /// Claude Code hooks: approvals on the phone, instant "done" and "arrived" signals.
    Hooks {
        #[command(subcommand)]
        action: Option<HooksCmd>,
    },
    /// Start Codex connected to Kiteline's shared Codex server (phone approvals + sending).
    /// Extra arguments go to `codex`.
    #[command(trailing_var_arg = true, allow_hyphen_values = true)]
    Codex { args: Vec<String> },
    /// Run as a Claude Code hook (reads the event on stdin). Installed by `kl hooks install`.
    #[command(hide = true)]
    Hook,
    /// Used by take-over: load the environment file (then delete it) and run the agent.
    #[command(hide = true, name = "takeover-exec")]
    TakeoverExec {
        env_file: std::path::PathBuf,
        #[arg(last = true, required = true)]
        command: Vec<std::ffi::OsString>,
    },
    /// Change the phone password.
    Password {
        #[arg(long)]
        password_stdin: bool,
    },
}

#[derive(Subcommand)]
enum HooksCmd {
    /// Show whether the hooks are installed.
    Status {
        #[arg(long)]
        settings: Option<std::path::PathBuf>,
    },
    /// Add Kiteline's hooks to ~/.claude/settings.json (merges; keeps a backup).
    Install {
        /// Use this settings file instead (e.g. a project's .claude/settings.json).
        #[arg(long)]
        settings: Option<std::path::PathBuf>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove only Kiteline's hooks.
    Uninstall {
        #[arg(long)]
        settings: Option<std::path::PathBuf>,
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum DeviceCmd {
    List,
    /// Approve a pending device (id or unique prefix).
    Approve {
        // Older ids can start with "-" (base64url).
        #[arg(allow_hyphen_values = true)]
        id: String,
    },
    /// Remove a device; it must sign in again.
    Revoke {
        #[arg(allow_hyphen_values = true)]
        id: String,
    },
    /// Let a device commit and push from the Changes view (each still asks to confirm; hooks run).
    AllowCommit {
        #[arg(allow_hyphen_values = true)]
        id: String,
    },
    /// Stop a device from committing and pushing (the phone can also turn this off itself).
    DenyCommit {
        #[arg(allow_hyphen_values = true)]
        id: String,
    },
}

pub fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn load() -> anyhow::Result<(Paths, Config)> {
    let paths = Paths::discover()?;
    paths.ensure()?;
    let config = Config::load(&paths.config_file())?;
    Ok((paths, config))
}

fn read_password(from_stdin: bool, confirm: bool) -> anyhow::Result<String> {
    if from_stdin || !std::io::stdin().is_terminal() {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        return Ok(s.trim_end_matches(['\r', '\n']).to_string());
    }
    let pw = rpassword::prompt_password("Phone password (8+ characters): ")?;
    if confirm {
        let again = rpassword::prompt_password("Again: ")?;
        anyhow::ensure!(pw == again, "passwords do not match");
    }
    Ok(pw)
}

fn run(cli: Cli) -> anyhow::Result<()> {
    let Some(cmd) = cli.cmd else {
        let (paths, config) = load()?;
        return print_sessions(&paths, &config, false, false);
    };
    match cmd {
        Cmd::Setup { password_stdin } => setup(password_stdin),
        Cmd::Password { password_stdin } => {
            let (paths, _) = load()?;
            AuthFiles::new(&paths).set_password(&read_password(password_stdin, true)?)?;
            println!("Password changed. Signed-in devices stay signed in; revoke them with `kl devices revoke <id>`.");
            Ok(())
        }
        Cmd::Serve { port, lan, tunnel, tailscale, tailscale_name_ok } => serve(port, lan, tunnel, tailscale, tailscale_name_ok),
        Cmd::Pair { url } => pair(url),
        Cmd::Devices { action } => devices(action.unwrap_or(DeviceCmd::List)),
        Cmd::Sessions { all, json } => {
            let (paths, config) = load()?;
            print_sessions(&paths, &config, all, json)
        }
        Cmd::New { agent, folder, message } => {
            let (paths, config) = load()?;
            new_session(&paths, &config, agent, folder, message.join(" "))
        }
        Cmd::Status => status(),
        Cmd::Doctor => {
            let (paths, config) = load()?;
            let ok = doctor::run(&paths, &config);
            if ok {
                Ok(())
            } else {
                Err(anyhow::anyhow!("doctor found problems (see ✗ above)"))
            }
        }
        Cmd::Codex { args } => {
            let (paths, _) = load()?;
            codex_desk(&paths, args)
        }
        Cmd::Hook => {
            hooks::run_hook();
            Ok(())
        }
        Cmd::TakeoverExec { env_file, command } => {
            let err = kl_server::takeover::exec_with_env_file(&env_file, &command[0], &command[1..]);
            Err(anyhow::anyhow!("cannot start {}: {err}", command[0].to_string_lossy()))
        }
        Cmd::Hooks { action } => {
            let (paths, config) = load()?;
            match action.unwrap_or(HooksCmd::Status { settings: None }) {
                HooksCmd::Status { settings } => hooks::status(&paths, settings),
                HooksCmd::Install { settings, dry_run } => hooks::install(&paths, &config, settings, dry_run),
                HooksCmd::Uninstall { settings, dry_run } => hooks::uninstall(&paths, settings, dry_run),
            }
        }
        Cmd::Install { dry_run } => {
            let (paths, config) = load()?;
            service::install(&paths, &config, dry_run)
        }
        Cmd::Uninstall { dry_run } => {
            let (paths, _) = load()?;
            service::uninstall(&paths, dry_run)
        }
    }
}

/// Replace this process with `codex --remote unix://… -C <cwd> <args>` (or plain `codex` when
/// Kiteline's Codex server is not running).
fn codex_desk(paths: &Paths, args: Vec<String>) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    let sock = paths.codex_socket();
    let mut cmd = std::process::Command::new("codex");
    if std::os::unix::net::UnixStream::connect(&sock).is_ok() {
        cmd.arg("--remote").arg(format!("unix://{}", sock.display())).arg("-C").arg(std::env::current_dir()?);
    } else {
        eprintln!("Kiteline's Codex server is not running (start `kl serve` or `kl install`); starting plain codex.");
    }
    cmd.args(args);
    Err(anyhow::anyhow!("cannot start codex: {}", cmd.exec()))
}

fn setup(password_stdin: bool) -> anyhow::Result<()> {
    let (paths, config) = load()?;
    let files = AuthFiles::new(&paths);
    if files.password_set()? {
        println!("A password is already set (change it with `kl password`).");
    } else {
        println!("Kiteline setup\n\nChoose the password your phone will use to sign in.");
        files.set_password(&read_password(password_stdin, true)?)?;
        println!("Password saved.");
    }
    println!(
        "\nNext:\n  1. kl serve --tunnel     run the server and show a QR code for your phone\n     (or kl serve --tailscale: a fixed address on your tailnet, see `kl doctor`)\n  2. scan the QR code on your phone and sign in\n  3. kl install            keep it running in the background (optional)\n\nData folder: {}\nPort: {} (127.0.0.1)",
        paths.data.display(),
        config.port
    );
    Ok(())
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("KL_LOG").unwrap_or_else(|_| EnvFilter::new("info,tower_http=warn,axum=warn,hyper=warn"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_target(false).try_init();
}

fn serve(port: Option<u16>, lan: bool, tunnel: bool, tailscale: bool, tailscale_name_ok: bool) -> anyhow::Result<()> {
    init_logging();
    let (paths, mut config) = load()?;
    if let Some(p) = port {
        config.port = p;
    }
    config.lan |= lan;
    let tailscale_flag = tailscale;
    let tailscale = (tailscale || config.tailscale) && !tunnel;
    let files = AuthFiles::new(&paths);
    if !files.password_set()? {
        tracing::warn!("no password yet: phones cannot sign in until you run `kl setup`");
    }
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        let app = kl_server::App::new(paths.clone(), config.clone());
        let runtime = client::Runtime {
            port: config.port,
            pid: std::process::id(),
            started_at: chrono::Utc::now(),
            tunnel_url: None,
            tailscale_url: None,
        };
        runtime.write(&paths)?;
        if tailscale {
            // In the background, so the local listener starts at once even while Tailscale is still starting.
            // A pairing code is printed only for a person watching (flag given or a terminal): a background
            // service logs just the address; `kl pair` makes a code on demand.
            let (paths, port, rt, app) = (paths.clone(), config.port, runtime.clone(), app.clone());
            let show_code = tailscale_flag || std::io::stdout().is_terminal();
            tokio::task::spawn_blocking(move || match tailscale_setup(port, tailscale_name_ok) {
                Ok(url) => {
                    app.hosts.allow(&url);
                    let mut rt = client::Runtime::read(&paths).unwrap_or(rt);
                    rt.tailscale_url = Some(url.clone());
                    let _ = rt.write(&paths);
                    tracing::info!("Tailscale: {url} (fixed address; the phone app keeps working after restarts)");
                    if show_code {
                        let _ = print_pairing(&AuthFiles::new(&paths), &url);
                    } else {
                        tracing::info!("pair a phone with `kl pair`");
                    }
                }
                Err(e) => tracing::error!("tailscale: {e:#}"),
            });
        } else {
            // Tailscale Serve set up earlier (or by hand) still forwards its ts.net name here: accept it.
            let (port, app) = (config.port, app.clone());
            tokio::task::spawn_blocking(move || {
                if let Some(url) = tailscale_active_url(port) {
                    app.hosts.allow(&url);
                }
            });
        }
        let _tunnel = if tunnel {
            match tunnel::start(config.port).await {
                Ok(t) => {
                    app.hosts.allow(&t.url);
                    let mut r = runtime.clone();
                    r.tunnel_url = Some(t.url.clone());
                    r.write(&paths)?;
                    print_pairing(&files, &t.url)?;
                    Some(t)
                }
                Err(e) => {
                    tracing::error!("tunnel: {e:#}");
                    None
                }
            }
        } else {
            None
        };
        let opts = kl_server::ServeOptions { port: config.port, lan: config.lan, lan_port: config.lan_port };
        let res = kl_server::serve(app, opts).await;
        let _ = std::fs::remove_file(paths.runtime_file());
        res
    })
}

/// Set up (or reuse) `tailscale serve` for Kiteline and return the fixed https URL.
fn tailscale_setup(port: u16, name_ok: bool) -> anyhow::Result<String> {
    let bin = tailscale::find().ok_or_else(|| {
        anyhow::anyhow!("Tailscale is not installed. Install the app from https://tailscale.com/download (macOS: brew install --cask tailscale), sign in, then run this again. Or use `kl serve --tunnel`.")
    })?;
    // At boot tailscaled may still be starting: give it up to a minute.
    let mut st = tailscale::status(&bin)?;
    for _ in 0..30 {
        if !matches!(st.backend.as_str(), "Starting" | "NoState") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
        st = tailscale::status(&bin)?;
    }
    if let Some(why) = tailscale::not_ready(&st) {
        anyhow::bail!(why);
    }
    let existing = tailscale::serve_state(&bin, &st, port)?;
    let (user, real) = tailscale::current_user();
    let hints = tailscale::personal_name_hints(&st.machine, &user, &real);
    if !hints.is_empty() {
        let msg = format!("the machine name \"{}\" {}. {}", st.machine, hints.join("; "), tailscale::CT_NOTE);
        // First certificate not issued by us yet: stop before it is, unless told the name is fine.
        if !matches!(existing, tailscale::Serve::Ours { .. }) && !name_ok {
            anyhow::bail!(
                "{msg}
To keep it private, {}. Then run this again, or pass --tailscale-name-ok to use the name as it is.",
                tailscale::rename_tip()
            );
        }
        tracing::warn!("{msg}");
    }
    tailscale::ensure_serve(&bin, &st, port)
}

fn print_pairing(files: &AuthFiles, base: &str) -> anyhow::Result<()> {
    let code = files.new_pair_code()?;
    let link = format!("{}/#pair={}", base.trim_end_matches('/'), code);
    println!("\nScan with your phone camera to sign in (one-time, valid 10 minutes; keep this code private):\n");
    println!("{}", qr::render(&link));
    println!("{link}\n");
    Ok(())
}

fn pair(url: Option<String>) -> anyhow::Result<()> {
    let (paths, config) = load()?;
    let files = AuthFiles::new(&paths);
    anyhow::ensure!(files.password_set()?, "set a password first: kl setup");
    let rt = client::Runtime::read(&paths);
    let port = rt.as_ref().map(|r| r.port).unwrap_or(config.port);
    // The Tailscale address is re-checked live (it may have been turned off since `kl serve` started).
    let base = url
        .or_else(|| tailscale_active_url(port))
        .or_else(|| rt.as_ref().and_then(|r| r.tunnel_url.clone()))
        .unwrap_or_else(|| format!("http://localhost:{port}"));
    print_pairing(&files, &base)?;
    println!("Opening the link signs the phone in once, no password needed (set pair_without_password = false in config.toml to also ask for it).");
    Ok(())
}

/// The ts.net URL when Tailscale Serve already proxies to Kiteline's port (set up earlier or by hand).
fn tailscale_active_url(port: u16) -> Option<String> {
    let bin = tailscale::find()?;
    let st = tailscale::status(&bin).ok()?;
    if tailscale::not_ready(&st).is_some() {
        return None; // logged out, off or no HTTPS: the ts.net address would not open
    }
    match tailscale::serve_state(&bin, &st, port).ok()? {
        tailscale::Serve::Ours { url, funnel: false } => Some(url),
        _ => None,
    }
}

fn devices(action: DeviceCmd) -> anyhow::Result<()> {
    let (paths, _) = load()?;
    let files = AuthFiles::new(&paths);
    match action {
        DeviceCmd::List => {
            let list = files.devices()?;
            if list.is_empty() {
                println!("No devices yet. Pair one with `kl pair` or `kl serve --tunnel`.");
            }
            for d in list {
                let status = match d.status {
                    DeviceStatus::Approved => "approved",
                    DeviceStatus::Pending => "PENDING ",
                };
                let commit = if d.may_commit { "  may commit and push" } else { "" };
                println!(
                    "{:<14} {status}  {:<10} last seen {} from {}{commit}",
                    d.id,
                    d.name,
                    d.last_seen_at.format("%Y-%m-%d %H:%M"),
                    d.last_ip
                );
            }
        }
        DeviceCmd::Approve { id } => {
            let d = files.approve(&id)?;
            println!("Approved {} ({}).", d.id, d.name);
        }
        DeviceCmd::Revoke { id } => {
            let n = files.revoke(&id)?;
            anyhow::ensure!(n > 0, "no device with id {id}");
            println!("Removed {n} device(s).");
        }
        DeviceCmd::AllowCommit { id } => {
            let d = files.set_may_commit(&id, true)?;
            println!("{} ({}) may now commit and push from the Changes view. Undo: kl devices deny-commit {}", d.id, d.name, d.id);
        }
        DeviceCmd::DenyCommit { id } => {
            let d = files.set_may_commit(&id, false)?;
            println!("{} ({}) may no longer commit or push.", d.id, d.name);
        }
    }
    Ok(())
}

/// `kl new`: the phone's New session, from this terminal.
fn new_session(
    paths: &Paths,
    config: &Config,
    agent: Option<String>,
    folder: Option<std::path::PathBuf>,
    message: String,
) -> anyhow::Result<()> {
    use kl_server::newsession::{self, Agent};
    let app = kl_server::App::new(paths.clone(), config.clone());
    let agent = match agent {
        Some(a) => a,
        None => app.launcher.installed().first().map(|a| a.id().to_string()).unwrap_or_else(|| Agent::Claude.id().to_string()),
    };
    let folder = match folder {
        Some(f) if f.starts_with("~") => paths.home.join(f.strip_prefix("~").unwrap_or(&f)),
        Some(f) if f.is_absolute() => f,
        Some(f) => std::env::current_dir()?.join(f),
        None => std::env::current_dir()?,
    };
    let rt = tokio::runtime::Runtime::new()?;
    let prompt = (!message.trim().is_empty()).then_some(message);
    let req = newsession::Request { agent, folder, prompt, start_id: None, device: None };
    let v = rt
        .block_on(async {
            let rx = newsession::begin(&app, req)?;
            tokio::select! {
                r = newsession::until_finished(rx.clone()) => r,
                // Ctrl-C while waiting for the agent closes its tmux session; once listed, the agent stays.
                _ = tokio::signal::ctrl_c() => {
                    app.launcher.cancel();
                    newsession::until_listed(rx).await
                }
            }
        })
        .map_err(|r| anyhow::anyhow!("{}", r.message))?;
    let name = app.session(v["id"].as_str().unwrap_or_default()).map(|s| s.harness.display_name()).unwrap_or("The agent");
    println!("{name} started in tmux session {} ({}).", v["tmux"].as_str().unwrap_or_default(), v["id"].as_str().unwrap_or_default());
    println!("Follow it here: {}", v["attach"].as_str().unwrap_or_default());
    match (v["prompt"]["status"].as_str(), v["prompt"]["error"].as_str()) {
        (Some("delivered"), _) => println!("First message delivered."),
        (Some("pending"), _) => println!("First message not confirmed: check the session."),
        (Some(_), _) => println!("First message typed (not confirmed yet)."),
        (None, Some(e)) => eprintln!("The first message was not sent: {e}"),
        _ => {}
    }
    Ok(())
}

fn print_sessions(paths: &Paths, config: &Config, all: bool, json: bool) -> anyhow::Result<()> {
    let app = kl_server::App::new(paths.clone(), config.clone());
    app.rescan_settled();
    let snap = app.snapshot.read().unwrap();
    let list: Vec<_> = snap.sessions.iter().filter(|s| all || s.live_state != LiveState::History).collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    if list.is_empty() {
        println!("No running agent sessions. `kl sessions --all` shows history.");
    }
    for s in &list {
        let state = match s.live_state {
            LiveState::Asking => "ASKING ",
            LiveState::Working => "working",
            LiveState::Open => "open   ",
            LiveState::History => "       ",
        };
        let ago = chrono::Utc::now().signed_duration_since(s.updated_at);
        let ago = if ago.num_minutes() < 60 {
            format!("{}m", ago.num_minutes())
        } else if ago.num_hours() < 48 {
            format!("{}h", ago.num_hours())
        } else {
            format!("{}d", ago.num_days())
        };
        let dir = std::path::Path::new(&s.cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        println!(
            "{state} {:<8} {:>4}  {:<18} {}{}",
            s.harness,
            ago,
            kl_parsers::text::truncate_chars(&dir, 18),
            kl_parsers::text::truncate_chars(&s.title, 70),
            if s.tty.is_empty() { String::new() } else { format!("  [{}]", s.tty) }
        );
    }
    if !all {
        let hidden = snap.sessions.len() - list.len();
        if hidden > 0 {
            println!("({hidden} history sessions hidden; --all to show)");
        }
    }
    Ok(())
}

fn status() -> anyhow::Result<()> {
    let (paths, config) = load()?;
    let rt = client::Runtime::read(&paths);
    let port = rt.as_ref().map(|r| r.port).unwrap_or(config.port);
    match client::health(port) {
        Ok(v) => {
            println!("Kiteline {v} is running on http://127.0.0.1:{port}");
            if let Some(url) = rt.as_ref().and_then(|r| r.tailscale_url.clone()) {
                println!("Tailscale: {url}");
            }
            if let Some(url) = rt.and_then(|r| r.tunnel_url) {
                println!("Tunnel: {url}");
            }
            Ok(())
        }
        Err(e) => Err(anyhow::anyhow!("not running on port {port} ({e}). Start it with `kl serve` or `kl install`.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_ids_starting_with_a_hyphen_are_ids_not_options() {
        for action in ["revoke", "approve", "allow-commit", "deny-commit"] {
            let cli = Cli::try_parse_from(["kl", "devices", action, "-xY3k_9aB2cD"]).unwrap();
            let Some(Cmd::Devices {
                action:
                    Some(DeviceCmd::Revoke { id } | DeviceCmd::Approve { id } | DeviceCmd::AllowCommit { id } | DeviceCmd::DenyCommit { id }),
            }) = cli.cmd
            else {
                panic!("{action}")
            };
            assert_eq!(id, "-xY3k_9aB2cD");
        }
    }
}
