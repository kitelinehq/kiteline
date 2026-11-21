//! Session and message types shared by parsers, platform probes and the server.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// A coding-agent CLI that Kiteline understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    Claude,
    Codex,
    Gemini,
    Pi,
    Opencode,
}

impl Harness {
    pub const ALL: [Harness; 5] = [Harness::Claude, Harness::Codex, Harness::Gemini, Harness::Pi, Harness::Opencode];

    pub fn as_str(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Codex => "codex",
            Harness::Gemini => "gemini",
            Harness::Pi => "pi",
            Harness::Opencode => "opencode",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Harness::Claude => "Claude Code",
            Harness::Codex => "Codex",
            Harness::Gemini => "Gemini CLI",
            Harness::Pi => "Pi",
            Harness::Opencode => "OpenCode",
        }
    }
}

impl fmt::Display for Harness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Harness {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Harness::ALL.into_iter().find(|h| h.as_str() == s).ok_or_else(|| format!("unknown harness: {s}"))
    }
}

/// How alive a session is right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LiveState {
    /// Transcript only; no agent process holds it.
    #[default]
    History,
    /// An agent process is running this session and is idle.
    Open,
    /// Mid-turn.
    Working,
    /// Waiting on the person (approval, question, menu).
    Asking,
}

/// How freely the agent acts, as last recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Permissions {
    #[default]
    Unknown,
    /// Never asks (bypass / danger-full-access).
    Skip,
    Auto,
    /// Accepts edits, asks for the rest.
    Edits,
    Plan,
    /// Asks first.
    Ask,
}

/// One agent session, discovered from its transcript and enriched with live state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    /// `<harness>:<native id>`, stable across restarts.
    pub id: String,
    pub harness: Harness,
    pub title: String,
    pub last_prompt: String,
    pub cwd: String,
    pub current_model: String,
    pub permissions: Permissions,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub live_state: LiveState,
    /// Controlling terminal of the live agent process (e.g. `ttys004`, `pts/3`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tty: String,
    /// Agent's own session id. Not sent to the phone.
    #[serde(skip)]
    pub native_id: String,
    /// Transcript path on this host. Not sent to the phone.
    #[serde(skip)]
    pub file: Option<PathBuf>,
    /// Live agent process, when known. Not sent to the phone.
    #[serde(skip)]
    pub pid: Option<i32>,
    /// Start time of `pid`: `(pid, pid_start)` is the process identity (pids get reused).
    #[serde(skip)]
    pub pid_start: Option<u64>,
    /// `live_state` comes from the agent itself (Claude's session record, Codex's rollout events), not from
    /// how recently the transcript was written. Not sent to the phone.
    #[serde(skip)]
    pub live_exact: bool,
}

impl Session {
    pub fn new(harness: Harness, native_id: impl Into<String>, updated_at: DateTime<Utc>) -> Self {
        let native_id = native_id.into();
        Session {
            id: format!("{}:{}", harness.as_str(), native_id),
            harness,
            title: String::new(),
            last_prompt: String::new(),
            cwd: String::new(),
            current_model: String::new(),
            permissions: Permissions::Unknown,
            updated_at,
            live_state: LiveState::History,
            tty: String::new(),
            native_id,
            file: None,
            pid: None,
            pid_start: None,
            live_exact: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// One message in a conversation view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_json_hides_host_only_fields() {
        let mut s = Session::new(Harness::Claude, "abc", Utc::now());
        s.file = Some("/secret/path.jsonl".into());
        s.pid = Some(42);
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"id\":\"claude:abc\""));
        assert!(!json.contains("secret"));
        assert!(!json.contains("nativeId"));
        assert!(!json.contains("\"pid\""));
        assert!(json.contains("\"liveState\":\"history\""));
    }

    #[test]
    fn harness_round_trip() {
        for h in Harness::ALL {
            assert_eq!(h.as_str().parse::<Harness>().unwrap(), h);
        }
        assert!("vim".parse::<Harness>().is_err());
    }
}
