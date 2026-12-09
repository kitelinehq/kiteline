//! "Take over": move an idle session out of a terminal Kiteline can't type into (VS Code, Ghostty,
//! Alacritty…) into a tmux session it can, keeping the session id, folder, flags and environment.
//! The person can follow it at the desk with `tmux attach -t <name>`.
//!
//! Only when the agent is idle (no turn running, no approval pending): the agent is stopped with
//! SIGTERM, and the replacement starts only after the old process has exited (never two writers).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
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
pub(crate) fn drop_var(k: &str) -> bool {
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

/// What take-over does with one flag of the original command line.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// Carried over (no value).
    Keep,
    /// Carried over with its value, unless `check` says the value lowers safety.
    KeepValue,
    /// Carried over with every value up to the next flag (Claude's variadic lists).
    KeepList,
    /// Lowers approvals or the sandbox: left out and reported.
    Lower,
    /// Same, with a list of values.
    LowerList,
    /// Picks the session to resume or the first prompt; the resume replaces it. Left out silently.
    Skip,
    SkipValue,
    /// Changes settings in ways Kiteline can't check: take-over is refused.
    RefuseValue(&'static str),
}

/// `None`: a flag Kiteline doesn't know, so take-over is refused rather than guessing.
fn flag_kind(h: Harness, flag: &str) -> Option<Kind> {
    use Kind::*;
    Some(match (h, flag) {
        (Harness::Claude, "--verbose" | "--debug" | "--strict-mcp-config") => Keep,
        (Harness::Claude, "--model" | "--permission-mode" | "--agent" | "--effort" | "--setting-sources") => KeepValue,
        // Restricting lists: dropping them would widen what the agent may do.
        (Harness::Claude, "--add-dir" | "--mcp-config" | "--disallowedTools" | "--disallowed-tools" | "--tools") => KeepList,
        (Harness::Claude, "--dangerously-skip-permissions" | "--allow-dangerously-skip-permissions") => Lower,
        (Harness::Claude, "--allowedTools" | "--allowed-tools") => LowerList,
        (Harness::Claude, "-c" | "--continue" | "-r" | "--resume" | "--fork-session" | "--ide") => Skip,
        (Harness::Claude, "--session-id") => SkipValue,
        (Harness::Claude, "--settings") => RefuseValue("it can change permissions in ways Kiteline can't check"),
        (Harness::Codex, "--search") => Keep,
        (Harness::Codex, "-m" | "--model" | "-a" | "--ask-for-approval" | "-s" | "--sandbox" | "-c" | "--config") => KeepValue,
        (Harness::Codex, "--yolo" | "--dangerously-bypass-approvals-and-sandbox" | "--full-auto") => Lower,
        (Harness::Codex, "--last") => Skip,
        (Harness::Codex, "-C" | "--cd" | "-i" | "--image") => SkipValue,
        (Harness::Codex, "-p" | "--profile") => RefuseValue("a profile can set approvals and the sandbox in ways Kiteline can't check"),
        _ => return None,
    })
}

/// Verdict on the value of a kept value-taking flag (allow-lists: an unknown value is dropped).
#[derive(Debug, PartialEq)]
enum Check {
    Keep,
    Lower,
    Refuse(String),
}

fn unquote(v: &str) -> &str {
    v.trim().trim_matches(|c| c == '"' || c == '\'')
}

fn check(h: Harness, flag: &str, value: &str) -> Check {
    let v = unquote(value);
    let keep_if = |ok: bool| if ok { Check::Keep } else { Check::Lower };
    match (h, flag) {
        (Harness::Claude, "--permission-mode") => keep_if(matches!(v, "default" | "plan")),
        (Harness::Codex, "-a" | "--ask-for-approval") => keep_if(matches!(v, "untrusted" | "on-request")),
        (Harness::Codex, "-s" | "--sandbox") => keep_if(matches!(v, "read-only" | "workspace-write")),
        (Harness::Codex, "-c" | "--config") => {
            let Some((key, val)) = value.split_once('=') else {
                return Check::Refuse(format!("`{flag} {value}` is not a key=value override Kiteline can check"));
            };
            let key = unquote(key).to_ascii_lowercase();
            let val = unquote(val);
            match key.as_str() {
                "approval_policy" => keep_if(matches!(val, "untrusted" | "on-request")),
                "sandbox_mode" => keep_if(matches!(val, "read-only" | "workspace-write")),
                "sandbox_workspace_write.network_access" => keep_if(val == "false"),
                k if k == "profile" || k.ends_with(".profile") => {
                    Check::Refuse(format!("`{flag} {key}=…` selects a profile, which can set approvals and the sandbox"))
                }
                k if ["approval", "sandbox", "permission", "trust", "profile"].iter().any(|w| k.contains(w)) => {
                    Check::Refuse(format!("`{flag} {key}=…` changes approvals, the sandbox or trust in a way Kiteline can't check"))
                }
                _ => Check::Keep,
            }
        }
        _ => Check::Keep,
    }
}

/// What the resumed agent is started with, and the flags left out because they lower safety.
#[derive(Debug, Clone, PartialEq)]
pub struct ResumeArgs {
    pub args: Vec<String>,
    pub dropped: Vec<String>,
}

/// Arguments for the resumed agent: kept flags from the original command line + resume.
///
/// Flags that lower approvals or the sandbox are left out and listed in `dropped`; flags whose effect
/// Kiteline can't check (`--settings`, Codex profiles, unknown flags, unknown approval/sandbox `-c`
/// keys) refuse the take-over with a message, so nothing is silently weakened or lost.
pub fn resume_args(h: Harness, original: &[String], native_id: &str) -> Result<ResumeArgs, String> {
    let mut out = Vec::new();
    let mut dropped = Vec::new();
    let mut i = 1;
    while i < original.len() {
        let a = original[i].as_str();
        if a == "--" {
            break; // the rest is the prompt
        }
        if !a.starts_with('-') || a == "-" {
            i += 1; // the prompt or a subcommand (`codex resume <id>`): the resume replaces it
            continue;
        }
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) => (f, Some(v.to_string())),
            None => (a, None),
        };
        let Some(kind) = flag_kind(h, flag) else {
            return Err(format!("Kiteline doesn't know the flag `{flag}`, so it can't restart the agent with the same safety settings."));
        };
        // Values: inline `--f=v`, the next argument, or (lists) every argument up to the next flag.
        let take_value = |i: &mut usize| match &inline {
            Some(v) => Some(v.clone()),
            None => {
                *i += 1;
                original.get(*i).cloned()
            }
        };
        let take_list = |i: &mut usize| {
            let mut vals: Vec<String> = inline.iter().cloned().collect();
            if inline.is_none() {
                while original.get(*i + 1).is_some_and(|n| !n.starts_with('-')) {
                    *i += 1;
                    vals.push(original[*i].clone());
                }
            }
            vals
        };
        match kind {
            Kind::Keep => out.push(flag.to_string()),
            Kind::Lower => dropped.push(a.to_string()),
            Kind::Skip => {}
            Kind::SkipValue => {
                take_value(&mut i);
            }
            Kind::RefuseValue(why) => {
                return Err(format!("The agent was started with `{flag}`; {why}. Restart it inside tmux at the computer instead."))
            }
            Kind::KeepValue => {
                let value = take_value(&mut i).unwrap_or_default();
                match check(h, flag, &value) {
                    Check::Keep => {
                        out.push(flag.to_string());
                        out.push(value);
                    }
                    Check::Lower => dropped.push(format!("{flag} {value}")),
                    Check::Refuse(why) => {
                        return Err(format!("The agent was started with {why}. Restart it inside tmux at the computer instead."))
                    }
                }
            }
            Kind::KeepList | Kind::LowerList => {
                let vals = take_list(&mut i);
                if kind == Kind::KeepList {
                    out.push(flag.to_string());
                    out.extend(vals);
                } else {
                    dropped.push(std::iter::once(flag.to_string()).chain(vals).collect::<Vec<_>>().join(" "));
                }
            }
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
    Ok(ResumeArgs { args, dropped })
}

fn find_in_path(env: &[String], name: &str) -> Option<String> {
    let path = env.iter().find_map(|e| e.strip_prefix("PATH="))?;
    std::env::split_paths(path).map(|d| d.join(name)).find(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned())
}

/// The tmux command line for the resumed agent: `kl takeover-exec <env file> -- <program> <args>`.
/// No environment variable is on it.
fn tmux_args(session: &str, cwd: &Path, helper: &Path, env_file: &Path, program: &str, args: &[String]) -> Vec<OsString> {
    // -u: treat this client as UTF-8 even when the service has no UTF-8 locale (D21).
    let mut v: Vec<OsString> =
        ["-u", "new-session", "-d", "-s", session, "-x", "160", "-y", "45", "-c"].iter().map(OsString::from).collect();
    v.push(cwd.into());
    v.push(helper.into());
    v.push(ENV_HELPER.into());
    v.push(env_file.into());
    v.push("--".into());
    v.push(program.into());
    v.extend(args.iter().map(OsString::from));
    v
}

/// Hidden `kl` subcommand that loads an environment file and becomes the agent.
pub const ENV_HELPER: &str = "takeover-exec";

/// `K=V` entries, NUL-separated, in a new `0600` file in the (0700) data folder. Also used by
/// `newsession` (values need not be UTF-8).
pub(crate) fn write_env_file<S: AsRef<OsStr>>(dir: &Path, env: &[S]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    let path = dir.join(format!("takeover-{:016x}.env", rand::random::<u64>()));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    for e in env {
        f.write_all(e.as_ref().as_bytes())?;
        f.write_all(b"\0")?;
    }
    f.sync_all()?;
    Ok(path)
}

/// Read and delete an environment file written by [`write_env_file`]. Refuses a symlink, a file of
/// another user or one others can read or write.
pub fn take_env_file(path: &Path) -> std::io::Result<Vec<(OsString, OsString)>> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::PermissionDenied, m.to_string());
    let meta = std::fs::symlink_metadata(path)?;
    let mine = meta.uid() == unsafe { libc::geteuid() };
    if !meta.file_type().is_file() || !mine || meta.mode() & 0o077 != 0 {
        let _ = std::fs::remove_file(path);
        return Err(bad("environment file must be a regular 0600 file of this user"));
    }
    let bytes = std::fs::read(path);
    std::fs::remove_file(path)?;
    Ok(bytes?
        .split(|&b| b == 0)
        .filter_map(|e| {
            let i = e.iter().position(|&b| b == b'=').filter(|&i| i > 0)?;
            Some((OsStr::from_bytes(&e[..i]).to_owned(), OsStr::from_bytes(&e[i + 1..]).to_owned()))
        })
        .collect())
}

/// `kl takeover-exec <file> -- <program> <args>`: replace this process with the agent, with exactly the
/// environment in `file` (which is deleted first). Returns only on error.
pub fn exec_with_env_file(file: &Path, program: &OsStr, args: &[OsString]) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    let env = match take_env_file(file) {
        Ok(e) => e,
        Err(e) => return e,
    };
    Command::new(program).args(args).env_clear().envs(with_pane_vars(env, |k| std::env::var_os(k))).exec()
}

/// The saved environment plus what tmux set for this pane: `TMUX` and `TMUX_PANE` always (the saved
/// environment never has them: [`drop_var`]), `TERM` when the saved environment has none.
fn with_pane_vars(mut env: Vec<(OsString, OsString)>, own: impl Fn(&str) -> Option<OsString>) -> Vec<(OsString, OsString)> {
    let has_term = env.iter().any(|(k, _)| k == "TERM");
    for k in ["TMUX", "TMUX_PANE", "TERM"] {
        if k == "TERM" && has_term {
            continue;
        }
        env.retain(|(n, _)| n != k);
        if let Some(v) = own(k) {
            env.push((k.into(), v));
        }
    }
    env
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
    if crate::send::remote_reason(&kl_platform::processes(), &p).is_some() || kl_platform::other_namespace(pid) == Some(true) {
        return Err(refuse(
            409,
            "remote",
            "One of the known remote clients (ssh, docker exec…) is in this session's terminal, or the agent runs in a container; it can't be moved.",
        ));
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
    let ResumeArgs { args, dropped } = resume_args(s.harness, &p.argv, &s.native_id).map_err(|m| refuse(409, "flags", m))?;
    let helper = std::env::current_exe().map_err(|e| refuse(500, "no_helper", format!("Can't find Kiteline's own program: {e}")))?;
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

    // The environment goes through a 0600 file, never the command line: tmux keeps the pane's start
    // command (`#{pane_start_command}`) and `ps` shows argv to every local user.
    let env_file =
        write_env_file(&app.paths.data, &env).map_err(|e| refuse(500, "env_file", format!("Can't save the environment: {e}")))?;
    let mut cmd = Command::new(tmux);
    cmd.args(tmux_args(&session_name, &cwd, &helper, &env_file, &program, &args));
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("CLAUDE_CODE_") {
            cmd.env_remove(k);
        }
    }
    let out = cmd.output();
    let failed = match &out {
        Ok(o) if o.status.success() => None,
        Ok(o) => Some(format!("tmux: {}", String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => Some(format!("tmux failed: {e}")),
    };
    if failed.is_none() {
        // The helper deletes the file before it starts the agent; don't leave it behind if it never ran.
        let t0 = Instant::now();
        while env_file.exists() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if std::fs::remove_file(&env_file).is_ok() && failed.is_none() {
        tracing::warn!(session = %s.id, "take over: the helper did not pick up the environment file; removed it");
    }
    if let Some(m) = failed {
        return Err(refuse(500, "tmux", m));
    }
    app.wake.notify_one();
    let mut res =
        json!({ "status": "moved", "tmux": session_name, "attach": format!("tmux attach -t {session_name}"), "dropped": dropped });
    if !dropped.is_empty() {
        res["note"] = json!(format!(
            "Restarted without {}: take-over never carries flags that lower approvals or the sandbox. Your settings files still apply. Restart it at the computer if you need these flags.",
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

    fn ok(h: Harness, a: &[&str], id: &str) -> ResumeArgs {
        resume_args(h, &v(a), id).unwrap_or_else(|e| panic!("{a:?} refused: {e}"))
    }

    fn args(h: Harness, a: &[&str], id: &str) -> Vec<String> {
        ok(h, a, id).args
    }

    #[test]
    fn claude_resume_keeps_flags_drops_prompt() {
        let argv = ["claude", "--model", "haiku", "--permission-mode=default", "fix the bug", "--verbose", "-c"];
        let r = ok(Harness::Claude, &argv, "s1");
        assert_eq!(r.args, v(&["--model", "haiku", "--permission-mode", "default", "--verbose", "--resume", "s1"]));
        assert!(r.dropped.is_empty());
        assert_eq!(
            args(Harness::Claude, &["claude", "--permission-mode", "plan"], "s1"),
            v(&["--permission-mode", "plan", "--resume", "s1"])
        );
        // npm installs: argv[0] is node, argv[1] the script.
        assert_eq!(args(Harness::Claude, &["node", "/usr/lib/claude/cli.js", "--resume", "old", "--", "-x"], "s1"), v(&["--resume", "s1"]));
    }

    /// Flags that restrict the agent are carried over (dropping them would widen what it may do).
    #[test]
    fn claude_restricting_flags_are_kept() {
        let r = ok(
            Harness::Claude,
            &[
                "claude",
                "--disallowedTools",
                "Bash(git push:*)",
                "WebFetch",
                "--disallowed-tools=Edit",
                "--tools",
                "Read,Grep",
                "--strict-mcp-config",
                "--mcp-config",
                "/w/mcp.json",
                "--setting-sources",
                "user,project",
                "--setting-sources=user",
            ],
            "s1",
        );
        assert_eq!(
            r.args,
            v(&[
                "--disallowedTools",
                "Bash(git push:*)",
                "WebFetch",
                "--disallowed-tools",
                "Edit",
                "--tools",
                "Read,Grep",
                "--strict-mcp-config",
                "--mcp-config",
                "/w/mcp.json",
                "--setting-sources",
                "user,project",
                "--setting-sources",
                "user",
                "--resume",
                "s1"
            ])
        );
        assert!(r.dropped.is_empty());
    }

    #[test]
    fn codex_resume() {
        let argv = ["codex", "-a", "on-request", "-s", "workspace-write", "-c", "model_reasoning_effort=high", "do it"];
        let r = ok(Harness::Codex, &argv, "t1");
        assert_eq!(r.args, v(&["resume", "t1", "-a", "on-request", "-s", "workspace-write", "-c", "model_reasoning_effort=high"]));
        assert!(r.dropped.is_empty());
        assert_eq!(
            args(Harness::Codex, &["codex", "--sandbox=read-only", "-a", "untrusted"], "t1"),
            v(&["resume", "t1", "--sandbox", "read-only", "-a", "untrusted"])
        );
    }

    /// Codex `-c` keys Kiteline knows keep their safe values.
    #[test]
    fn codex_safe_config_values_are_kept() {
        for c in [
            "approval_policy=untrusted",
            "approval_policy=\"on-request\"",
            "sandbox_mode=read-only",
            "sandbox_mode='workspace-write'",
            "sandbox_workspace_write.network_access=false",
        ] {
            let r = ok(Harness::Codex, &["codex", "-c", c], "t1");
            assert_eq!(r.args, v(&["resume", "t1", "-c", c]), "{c}");
            assert!(r.dropped.is_empty(), "{c}");
            let r = ok(Harness::Codex, &["codex", &format!("--config={c}")], "t1");
            assert_eq!(r.args, v(&["resume", "t1", "--config", c]), "{c}");
        }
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
            (Harness::Claude, &["--allowedTools", "Bash", "Edit"], "--allowedTools Bash Edit"),
            (Harness::Claude, &["--allowed-tools=Bash(rm:*)"], "--allowed-tools Bash(rm:*)"),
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
            (Harness::Codex, &["-c", "approval_policy=on-failure"], "-c approval_policy=on-failure"),
            (Harness::Codex, &["--config", "sandbox_mode=danger-full-access"], "--config sandbox_mode=danger-full-access"),
            (
                Harness::Codex,
                &["--config=sandbox_workspace_write.network_access=true"],
                "--config sandbox_workspace_write.network_access=true",
            ),
        ];
        for (h, flags, want) in cases {
            let name = if *h == Harness::Claude { "claude" } else { "codex" };
            let mut argv = vec![name, "--model", "m1"];
            argv.extend_from_slice(flags);
            argv.push("--verbose");
            argv.push("prompt");
            if *h == Harness::Codex {
                argv.retain(|a| *a != "--verbose");
            }
            let r = ok(*h, &argv, "id1");
            assert_eq!(r.dropped, v(&[want]), "{flags:?}");
            let joined = r.args.join(" ");
            for f in *flags {
                assert!(!r.args.iter().any(|a| a == f), "{f} carried over: {joined}");
            }
            for bad in [
                "dangerously",
                "bypass",
                "never",
                "on-failure",
                "danger-full-access",
                "yolo",
                "acceptEdits",
                "dontAsk",
                "allowed",
                "approval_policy",
                "sandbox_",
                "network_access",
                "full-auto",
            ] {
                assert!(!joined.contains(bad), "{flags:?} → {joined}");
            }
            assert!(joined.contains("--model m1") && joined.contains("id1"), "{joined}");
            if *h == Harness::Claude {
                assert!(joined.contains("--verbose"), "flags after the dropped one survive: {joined}");
            }
            assert!(!joined.contains("prompt"), "{joined}");
        }
    }

    /// Flags whose effect Kiteline can't check refuse the take-over instead of being silently dropped.
    #[test]
    fn unknown_or_unverifiable_flags_refuse_take_over() {
        let cases: &[(Harness, &[&str], &str)] = &[
            (Harness::Claude, &["--settings", "/tmp/s.json"], "--settings"),
            (Harness::Claude, &["--settings={\"permissions\":{\"defaultMode\":\"bypassPermissions\"}}"], "--settings"),
            (Harness::Claude, &["--permission-prompt-tool", "mcp__x__y"], "--permission-prompt-tool"),
            (Harness::Claude, &["-p", "hello"], "-p"),
            (Harness::Claude, &["--brand-new-flag"], "--brand-new-flag"),
            (Harness::Codex, &["-p", "fast"], "-p"),
            (Harness::Codex, &["--profile", "fast"], "--profile"),
            (Harness::Codex, &["--profile=fast"], "--profile"),
            (Harness::Codex, &["-c", "profile=fast"], "profile"),
            (Harness::Codex, &["-c", "profile=\"fast\""], "profile"),
            (Harness::Codex, &["--config", "profiles.fast.approval_policy=never"], "profiles.fast.approval_policy"),
            (Harness::Codex, &["-c", "projects.\"/w\".trust_level=trusted"], "trust_level"),
            (Harness::Codex, &["-c", "sandbox_workspace_write.writable_roots=[\"/\"]"], "writable_roots"),
            (Harness::Codex, &["-c", "default_permissions=full"], "default_permissions"),
            (Harness::Codex, &["-c", "no_equals_sign"], "no_equals_sign"),
            (Harness::Codex, &["--oss"], "--oss"),
            (Harness::Codex, &["--add-dir", "/"], "--add-dir"),
        ];
        for (h, flags, mention) in cases {
            let name = if *h == Harness::Claude { "claude" } else { "codex" };
            let mut argv = vec![name, "--model", "m1"];
            argv.extend_from_slice(flags);
            let e = resume_args(*h, &v(&argv), "id1").expect_err(&format!("{flags:?} accepted"));
            assert!(e.contains(mention), "{flags:?}: {e}");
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

    /// The environment (API keys…) goes through a 0600 file, never the tmux command line.
    #[test]
    fn environment_is_not_on_the_tmux_command_line() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let env = v(&["PATH=/usr/bin", "ANTHROPIC_API_KEY=sk-ant-secret-value", "OPENAI_API_KEY=sk-other-secret", "A=b=c"]);
        let file = write_env_file(dir.path(), &env).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        let argv = tmux_args("kl-claude-x", Path::new("/w"), Path::new("/opt/kl"), &file, "/usr/bin/claude", &v(&["--resume", "x"]));
        for a in &argv {
            let a = a.to_string_lossy();
            assert!(!a.contains("secret") && !a.contains("API_KEY") && !a.contains("PATH="), "{a} on the command line");
        }
        let tail: Vec<String> = argv[11..].iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(tail, v(&["/opt/kl", ENV_HELPER, &file.to_string_lossy(), "--", "/usr/bin/claude", "--resume", "x"]));
        let got = take_env_file(&file).unwrap();
        assert!(!file.exists(), "deleted once read");
        let got: Vec<String> = got.iter().map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy())).collect();
        assert_eq!(got, env);
    }

    #[test]
    fn the_panes_own_tmux_variables_are_kept() {
        let own = |k: &str| match k {
            "TMUX" => Some(OsString::from("/tmp/tmux-1/default,1,0")),
            "TMUX_PANE" => Some(OsString::from("%3")),
            "TERM" => Some(OsString::from("tmux-256color")),
            _ => None,
        };
        let saved = |v: &[(&str, &str)]| v.iter().map(|(k, v)| (OsString::from(k), OsString::from(v))).collect::<Vec<_>>();
        let got = with_pane_vars(saved(&[("HOME", "/h")]), own);
        assert_eq!(got, saved(&[("HOME", "/h"), ("TMUX", "/tmp/tmux-1/default,1,0"), ("TMUX_PANE", "%3"), ("TERM", "tmux-256color")]));
        let got = with_pane_vars(saved(&[("TERM", "xterm-256color"), ("TMUX", "stale")]), own);
        assert_eq!(got, saved(&[("TERM", "xterm-256color"), ("TMUX", "/tmp/tmux-1/default,1,0"), ("TMUX_PANE", "%3")]));
        assert_eq!(with_pane_vars(saved(&[("A", "1")]), |_| None), saved(&[("A", "1")]));
    }

    #[test]
    fn env_file_must_be_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("open.env");
        std::fs::write(&f, "A=1\0").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(take_env_file(&f).is_err());
        let target = write_env_file(dir.path(), &v(&["A=1"])).unwrap();
        let link = dir.path().join("link.env");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(take_env_file(&link).is_err(), "symlink refused");
        assert!(take_env_file(&dir.path().join("missing.env")).is_err());
    }
}
