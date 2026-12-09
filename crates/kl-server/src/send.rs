//! Sending from the phone into a live session's terminal.
//!
//! Order of checks (review "High" items):
//! 1. `deliveryId` seen before → return the earlier result; never type twice.
//! 2. One delivery per session at a time.
//! 3. Same process `(pid, start)`, still in the foreground of its tty.
//! 4. A terminal adapter exists (tmux, Terminal.app, iTerm2); otherwise the session is read-only.
//! 5. The input line is empty (someone typing at the desk, or a numbered menu, → refuse with 409).
//! 6. Paste + submit; tmux and iTerm2 re-check identity/foreground right before Return.
//! 7. Confirm arrival: Claude's `UserPromptSubmit` hook, else the transcript's last prompt.
//!    Never re-send automatically.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kl_core::{LiveState, Session};
use kl_platform::term::{self, InputLine, Key, NoSurface, Surface};
use serde_json::{json, Value};

use crate::state::App;

const REMEMBERED: usize = 256;

#[derive(Default)]
pub struct Deliveries {
    busy: Mutex<HashSet<String>>,
    done: Mutex<VecDeque<(String, Value)>>,
}

impl Deliveries {
    fn result(&self, id: &str) -> Option<Value> {
        self.done.lock().unwrap().iter().find(|(k, _)| k == id).map(|(_, v)| v.clone())
    }
    fn remember(&self, id: &str, v: &Value) {
        let mut d = self.done.lock().unwrap();
        if d.len() >= REMEMBERED {
            d.pop_front();
        }
        d.push_back((id.to_string(), v.clone()));
    }
}

/// A refusal the phone shows as-is.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

fn refuse(status: u16, code: &'static str, message: impl Into<String>) -> Refused {
    Refused { status, code, message: message.into() }
}

pub fn valid_delivery_id(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Normalised for comparing what we typed with what the agent recorded.
pub fn norm(s: &str) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(200).collect()
}

/// The live process behind a session, checked fresh.
fn live_target(s: &Session) -> Result<(i32, String), Refused> {
    if s.live_state == LiveState::History {
        return Err(refuse(409, "not_running", "This session is not running on the computer."));
    }
    let (Some(pid), Some(start)) = (s.pid, s.pid_start) else {
        return Err(refuse(409, "not_running", "Can't find the agent process for this session."));
    };
    check_target(&kl_platform::processes(), pid, start, kl_platform::other_namespace(pid) == Some(true))
}

/// The checks behind [`live_target`] on a process list: same `(pid, start)`, a terminal, no remote
/// client in its foreground, not in a container, and the agent itself in the foreground.
fn check_target(procs: &[kl_platform::ProcInfo], pid: i32, start: u64, other_ns: bool) -> Result<(i32, String), Refused> {
    let p = procs.iter().find(|p| p.pid == pid && p.start == start).ok_or_else(|| refuse(409, "gone", "The agent process has exited."))?;
    if p.tty.is_empty() {
        return Err(refuse(409, "no_terminal", "This agent has no terminal (started in the background)."));
    }
    let remote = remote_reason(procs, p).or_else(|| other_ns.then(|| Remote::Inside("another namespace (a container or sandbox)".into())));
    match remote {
        Some(Remote::Foreground(r)) => {
            return Err(refuse(
                409,
                "remote",
                format!(
                    "`{r}` is in the foreground of this terminal. It is one of the known remote clients (ssh, docker exec, kubectl exec…), so typing could reach another machine or a container. Kiteline never types into it."
                ),
            ))
        }
        Some(Remote::Inside(r)) => {
            return Err(refuse(
                409,
                "remote",
                format!("This agent runs inside {r}, so its terminal is not this computer's. Kiteline never types into it."),
            ))
        }
        None => {}
    }
    if !p.foreground {
        return Err(refuse(409, "not_foreground", "The agent is not in the foreground of its terminal (is a command running in it?)."));
    }
    Ok((pid, p.tty.clone()))
}

/// The terminal leads off this machine: typing would land somewhere we can't see.
#[derive(Debug, PartialEq)]
pub enum Remote {
    /// A known remote/container client is in the foreground of the agent's terminal.
    Foreground(String),
    /// The agent itself runs under one (a container's tty is not ours).
    Inside(String),
}

/// Known remote and container clients: `ssh`, `mosh`, `docker exec`, `kubectl exec`, `nsenter`… or a
/// container runtime shim. A list, so a client it doesn't know is not detected (docs/threat-model.md).
pub fn remote_program(p: &kl_platform::ProcInfo) -> Option<String> {
    let base = |s: &str| s.rsplit('/').next().unwrap_or(s).to_string();
    let name = p.argv.first().map(|a| base(a)).filter(|n| !n.is_empty()).unwrap_or_else(|| base(&p.comm));
    let has = |words: &[&str]| p.argv.iter().skip(1).any(|a| words.contains(&a.as_str()));
    match name.as_str() {
        "ssh"
        | "slogin"
        | "dbclient"
        | "mosh"
        | "mosh-client"
        | "autossh"
        | "et"
        | "telnet"
        | "rlogin"
        | "rsh"
        | "tsh"
        | "session-manager-plugin"
        | "nsenter"
        | "lxc-attach"
        | "systemd-nspawn"
        | "runc"
        | "crun"
        | "bwrap" => Some(name),
        "docker" | "podman" | "nerdctl" | "docker-compose" | "lxc" | "incus" if has(&["exec", "attach", "run", "shell", "console"]) => {
            Some(format!("{name} exec"))
        }
        "kubectl" | "oc" if has(&["exec", "attach", "debug", "run"]) => Some(format!("{name} exec")),
        "vagrant" if has(&["ssh"]) => Some("vagrant ssh".into()),
        "machinectl" if has(&["shell", "login"]) => Some("machinectl shell".into()),
        "multipass" if has(&["shell", "exec"]) => Some("multipass shell".into()),
        "flatpak" if has(&["run", "enter"]) => Some("flatpak run".into()),
        n if n.starts_with("containerd-shim") || n == "conmon" || n == "conmonrs" => Some("a container".into()),
        _ => None,
    }
}

/// Is `q` a descendant of `pid`? (The agent's own children — `git push` over ssh, `docker run` in a
/// tool call, a Docker MCP server — share its terminal but are not where typed text goes.)
fn descends_from(procs: &[kl_platform::ProcInfo], q: &kl_platform::ProcInfo, pid: i32) -> bool {
    let mut ppid = q.ppid;
    for _ in 0..64 {
        if ppid == pid {
            return true;
        }
        if ppid <= 1 {
            return false;
        }
        match procs.iter().find(|p| p.pid == ppid) {
            Some(p) => ppid = p.ppid,
            None => return false,
        }
    }
    false
}

/// Is typing into `agent`'s terminal going off this machine? Checks the terminal's foreground
/// processes (except the agent's own descendants) and the agent's ancestors.
pub fn remote_reason(procs: &[kl_platform::ProcInfo], agent: &kl_platform::ProcInfo) -> Option<Remote> {
    if let Some(r) = procs
        .iter()
        .filter(|q| q.pid != agent.pid && q.foreground && q.tty == agent.tty && !descends_from(procs, q, agent.pid))
        .find_map(remote_program)
    {
        return Some(Remote::Foreground(r));
    }
    let mut ppid = agent.ppid;
    for _ in 0..64 {
        if ppid <= 1 {
            break;
        }
        let Some(q) = procs.iter().find(|q| q.pid == ppid) else { break };
        if let Some(r) = remote_program(q) {
            return Some(Remote::Inside(if r.starts_with("a ") { r } else { format!("`{r}`") }));
        }
        ppid = q.ppid;
    }
    None
}

fn surface_for(tty: &str) -> Result<Surface, Refused> {
    term::locate(tty).map_err(|e| match e {
        NoSurface::NoTty => refuse(409, "no_terminal", "This agent has no terminal."),
        NoSurface::Unsupported => refuse(
            409,
            "read_only",
            "Kiteline can't type into this terminal app. Run the agent inside tmux (or Terminal.app or iTerm2 on a Mac) to send from the phone.",
        ),
    })
}

fn still_same(pid: i32, start: u64) -> bool {
    kl_platform::proc_info(pid).is_some_and(|p| p.start == start && p.foreground)
}

/// Blocking part: checks + typing. Returns the adapter kind.
fn type_into(s: &Session, text: &str) -> Result<&'static str, Refused> {
    let (pid, tty) = live_target(s)?;
    let start = s.pid_start.unwrap_or_default();
    let surface = surface_for(&tty)?;
    let styled = matches!(surface, Surface::Tmux { .. });
    let screen = term::read(&surface, styled).map_err(|e| refuse(502, "terminal", format!("Couldn't read the terminal: {e}")))?;
    match term::input_line(&screen) {
        InputLine::Empty => {}
        InputLine::Text(t) => {
            let t = kl_parsers::text::truncate_chars(&t, 60);
            return Err(refuse(
                409,
                "desk_typing",
                format!("Something is already in the agent's input at the computer (\u{201c}{t}\u{201d}). Not typing over it."),
            ));
        }
        InputLine::Menu => {
            return Err(refuse(
                409,
                "needs_answer",
                "The agent is showing a question with numbered choices (for example whether to trust this folder). Answer it on the Screen view, then send your message.",
            ));
        }
        InputLine::Unknown => {
            return Err(refuse(409, "no_prompt", "Can't see the agent's input line (still starting, or a full-screen view is open)."));
        }
    }
    term::paste_and_submit(&surface, text, &|| still_same(pid, start))
        .map_err(|e| refuse(502, "terminal", format!("Typing failed: {e}")))?;
    Ok(surface.kind())
}

/// Send `text` to a session. `Ok` carries `{status: delivered|sent, via}`.
pub async fn send(app: Arc<App>, session_id: &str, text: String, delivery_id: &str) -> Result<Value, Refused> {
    if !valid_delivery_id(delivery_id) {
        return Err(refuse(400, "bad_request", "deliveryId: 8–64 letters, digits, - or _"));
    }
    if let Some(prev) = app.deliveries.result(delivery_id) {
        return Ok(prev);
    }
    let text = term::sanitize(&text);
    if text.trim().is_empty() {
        return Err(refuse(400, "bad_request", "Empty message."));
    }
    if text.len() > term::MAX_PROMPT_BYTES {
        return Err(refuse(413, "too_long", "Message too long (100 KB max)."));
    }
    let session = app.session(session_id).ok_or_else(|| refuse(404, "not_found", "No such session."))?;
    // Keyed by the session found: a new session's placeholder id and its own id share one lock.
    let key = session.id.clone();
    if !app.deliveries.busy.lock().unwrap().insert(key.clone()) {
        return Err(refuse(409, "busy", "Another message to this session is still being sent."));
    }
    let result = send_locked(&app, session, text, delivery_id).await;
    app.deliveries.busy.lock().unwrap().remove(&key);
    result
}

async fn send_locked(app: &Arc<App>, session: Session, text: String, delivery_id: &str) -> Result<Value, Refused> {
    // Codex thread on the shared server: no typing needed.
    if session.harness == kl_core::Harness::Codex && app.codex.has_thread(&session.native_id) {
        app.codex
            .start_turn(&session.native_id, &text)
            .await
            .map_err(|e| refuse(502, "codex", format!("Codex refused the message: {e}")))?;
        tracing::info!(session = %session.id, bytes = text.len(), "sent to Codex server from phone");
        let v = json!({ "status": "delivered", "via": "Codex server" });
        app.deliveries.remember(delivery_id, &v);
        return Ok(v);
    }
    let mut events = app.hub.events.subscribe(); // before typing, so the hook can't be missed
    let before = norm(&session.last_prompt);
    let (s2, t2) = (session.clone(), text.clone());
    let via = tokio::task::spawn_blocking(move || type_into(&s2, &t2)).await.map_err(|_| refuse(500, "internal", "send task failed"))??;
    tracing::info!(session = %session.id, via, bytes = text.len(), "typed message from phone");

    let want = norm(&text);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut delivered = false;
    while tokio::time::Instant::now() < deadline && !delivered {
        tokio::select! {
            ev = events.recv() => {
                if let Ok(ev) = ev {
                    delivered = ev.session_id == session.id && ev.event == "UserPromptSubmit" && ev.prompt.as_deref().map(norm).is_some_and(|p| p == want || p.starts_with(&want) || want.starts_with(&p));
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(700)) => {
                // Agents without hooks: the transcript's last prompt changes to ours.
                let a = app.clone();
                let _ = tokio::task::spawn_blocking(move || a.rescan()).await;
                if let Some(now) = app.session(&session.id) {
                    let p = norm(&now.last_prompt);
                    delivered = p != before && (p == want || p.starts_with(&want.chars().take(80).collect::<String>()));
                }
            }
        }
    }
    let v = json!({ "status": if delivered { "delivered" } else { "sent" }, "via": via });
    app.deliveries.remember(delivery_id, &v);
    Ok(v)
}

/// What the phone may do with this session (shared Codex server first, then its terminal).
pub fn session_info(app: &App, s: &Session) -> Value {
    if s.harness == kl_core::Harness::Codex && app.codex.has_thread(&s.native_id) {
        return json!({ "kind": "Codex server", "canType": true, "keys": false });
    }
    terminal_info(s)
}

/// What the phone may do with this session's terminal.
pub fn terminal_info(s: &Session) -> Value {
    match live_target(s).and_then(|(_, tty)| surface_for(&tty)) {
        Ok(surface) => json!({ "kind": surface.kind(), "canType": true, "keys": surface.has_keys() }),
        Err(r) => {
            let movable = r.code == "read_only" && matches!(s.harness, kl_core::Harness::Claude | kl_core::Harness::Codex);
            json!({ "canType": false, "reason": r.message, "code": r.code, "takeOver": movable })
        }
    }
}

/// Visible screen, plain text.
pub fn screen(s: &Session) -> Result<Value, Refused> {
    let (_, tty) = live_target(s)?;
    let surface = surface_for(&tty)?;
    let text = term::read(&surface, false).map_err(|e| refuse(502, "terminal", format!("Couldn't read the terminal: {e}")))?;
    let lines: Vec<&str> = text.lines().collect();
    let end = lines.iter().rposition(|l| !l.trim().is_empty()).map(|i| i + 1).unwrap_or(0);
    let start = end.saturating_sub(80);
    Ok(json!({ "kind": surface.kind(), "keys": surface.has_keys(), "text": lines[start..end].join("\n") }))
}

/// One key (menus, interrupt). Same identity/foreground checks as typing.
pub fn key(s: &Session, k: Key) -> Result<Value, Refused> {
    let (_, tty) = live_target(s)?;
    let surface = surface_for(&tty)?;
    term::send_key(&surface, k).map_err(|e| refuse(409, "terminal", e.to_string()))?;
    Ok(json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_ids_and_norm() {
        assert!(valid_delivery_id("abc12345"));
        assert!(!valid_delivery_id("short"));
        assert!(!valid_delivery_id("has space here"));
        assert_eq!(norm("  fix\n the   bug "), "fix the bug");
    }

    fn proc(pid: i32, ppid: i32, argv: &[&str], tty: &str, fg: bool) -> kl_platform::ProcInfo {
        kl_platform::ProcInfo {
            pid,
            ppid,
            comm: argv[0].rsplit('/').next().unwrap().chars().take(15).collect(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            tty: tty.into(),
            foreground: fg,
            ..Default::default()
        }
    }

    #[test]
    fn remote_foreground_and_containers_are_never_typed_into() {
        let tmux = proc(10, 1, &["tmux"], "", false);
        let shell = proc(11, 10, &["-zsh"], "pts/3", false);
        let agent = proc(12, 11, &["node", "/usr/bin/claude"], "pts/3", false);
        let base = vec![tmux.clone(), shell.clone(), agent.clone()];
        assert_eq!(remote_reason(&base, &agent), None, "plain tmux pane");
        for (argv, want) in [
            (&["ssh", "box.example.com"][..], "ssh"),
            (&["/usr/bin/ssh", "-t", "box"][..], "ssh"),
            (&["mosh-client", "-#", "box"][..], "mosh-client"),
            (&["mosh", "box"][..], "mosh"),
            (&["autossh", "box"][..], "autossh"),
            (&["et", "box"][..], "et"),
            (&["docker", "exec", "-it", "web", "bash"][..], "docker exec"),
            (&["docker", "run", "-it", "ubuntu"][..], "docker exec"),
            (&["podman", "exec", "-it", "c", "sh"][..], "podman exec"),
            (&["kubectl", "exec", "-it", "pod", "--", "sh"][..], "kubectl exec"),
            (&["kubectl", "-n", "x", "attach", "pod"][..], "kubectl exec"),
            (&["vagrant", "ssh"][..], "vagrant ssh"),
            (&["slogin", "box"][..], "slogin"),
            (&["dbclient", "box"][..], "dbclient"),
            (&["tsh", "ssh", "root@node"][..], "tsh"),
            (&["session-manager-plugin", "{}", "us-east-1"][..], "session-manager-plugin"),
            (&["nsenter", "-t", "1", "-a", "sh"][..], "nsenter"),
            (&["lxc-attach", "-n", "c1"][..], "lxc-attach"),
            (&["systemd-nspawn", "-D", "/srv/c"][..], "systemd-nspawn"),
            (&["runc", "exec", "-t", "c1", "sh"][..], "runc"),
            (&["crun", "exec", "c1", "sh"][..], "crun"),
            (&["bwrap", "--bind", "/", "/", "sh"][..], "bwrap"),
            (&["docker-compose", "exec", "web", "sh"][..], "docker-compose exec"),
            (&["docker", "compose", "run", "web"][..], "docker exec"),
            (&["lxc", "exec", "c1", "--", "bash"][..], "lxc exec"),
            (&["incus", "shell", "c1"][..], "incus exec"),
            (&["machinectl", "shell", "c1"][..], "machinectl shell"),
            (&["multipass", "shell", "vm"][..], "multipass shell"),
            (&["flatpak", "run", "org.example.App"][..], "flatpak run"),
        ] {
            let mut procs = base.clone();
            procs.push(proc(20, 11, argv, "pts/3", true));
            assert_eq!(remote_reason(&procs, &agent), Some(Remote::Foreground(want.into())), "{argv:?}");
            // In the background, or on another terminal, it does not matter.
            procs.last_mut().unwrap().foreground = false;
            assert_eq!(remote_reason(&procs, &agent), None, "{argv:?} in the background");
            procs.last_mut().unwrap().foreground = true;
            procs.last_mut().unwrap().tty = "pts/4".into();
            assert_eq!(remote_reason(&procs, &agent), None, "{argv:?} on another terminal");
        }
        for argv in [
            &["docker", "logs", "-f", "web"][..],
            &["kubectl", "get", "pods"][..],
            &["vim", "ssh"][..],
            &["sshd"][..],
            &["machinectl", "list"][..],
            &["flatpak", "list"][..],
            &["multipass", "list"][..],
        ] {
            let mut procs = base.clone();
            procs.push(proc(20, 11, argv, "pts/3", true));
            assert_eq!(remote_reason(&procs, &agent), None, "{argv:?} is local");
        }
        // The agent inside a container (Linux shows its processes; its pts/N is the container's).
        let shim = proc(5, 1, &["/usr/bin/containerd-shim-runc-v2", "-namespace", "moby"], "", false);
        let inner = proc(12, 6, &["claude"], "pts/0", true);
        let procs = vec![shim, proc(6, 5, &["bash"], "pts/0", false), inner.clone()];
        assert_eq!(remote_reason(&procs, &inner), Some(Remote::Inside("a container".into())));
        let conmon = vec![proc(5, 1, &["conmon"], "", false), proc(6, 5, &["sh"], "pts/0", false), inner.clone()];
        assert_eq!(remote_reason(&conmon, &inner), Some(Remote::Inside("a container".into())));
        let conmonrs = vec![proc(5, 1, &["conmonrs"], "", false), proc(6, 5, &["sh"], "pts/0", false), inner.clone()];
        assert_eq!(remote_reason(&conmonrs, &inner), Some(Remote::Inside("a container".into())));
        let bwrap = vec![proc(5, 1, &["bwrap", "--unshare-all", "claude"], "pts/0", false), proc(12, 5, &["claude"], "pts/0", true)];
        assert_eq!(remote_reason(&bwrap, &bwrap[1]), Some(Remote::Inside("`bwrap`".into())));
        // A parent loop cannot hang the check.
        let looped = vec![proc(6, 7, &["a"], "", false), proc(7, 6, &["b"], "", false), proc(12, 6, &["claude"], "pts/0", true)];
        assert_eq!(remote_reason(&looped, &looped[2]), None);
    }

    /// The agent's own children (a `git push` over ssh, `docker run` in a tool call, a Docker MCP server)
    /// share its terminal and process group; they don't make the session remote.
    #[test]
    fn agent_children_do_not_make_the_session_remote() {
        let shell = proc(11, 10, &["-zsh"], "pts/3", false);
        let agent = proc(12, 11, &["node", "/usr/bin/claude"], "pts/3", true);
        for child in [
            &["ssh", "git@github.com", "git-receive-pack 'x.git'"][..],
            &["docker", "run", "-i", "--rm", "mcp/github"][..],
            &["kubectl", "exec", "pod", "--", "ls"][..],
        ] {
            let mut procs = vec![shell.clone(), agent.clone(), proc(30, 12, child, "pts/3", true)];
            assert_eq!(remote_reason(&procs, &agent), None, "{child:?} as the agent's child");
            // A grandchild (git → ssh) too.
            procs[2] = proc(30, 12, &["git", "push"], "pts/3", true);
            procs.push(proc(31, 30, child, "pts/3", true));
            assert_eq!(remote_reason(&procs, &agent), None, "{child:?} as the agent's grandchild");
            // The same program started by the shell (a sibling) is still remote.
            procs.push(proc(32, 11, child, "pts/3", true));
            assert!(matches!(remote_reason(&procs, &agent), Some(Remote::Foreground(_))), "{child:?} from the shell");
        }
    }

    /// `(pid, start)` identity, terminal, remote, namespace and foreground checks on a process list.
    #[test]
    fn target_needs_same_pid_and_start_in_the_foreground() {
        let mut agent = proc(12, 11, &["claude"], "pts/3", true);
        agent.start = 1_700_000_000;
        let procs = vec![proc(11, 1, &["-zsh"], "pts/3", false), agent.clone()];
        assert_eq!(check_target(&procs, 12, 1_700_000_000, false).unwrap(), (12, "pts/3".to_string()));
        assert_eq!(check_target(&procs, 12, 1_700_000_001, false).unwrap_err().code, "gone", "pid reused by another process");
        assert_eq!(check_target(&procs, 13, 1_700_000_000, false).unwrap_err().code, "gone");
        let r = check_target(&procs, 12, 1_700_000_000, true).unwrap_err();
        assert_eq!((r.code, r.message.contains("namespace")), ("remote", true), "{r:?}");
        let mut bg = procs.clone();
        bg[1].foreground = false;
        assert_eq!(check_target(&bg, 12, 1_700_000_000, false).unwrap_err().code, "not_foreground");
        let mut no_tty = procs.clone();
        no_tty[1].tty.clear();
        assert_eq!(check_target(&no_tty, 12, 1_700_000_000, false).unwrap_err().code, "no_terminal");
        let mut ssh = procs.clone();
        ssh[1].foreground = false;
        ssh.push(proc(20, 11, &["ssh", "box"], "pts/3", true));
        let r = check_target(&ssh, 12, 1_700_000_000, false).unwrap_err();
        assert_eq!(r.code, "remote");
        assert!(r.message.contains("known remote clients"), "{}", r.message);
    }

    #[test]
    fn history_sessions_are_refused() {
        let s = Session::new(kl_core::Harness::Claude, "x", chrono::Utc::now());
        assert_eq!(live_target(&s).unwrap_err().code, "not_running");
        assert_eq!(terminal_info(&s)["canType"], false);
    }
}
