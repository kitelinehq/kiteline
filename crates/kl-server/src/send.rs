//! Sending from the phone into a live session's terminal.
//!
//! Order of checks (review "High" items):
//! 1. `deliveryId` seen before → return the earlier result; never type twice.
//! 2. One delivery per session at a time.
//! 3. Same process `(pid, start)`, still in the foreground of its tty.
//! 4. A terminal adapter exists (tmux, Terminal.app); otherwise the session is read-only.
//! 5. The input line is empty (someone typing at the desk, or a menu, → refuse with 409).
//! 6. Paste + submit; tmux re-checks identity/foreground right before Return.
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
    let p = kl_platform::proc_info(pid).filter(|p| p.start == start).ok_or_else(|| refuse(409, "gone", "The agent process has exited."))?;
    if p.tty.is_empty() {
        return Err(refuse(409, "no_terminal", "This agent has no terminal (started in the background)."));
    }
    if !p.foreground {
        return Err(refuse(409, "not_foreground", "The agent is not in the foreground of its terminal (is a command running in it?)."));
    }
    Ok((pid, p.tty))
}

fn surface_for(tty: &str) -> Result<Surface, Refused> {
    term::locate(tty).map_err(|e| match e {
        NoSurface::NoTty => refuse(409, "no_terminal", "This agent has no terminal."),
        NoSurface::Unsupported => refuse(
            409,
            "read_only",
            "Kiteline can't type into this terminal app. Run the agent inside tmux (or Terminal.app on a Mac) to send from the phone.",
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
    if !app.deliveries.busy.lock().unwrap().insert(session_id.to_string()) {
        return Err(refuse(409, "busy", "Another message to this session is still being sent."));
    }
    let result = send_locked(&app, session, text, delivery_id).await;
    app.deliveries.busy.lock().unwrap().remove(session_id);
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

    #[test]
    fn history_sessions_are_refused() {
        let s = Session::new(kl_core::Harness::Claude, "x", chrono::Utc::now());
        assert_eq!(live_target(&s).unwrap_err().code, "not_running");
        assert_eq!(terminal_info(&s)["canType"], false);
    }
}
