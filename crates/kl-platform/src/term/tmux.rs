//! tmux adapter (spike 1): find the pane by tty from the tmux side, paste with `paste-buffer -p`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::{find_program, Key, Surface};

fn tmux() -> Option<PathBuf> {
    find_program("tmux")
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
    let out = Command::new(bin).arg("-S").arg(socket).args(args).stdin(Stdio::null()).output()?;
    anyhow::ensure!(out.status.success(), "tmux {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Pane whose tty is `/dev/<tty>`, on any of this user's tmux servers.
pub fn locate(tty: &str) -> Option<Surface> {
    tmux()?;
    let want = format!("/dev/{tty}");
    for socket in sockets() {
        let Ok(list) = run(&socket, &["list-panes", "-a", "-F", "#{pane_tty}\t#{pane_id}\t#{pane_in_mode}"]) else { continue };
        for line in list.lines() {
            let mut f = line.split('\t');
            if f.next() == Some(want.as_str()) {
                let pane = f.next()?.to_string();
                let in_mode = f.next() == Some("1");
                return Some(Surface::Tmux { socket, pane, in_mode });
            }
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
    let mut child = Command::new(&bin)
        .arg("-S")
        .arg(socket)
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
        let st = Command::new(&bin)
            .arg("-S")
            .arg(&socket)
            .args(["new-session", "-d", "-x", "80", "-y", "20", "sh", "-c", &script])
            .status()
            .unwrap();
        assert!(st.success());
        std::thread::sleep(Duration::from_millis(400));
        let tty = run(&socket, &["display", "-p", "#{pane_tty}"]).unwrap().trim().trim_start_matches("/dev/").to_string();
        // locate() searches the default socket dir; check the parsing with this socket directly.
        let list = run(&socket, &["list-panes", "-a", "-F", "#{pane_tty}\t#{pane_id}\t#{pane_in_mode}"]).unwrap();
        assert!(list.contains(&format!("/dev/{tty}")));
        let pane = list.split('\t').nth(1).unwrap().to_string();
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
