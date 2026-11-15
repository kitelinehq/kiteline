//! tmux adapter (spike 1): find the pane by tty from the tmux side, paste with `paste-buffer -p`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::{find_program, Key, Surface};

fn tmux() -> Option<PathBuf> {
    find_program("tmux")
}

/// A tmux client command for one server. `-u` tells tmux the client is UTF-8 even when no UTF-8 locale is
/// set (a launchd or systemd service may have none), so it doesn't rewrite non-ASCII output (D21).
fn client(bin: &Path, socket: &Path) -> Command {
    let mut c = Command::new(bin);
    c.arg("-u").arg("-S").arg(socket);
    c
}

/// `list-panes` format. Fields are separated by spaces, not tabs: without a UTF-8 locale tmux replaces
/// control characters in `-F` output with `_` (a tab gives `/dev/ttys007_%0_0`), but leaves printable ASCII
/// alone, and none of these fields can contain whitespace.
const PANE_FORMAT: &str = "#{pane_tty} #{pane_id} #{pane_in_mode}";

/// The pane id and copy-mode flag for `/dev/<tty>` in `list-panes -F PANE_FORMAT` output.
fn find_pane(list: &str, want: &str) -> Option<(String, bool)> {
    list.lines().find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        (f.len() == 3 && f[0] == want && f[1].starts_with('%')).then(|| (f[1].to_string(), f[2] == "1"))
    })
}

/// Every tmux server socket of this user (`$TMUX_TMPDIR` or `/tmp`, dir `tmux-<uid>`).
pub fn sockets() -> Vec<PathBuf> {
    let base = std::env::var_os("TMUX_TMPDIR").map(PathBuf::from).unwrap_or_else(|| "/tmp".into());
    let dir = base.join(format!("tmux-{}", unsafe { libc::getuid() }));
    let Ok(rd) = std::fs::read_dir(&dir) else { return vec![] };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| {
            use std::os::unix::fs::FileTypeExt;
            e.file_type().map(|t| t.is_socket()).unwrap_or(false)
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

fn run(socket: &Path, args: &[&str]) -> anyhow::Result<String> {
    let bin = tmux().ok_or_else(|| anyhow::anyhow!("tmux not found"))?;
    let out = client(&bin, socket).args(args).stdin(Stdio::null()).output()?;
    anyhow::ensure!(out.status.success(), "tmux {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Pane whose tty is `/dev/<tty>`, on any of this user's tmux servers.
pub fn locate(tty: &str) -> Option<Surface> {
    tmux()?;
    let want = format!("/dev/{tty}");
    for socket in sockets() {
        let Ok(list) = run(&socket, &["list-panes", "-a", "-F", PANE_FORMAT]) else { continue };
        if let Some((pane, in_mode)) = find_pane(&list, &want) {
            return Some(Surface::Tmux { socket, pane, in_mode });
        }
    }
    None
}

pub fn capture(socket: &Path, pane: &str, styled: bool) -> anyhow::Result<String> {
    let mut args = vec!["capture-pane", "-p", "-t", pane];
    if styled {
        args.push("-e");
    }
    run(socket, &args)
}

/// Copy mode swallows Enter (spike 1 #7): leave it first. Then one bracketed paste, a pause for the
/// agent to take it, a last identity/foreground check, and Return.
pub fn paste_and_submit(socket: &Path, pane: &str, in_mode: bool, text: &str, still_ok: &dyn Fn() -> bool) -> anyhow::Result<()> {
    let bin = tmux().ok_or_else(|| anyhow::anyhow!("tmux not found"))?;
    if in_mode {
        let _ = run(socket, &["send-keys", "-t", pane, "-X", "cancel"]);
    }
    let buffer = format!("kl-{}", std::process::id());
    // load-buffer from stdin: no argv size limit (100 KB proven), no shell.
    let mut child = client(&bin, socket)
        .args(["load-buffer", "-b", &buffer, "-", ";", "paste-buffer", "-p", "-d", "-b", &buffer, "-t", pane])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(text.as_bytes())?;
    let out = child.wait_with_output()?;
    anyhow::ensure!(out.status.success(), "tmux paste: {}", String::from_utf8_lossy(&out.stderr).trim());
    std::thread::sleep(Duration::from_millis(600));
    anyhow::ensure!(still_ok(), "the agent left the foreground while typing; not pressing Return");
    run(socket, &["send-keys", "-t", pane, "Enter"])?;
    Ok(())
}

pub fn send_key(socket: &Path, pane: &str, key: Key) -> anyhow::Result<()> {
    let digit;
    let name = match key {
        Key::Enter => "Enter",
        Key::Escape => "Escape",
        Key::Up => "Up",
        Key::Down => "Down",
        Key::Tab => "Tab",
        Key::CtrlC => "C-c",
        Key::Digit(d) => {
            digit = (b'0' + d.min(9)) as char;
            return run(socket, &["send-keys", "-t", pane, "-l", &digit.to_string()]).map(|_| ());
        }
    };
    run(socket, &["send-keys", "-t", pane, name]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_pane_parses_space_separated_output() {
        let list = "/dev/ttys003 %0 0\n/dev/ttys007 %4 1\n/dev/pts/2 %9 0\n";
        assert_eq!(find_pane(list, "/dev/ttys007"), Some(("%4".into(), true)));
        assert_eq!(find_pane(list, "/dev/ttys003"), Some(("%0".into(), false)));
        assert_eq!(find_pane(list, "/dev/pts/2"), Some(("%9".into(), false)));
        assert_eq!(find_pane(list, "/dev/ttys008"), None);
        assert_eq!(find_pane(list, "/dev/ttys00"), None, "no prefix matches");
    }

    /// D21: what tmux 3.6a printed for the old tab format with no UTF-8 locale. It must never match the
    /// wrong pane; the space format above is what tmux prints in every locale.
    #[test]
    fn find_pane_never_misreads_tab_mangled_output() {
        assert_eq!(find_pane("/dev/ttys007_%0_0\n", "/dev/ttys007"), None);
        assert_eq!(find_pane("/dev/ttys007_%0_0\n", "/dev/ttys007_%0_0"), None);
        // Tabs, if a tmux does keep them, still parse (whitespace split).
        assert_eq!(find_pane("/dev/ttys007\t%0\t1\n", "/dev/ttys007"), Some(("%0".into(), true)));
    }

    #[test]
    fn every_client_command_passes_u() {
        let c = client(Path::new("/usr/bin/tmux"), Path::new("/tmp/s"));
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, ["-u", "-S", "/tmp/s"]);
    }

    /// Real tmux, private socket: locate by tty, paste multi-line text in one go, copy-mode cancel.
    #[test]
    fn real_tmux_round_trip() {
        if tmux().is_none() {
            eprintln!("tmux not installed; skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("got.txt");
        // A "TUI" that enables bracketed paste and records one submitted line per read.
        let script =
            format!("printf '\\033[?2004h'; stty -echo; while IFS= read -r l; do printf '%s\\n' \"$l\" >> '{}'; done", out.display());
        let tdir = tempfile::Builder::new().prefix("klt").tempdir_in("/tmp").unwrap();
        let socket = tdir.path().join("s");
        let bin = tmux().unwrap();
        // The server runs with no locale at all (D21): only PATH survives.
        let st = Command::new(&bin)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .arg("-S")
            .arg(&socket)
            .args(["new-session", "-d", "-x", "80", "-y", "20", "sh", "-c", &script])
            .status()
            .unwrap();
        assert!(st.success());
        std::thread::sleep(Duration::from_millis(400));
        let tty = run(&socket, &["display", "-p", "#{pane_tty}"]).unwrap().trim().trim_start_matches("/dev/").to_string();
        // locate() searches the default socket dir; check the parsing with this socket directly.
        let list = run(&socket, &["list-panes", "-a", "-F", PANE_FORMAT]).unwrap();
        let (pane, _) = find_pane(&list, &format!("/dev/{tty}")).expect("pane for our tty");
        run(&socket, &["copy-mode", "-t", &pane]).unwrap();
        let in_mode = run(&socket, &["display", "-p", "-t", &pane, "#{pane_in_mode}"]).unwrap().trim() == "1";
        assert!(in_mode);
        paste_and_submit(&socket, &pane, in_mode, "hello 🚀 $HOME `x`", &|| true).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let _ = Command::new(&bin).arg("-S").arg(&socket).arg("kill-server").status();
        let got = std::fs::read_to_string(&out).unwrap_or_default();
        assert!(got.contains("hello 🚀 $HOME `x`"), "got {got:?}");
    }
}
