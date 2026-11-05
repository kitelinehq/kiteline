//! Codex CLI: `~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl`.

use std::path::Path;
use std::sync::LazyLock;

use kl_core::{Harness, LiveState, Message, Permissions, Role, Session};
use regex::Regex;
use serde_json::Value;

use crate::read::{head, json_lines, json_lines_with, tail};
use crate::text::{clean, content_text, display_text, is_injected, is_title_prompt, last_model};
use crate::{mtime, HEAD_BYTES, MESSAGES_BYTES, MESSAGE_LIMIT, TAIL_BYTES};

static FILE_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\.jsonl$").unwrap());
static APPROVAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""approval_policy"\s*:\s*"([\w-]+)""#).unwrap());
static SANDBOX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""sandbox_policy"\s*:\s*(?:\{\s*"type"\s*:\s*)?"([\w-]+)""#).unwrap());

fn message(row: &Value) -> Option<(&str, String)> {
    if row.get("type").and_then(Value::as_str) != Some("response_item") {
        return None;
    }
    let p = row.get("payload")?;
    if p.get("type").and_then(Value::as_str) != Some("message") {
        return None;
    }
    let role = p.get("role").and_then(Value::as_str)?;
    Some((role, content_text(p.get("content").unwrap_or(&Value::Null))))
}

pub fn permissions(text: &str) -> Permissions {
    let Some(approval) = APPROVAL.captures_iter(text).last().map(|c| c[1].to_string()) else {
        return Permissions::Unknown;
    };
    let sandbox = SANDBOX.captures_iter(text).last().map(|c| c[1].to_string()).unwrap_or_default();
    if approval == "never" && sandbox == "danger-full-access" {
        Permissions::Skip
    } else {
        Permissions::Ask
    }
}

pub fn native_id(path: &Path) -> Option<String> {
    FILE_ID.captures(&path.to_string_lossy()).map(|c| c[1].to_string())
}

pub fn record(path: &Path) -> Option<Session> {
    let head_text = head(path, HEAD_BYTES).ok()?;
    let rows: Vec<Value> = json_lines_with(&head_text, &["session_meta", "\"user\""]).collect();
    let meta = rows.iter().find(|r| r.get("type").and_then(Value::as_str) == Some("session_meta")).and_then(|r| r.get("payload"));
    let meta_str = |k: &str| meta.and_then(|m| m.get(k)).and_then(Value::as_str).map(str::to_string);
    let id = native_id(path).or_else(|| meta_str("id")).or_else(|| meta_str("session_id"))?;
    let cwd = meta_str("cwd").unwrap_or_default();

    let prompts: Vec<String> =
        rows.iter().filter_map(message).filter(|(r, _)| *r == "user").map(|(_, t)| t).filter(|t| is_title_prompt(t)).collect();
    let tail_text = tail(path, TAIL_BYTES).ok()?;
    let last = tail_text
        .lines()
        .rev()
        .filter(|l| l.contains("\"user\""))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|r| message(&r).filter(|(role, _)| *role == "user").map(|(_, t)| t))
        .find(|t| !t.trim().is_empty() && !is_injected(t));

    let mut s = Session::new(Harness::Codex, id, mtime(path)?);
    s.title = prompts.iter().find(|t| !t.contains("AGENTS.md")).or(prompts.first()).map(|t| clean(t, 220)).unwrap_or_default();
    if s.title.is_empty() {
        s.title = Path::new(&cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    }
    if s.title.is_empty() {
        s.title = "Untitled Codex session".into();
    }
    s.last_prompt = last.map(|t| clean(&t, 260)).unwrap_or_default();
    s.cwd = cwd;
    s.current_model = last_model(&tail_text);
    s.permissions = permissions(&tail_text);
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

/// Working when the last turn event in the tail is `task_started` (Codex writes `task_complete`
/// or `turn_aborted` when a turn ends).
pub fn work_state(path: &Path) -> LiveState {
    let Ok(text) = tail(path, TAIL_BYTES) else { return LiveState::Open };
    let mut last = "";
    for line in text.lines() {
        if !(line.contains("task_started") || line.contains("task_complete") || line.contains("turn_aborted")) {
            continue;
        }
        if let Ok(row) = serde_json::from_str::<Value>(line) {
            if row.get("type").and_then(Value::as_str) == Some("event_msg") {
                match row.pointer("/payload/type").and_then(Value::as_str) {
                    Some("task_started") => last = "started",
                    Some("task_complete") | Some("turn_aborted") => last = "ended",
                    _ => {}
                }
            }
        }
    }
    if last == "started" {
        LiveState::Working
    } else {
        LiveState::Open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    const ID: &str = "019a0c3e-1111-7222-8333-444455556666";

    fn file(rows: &[Value]) -> (tempfile::TempDir, std::path::PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(format!("rollout-2026-11-05T10-00-00-{ID}.jsonl"));
        let mut f = std::fs::File::create(&p).unwrap();
        for r in rows {
            writeln!(f, "{r}").unwrap();
        }
        (d, p)
    }

    fn msg(role: &str, text: &str) -> Value {
        let kind = if role == "assistant" { "output_text" } else { "input_text" };
        json!({"type":"response_item","timestamp":"2026-11-05T10:00:01Z","payload":{"type":"message","role":role,"content":[{"type":kind,"text":text}]}})
    }

    #[test]
    fn record_skips_preambles_and_reads_policy() {
        let (_d, p) = file(&[
            json!({"type":"session_meta","payload":{"id":ID,"cwd":"/work/api"}}),
            msg("developer", "<permissions instructions>…"),
            msg("user", "# AGENTS.md instructions for /work/api\n\nbe nice"),
            msg("user", "<environment_context><cwd>/work/api</cwd></environment_context>"),
            msg("user", "Add rate limiting to the login endpoint"),
            json!({"type":"turn_context","payload":{"model":"gpt-5.5-codex","approval_policy":"never","sandbox_policy":{"type":"danger-full-access"}}}),
            msg("assistant", "Done."),
        ]);
        let s = record(&p).unwrap();
        assert_eq!(s.id, format!("codex:{ID}"));
        assert_eq!(s.title, "Add rate limiting to the login endpoint");
        assert_eq!(s.cwd, "/work/api");
        assert_eq!(s.current_model, "gpt-5.5-codex");
        assert_eq!(s.permissions, Permissions::Skip);
        let m = messages(&p);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].text, "Add rate limiting to the login endpoint");
        assert_eq!(m[1].role, Role::Assistant);
    }

    #[test]
    fn work_state_follows_last_turn_event() {
        let started = json!({"type":"event_msg","payload":{"type":"task_started"}});
        let done = json!({"type":"event_msg","payload":{"type":"task_complete"}});
        let (_d, p) = file(std::slice::from_ref(&started));
        assert_eq!(work_state(&p), LiveState::Working);
        let (_d, p) = file(&[started, done]);
        assert_eq!(work_state(&p), LiveState::Open);
    }

    #[test]
    fn ask_policy() {
        assert_eq!(permissions(r#""approval_policy":"on-request","sandbox_policy":{"type":"workspace-write"}"#), Permissions::Ask);
        assert_eq!(permissions("{}"), Permissions::Unknown);
    }
}
