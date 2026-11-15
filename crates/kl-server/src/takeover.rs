//! "Take over": move an idle session out of a terminal Kiteline can't type into (VS Code, Ghostty,
//! Alacritty…) into a tmux session it can, keeping the session id, folder, flags and environment.
//! The person can follow it at the desk with `tmux attach -t <name>`.
//!
//! Only when the agent is idle (no turn running, no approval pending): the agent is stopped with
//! SIGTERM, and the replacement starts only after the old process has exited (never two writers).

use std::process::Command;
use std::time::{Duration, Instant};

use kl_core::{Harness, LiveState, Session};
use kl_platform::term;
use serde_json::{json, Value};

use crate::send::Refused;
use crate::state::App;

fn refuse(status: u16, code: &'static str, message: impl Into<String>) -> Refused {
    Refused { status, code, message: message.into() }
}

/// Environment variables that describe the old terminal or mark a nested agent: not carried over.
fn drop_var(k: &str) -> bool {
    k.starts_with("CLAUDE_CODE_")
        || matches!(k, "CLAUDECODE" | "CLAUDE_PID" | "TMUX" | "TMUX_PANE" | "TERM_SESSION_ID" | "WINDOWID" | "_")
        || k.starts_with("TERM_PROGRAM")
        || k.starts_with("ITERM_")
        || k.starts_with("VSCODE_")
        || k.starts_with("KITTY_")
        || k.starts_with("WEZTERM_")
        || k.starts_with("ALACRITTY_")
        || k.starts_with("GHOSTTY_")
}

/// Flags worth keeping when resuming (value-taking flags list their value next).
fn kept_flags(h: Harness) -> (&'static [&'static str], &'static [&'static str]) {
    match h {
        Harness::Claude => (
            &["--model", "--permission-mode", "--add-dir", "--settings", "--agent", "--effort", "--mcp-config"],
            &["--dangerously-skip-permissions", "--verbose", "--debug"],
        ),
        Harness::Codex => (
            &["-m", "--model", "-a", "--ask-for-approval", "-s", "--sandbox", "-p", "--profile", "-c", "--config"],
            &["--search", "--yolo"],
        ),
        _ => (&[], &[]),
    }
}

/// Arguments for the resumed agent: kept flags from the original command line + resume.
pub fn resume_args(h: Harness, original: &[String], native_id: &str) -> Vec<String> {
    let (with_value, alone) = kept_flags(h);
    let mut out = Vec::new();
    let mut i = 1;
    while i < original.len() {
        let a = original[i].as_str();
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with('-') => (f, Some(v)),
            _ => (a, None),
        };
        if with_value.contains(&flag) {
            out.push(flag.to_string());
            match inline {
                Some(v) => out.push(v.to_string()),
                None => {
                    if let Some(v) = original.get(i + 1) {
                        out.push(v.clone());
                    }
                    i += 1;
                }
            }
        } else if alone.contains(&a) {
            out.push(a.to_string());
        }
        i += 1;
    }
    match h {
        Harness::Codex => {
            let mut v = vec!["resume".to_string(), native_id.to_string()];
            v.extend(out);
            v
        }
        _ => {
            out.push("--resume".into());
            out.push(native_id.into());
            out
        }
    }
}

fn find_in_path(env: &[String], name: &str) -> Option<String> {
    let path = env.iter().find_map(|e| e.strip_prefix("PATH="))?;
    std::env::split_paths(path).map(|d| d.join(name)).find(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned())
}

/// Blocking. Returns `{status: "moved", tmux, attach}`.
pub fn take_over(app: &App, s: &Session) -> Result<Value, Refused> {
    let name = match s.harness {
        Harness::Claude => "claude",
        Harness::Codex => "codex",
        _ => return Err(refuse(409, "unsupported", "Take over works for Claude Code and Codex sessions.")),
    };
    if s.live_state != LiveState::Open {
        return Err(refuse(409, "busy", "Only an idle session can be moved (wait until it finishes, or stop it first)."));
    }
    if app.hub.list().iter().any(|a| a.session_id == s.id) {
        return Err(refuse(409, "busy", "Answer the pending approval first."));
    }
    let (Some(pid), Some(start)) = (s.pid, s.pid_start) else {
        return Err(refuse(409, "not_running", "Can't find the agent process for this session."));
    };
    let p = kl_platform::proc_info(pid).filter(|p| p.start == start).ok_or_else(|| refuse(409, "gone", "The agent process has exited."))?;
    if !p.tty.is_empty() && term::locate(&p.tty).is_ok() {
        return Err(refuse(409, "not_needed", "The phone can already type into this terminal."));
    }
    let tmux = term::find_program("tmux")
        .ok_or_else(|| refuse(409, "no_tmux", "Install tmux on the computer first (brew install tmux / apt install tmux)."))?;
    let env: Vec<String> = kl_platform::environ(pid).into_iter().filter(|e| e.split_once('=').is_some_and(|(k, _)| !drop_var(k))).collect();
    if env.is_empty() {
        return Err(refuse(409, "no_env", "Can't read the agent's environment, so it can't be restarted safely."));
    }
    let program = find_in_path(&env, name)
        .or_else(|| term::find_program(name).map(|p| p.to_string_lossy().into_owned()))
        .ok_or_else(|| refuse(409, "no_program", format!("Can't find `{name}` to restart it.")))?;
    let cwd = p.cwd.clone().ok_or_else(|| refuse(409, "no_cwd", "Can't read the agent's folder."))?;
    let args = resume_args(s.harness, &p.argv, &s.native_id);
    let short: String = s.native_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    let session_name = format!("kl-{name}-{short}");

    // Stop the old agent and wait for it to be gone.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let t0 = Instant::now();
    while kl_platform::proc_info(pid).is_some_and(|q| q.start == start) {
        if t0.elapsed() > Duration::from_secs(8) {
            return Err(refuse(500, "stop_failed", "The agent did not stop within 8 s; nothing was restarted."));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    tracing::info!(session = %s.id, pid, "take over: old agent stopped, resuming in tmux {session_name}");

    let mut cmd = Command::new(tmux);
    // -u: treat this client as UTF-8 even when the service has no UTF-8 locale (D21).
    cmd.args(["-u", "new-session", "-d", "-s", &session_name, "-x", "160", "-y", "45", "-c"]).arg(&cwd);
    cmd.arg("env").arg("-i").args(&env).arg(&program).args(&args);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("CLAUDE_CODE_") {
            cmd.env_remove(k);
        }
    }
    let out = cmd.output().map_err(|e| refuse(500, "tmux", format!("tmux failed: {e}")))?;
    if !out.status.success() {
        return Err(refuse(500, "tmux", format!("tmux: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    app.wake.notify_one();
    Ok(json!({ "status": "moved", "tmux": session_name, "attach": format!("tmux attach -t {session_name}") }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn claude_resume_keeps_flags_drops_prompt() {
        let argv = v(&["claude", "--model", "haiku", "--permission-mode=default", "fix the bug", "--dangerously-skip-permissions", "-c"]);
        assert_eq!(
            resume_args(Harness::Claude, &argv, "s1"),
            v(&["--model", "haiku", "--permission-mode", "default", "--dangerously-skip-permissions", "--resume", "s1"])
        );
    }

    #[test]
    fn codex_resume() {
        let argv = v(&["codex", "-a", "on-request", "-s", "workspace-write", "do it"]);
        assert_eq!(resume_args(Harness::Codex, &argv, "t1"), v(&["resume", "t1", "-a", "on-request", "-s", "workspace-write"]));
    }

    #[test]
    fn terminal_markers_are_dropped() {
        for k in ["CLAUDE_CODE_CHILD_SESSION", "TMUX", "TERM_PROGRAM", "ITERM_SESSION_ID", "VSCODE_PID", "CLAUDECODE"] {
            assert!(drop_var(k), "{k}");
        }
        for k in ["PATH", "HOME", "ANTHROPIC_API_KEY", "SSH_AUTH_SOCK", "TERM"] {
            assert!(!drop_var(k), "{k}");
        }
    }
}
