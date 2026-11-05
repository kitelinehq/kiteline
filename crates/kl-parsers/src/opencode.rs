//! OpenCode keeps sessions in its own store; ask its CLI (`opencode session list`, `opencode export`).

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeZone, Utc};
use kl_core::{Harness, Message, Role, Session};
use serde_json::Value;

use crate::text::{clean, content_text, display_text};
use crate::MESSAGE_LIMIT;

/// Run a command with a timeout; returns stdout on exit status 0.
pub fn run(program: &str, args: &[&str], timeout: Duration, max_bytes: usize) -> Option<String> {
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout).take(max_bytes as u64).read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().ok()?;
                return status.success().then(|| String::from_utf8_lossy(&out).into_owned());
            }
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn time_of(v: Option<&Value>) -> Option<DateTime<Utc>> {
    match v? {
        Value::Number(n) => Utc.timestamp_millis_opt(n.as_i64()?).single(),
        Value::String(s) => DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Utc)),
        _ => None,
    }
}

pub fn parse_list(json: &str) -> Vec<Session> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    let rows = v.as_array().cloned().or_else(|| v.get("sessions").and_then(Value::as_array).cloned()).unwrap_or_default();
    rows.iter()
        .filter_map(|row| {
            let id = row.get("id").or_else(|| row.get("sessionId")).and_then(Value::as_str)?;
            let updated = time_of(row.pointer("/time/updated"))
                .or_else(|| time_of(row.get("updatedAt")))
                .or_else(|| time_of(row.get("updated")))
                .unwrap_or_else(Utc::now);
            let mut s = Session::new(Harness::Opencode, id, updated);
            let title = row.get("title").or_else(|| row.get("name")).and_then(Value::as_str).unwrap_or("");
            s.title = Some(clean(title, 220)).filter(|t| !t.is_empty()).unwrap_or_else(|| "Untitled OpenCode session".into());
            s.cwd = row.get("directory").or_else(|| row.get("cwd")).and_then(Value::as_str).unwrap_or_default().to_string();
            Some(s)
        })
        .collect()
}

pub fn list() -> Vec<Session> {
    run("opencode", &["session", "list", "--format", "json"], Duration::from_secs(5), 4 << 20).map(|o| parse_list(&o)).unwrap_or_default()
}

pub fn parse_export(json: &str) -> Vec<Message> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    let mut out = Vec::new();
    for m in v.get("messages").and_then(Value::as_array).into_iter().flatten() {
        let role = m.get("role").or_else(|| m.pointer("/info/role")).and_then(Value::as_str).unwrap_or("assistant");
        let role = if role == "user" { Role::User } else { Role::Assistant };
        let raw =
            ["content", "text", "parts"].iter().filter_map(|k| m.get(*k)).map(content_text).find(|t| !t.is_empty()).unwrap_or_default();
        let text = display_text(&raw, MESSAGE_LIMIT);
        if !text.is_empty() {
            let at = m.get("timestamp").or_else(|| m.pointer("/time/created")).map(|t| t.to_string().trim_matches('"').to_string());
            out.push(Message { role, text, at });
        }
    }
    crate::keep_last(out)
}

pub fn messages(native_id: &str) -> Vec<Message> {
    run("opencode", &["export", native_id], Duration::from_secs(5), 6 << 20).map(|o| parse_export(&o)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_list_and_export() {
        let list = r#"[{"id":"ses_1","title":"Fix CI","directory":"/w/ci","time":{"updated":1793900000000}}]"#;
        let s = &parse_list(list)[0];
        assert_eq!(s.id, "opencode:ses_1");
        assert_eq!(s.cwd, "/w/ci");
        assert_eq!(s.updated_at.timestamp_millis(), 1793900000000);
        let export =
            r#"{"messages":[{"info":{"role":"user"},"parts":[{"type":"text","text":"why red?"}]},{"role":"assistant","content":"lint"}]}"#;
        let m = parse_export(export);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].role, Role::User);
        assert_eq!(m[0].text, "why red?");
    }

    #[test]
    fn run_times_out() {
        let t = Instant::now();
        assert!(run("sleep", &["5"], Duration::from_millis(200), 1024).is_none());
        assert!(t.elapsed() < Duration::from_secs(2));
        assert_eq!(run("echo", &["hi"], Duration::from_secs(2), 1024).as_deref(), Some("hi\n"));
    }
}
