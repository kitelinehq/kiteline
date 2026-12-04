//! Background service: launchd (macOS) or systemd --user (Linux).
//!
//! The service runs a copy of the binary at a fixed path in the data dir (spike 9: macOS ties
//! the Terminal automation grant to the binary's real path; Homebrew paths change every upgrade).
//! On Linux, lingering must be on for the service to run without a login session (spike 7).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use kl_core::{Config, Paths};

pub const LABEL: &str = "dev.kiteline.agent";
pub const UNIT: &str = "kiteline.service";

fn service_path_env(home: &Path) -> String {
    let mut dirs = vec![
        home.join(".local/bin").display().to_string(),
        home.join(".cargo/bin").display().to_string(),
        home.join(".opencode/bin").display().to_string(),
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
        "/usr/bin".into(),
        "/bin".into(),
        "/usr/sbin".into(),
        "/sbin".into(),
    ];
    // Agents installed via nvm/npm live on the user's PATH; keep it so `opencode`, `cloudflared` resolve.
    if let Some(p) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&p) {
            let d = d.display().to_string();
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    }
    dirs.join(":")
}

/// A UTF-8 character locale for the service. launchd and systemd start services with almost no
/// environment; without a UTF-8 LC_CTYPE, tmux rewrites non-ASCII and control characters in its output
/// (D21). Keep the installing user's UTF-8 setting if there is one, else a locale every system has:
/// en_US.UTF-8 on macOS, C.UTF-8 on Linux (glibc 2.35+, musl, Debian/Ubuntu/Fedora). Only LC_CTYPE is set,
/// so messages, dates and sorting stay as the system default.
fn service_ctype() -> String {
    for k in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Ok(v) = std::env::var(k) {
            let l = v.to_ascii_lowercase();
            if l.contains("utf-8") || l.contains("utf8") {
                return v;
            }
        }
    }
    if cfg!(target_os = "macos") {
        "en_US.UTF-8".into()
    } else {
        "C.UTF-8".into()
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn launchd_plist(bin: &Path, paths: &Paths) -> String {
    let log = paths.logs().join("kiteline.log");
    let mut env = format!(
        "<key>PATH</key><string>{}</string><key>LC_CTYPE</key><string>{}</string>",
        xml_escape(&service_path_env(&paths.home)),
        xml_escape(&service_ctype())
    );
    if std::env::var_os("KITELINE_HOME").is_some() {
        env.push_str(&format!("<key>KITELINE_HOME</key><string>{}</string>", xml_escape(&paths.data.display().to_string())));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{bin}</string><string>serve</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
  <key>EnvironmentVariables</key><dict>{env}</dict>
</dict>
</plist>
"#,
        bin = xml_escape(&bin.display().to_string()),
        log = xml_escape(&log.display().to_string()),
    )
}

pub fn systemd_unit(bin: &Path, paths: &Paths) -> String {
    let mut env = format!("Environment=\"PATH={}\"\nEnvironment=\"LC_CTYPE={}\"\n", service_path_env(&paths.home), service_ctype());
    if std::env::var_os("KITELINE_HOME").is_some() {
        env.push_str(&format!("Environment=\"KITELINE_HOME={}\"\n", paths.data.display()));
    }
    format!(
        "[Unit]\nDescription=Kiteline (phone control for coding agents)\nAfter=network-online.target\n\n[Service]\nExecStart=\"{}\" serve\nRestart=on-failure\nRestartSec=2\n{env}\n[Install]\nWantedBy=default.target\n",
        bin.display()
    )
}

fn plist_path(paths: &Paths) -> PathBuf {
    paths.home.join("Library/LaunchAgents").join(format!("{LABEL}.plist"))
}

fn unit_path(paths: &Paths) -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| paths.home.join(".config"));
    base.join("systemd/user").join(UNIT)
}

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

fn run(dry: bool, program: &str, args: &[&str]) -> anyhow::Result<bool> {
    println!("  $ {program} {}", args.join(" "));
    if dry {
        return Ok(true);
    }
    let out = Command::new(program).args(args).output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if !err.trim().is_empty() {
            println!("    {}", err.trim());
        }
    }
    Ok(out.status.success())
}

fn write(dry: bool, path: &Path, text: &str) -> anyhow::Result<()> {
    println!("  write {}", path.display());
    if dry {
        for l in text.lines() {
            println!("    | {l}");
        }
        return Ok(());
    }
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    fs::write(path, text)?;
    Ok(())
}

fn copy_binary(dry: bool, paths: &Paths) -> anyhow::Result<PathBuf> {
    let src = std::env::current_exe()?.canonicalize()?;
    let dst = paths.service_bin();
    println!("  copy {} -> {}", src.display(), dst.display());
    if !dry && src != dst {
        fs::create_dir_all(dst.parent().unwrap())?;
        // Replace in place: same path keeps macOS permissions (spike 9).
        let tmp = dst.with_extension("new");
        fs::copy(&src, &tmp)?;
        kl_core::paths::set_mode(&tmp, 0o755)?;
        fs::rename(&tmp, &dst)?;
    }
    Ok(dst)
}

/// Login name of the current user (from the password database; `$USER` is often unset in
/// services, containers and `sudo -u`).
pub fn username() -> String {
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            return std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned();
        }
    }
    std::env::var("USER").unwrap_or_else(|_| "<you>".into())
}

pub fn linger_enabled() -> Option<bool> {
    // systemd keeps one flag file per lingering user; works without a login session.
    let dir = Path::new("/var/lib/systemd/linger");
    if dir.is_dir() {
        return Some(dir.join(username()).exists());
    }
    let out = Command::new("loginctl").args(["show-user", &uid().to_string(), "-p", "Linger", "--value"]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim() == "yes")
}

pub fn installed(paths: &Paths) -> bool {
    if cfg!(target_os = "macos") {
        plist_path(paths).exists()
    } else {
        unit_path(paths).exists()
    }
}

pub fn install(paths: &Paths, config: &Config, dry: bool) -> anyhow::Result<()> {
    println!("{} the Kiteline background service:", if dry { "Would install" } else { "Installing" });
    let bin = copy_binary(dry, paths)?;
    if cfg!(target_os = "macos") {
        let plist = plist_path(paths);
        write(dry, &plist, &launchd_plist(&bin, paths))?;
        let target = format!("gui/{}", uid());
        let _ = run(dry, "launchctl", &["bootout", &format!("{target}/{LABEL}")]);
        anyhow::ensure!(run(dry, "launchctl", &["bootstrap", &target, &plist.display().to_string()])?, "launchctl bootstrap failed");
    } else {
        write(dry, &unit_path(paths), &systemd_unit(&bin, paths))?;
        anyhow::ensure!(
            run(dry, "systemctl", &["--user", "daemon-reload"])?,
            "systemctl --user daemon-reload failed (is systemd running?)"
        );
        anyhow::ensure!(run(dry, "systemctl", &["--user", "enable", UNIT])?, "systemctl --user enable failed");
        // `restart`, not `enable --now`: on an upgrade the old process is still running and `--now` would leave it.
        anyhow::ensure!(run(dry, "systemctl", &["--user", "restart", UNIT])?, "systemctl --user restart failed");
        if linger_enabled() == Some(false) {
            let user = username();
            println!(
                "\n! Lingering is off: the service stops when you log out and will not start at boot.\n  Turn it on once (needs sudo):  sudo loginctl enable-linger {user}"
            );
        }
    }
    if !dry {
        println!("\nInstalled. Check it with `kl status` (port {}). Logs: {}", config.port, paths.logs().join("kiteline.log").display());
    }
    Ok(())
}

pub fn uninstall(paths: &Paths, dry: bool) -> anyhow::Result<()> {
    println!("{} the Kiteline background service:", if dry { "Would remove" } else { "Removing" });
    if cfg!(target_os = "macos") {
        let _ = run(dry, "launchctl", &["bootout", &format!("gui/{}/{LABEL}", uid())]);
        let p = plist_path(paths);
        println!("  remove {}", p.display());
        if !dry && p.exists() {
            fs::remove_file(p)?;
        }
    } else {
        let _ = run(dry, "systemctl", &["--user", "disable", "--now", UNIT]);
        let p = unit_path(paths);
        println!("  remove {}", p.display());
        if !dry && p.exists() {
            fs::remove_file(p)?;
        }
        let _ = run(dry, "systemctl", &["--user", "daemon-reload"]);
    }
    println!("Settings and devices are kept in {}.", paths.data.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_and_unit_point_at_stable_binary() {
        let p = Paths::with("/Users/u/Library/Application Support/Kiteline", "/Users/u");
        let bin = p.service_bin();
        let plist = launchd_plist(&bin, &p);
        assert!(plist.contains("<string>/Users/u/Library/Application Support/Kiteline/bin/kiteline</string><string>serve</string>"));
        assert!(plist.contains(LABEL));
        assert!(plist.contains("<key>PATH</key>"));
        // D21: a UTF-8 character locale, or tmux rewrites its output.
        let ctype = service_ctype();
        assert!(ctype.to_ascii_lowercase().contains("utf"), "{ctype}");
        assert!(plist.contains(&format!("<key>LC_CTYPE</key><string>{ctype}</string>")));
        let unit = systemd_unit(&bin, &p);
        assert!(unit.contains("ExecStart=\"/Users/u/Library/Application Support/Kiteline/bin/kiteline\" serve"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=default.target"));
        assert!(unit.contains(&format!("Environment=\"LC_CTYPE={ctype}\"")));
    }

    #[test]
    fn xml_is_escaped() {
        assert_eq!(xml_escape("a&b<c>"), "a&amp;b&lt;c&gt;");
    }
}
