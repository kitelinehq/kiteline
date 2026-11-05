//! Pi: `~/.pi/agent/sessions/<project>/<ts>_<uuid>.jsonl`.

use std::path::Path;
use std::sync::LazyLock;

use kl_core::{Harness, Message, Role, Session};
use regex::Regex;
use serde_json::Value;

use crate::read::{head, json_lines, tail};
use crate::text::{clean, content_text, display_text, is_injected, is_title_prompt, last_model};
use crate::{mtime, HEAD_BYTES, MESSAGES_BYTES, MESSAGE_LIMIT, TAIL_BYTES};

static FILE_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9a-f]{8}-[0-9a-f-]{27,}").unwrap());

fn message(row: &Value) -> Option<(&str, String)> {
    if row.get("type").and_then(Value::as_str) != Some("message") {
        return None;
    }
    let m = row.get("message")?;
    Some((m.get("role").and_then(Value::as_str)?, content_text(m.get("content").unwrap_or(&Value::Null))))
}

pub fn record(path: &Path) -> Option<Session> {
    let head_text = head(path, HEAD_BYTES).ok()?;
    let rows: Vec<Value> = json_lines(&head_text).collect();
    let meta = rows.iter().find(|r| r.get("type").and_then(Value::as_str) == Some("session"));
    let id = meta
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| FILE_ID.find(&path.file_stem()?.to_string_lossy()).map(|m| m.as_str().to_string()))?;
    let first = rows.iter().filter_map(message).filter(|(r, _)| *r == "user").map(|(_, t)| t).find(|t| is_title_prompt(t));
    let tail_text = tail(path, TAIL_BYTES).ok()?;
    let last = json_lines(&tail_text)
        .filter_map(|r| message(&r).filter(|(role, _)| *role == "user").map(|(_, t)| t))
        .filter(|t| !t.trim().is_empty() && !is_injected(t))
        .last();
    let mut s = Session::new(Harness::Pi, id, mtime(path)?);
    s.title = first.map(|t| clean(&t, 220)).unwrap_or_else(|| "Untitled Pi session".into());
    s.last_prompt = last.map(|t| clean(&t, 260)).unwrap_or_default();
    s.cwd = meta.and_then(|m| m.get("cwd")).and_then(Value::as_str).unwrap_or_default().to_string();
    s.current_model = last_model(&tail_text);
    s.file = Some(path.to_path_buf());
    Some(s)
}

pub fn messages(path: &Path) -> Vec<Message> {
    let Ok(text) = tail(path, MESSAGES_BYTES) else { return vec![] };
    let mut out = Vec::new();
    for row in json_lines(&text) {
        let Some((role, raw)) = message(&row) else { continue };
        let role = match role {
            "user" if !is_injected(&raw) => Role::User,
            "assistant" => Role::Assistant,
            _ => continue,
        };
        let text = display_text(&raw, MESSAGE_LIMIT);
        if !text.is_empty() {
            out.push(Message { role, text, at: row.get("timestamp").and_then(Value::as_str).map(str::to_string) });
        }
    }
    crate::keep_last(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    #[test]
    fn reads_session() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("2026-11-05T10-00-00_0b1c2d3e-aaaa-bbbb-cccc-ddddeeeeffff.jsonl");
        let mut f = std::fs::File::create(&p).unwrap();
        for r in [
            json!({"type":"session","id":"pi-1","cwd":"/work/pi"}),
            json!({"type":"message","message":{"role":"user","content":[{"type":"text","text":"Write a haiku about Rust"}]}}),
            json!({"type":"message","message":{"role":"assistant","model":"claude-sonnet-5-5","content":[{"type":"text","text":"Borrow checker sighs"}]}}),
        ] {
            writeln!(f, "{r}").unwrap();
        }
        let s = record(&p).unwrap();
        assert_eq!(s.id, "pi:pi-1");
        assert_eq!(s.title, "Write a haiku about Rust");
        assert_eq!(s.cwd, "/work/pi");
        assert_eq!(s.current_model, "claude-sonnet-5-5");
        assert_eq!(messages(&p).len(), 2);
    }
}
