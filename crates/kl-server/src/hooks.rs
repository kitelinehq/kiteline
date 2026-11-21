//! Agent hook events and phone approvals.
//!
//! `kl hook` (installed as a Claude Code hook) writes one JSON line to the daemon's Unix socket.
//! For `PermissionRequest` it then waits for one line back: the exact JSON it must print.
//!
//! Safety rules (spike 2 + review critical #3):
//! - The socket only *receives* events. Nothing local can answer an approval: decisions come only
//!   from an approved device over the authenticated API.
//! - No answer (timeout, daemon down, hook killed) means the hook prints nothing and Claude's own
//!   desk dialog decides. Nothing is ever auto-allowed.
//! - First answer wins: when the desk answers first, the card is withdrawn (hook connection closes,
//!   or `PostToolUse` / `Stop` / `UserPromptSubmit` arrive for that session).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use kl_core::Harness;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, oneshot};

use crate::state::App;

/// Largest hook payload accepted (tool inputs can carry whole files).
pub const MAX_EVENT_BYTES: usize = 1 << 20;
/// More pending approvals than this is a runaway or abuse; extra ones go straight to the desk.
pub const MAX_PENDING: usize = 64;

/// One hook event, reduced to what Kiteline uses. Paths like `transcript_path` are dropped.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookEvent {
    pub event: String,
    pub harness: Harness,
    /// Kiteline session id (`claude:<id>`).
    pub session_id: String,
    pub cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notification_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip)]
    pub tool_input: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub at: DateTime<Utc>,
}

impl HookEvent {
    /// Parse a Claude Code hook payload. `None` if it is not one.
    pub fn from_claude(v: &Value) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let event = s("hook_event_name")?;
        let native = s("session_id")?;
        if native.is_empty() || native.len() > 200 {
            return None;
        }
        Some(HookEvent {
            event,
            harness: Harness::Claude,
            session_id: format!("claude:{native}"),
            cwd: s("cwd").unwrap_or_default(),
            prompt: s("prompt"),
            last_message: s("last_assistant_message"),
            notification_type: s("notification_type"),
            tool_name: s("tool_name"),
            tool_input: v.get("tool_input").cloned(),
            permission_mode: s("permission_mode"),
            source: s("source"),
            at: Utc::now(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(String),
}

/// A tool call waiting for a yes/no, as the phone sees it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    pub id: String,
    pub session_id: String,
    pub harness: Harness,
    pub tool: String,
    /// One line: the command, file or URL.
    pub summary: String,
    /// Full tool input, pretty JSON, truncated.
    pub detail: String,
    pub cwd: String,
    pub mode: String,
    pub created_at: DateTime<Utc>,
    /// Matches the later `PostToolUse` that proves the desk answered. Not sent to the phone.
    #[serde(skip)]
    pub input_key: String,
    /// Identifies the agent's request across re-deliveries (Codex resends pending approvals with new ids after
    /// a reconnect), so the phone is notified once. Empty: the approval id is the key. Not sent to the phone.
    #[serde(skip)]
    pub push_key: String,
    /// Arrived while Codex was re-delivering requests from before Kiteline started: shown, not notified.
    #[serde(skip)]
    pub replay: bool,
}

impl Approval {
    pub fn from_event(ev: &HookEvent) -> Self {
        let tool = ev.tool_name.clone().unwrap_or_else(|| "tool".into());
        let input = ev.tool_input.clone().unwrap_or(Value::Null);
        Approval {
            id: new_id(),
            session_id: ev.session_id.clone(),
            harness: ev.harness,
            summary: summarize(&tool, &input),
            detail: kl_parsers::text::truncate_chars(&serde_json::to_string_pretty(&input).unwrap_or_default(), 4000),
            input_key: input_key(&tool, &input),
            tool,
            cwd: ev.cwd.clone(),
            mode: ev.permission_mode.clone().unwrap_or_default(),
            created_at: ev.at,
            push_key: String::new(),
            replay: false,
        }
    }
}

fn new_id() -> String {
    use rand::Rng;
    let mut b = [0u8; 9];
    rand::thread_rng().fill(&mut b);
    hex::encode(b)
}

fn input_key(tool: &str, input: &Value) -> String {
    format!("{tool}\u{0}{input}")
}

/// One-line description of a tool call.
pub fn summarize(tool: &str, input: &Value) -> String {
    let field = |k: &str| input.get(k).and_then(Value::as_str);
    let line = match tool {
        "Bash" => field("command").map(str::to_string),
        "Edit" | "MultiEdit" | "Write" | "Read" | "NotebookEdit" => field("file_path").or(field("notebook_path")).map(str::to_string),
        "WebFetch" => field("url").map(str::to_string),
        "WebSearch" => field("query").map(str::to_string),
        "Glob" | "Grep" => field("pattern").map(str::to_string),
        _ => None,
    };
    let line = line.unwrap_or_else(|| if input.is_null() { String::new() } else { input.to_string() });
    kl_parsers::text::truncate_chars(line.trim(), 300)
}

struct Pending {
    approval: Approval,
    reply: Option<oneshot::Sender<Decision>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DecideError {
    /// Already answered elsewhere, withdrawn or expired.
    Gone,
}

/// Pending approvals plus the event stream other parts subscribe to (send engine, live state).
pub struct Hub {
    pending: Mutex<Vec<Pending>>,
    /// Every hook event, for anyone waiting on one (e.g. "did my prompt arrive?").
    pub events: broadcast::Sender<HookEvent>,
    /// New approvals-list version after each change.
    pub changes: broadcast::Sender<String>,
    /// Last event per session (latest hook state).
    pub last: Mutex<HashMap<String, HookEvent>>,
}

impl Default for Hub {
    fn default() -> Self {
        Hub {
            pending: Mutex::new(Vec::new()),
            events: broadcast::channel(256).0,
            changes: broadcast::channel(16).0,
            last: Mutex::new(HashMap::new()),
        }
    }
}

impl Hub {
    /// Register an approval; the receiver gets the phone's answer. `None` when too many are pending.
    pub fn add(&self, approval: Approval) -> Option<oneshot::Receiver<Decision>> {
        let (tx, rx) = oneshot::channel();
        {
            let mut p = self.pending.lock().unwrap();
            if p.len() >= MAX_PENDING {
                return None;
            }
            p.push(Pending { approval, reply: Some(tx) });
        }
        self.changed();
        Some(rx)
    }

    /// Answer from an approved device. First answer wins; later ones get `Gone`.
    pub fn decide(&self, id: &str, decision: Decision) -> Result<Approval, DecideError> {
        let taken = {
            let mut p = self.pending.lock().unwrap();
            let i = p.iter().position(|x| x.approval.id == id).ok_or(DecideError::Gone)?;
            p.remove(i)
        };
        self.changed();
        match taken.reply.map(|tx| tx.send(decision)) {
            Some(Ok(())) => Ok(taken.approval),
            _ => Err(DecideError::Gone),
        }
    }

    pub fn withdraw(&self, id: &str) {
        let removed = {
            let mut p = self.pending.lock().unwrap();
            let n = p.len();
            p.retain(|x| x.approval.id != id);
            n != p.len()
        };
        if removed {
            self.changed();
        }
    }

    /// The desk (or the agent) moved on: drop cards for this session. With `input_key`, only that call.
    pub fn withdraw_session(&self, session_id: &str, input_key: Option<&str>) {
        let removed = {
            let mut p = self.pending.lock().unwrap();
            let n = p.len();
            p.retain(|x| !(x.approval.session_id == session_id && input_key.is_none_or(|k| x.approval.input_key == k)));
            n != p.len()
        };
        if removed {
            self.changed();
        }
    }

    pub fn list(&self) -> Vec<Approval> {
        self.pending.lock().unwrap().iter().map(|p| p.approval.clone()).collect()
    }

    pub fn version(&self) -> String {
        crate::state::version_of(&self.list())
    }

    fn changed(&self) {
        let _ = self.changes.send(self.version());
    }

    /// Record an event and withdraw cards it makes stale.
    pub fn observe(&self, ev: &HookEvent) {
        match ev.event.as_str() {
            "PostToolUse" => {
                let tool = ev.tool_name.clone().unwrap_or_default();
                let key = input_key(&tool, ev.tool_input.as_ref().unwrap_or(&Value::Null));
                self.withdraw_session(&ev.session_id, Some(&key));
            }
            "Stop" | "UserPromptSubmit" | "SessionEnd" | "SessionStart" => self.withdraw_session(&ev.session_id, None),
            _ => {}
        }
        self.last.lock().unwrap().insert(ev.session_id.clone(), ev.clone());
        let _ = self.events.send(ev.clone());
    }
}

/// The JSON `kl hook` prints for a decision (Claude Code `PermissionRequest` output).
pub fn claude_reply(d: &Decision) -> Value {
    let decision = match d {
        Decision::Allow => json!({ "behavior": "allow" }),
        Decision::Deny(msg) => json!({ "behavior": "deny", "message": msg }),
    };
    json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision } })
}

/// Bind the hook socket (owner-only). Refuses if another daemon is already listening on it.
pub fn bind(path: &Path) -> anyhow::Result<UnixListener> {
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            anyhow::bail!("{} is in use (is another kl running?)", path.display());
        }
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)
        .map_err(|e| anyhow::anyhow!("cannot create hook socket {}: {e} (path too long? set KITELINE_HOME)", path.display()))?;
    kl_core::paths::set_mode(path, 0o600)?;
    Ok(listener)
}

/// Accept hook connections forever.
pub async fn serve(app: Arc<App>, listener: UnixListener) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let app = app.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle(app, stream).await {
                        tracing::debug!("hook connection: {e:#}");
                    }
                });
            }
            Err(e) => {
                tracing::warn!("hook socket accept: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

async fn handle(app: Arc<App>, stream: UnixStream) -> anyhow::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read.take(MAX_EVENT_BYTES as u64 + 1));
    let mut line = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), reader.read_until(b'\n', &mut line)).await??;
    anyhow::ensure!(line.len() <= MAX_EVENT_BYTES, "event too large");
    let v: Value = serde_json::from_slice(&line)?;
    let ev = HookEvent::from_claude(&v).ok_or_else(|| anyhow::anyhow!("not a hook event"))?;
    tracing::debug!(event = %ev.event, session = %ev.session_id, "hook");
    app.hub.observe(&ev);
    app.wake.notify_one();

    if ev.event != "PermissionRequest" {
        return Ok(());
    }
    let approval = Approval::from_event(&ev);
    let id = approval.id.clone();
    let Some(rx) = app.hub.add(approval) else {
        tracing::warn!("too many pending approvals; leaving this one to the desk");
        return Ok(());
    };
    tracing::info!(session = %ev.session_id, tool = ?ev.tool_name, "approval waiting for the phone");
    let wait = Duration::from_secs(app.config.approval_wait_secs.max(1));
    // EOF on the hook connection = the hook was killed (desk answered or Claude gave up).
    let mut probe = [0u8; 1];
    let mut rest = reader.into_inner().into_inner();
    tokio::select! {
        d = rx => {
            if let Ok(d) = d {
                let mut out = claude_reply(&d).to_string();
                out.push('\n');
                write.write_all(out.as_bytes()).await?;
                write.shutdown().await?;
            }
        }
        _ = rest.read(&mut probe) => {
            tracing::info!(session = %ev.session_id, "hook went away; approval withdrawn");
            app.hub.withdraw(&id);
        }
        _ = tokio::time::sleep(wait) => {
            tracing::info!(session = %ev.session_id, "approval timed out; the desk dialog decides");
            app.hub.withdraw(&id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn perm(session: &str, cmd: &str) -> HookEvent {
        HookEvent::from_claude(&json!({
            "hook_event_name": "PermissionRequest", "session_id": session, "cwd": "/w",
            "permission_mode": "default", "tool_name": "Bash",
            "tool_input": { "command": cmd, "description": "x" }, "transcript_path": "/secret/t.jsonl"
        }))
        .unwrap()
    }

    #[test]
    fn parses_claude_payload_and_hides_paths() {
        let ev = perm("s1", "touch a");
        assert_eq!(ev.session_id, "claude:s1");
        let a = Approval::from_event(&ev);
        assert_eq!(a.summary, "touch a");
        let j = serde_json::to_string(&a).unwrap();
        assert!(!j.contains("secret") && !j.contains("inputKey"), "{j}");
        assert!(HookEvent::from_claude(&json!({"session_id": "x"})).is_none());
    }

    #[test]
    fn first_answer_wins() {
        let hub = Hub::default();
        let a = Approval::from_event(&perm("s1", "ls"));
        let id = a.id.clone();
        let mut rx = hub.add(a).unwrap();
        assert_eq!(hub.list().len(), 1);
        hub.decide(&id, Decision::Deny("no".into())).unwrap();
        assert_eq!(rx.try_recv().unwrap(), Decision::Deny("no".into()));
        assert_eq!(hub.decide(&id, Decision::Allow), Err(DecideError::Gone));
        assert!(hub.list().is_empty());
    }

    #[test]
    fn desk_answer_withdraws_only_matching_card() {
        let hub = Hub::default();
        let _r1 = hub.add(Approval::from_event(&perm("s1", "ls"))).unwrap();
        let _r2 = hub.add(Approval::from_event(&perm("s1", "rm x"))).unwrap();
        let _r3 = hub.add(Approval::from_event(&perm("s2", "ls"))).unwrap();
        let mut post = perm("s1", "ls");
        post.event = "PostToolUse".into();
        hub.observe(&post);
        let left: Vec<_> = hub.list().into_iter().map(|a| (a.session_id, a.summary)).collect();
        assert_eq!(left, vec![("claude:s1".into(), "rm x".into()), ("claude:s2".into(), "ls".into())]);
        let mut stop = perm("s1", "");
        stop.event = "Stop".into();
        hub.observe(&stop);
        assert_eq!(hub.list().len(), 1);
    }

    #[test]
    fn decision_json_matches_claude_contract() {
        assert_eq!(
            claude_reply(&Decision::Allow).to_string(),
            r#"{"hookSpecificOutput":{"decision":{"behavior":"allow"},"hookEventName":"PermissionRequest"}}"#
        );
        let deny = claude_reply(&Decision::Deny("not now".into()));
        assert_eq!(deny["hookSpecificOutput"]["decision"]["message"], "not now");
    }

    #[test]
    fn summaries() {
        assert_eq!(summarize("Edit", &json!({"file_path": "/a/b.rs", "old_string": "x"})), "/a/b.rs");
        assert_eq!(summarize("WebFetch", &json!({"url": "https://x.dev"})), "https://x.dev");
        assert!(summarize("mcp__db__query", &json!({"sql": "select 1"})).contains("select 1"));
    }
}
