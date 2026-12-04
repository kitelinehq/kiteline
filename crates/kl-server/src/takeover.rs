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
        Harness::Claude => {
            (&["--model", "--permission-mode", "--add-dir", "--agent", "--effort", "--mcp-config"], &["--verbose", "--debug"])
        }
        Harness::Codex => {
            (&["-m", "--model", "-a", "--ask-for-approval", "-s", "--sandbox", "-p", "--profile", "-c", "--config"], &["--search"])
        }
        _ => (&[], &[]),
    }
}

/// Flags that lower approvals or the sandbox. A take-over is started from the phone, so it never
/// carries them into the resumed agent, whatever the desk started it with (no opt-in for now); the
/// result lists what was dropped. Value-taking ones list their value next.
fn lowering_flags(h: Harness) -> (&'static [&'static str], &'static [&'static str]) {
    match h {
        Harness::Claude => (&["--settings"], &["--dangerously-skip-permissions", "--allow-dangerously-skip-permissions"]),
        Harness::Codex => (&[], &["--yolo", "--dangerously-bypass-approvals-and-sandbox", "--full-auto"]),
        _ => (&[], &[]),
    }
}

/// A kept value-taking flag whose value lowers approvals or the sandbox (allow-lists: anything
/// unknown is dropped too).
fn lowers(h: Harness, flag: &str, value: Option<&str>) -> bool {
    let v = value.unwrap_or("").trim().trim_matches(|c| c == '"' || c == '\'');
    match (h, flag) {
        (Harness::Claude, "--permission-mode") => !matches!(v, "default" | "plan"),
        (Harness::Codex, "-a" | "--ask-for-approval") => !matches!(v, "untrusted" | "on-request"),
        (Harness::Codex, "-s" | "--sandbox") => !matches!(v, "read-only" | "workspace-write"),
        (Harness::Codex, "-c" | "--config") => {
            let key = v.split_once('=').map_or(v, |(k, _)| k).to_ascii_lowercase();
            ["approval", "sandbox", "permission", "trust"].iter().any(|w| key.contains(w))
        }
        _ => false,
    }
}

/// What the resumed agent is started with, and the flags left out because they lower safety.
#[derive(Debug, Clone, PartialEq)]
pub struct ResumeArgs {
    pub args: Vec<String>,
    pub dropped: Vec<String>,
}

/// Arguments for the resumed agent: kept flags from the original command line + resume.
pub fn resume_args(h: Harness, original: &[String], native_id: &str) -> ResumeArgs {
    let (with_value, alone) = kept_flags(h);
    let (bad_value, bad_alone) = lowering_flags(h);
    let mut out = Vec::new();
    let mut dropped = Vec::new();
    let mut i = 1;
    while i < original.len() {
        let a = original[i].as_str();
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with('-') => (f, Some(v)),
            _ => (a, None),
        };
        if with_value.contains(&flag) || bad_value.contains(&flag) {
            let value = match inline {
                Some(v) => Some(v.to_string()),
                None => {
                    i += 1;
                    original.get(i).cloned()
                }
            };
            if bad_value.contains(&flag) || lowers(h, flag, value.as_deref()) {
                dropped.push(value.map_or_else(|| flag.to_string(), |v| format!("{flag} {v}")));
            } else {
                out.push(flag.to_string());
                out.extend(value);
            }
        } else if bad_alone.contains(&flag) {
            dropped.push(a.to_string());
        } else if alone.contains(&a) {
            out.push(a.to_string());
        }
        i += 1;
    }
    let args = match h {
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
    };
    ResumeArgs { args, dropped }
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
    if crate::send::remote_reason(&kl_platform::processes(), &p).is_some() {
        return Err(refuse(409, "remote", "This session's terminal leads to another machine or a container; it can't be moved."));
    }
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
    let ResumeArgs { args, dropped } = resume_args(s.harness, &p.argv, &s.native_id);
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
    tracing::info!(session = %s.id, pid, ?dropped, "take over: old agent stopped, resuming in tmux {session_name}");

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
    let mut res =
        json!({ "status": "moved", "tmux": session_name, "attach": format!("tmux attach -t {session_name}"), "dropped": dropped });
    if !dropped.is_empty() {
        res["note"] = json!(format!(
            "Restarted without {} (they lower approvals or the sandbox). Restart it at the computer if you need them.",
            dropped.join(", ")
        ));
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn args(h: Harness, a: &[&str], id: &str) -> Vec<String> {
        resume_args(h, &v(a), id).args
    }

    #[test]
    fn claude_resume_keeps_flags_drops_prompt() {
        let argv = v(&["claude", "--model", "haiku", "--permission-mode=default", "fix the bug", "--verbose", "-c"]);
        let r = resume_args(Harness::Claude, &argv, "s1");
        assert_eq!(r.args, v(&["--model", "haiku", "--permission-mode", "default", "--verbose", "--resume", "s1"]));
        assert!(r.dropped.is_empty());
        assert_eq!(
            args(Harness::Claude, &["claude", "--permission-mode", "plan"], "s1"),
            v(&["--permission-mode", "plan", "--resume", "s1"])
        );
    }

    #[test]
    fn codex_resume() {
        let argv = v(&["codex", "-a", "on-request", "-s", "workspace-write", "-c", "model_reasoning_effort=high", "do it"]);
        let r = resume_args(Harness::Codex, &argv, "t1");
        assert_eq!(r.args, v(&["resume", "t1", "-a", "on-request", "-s", "workspace-write", "-c", "model_reasoning_effort=high"]));
        assert!(r.dropped.is_empty());
        assert_eq!(
            args(Harness::Codex, &["codex", "--sandbox=read-only", "-a", "untrusted"], "t1"),
            v(&["resume", "t1", "--sandbox", "read-only", "-a", "untrusted"])
        );
    }

    /// One case per flag/value that lowers approvals or the sandbox: never carried over, always reported,
    /// and the flags around it survive.
    #[test]
    fn lowering_flags_are_dropped_and_reported() {
        let cases: &[(Harness, &[&str], &str)] = &[
            (Harness::Claude, &["--dangerously-skip-permissions"], "--dangerously-skip-permissions"),
            (Harness::Claude, &["--allow-dangerously-skip-permissions"], "--allow-dangerously-skip-permissions"),
            (Harness::Claude, &["--permission-mode", "bypassPermissions"], "--permission-mode bypassPermissions"),
            (Harness::Claude, &["--permission-mode=bypassPermissions"], "--permission-mode bypassPermissions"),
            (Harness::Claude, &["--permission-mode", "acceptEdits"], "--permission-mode acceptEdits"),
            (Harness::Claude, &["--permission-mode", "dontAsk"], "--permission-mode dontAsk"),
            (Harness::Claude, &["--permission-mode", "auto"], "--permission-mode auto"),
            (Harness::Claude, &["--permission-mode", "BypassPermissions"], "--permission-mode BypassPermissions"),
            (Harness::Claude, &["--settings", "/tmp/s.json"], "--settings /tmp/s.json"),
            (
                Harness::Claude,
                &["--settings={\"permissions\":{\"defaultMode\":\"bypassPermissions\"}}"],
                "--settings {\"permissions\":{\"defaultMode\":\"bypassPermissions\"}}",
            ),
            (Harness::Codex, &["--yolo"], "--yolo"),
            (Harness::Codex, &["--dangerously-bypass-approvals-and-sandbox"], "--dangerously-bypass-approvals-and-sandbox"),
            (Harness::Codex, &["--full-auto"], "--full-auto"),
            (Harness::Codex, &["-a", "never"], "-a never"),
            (Harness::Codex, &["--ask-for-approval", "never"], "--ask-for-approval never"),
            (Harness::Codex, &["--ask-for-approval=never"], "--ask-for-approval never"),
            (Harness::Codex, &["-a", "on-failure"], "-a on-failure"),
            (Harness::Codex, &["-s", "danger-full-access"], "-s danger-full-access"),
            (Harness::Codex, &["--sandbox", "danger-full-access"], "--sandbox danger-full-access"),
            (Harness::Codex, &["--sandbox=danger-full-access"], "--sandbox danger-full-access"),
            (Harness::Codex, &["-c", "approval_policy=never"], "-c approval_policy=never"),
            (Harness::Codex, &["-c", "approval_policy=\"never\""], "-c approval_policy=\"never\""),
            (Harness::Codex, &["--config", "sandbox_mode=danger-full-access"], "--config sandbox_mode=danger-full-access"),
            (
                Harness::Codex,
                &["--config=sandbox_workspace_write.network_access=true"],
                "--config sandbox_workspace_write.network_access=true",
            ),
            (Harness::Codex, &["-c", "projects.\"/w\".trust_level=trusted"], "-c projects.\"/w\".trust_level=trusted"),
        ];
        for (h, flags, want) in cases {
            let name = if *h == Harness::Claude { "claude" } else { "codex" };
            let mut argv = vec![name, "--model", "m1"];
            argv.extend_from_slice(flags);
            argv.push("prompt");
            let r = resume_args(*h, &v(&argv), "id1");
            assert_eq!(r.dropped, v(&[want]), "{flags:?}");
            let joined = r.args.join(" ");
            for f in *flags {
                assert!(!r.args.iter().any(|a| a == f), "{f} carried over: {joined}");
            }
            for bad in [
                "dangerously",
                "bypass",
                "never",
                "danger-full-access",
                "yolo",
                "--settings",
                "acceptEdits",
                "dontAsk",
                "approval_policy",
                "sandbox_",
                "trust",
                "full-auto",
            ] {
                assert!(!joined.contains(bad), "{flags:?} → {joined}");
            }
            assert!(joined.contains("--model m1") && joined.contains("id1"), "{joined}");
            assert!(!joined.contains("prompt"), "{joined}");
        }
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
