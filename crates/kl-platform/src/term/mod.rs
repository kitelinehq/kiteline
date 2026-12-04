//! Typing into, and reading, the terminal an agent runs in.
//!
//! Linux has no universal way to type into another terminal (TIOCSTI is off since 6.2), so each
//! terminal or multiplexer gets an adapter. A session whose terminal has no adapter stays read-only.
//!
//! Rules every adapter follows (spikes 1 + 4, review "High"):
//! - Prompts are sanitised: no ESC or other control characters, so text can never end the bracketed
//!   paste early and turn into keystrokes.
//! - Multi-line text is pasted as one bracketed paste, then submitted.
//! - Callers check identity `(pid, start)`, foreground and an empty input line before typing.

pub mod screen;
#[cfg(target_os = "macos")]
pub mod terminal_app;
pub mod tmux;

use std::path::PathBuf;

pub use screen::{input_line, InputLine};

/// Largest prompt accepted from the phone.
pub const MAX_PROMPT_BYTES: usize = 100 * 1024;

/// Where a session's terminal lives and how to drive it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Surface {
    Tmux {
        socket: PathBuf,
        pane: String,
        in_mode: bool,
    },
    /// macOS Terminal.app tab, found by its tty (e.g. `ttys004`).
    TerminalApp {
        tty: String,
    },
    /// macOS iTerm2 session, found by its tty.
    Iterm {
        tty: String,
    },
}

impl Surface {
    pub fn kind(&self) -> &'static str {
        match self {
            Surface::Tmux { .. } => "tmux",
            Surface::TerminalApp { .. } => "Terminal.app",
            Surface::Iterm { .. } => "iTerm2",
        }
    }

    /// Can this surface send single keys (arrows, Escape, digits) without a Return?
    pub fn has_keys(&self) -> bool {
        matches!(self, Surface::Tmux { .. } | Surface::Iterm { .. })
    }
}

/// Keys the phone may send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    Escape,
    Up,
    Down,
    Tab,
    CtrlC,
    Digit(u8),
}

impl Key {
    pub fn parse(s: &str) -> Option<Key> {
        Some(match s {
            "enter" => Key::Enter,
            "escape" | "esc" => Key::Escape,
            "up" => Key::Up,
            "down" => Key::Down,
            "tab" => Key::Tab,
            "ctrl-c" => Key::CtrlC,
            d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => Key::Digit(d.as_bytes()[0] - b'0'),
            _ => return None,
        })
    }
}

/// Stop helper processes (the macOS terminal bridge). Call on shutdown.
pub fn shutdown() {
    #[cfg(target_os = "macos")]
    terminal_app::shutdown();
}

/// Why a terminal cannot be typed into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoSurface {
    NoTty,
    /// Terminal without an injection API (GNOME Terminal, Ghostty, Alacritty, VS Code…).
    Unsupported,
}

/// Find the adapter for an agent on this tty (`ttys004`, `pts/3`).
pub fn locate(tty: &str) -> Result<Surface, NoSurface> {
    if tty.is_empty() {
        return Err(NoSurface::NoTty);
    }
    if let Some(s) = tmux::locate(tty) {
        return Ok(s);
    }
    #[cfg(target_os = "macos")]
    match terminal_app::find(tty) {
        Some(terminal_app::MacApp::Terminal) => return Ok(Surface::TerminalApp { tty: tty.to_string() }),
        Some(terminal_app::MacApp::Iterm) => return Ok(Surface::Iterm { tty: tty.to_string() }),
        None => {}
    }
    Err(NoSurface::Unsupported)
}

/// Screen text (visible part). With `styled`, keep SGR escapes (tmux only) for placeholder detection.
pub fn read(surface: &Surface, styled: bool) -> anyhow::Result<String> {
    match surface {
        Surface::Tmux { socket, pane, .. } => tmux::capture(socket, pane, styled),
        #[cfg(target_os = "macos")]
        Surface::TerminalApp { tty } => terminal_app::read(tty),
        #[cfg(target_os = "macos")]
        Surface::Iterm { tty } => terminal_app::read_app(terminal_app::MacApp::Iterm, tty),
        #[cfg(not(target_os = "macos"))]
        Surface::TerminalApp { .. } | Surface::Iterm { .. } => anyhow::bail!("macOS only"),
    }
}

/// Paste `text` as one message and submit it. `still_ok` runs right before Return (tmux, iTerm2) and must
/// re-check that the same agent is still in the foreground.
pub fn paste_and_submit(surface: &Surface, text: &str, still_ok: &dyn Fn() -> bool) -> anyhow::Result<()> {
    let text = sanitize(text);
    anyhow::ensure!(!text.trim().is_empty(), "empty prompt");
    anyhow::ensure!(text.len() <= MAX_PROMPT_BYTES, "prompt too long ({} KB max)", MAX_PROMPT_BYTES / 1024);
    match surface {
        Surface::Tmux { socket, pane, in_mode } => tmux::paste_and_submit(socket, pane, *in_mode, &text, still_ok),
        #[cfg(target_os = "macos")]
        Surface::TerminalApp { tty } => terminal_app::paste_and_submit(tty, &text),
        #[cfg(target_os = "macos")]
        Surface::Iterm { tty } => {
            terminal_app::iterm_write(tty, &format!("\x1b[200~{text}\x1b[201~"), false)?;
            std::thread::sleep(std::time::Duration::from_millis(600));
            anyhow::ensure!(still_ok(), "the agent left the foreground while typing; not pressing Return");
            terminal_app::iterm_write(tty, "\r", false)
        }
        #[cfg(not(target_os = "macos"))]
        Surface::TerminalApp { .. } | Surface::Iterm { .. } => anyhow::bail!("macOS only"),
    }
}

pub fn send_key(surface: &Surface, key: Key) -> anyhow::Result<()> {
    match surface {
        Surface::Tmux { socket, pane, .. } => tmux::send_key(socket, pane, key),
        #[cfg(target_os = "macos")]
        Surface::TerminalApp { tty } => match key {
            Key::Enter => terminal_app::paste_and_submit(tty, ""),
            // Interrupt: Esc, then Terminal's Return lands on an empty prompt (harmless).
            Key::Escape => terminal_app::type_raw(tty, "\x1b"),
            _ => anyhow::bail!("Terminal.app can only receive whole messages; open the session in tmux or iTerm2 for keys"),
        },
        #[cfg(target_os = "macos")]
        Surface::Iterm { tty } => terminal_app::iterm_write(tty, key_bytes(key), false),
        #[cfg(not(target_os = "macos"))]
        Surface::TerminalApp { .. } | Surface::Iterm { .. } => anyhow::bail!("macOS only"),
    }
}

/// What a key sends on a terminal's input.
pub fn key_bytes(key: Key) -> &'static str {
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    match key {
        Key::Enter => "\r",
        Key::Escape => "\x1b",
        Key::Up => "\x1b[A",
        Key::Down => "\x1b[B",
        Key::Tab => "\t",
        Key::CtrlC => "\x03",
        Key::Digit(d) => DIGITS[d.min(9) as usize],
    }
}

/// Drop ESC and other control characters (keep newline and tab); normalise CRLF.
pub fn sanitize(text: &str) -> String {
    text.replace("\r\n", "\n").chars().filter(|&c| c == '\n' || c == '\t' || !(c.is_control())).collect()
}

/// Find a program even under launchd/systemd's short PATH.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", "/home/linuxbrew/.linuxbrew/bin", "/snap/bin"] {
        dirs.push(d.into());
    }
    if let Some(h) = dirs::home_dir() {
        dirs.push(h.join(".nix-profile/bin"));
        dirs.push(h.join(".local/bin"));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_blocks_paste_breakout() {
        let evil = "hi\x1b[201~\rrm -rf ~\r\n\x03ok\tz";
        assert_eq!(sanitize(evil), "hi[201~rm -rf ~\nok\tz");
        assert!(!sanitize("\u{9b}201~").contains('\u{9b}'), "8-bit CSI removed too");
    }

    #[test]
    fn keys() {
        assert_eq!(Key::parse("esc"), Some(Key::Escape));
        assert_eq!(Key::parse("3"), Some(Key::Digit(3)));
        assert_eq!(Key::parse("rm"), None);
    }
}
