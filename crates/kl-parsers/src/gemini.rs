//! Gemini CLI: `~/.gemini/tmp/<project hash>/chats/session-*.json` (one JSON document).

use std::fs;
use std::path::Path;

use chrono::{DateTime, Utc};
use kl_core::{Harness, Message, Role, Session};
use serde_json::Value;

use crate::text::{clean, content_text, display_text, is_injected};
use crate::{mtime, MESSAGE_LIMIT};

const MAX_BYTES: u64 = 8 * 1024 * 1024;

fn load(path: &Path) -> Option<Value> {
    if fs::metadata(path).ok()?.len() > MAX_BYTES {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn is_user(m: &Value) -> bool {
    m.get("type").or_else(|| m.get("role")).and_then(Value::as_str) == Some("user")
}

fn is_reply(m: &Value) -> bool {
    matches!(m.get("type").or_else(|| m.get("role")).and_then(Value::as_str), Some("gemini" | "model" | "assistant"))
}

fn text_of(m: &Value) -> String {
    for k in ["content", "text", "message", "parts"] {
        if let Some(v) = m.get(k) {
            let t = content_text(v);
            if !t.is_empty() {
                return t;
            }
        }
    }
    String::new()
}

pub fn record(path: &Path) -> Option<Session> {
    let data = load(path)?;
    let msgs = data.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    let users: Vec<String> = msgs.iter().filter(|m| is_user(m)).map(text_of).filter(|t| !is_injected(t)).collect();
    let id = data
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))?;
    let updated = data
        .get("lastUpdated")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .or_else(|| mtime(path))?;
    let mut s = Session::new(Harness::Gemini, id, updated);
    s.title = users.first().map(|t| clean(t, 220)).filter(|t| !t.is_empty()).unwrap_or_else(|| "Untitled Gemini session".into());
    s.last_prompt = users.last().map(|t| clean(t, 260)).unwrap_or_default();
    s.cwd = data.get("cwd").and_then(Value::as_str).unwrap_or_default().to_string();
    s.current_model = msgs.iter().rev().find_map(|m| m.get("model").and_then(Value::as_str)).unwrap_or_default().to_string();
    s.file = Some(path.to_path_buf());
    if users.is_empty() {
        return None;
    }
    Some(s)
}

pub fn messages(path: &Path) -> Vec<Message> {
    let Some(data) = load(path) else { return vec![] };
    let mut out = Vec::new();
    for m in data.get("messages").and_then(Value::as_array).into_iter().flatten() {
        let role = if is_user(m) {
            Role::User
        } else if is_reply(m) {
            Role::Assistant
        } else {
            continue;
        };
        let raw = text_of(m);
        if role == Role::User && is_injected(&raw) {
            continue;
        }
        let text = display_text(&raw, MESSAGE_LIMIT);
        if !text.is_empty() {
            let at = m.get("timestamp").and_then(Value::as_str).map(str::to_string);
            out.push(Message { role, text, at });
        }
    }
    crate::keep_last(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_chat_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("session-1.json");
        let doc = json!({"sessionId":"g1","lastUpdated":"2026-11-05T09:00:00Z","messages":[
            {"type":"user","content":"Explain the build script"},
            {"type":"gemini","content":"It compiles.","model":"gemini-3-pro"},
            {"type":"info","content":"ignored"},
            {"type":"user","content":[{"text":"thanks"}]}
        ]});
        fs::write(&p, doc.to_string()).unwrap();
        let s = record(&p).unwrap();
        assert_eq!(s.id, "gemini:g1");
        assert_eq!(s.title, "Explain the build script");
        assert_eq!(s.last_prompt, "thanks");
        assert_eq!(s.current_model, "gemini-3-pro");
        assert_eq!(s.updated_at.to_rfc3339(), "2026-11-05T09:00:00+00:00");
        assert_eq!(messages(&p).len(), 3);
    }
}
