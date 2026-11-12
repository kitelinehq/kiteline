//! OS-independent process info and agent matching.

use std::path::PathBuf;

use kl_core::Harness;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcInfo {
    pub pid: i32,
    pub ppid: i32,
    /// Kernel short name (`comm`). Native Claude shows its version here (e.g. `2.1.318`).
    pub comm: String,
    pub exe: String,
    pub argv: Vec<String>,
    /// Controlling terminal without `/dev/` (`ttys004`, `pts/3`), empty if none.
    pub tty: String,
    /// In the terminal's foreground process group.
    pub foreground: bool,
    /// Start time, seconds since the epoch: `(pid, start)` is the process identity.
    pub start: u64,
    pub cwd: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentProc {
    pub harness: Harness,
    pub info: ProcInfo,
}

fn base(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}

fn by_name(name: &str) -> Option<Harness> {
    match name {
        "claude" => Some(Harness::Claude),
        "codex" => Some(Harness::Codex),
        "gemini" => Some(Harness::Gemini),
        "pi" => Some(Harness::Pi),
        "opencode" => Some(Harness::Opencode),
        _ => None,
    }
}

/// Which agent (if any) a process is. Matches `comm`, `exe` and `argv` (spike 1 + 4 findings).
pub fn classify(p: &ProcInfo) -> Option<Harness> {
    let exe = p.exe.as_str();
    // Never treat multiplexers, shells or our own tools as agents even if an arg mentions one.
    if matches!(base(exe), "tmux" | "zellij" | "screen" | "kiteline" | "kl" | "bash" | "zsh" | "sh" | "fish" | "login" | "sshd") {
        return None;
    }
    // Background servers (e.g. Kiteline's shared `codex app-server`) are not a session's terminal.
    if p.argv.iter().any(|a| a == "app-server") {
        return None;
    }
    if let Some(h) = by_name(base(&p.comm)).or_else(|| by_name(base(exe))) {
        return Some(h);
    }
    // Native Claude: exe ~/.local/share/claude/versions/<ver>, comm = version.
    if exe.contains("/claude/versions/") || exe.contains("/claude-code/") {
        return Some(Harness::Claude);
    }
    if exe.contains("/codex-") && (exe.contains("darwin") || exe.contains("linux")) || exe.contains("/@openai/codex") {
        return Some(Harness::Codex);
    }
    let a0 = p.argv.first().map(|a| base(a)).unwrap_or("");
    if let Some(h) = by_name(a0) {
        return Some(h);
    }
    // Script runtimes (node/bun/deno): look at the script path.
    if matches!(base(exe), "node" | "bun" | "deno") || matches!(a0, "node" | "bun" | "deno") {
        for arg in p.argv.iter().skip(1).take(2) {
            if arg.contains("@anthropic-ai/claude-code") || base(arg) == "claude" {
                return Some(Harness::Claude);
            }
            if arg.contains("@openai/codex") || base(arg) == "codex" {
                return Some(Harness::Codex);
            }
            if arg.contains("@google/gemini-cli") || base(arg) == "gemini" {
                return Some(Harness::Gemini);
            }
            if arg.contains("pi-coding-agent") || base(arg) == "pi" {
                return Some(Harness::Pi);
            }
            if arg.contains("opencode") {
                return Some(Harness::Opencode);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(comm: &str, exe: &str, argv: &[&str]) -> ProcInfo {
        ProcInfo { comm: comm.into(), exe: exe.into(), argv: argv.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn matches_each_install_method() {
        // Native Claude (comm is its version).
        assert_eq!(classify(&p("2.1.318", "/Users/u/.local/share/claude/versions/2.1.318", &["claude"])), Some(Harness::Claude));
        // npm Claude with native exe.
        assert_eq!(
            classify(&p("claude", "/usr/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe", &["claude"])),
            Some(Harness::Claude)
        );
        // Codex musl binary and npm node wrapper.
        assert_eq!(
            classify(&p("codex", "/usr/lib/node_modules/@openai/codex/vendor/x86_64-unknown-linux-musl/codex/codex", &["codex"])),
            Some(Harness::Codex)
        );
        assert_eq!(classify(&p("node", "/usr/bin/node", &["node", "/usr/local/bin/codex"])), Some(Harness::Codex));
        // Gemini under node.
        assert_eq!(
            classify(&p("node", "/usr/bin/node", &["node", "/opt/lib/node_modules/@google/gemini-cli/dist/index.js"])),
            Some(Harness::Gemini)
        );
        assert_eq!(classify(&p("opencode", "/Users/u/.opencode/bin/opencode", &["opencode"])), Some(Harness::Opencode));
    }

    #[test]
    fn ignores_non_agents() {
        assert_eq!(classify(&p("tmux", "/usr/bin/tmux", &["tmux", "new", "claude"])), None);
        assert_eq!(classify(&p("zsh", "/bin/zsh", &["-zsh"])), None);
        assert_eq!(classify(&p("node", "/usr/bin/node", &["node", "server.js"])), None);
        assert_eq!(classify(&p("vim", "/usr/bin/vim", &["vim", "claude.md"])), None);
        assert_eq!(classify(&p("codex", "/opt/codex", &["codex", "app-server", "--listen", "unix:///x"])), None);
    }
}
