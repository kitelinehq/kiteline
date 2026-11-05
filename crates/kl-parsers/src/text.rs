//! Text helpers shared by all transcript readers.
//!
//! Ported from Shed (`server/sessions.js`, MIT, Copyright (c) Shed contributors) with fixes:
//! slash commands are shown as `/cmd args` instead of hidden, and short replies ("yes", "ok")
//! stay in the conversation view (they are only skipped as session titles).

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

static ENV_CTX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<environment_context>.*?</environment_context>").unwrap());
static SYS_REMINDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<system-reminder>.*?</system-reminder>").unwrap());
static MEM_CITE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<oai-mem-citation>.*?</oai-mem-citation>").unwrap());
static ANY_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static TRAILING_WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)[ \t]+$").unwrap());
static BLANK_RUNS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());
static WRAPPER_ROW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*<(command-name|command-message|command-args|local-command-stdout|local-command-stderr|local-command-caveat|system-reminder|bash-input|bash-stdout|bash-stderr|task-notification)>").unwrap()
});
static PREAMBLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(# AGENTS\.md instructions|<environment_context>|<permissions instructions>|<user_instructions>|You are Codex,|Caveat: The messages below)").unwrap()
});
static CMD_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<command-name>\s*(.*?)\s*</command-name>").unwrap());
static CMD_ARGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<command-args>\s*(.*?)\s*</command-args>").unwrap());
static MODEL_FIELD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""model"\s*:\s*"([^"<]{1,100})""#).unwrap());

/// First `limit` characters (not bytes).
pub fn truncate_chars(s: &str, limit: usize) -> String {
    match s.char_indices().nth(limit) {
        Some((i, _)) => s[..i].to_string(),
        None => s.to_string(),
    }
}

/// One-line summary: drops harness blocks and tags, collapses whitespace.
pub fn clean(text: &str, limit: usize) -> String {
    let t = ENV_CTX.replace_all(text, "");
    let t = SYS_REMINDER.replace_all(&t, "");
    let t = ANY_TAG.replace_all(&t, " ");
    let t = SPACES.replace_all(&t, " ");
    truncate_chars(t.trim(), limit)
}

/// Text for the conversation view: keeps line breaks (Markdown survives), drops harness-injected blocks.
pub fn display_text(text: &str, limit: usize) -> String {
    let t = ENV_CTX.replace_all(text, "");
    let t = SYS_REMINDER.replace_all(&t, "");
    let t = MEM_CITE.replace_all(&t, "");
    let t = t.replace("\r\n", "\n").replace('\r', "\n");
    let t = TRAILING_WS.replace_all(&t, "");
    let t = BLANK_RUNS.replace_all(&t, "\n\n");
    truncate_chars(t.trim(), limit)
}

/// Text of a message `content` field: a string, or an array of blocks. Tool results, tool calls,
/// thinking and images are not text a person wrote or reads.
pub fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|c| match c {
                Value::String(s) => Some(s.as_str()),
                Value::Object(o) => {
                    let kind = o.get("type").and_then(Value::as_str).unwrap_or("");
                    if matches!(kind, "tool_result" | "tool_use" | "thinking" | "redacted_thinking" | "image") {
                        return None;
                    }
                    o.get("text").and_then(Value::as_str).or_else(|| o.get("content").and_then(Value::as_str))
                }
                _ => None,
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

/// `/model opus` for a Claude slash-command row, else `None`.
pub fn slash_command(text: &str) -> Option<String> {
    let name = CMD_NAME.captures(text)?.get(1)?.as_str().trim();
    if name.is_empty() {
        return None;
    }
    let name = if name.starts_with('/') { name.to_string() } else { format!("/{name}") };
    let args = CMD_ARGS.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().trim()).unwrap_or("");
    Some(if args.is_empty() { name } else { format!("{name} {args}") })
}

/// A row the agent CLI wrote itself (command output, reminders, notifications, preambles):
/// never shown as a user message.
pub fn is_injected(text: &str) -> bool {
    if WRAPPER_ROW.is_match(text) {
        return true;
    }
    PREAMBLE.is_match(&clean(text, 1000))
}

/// Good enough to be a session title: not injected and longer than a short reply.
pub fn is_title_prompt(text: &str) -> bool {
    !is_injected(text) && clean(text, 1000).chars().count() > 8
}

/// Last `"model": "…"` in a chunk of transcript.
pub fn last_model(text: &str) -> String {
    MODEL_FIELD.captures_iter(text).last().map(|c| c[1].to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clean_drops_tags_and_env_context() {
        assert_eq!(clean("<environment_context>cwd</environment_context>  Fix   the <b>bug</b>\n", 100), "Fix the bug");
        assert_eq!(clean("héllo wörld", 3), "hél");
    }

    #[test]
    fn display_text_keeps_markdown_lines() {
        let t = display_text("# Title\r\n\r\n\r\n\r\n- a  \n- b<system-reminder>x</system-reminder>", 1000);
        assert_eq!(t, "# Title\n\n- a\n- b");
    }

    #[test]
    fn content_text_skips_tools_and_thinking() {
        let c = json!([{"type":"thinking","thinking":"hmm"},{"type":"text","text":"Hi"},{"type":"tool_use","name":"Bash"},{"type":"tool_result","content":"out"},"raw"]);
        assert_eq!(content_text(&c), "Hi\n\nraw");
        assert_eq!(content_text(&json!("plain")), "plain");
        assert_eq!(content_text(&json!(null)), "");
    }

    #[test]
    fn slash_commands_are_rendered() {
        let row = "<command-message>model</command-message>\n<command-name>/model</command-name>\n<command-args>opus</command-args>";
        assert_eq!(slash_command(row).as_deref(), Some("/model opus"));
        assert_eq!(slash_command("<command-name>clear</command-name>").as_deref(), Some("/clear"));
        assert_eq!(slash_command("just text"), None);
    }

    #[test]
    fn injected_rows_and_titles() {
        assert!(is_injected("<local-command-stdout>Set model</local-command-stdout>"));
        assert!(is_injected("# AGENTS.md instructions for /x"));
        assert!(!is_injected("yes"));
        assert!(!is_title_prompt("yes"));
        assert!(is_title_prompt("Build the lunar dashboard"));
    }

    #[test]
    fn last_model_picks_latest() {
        assert_eq!(last_model(r#"{"model":"a"} {"model": "claude-opus-5-5"}"#), "claude-opus-5-5");
        assert_eq!(last_model("{}"), "");
    }
}
