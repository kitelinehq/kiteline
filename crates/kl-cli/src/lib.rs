//! `kl` / `kiteline` command line.

mod client;
mod doctor;
pub mod hooks;
mod qr;
pub mod service;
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
    },
    /// Pair a phone: print a one-time QR code / link (valid 10 minutes).
    Pair {
        /// Base URL the phone will open (default: the running tunnel, else http://localhost:<port>).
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
        id: String,
    },
    /// Remove a device; it must sign in again.
    Revoke {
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
        Cmd::Serve { port, lan, tunnel } => serve(port, lan, tunnel),
        Cmd::Pair { url } => pair(url),
        Cmd::Devices { action } => devices(action.unwrap_or(DeviceCmd::List)),
        Cmd::Sessions { all, json } => {
            let (paths, config) = load()?;
            print_sessions(&paths, &config, all, json)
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
        "\nNext:\n  1. kl serve --tunnel     run the server and show a QR code for your phone\n  2. scan the QR code on your phone and sign in\n  3. kl install            keep it running in the background (optional)\n\nData folder: {}\nPort: {} (127.0.0.1)",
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

fn serve(port: Option<u16>, lan: bool, tunnel: bool) -> anyhow::Result<()> {
    init_logging();
    let (paths, mut config) = load()?;
    if let Some(p) = port {
        config.port = p;
    }
    config.lan |= lan;
    let files = AuthFiles::new(&paths);
    if !files.password_set()? {
        tracing::warn!("no password yet: phones cannot sign in until you run `kl setup`");
    }
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        let app = kl_server::App::new(paths.clone(), config.clone());
        let runtime = client::Runtime { port: config.port, pid: std::process::id(), started_at: chrono::Utc::now(), tunnel_url: None };
        runtime.write(&paths)?;
        let _tunnel = if tunnel {
            match tunnel::start(config.port).await {
                Ok(t) => {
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
    let base = url
        .or_else(|| client::Runtime::read(&paths).and_then(|r| r.tunnel_url))
        .unwrap_or_else(|| format!("http://localhost:{}", config.port));
    print_pairing(&files, &base)?;
    println!("Opening the link signs the phone in once, no password needed (set pair_without_password = false in config.toml to also ask for it).");
    Ok(())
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
                println!("{:<14} {status}  {:<10} last seen {} from {}", d.id, d.name, d.last_seen_at.format("%Y-%m-%d %H:%M"), d.last_ip);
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
            if let Some(url) = rt.and_then(|r| r.tunnel_url) {
                println!("Tunnel: {url}");
            }
            Ok(())
        }
        Err(e) => Err(anyhow::anyhow!("not running on port {port} ({e}). Start it with `kl serve` or `kl install`.")),
    }
}
