//! Codex adapter (spike 3): Kiteline runs one shared `codex app-server` on a Unix socket; the desk
//! runs `kl codex` (= `codex --remote unix://… -C <cwd>`). Desk and phone then see the same threads:
//! approvals fan out to both and the first answer wins; the phone sends with `turn/start`.
//!
//! Transport: WebSocket over the Unix socket, one JSON-RPC message per text frame.
//! Plain `codex` sessions (own in-process server) still work through the terminal adapters.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use kl_core::Harness;
use serde_json::{json, Value};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use crate::hooks::{Approval, Decision};
use crate::state::App;

type CallResult = Result<Value, Value>;

#[derive(Default)]
pub struct Codex {
    out: Mutex<Option<mpsc::UnboundedSender<String>>>,
    next_id: AtomicI64,
    calls: Mutex<HashMap<i64, oneshot::Sender<CallResult>>>,
    /// Threads this connection has resumed (receives their events and approvals).
    threads: Mutex<HashSet<String>>,
    /// JSON-RPC request id (as text) → hub approval id.
    requests: Mutex<HashMap<String, String>>,
    /// The first pass over the server's threads has ended: approvals before that are re-deliveries of
    /// requests made before Kiteline (re)started, already notified then.
    caught_up: std::sync::atomic::AtomicBool,
}

impl Codex {
    pub fn connected(&self) -> bool {
        self.out.lock().unwrap().is_some()
    }

    pub fn caught_up(&self) -> bool {
        self.caught_up.load(Ordering::Relaxed)
    }

    pub fn has_thread(&self, id: &str) -> bool {
        self.threads.lock().unwrap().contains(id)
    }

    fn send_raw(&self, v: Value) -> bool {
        self.out.lock().unwrap().as_ref().is_some_and(|tx| tx.send(v.to_string()).is_ok())
    }

    pub async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        self.calls.lock().unwrap().insert(id, tx);
        if !self.send_raw(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) {
            self.calls.lock().unwrap().remove(&id);
            anyhow::bail!("Codex server not connected");
        }
        match tokio::time::timeout(Duration::from_secs(20), rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => anyhow::bail!("{}", e.get("message").and_then(Value::as_str).unwrap_or("Codex error")),
            _ => {
                self.calls.lock().unwrap().remove(&id);
                anyhow::bail!("Codex server did not answer")
            }
        }
    }

    /// Send a prompt into a thread (`turn/start`).
    pub async fn start_turn(&self, thread: &str, text: &str) -> anyhow::Result<()> {
        self.call("turn/start", json!({ "threadId": thread, "input": [{ "type": "text", "text": text }] })).await.map(|_| ())
    }

    fn reset(&self) {
        *self.out.lock().unwrap() = None;
        self.threads.lock().unwrap().clear();
        self.requests.lock().unwrap().clear();
        for (_, tx) in self.calls.lock().unwrap().drain() {
            let _ = tx.send(Err(json!({ "message": "disconnected" })));
        }
    }
}

/// `codex app-server` child, killed with its whole process group (the npm wrapper leaves the
/// native binary running otherwise, spike 3 #12).
pub struct ServerChild(tokio::process::Child);

impl Drop for ServerChild {
    fn drop(&mut self) {
        if let Some(pid) = self.0.id() {
            unsafe { libc::killpg(pid as i32, libc::SIGTERM) };
        }
    }
}

/// Start the shared app-server. `None` when one already answers on `socket` (e.g. left by a
/// Kiteline that was killed hard): it is reused.
pub fn spawn_server(bin: &Path, socket: &Path) -> anyhow::Result<Option<ServerChild>> {
    if std::os::unix::net::UnixStream::connect(socket).is_ok() {
        tracing::info!("reusing the Codex server already on {}", socket.display());
        return Ok(None);
    }
    let _ = std::fs::remove_file(socket);
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("app-server").arg("--listen").arg(format!("unix://{}", socket.display()));
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    cmd.process_group(0).kill_on_drop(true);
    if let Some(home) = dirs::home_dir() {
        cmd.current_dir(home);
    }
    // Kiteline's own markers must not leak into agents (see backlog: child-session markers).
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("CLAUDE_CODE_") {
            cmd.env_remove(k);
        }
    }
    Ok(Some(ServerChild(cmd.spawn()?)))
}

/// Connect (and reconnect) to the app-server socket forever.
pub async fn run(app: Arc<App>, socket: PathBuf) {
    loop {
        if socket.exists() {
            match session(&app, &socket).await {
                Ok(()) => tracing::info!("Codex server connection closed"),
                Err(e) => tracing::debug!("Codex server: {e:#}"),
            }
            app.codex.reset();
            withdraw_all(&app);
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn withdraw_all(app: &App) {
    for a in app.hub.list() {
        if a.harness == Harness::Codex {
            app.hub.withdraw(&a.id);
        }
    }
}

async fn session(app: &Arc<App>, socket: &Path) -> anyhow::Result<()> {
    let stream = UnixStream::connect(socket).await?;
    let (ws, _) = tokio_tungstenite::client_async("ws://localhost/", stream).await?;
    let (mut sink, mut source) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    *app.codex.out.lock().unwrap() = Some(tx);
    let writer = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    let a2 = app.clone();
    let setup = tokio::spawn(async move {
        let init = json!({ "clientInfo": { "name": "kiteline", "title": "Kiteline", "version": kl_core::VERSION } });
        if let Err(e) = a2.codex.call("initialize", init).await {
            tracing::warn!("Codex initialize: {e:#}");
            return;
        }
        a2.codex.send_raw(json!({ "jsonrpc": "2.0", "method": "initialized" }));
        tracing::info!("connected to the Codex server");
        // New threads only accept resume after their first turn: keep polling.
        loop {
            follow_threads(&a2).await;
            a2.codex.caught_up.store(true, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });

    while let Some(msg) = source.next().await {
        let text = match msg? {
            Message::Text(t) => t.to_string(),
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        handle(app, v);
    }
    setup.abort();
    writer.abort();
    Ok(())
}

async fn follow_threads(app: &Arc<App>) {
    let Ok(list) = app.codex.call("thread/loaded/list", json!({})).await else { return };
    let ids: Vec<String> =
        list.get("data").and_then(Value::as_array).into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
    for id in ids {
        if app.codex.has_thread(&id) {
            continue;
        }
        if app.codex.call("thread/resume", json!({ "threadId": id })).await.is_ok() {
            tracing::info!(thread = %id, "following Codex thread");
            app.codex.threads.lock().unwrap().insert(id);
            app.wake.notify_one();
        }
    }
}

fn handle(app: &Arc<App>, v: Value) {
    let method = v.get("method").and_then(Value::as_str);
    let id = v.get("id").cloned();
    match (method, id) {
        // Response to one of our calls.
        (None, Some(id)) => {
            let Some(n) = id.as_i64() else { return };
            if let Some(tx) = app.codex.calls.lock().unwrap().remove(&n) {
                let _ = tx.send(match v.get("error") {
                    Some(e) => Err(e.clone()),
                    None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                });
            }
        }
        // Server → client request.
        (Some(m), Some(id)) => match m {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                approval(app, m, id, v.get("params").cloned().unwrap_or(Value::Null))
            }
            // Others (permission profiles, user input, auth refresh…) are left to the desk client.
            _ => tracing::debug!(method = m, "Codex request left to the desk"),
        },
        // Notification.
        (Some(m), None) => match m {
            "serverRequest/resolved" => {
                let rid = v.pointer("/params/requestId").map(|r| r.to_string()).unwrap_or_default();
                if let Some(hub_id) = app.codex.requests.lock().unwrap().remove(&rid) {
                    app.hub.withdraw(&hub_id); // answered (by us or the desk)
                }
            }
            m if m.starts_with("turn/") || m == "thread/started" => app.wake.notify_one(),
            _ => {}
        },
        (None, None) => {}
    }
}

/// Inner command of `/bin/zsh -lc '…'`, else the whole command.
fn command_text(p: &Value) -> String {
    if let Some(c) = p.pointer("/commandActions/0/command").and_then(Value::as_str) {
        return c.to_string();
    }
    p.get("command").and_then(Value::as_str).unwrap_or_default().to_string()
}

pub fn approval_from(method: &str, p: &Value) -> Approval {
    let thread = p.get("threadId").and_then(Value::as_str).unwrap_or_default();
    let reason = p.get("reason").and_then(Value::as_str).unwrap_or_default();
    let (tool, summary) = if method.contains("fileChange") {
        let root = p.get("grantRoot").and_then(Value::as_str).unwrap_or_default();
        ("Edit files".to_string(), if root.is_empty() { reason.to_string() } else { format!("write access under {root}") })
    } else {
        ("Command".to_string(), command_text(p))
    };
    let mut detail = p.clone();
    if let Some(o) = detail.as_object_mut() {
        for k in ["proposedExecpolicyAmendment", "availableDecisions", "startedAtMs", "turnId", "itemId", "environmentId"] {
            o.remove(k);
        }
    }
    Approval {
        id: String::new(),
        session_id: format!("codex:{thread}"),
        harness: Harness::Codex,
        tool,
        summary: kl_parsers::text::truncate_chars(summary.trim(), 300),
        detail: kl_parsers::text::truncate_chars(&serde_json::to_string_pretty(&detail).unwrap_or_default(), 4000),
        cwd: p.get("cwd").and_then(Value::as_str).unwrap_or_default().to_string(),
        mode: String::new(),
        created_at: Utc::now(),
        input_key: String::new(),
        push_key: match p.get("itemId").and_then(Value::as_str) {
            Some(item) if !thread.is_empty() => format!("codex:{thread}:{item}"),
            _ => String::new(),
        },
        replay: false,
    }
}

fn approval(app: &Arc<App>, method: &str, rpc_id: Value, params: Value) {
    let mut a = approval_from(method, &params);
    a.id = format!("cx{}", rand_hex());
    a.replay = !app.codex.caught_up();
    let hub_id = a.id.clone();
    let Some(rx) = app.hub.add(a) else { return };
    app.codex.requests.lock().unwrap().insert(rpc_id.to_string(), hub_id);
    app.wake.notify_one();
    let app = app.clone();
    tokio::spawn(async move {
        if let Ok(d) = rx.await {
            let decision = if d == Decision::Allow { "accept" } else { "decline" };
            app.codex.send_raw(json!({ "jsonrpc": "2.0", "id": rpc_id, "result": { "decision": decision } }));
        }
    });
}

fn rand_hex() -> String {
    use rand::Rng;
    let mut b = [0u8; 9];
    rand::thread_rng().fill(&mut b);
    hex::encode(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_approval_card() {
        let p = json!({
            "kind": "command", "threadId": "t1", "turnId": "u", "itemId": "call_1", "reason": "needs approval",
            "command": "/bin/zsh -lc 'pwd > where.txt'", "cwd": "/w/proj",
            "commandActions": [{ "type": "unknown", "command": "pwd > where.txt" }],
            "proposedExecpolicyAmendment": ["/bin/zsh"]
        });
        let a = approval_from("item/commandExecution/requestApproval", &p);
        assert_eq!(
            (a.session_id.as_str(), a.tool.as_str(), a.summary.as_str(), a.cwd.as_str()),
            ("codex:t1", "Command", "pwd > where.txt", "/w/proj")
        );
        assert!(!a.detail.contains("proposedExecpolicyAmendment"));
        assert_eq!(a.push_key, "codex:t1:call_1", "the same request after a reconnect is notified once");
        let f = approval_from("item/fileChange/requestApproval", &json!({ "threadId": "t2", "reason": "patch src/x.rs" }));
        assert_eq!((f.tool.as_str(), f.summary.as_str()), ("Edit files", "patch src/x.rs"));
    }
}
