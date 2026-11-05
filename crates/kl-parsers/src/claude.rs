//! Claude Code: `~/.claude/projects/<project>/<session>.jsonl`.

use std::path::Path;

use kl_core::{Harness, Message, Permissions, Role, Session};
use serde_json::Value;

use crate::read::{head, json_lines, json_lines_with, tail};
use crate::text::{clean, content_text, display_text, is_injected, is_title_prompt, last_model, slash_command};
use crate::{mtime, HEAD_BYTES, MESSAGES_BYTES, MESSAGE_LIMIT, TAIL_BYTES};

fn is_main_row(row: &Value, kind: &str) -> bool {
    row.get("type").and_then(Value::as_str) == Some(kind)
        && !row.get("isSidechain").and_then(Value::as_bool).unwrap_or(false)
        && !row.get("isMeta").and_then(Value::as_bool).unwrap_or(false)
        && !row.get("isCompactSummary").and_then(Value::as_bool).unwrap_or(false)
}

fn user_text(row: &Value) -> String {
    content_text(row.pointer("/message/content").unwrap_or(&Value::Null))
}

pub fn permissions(text: &str) -> Permissions {
    // Last "permissionMode" wins: it changes mid-session (Shift+Tab).
    let mode = text.rmatch_indices("\"permissionMode\"").next().and_then(|(i, _)| {
        let rest = &text[i + 16..];
        let start = rest.find('"')? + 1;
        let end = rest[start..].find('"')? + start;
        Some(rest[start..end].to_string())
    });
    match mode.as_deref() {
        Some("bypassPermissions") | Some("dontAsk") => Permissions::Skip,
        Some("auto") => Permissions::Auto,
        Some("acceptEdits") => Permissions::Edits,
        Some("plan") => Permissions::Plan,
        Some("default") => Permissions::Ask,
        _ => Permissions::Unknown,
    }
}

pub fn record(path: &Path) -> Option<Session> {
    let head_text = head(path, HEAD_BYTES).ok()?;
    let tail_text = tail(path, TAIL_BYTES).ok()?;
    const NEEDLES: &[&str] = &["\"user\"", "-title\"", "\"cwd\""];
    let rows: Vec<Value> = json_lines_with(&head_text, NEEDLES).collect();
    let tail_rows: Vec<Value> = json_lines_with(&tail_text, NEEDLES).collect();

    let first = rows.iter().find(|r| is_main_row(r, "user") && is_title_prompt(&user_text(r)));
    let str_field = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).map(str::to_string);
    let last_of = |kind: &str, field: &str| {
        // Head then tail, in file order; the last one written wins.
        rows.iter()
            .chain(tail_rows.iter())
            .filter(|r| r.get("type").and_then(Value::as_str) == Some(kind))
            .filter_map(|r| str_field(r, field))
            .next_back()
    };
    let custom = last_of("custom-title", "customTitle");
    let ai = last_of("ai-title", "aiTitle");

    let native_id = first
        .and_then(|r| str_field(r, "sessionId"))
        .or_else(|| rows.iter().find_map(|r| str_field(r, "sessionId")))
        .or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))?;
    let cwd = first.and_then(|r| str_field(r, "cwd")).or_else(|| rows.iter().find_map(|r| str_field(r, "cwd"))).unwrap_or_default();

    let mut s = Session::new(Harness::Claude, native_id, mtime(path)?);
    s.title = custom
        .or(ai)
        .map(|t| clean(&t, 220))
        .filter(|t| !t.is_empty())
        .or_else(|| first.map(|r| clean(&user_text(r), 220)))
        .unwrap_or_default();
    s.last_prompt = tail_rows
        .iter()
        .filter(|r| is_main_row(r, "user"))
        .map(user_text)
        .rfind(|t| !t.trim().is_empty() && !is_injected(t))
        .map(|t| clean(&t, 260))
        .unwrap_or_default();
    s.cwd = cwd;
    s.current_model = last_model(&tail_text);
    s.permissions = permissions(&tail_text);
    s.file = Some(path.to_path_buf());
    if s.title.is_empty() && s.cwd.is_empty() {
        return None; // empty or broken file
    }
    if s.title.is_empty() {
        s.title = "Untitled Claude session".into();
    }
    Some(s)
}

pub fn messages(path: &Path) -> Vec<Message> {
    let Ok(text) = tail(path, MESSAGES_BYTES) else { return vec![] };
    let mut out = Vec::new();
    for row in json_lines(&text) {
        let at = row.get("timestamp").and_then(Value::as_str).map(str::to_string);
        if is_main_row(&row, "user") {
            let raw = user_text(&row);
            let text = match slash_command(&raw) {
                Some(cmd) => cmd,
                None if is_injected(&raw) => continue,
                None => display_text(&raw, MESSAGE_LIMIT),
            };
            if !text.is_empty() {
                out.push(Message { role: Role::User, text, at });
            }
        } else if is_main_row(&row, "assistant") {
            let text = display_text(&user_text(&row), MESSAGE_LIMIT);
            if !text.is_empty() {
                out.push(Message { role: Role::Assistant, text, at });
            }
        }
    }
    crate::keep_last(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn file(rows: &[Value]) -> tempfile::NamedTempFile {
        let mut f = tempfile::Builder::new().suffix(".jsonl").tempfile().unwrap();
        for r in rows {
            writeln!(f, "{r}").unwrap();
        }
        f
    }

    #[test]
    fn record_reads_title_cwd_model_and_mode() {
        let f = file(&[
            json!({"type":"user","sessionId":"s1","cwd":"/work/app","isSidechain":false,"message":{"role":"user","content":"<command-name>/clear</command-name>"}}),
            json!({"type":"user","sessionId":"s1","cwd":"/work/app","isSidechain":false,"message":{"role":"user","content":"Build the lunar dashboard please"}}),
            json!({"type":"assistant","sessionId":"s1","message":{"role":"assistant","model":"claude-opus-5-5","content":[{"type":"text","text":"Sure"}]}}),
            json!({"type":"permission-mode","permissionMode":"acceptEdits","sessionId":"s1"}),
            json!({"type":"user","sessionId":"s1","isSidechain":false,"message":{"role":"user","content":"yes"}}),
        ]);
        let s = record(f.path()).unwrap();
        assert_eq!(s.id, "claude:s1");
        assert_eq!(s.title, "Build the lunar dashboard please");
        assert_eq!(s.cwd, "/work/app");
        assert_eq!(s.current_model, "claude-opus-5-5");
        assert_eq!(s.permissions, Permissions::Edits);
        assert_eq!(s.last_prompt, "yes", "short replies count as the last prompt");
    }

    #[test]
    fn custom_title_beats_ai_title_beats_first_prompt() {
        let f = file(&[
            json!({"type":"user","sessionId":"s2","cwd":"/w","message":{"content":"Refactor the parser module now"}}),
            json!({"type":"ai-title","aiTitle":"Parser refactor","sessionId":"s2"}),
        ]);
        assert_eq!(record(f.path()).unwrap().title, "Parser refactor");
        let f = file(&[
            json!({"type":"user","sessionId":"s2","cwd":"/w","message":{"content":"Refactor the parser module now"}}),
            json!({"type":"ai-title","aiTitle":"Parser refactor","sessionId":"s2"}),
            json!({"type":"custom-title","customTitle":"My parser","sessionId":"s2"}),
        ]);
        assert_eq!(record(f.path()).unwrap().title, "My parser");
    }

    #[test]
    fn messages_hide_tool_output_and_wrappers_but_keep_commands_and_short_replies() {
        // Same fixture as Shed's sessions.test.js, plus the two fixes.
        let f = file(&[
            json!({"type":"user","message":{"role":"user","content":"Build the lunar dashboard please"}}),
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Listing the files first."},{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}),
            json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"Exit code 1"}]}}),
            json!({"type":"user","message":{"role":"user","content":"<local-command-stdout>Set model to opus</local-command-stdout>"}}),
            json!({"type":"user","message":{"role":"user","content":"<command-name>/model</command-name><command-args>opus</command-args>"}}),
            json!({"type":"user","isMeta":true,"message":{"role":"user","content":"Caveat: injected"}}),
            json!({"type":"user","isSidechain":true,"message":{"role":"user","content":"subagent prompt"}}),
            json!({"type":"user","message":{"role":"user","content":"ok"}}),
        ]);
        let got: Vec<_> = messages(f.path()).into_iter().map(|m| (m.role, m.text)).collect();
        assert_eq!(
            got,
            vec![
                (Role::User, "Build the lunar dashboard please".to_string()),
                (Role::Assistant, "Listing the files first.".to_string()),
                (Role::User, "/model opus".to_string()),
                (Role::User, "ok".to_string()),
            ]
        );
    }

    #[test]
    fn empty_file_is_not_a_session() {
        let f = file(&[json!({"type":"queue-operation"})]);
        assert!(record(f.path()).is_none());
    }
}
