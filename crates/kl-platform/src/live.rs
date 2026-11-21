//! Live state: which sessions an agent process is running and whether it is working or asking.
//!
//! Signals, best first:
//! 1. Claude's own `~/.claude/sessions/<pid>.json` (`sessionId`, `status: busy|waiting|idle`).
//! 2. An agent process holding the transcript open (Codex/Pi; Codex turn state from the transcript).
//! 3. An agent process whose cwd equals the session cwd, started before the session's last write
//!    (Codex in a terminal writes through a helper, so (2) often misses it).
//!
//! Phase 2 adds hooks/app-server events and screen reading; this module stays the fallback.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use kl_core::{Harness, LiveState, Paths, Session};
use serde::Deserialize;

use crate::proc::AgentProc;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeLive {
    pub pid: i32,
    pub session_id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub status_updated_at: i64,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub name: String,
}

/// One snapshot of the host, taken once per scan.
#[derive(Debug, Default, Clone)]
pub struct LiveProbe {
    pub agents: Vec<AgentProc>,
    /// Claude session id → live record (only for live pids).
    pub claude: HashMap<String, ClaudeLive>,
    /// Open transcript path → pid.
    pub open: HashMap<PathBuf, i32>,
}

pub fn read_claude_sessions(dir: &Path, alive: impl Fn(i32) -> bool) -> HashMap<String, ClaudeLive> {
    let mut out = HashMap::new();
    let Ok(entries) = fs::read_dir(dir) else { return out };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = fs::read(&p) else { continue };
        let Ok(rec) = serde_json::from_slice::<ClaudeLive>(&bytes) else { continue };
        if !rec.session_id.is_empty() && alive(rec.pid) {
            out.insert(rec.session_id.clone(), rec);
        }
    }
    out
}

impl LiveProbe {
    pub fn collect(paths: &Paths) -> Self {
        let mut agents = crate::agent_processes();
        // npm wrappers spawn the native binary: keep the top-most process of each agent tree.
        let ids: HashMap<i32, Harness> = agents.iter().map(|a| (a.info.pid, a.harness)).collect();
        agents.retain(|a| ids.get(&a.info.ppid) != Some(&a.harness));
        let claude = read_claude_sessions(&paths.claude_sessions(), crate::pid_alive);
        let mut open = HashMap::new();
        for a in &agents {
            if a.harness == Harness::Claude || a.harness == Harness::Opencode {
                continue; // Claude has its own record; OpenCode has no transcript file.
            }
            for f in crate::open_files(a.info.pid) {
                let ext = f.extension().and_then(|x| x.to_str());
                if matches!(ext, Some("jsonl" | "json")) {
                    open.insert(f, a.info.pid);
                }
            }
        }
        LiveProbe { agents, claude, open }
    }

    fn agent(&self, pid: i32) -> Option<&AgentProc> {
        self.agents.iter().find(|a| a.info.pid == pid)
    }
}

fn claude_state(status: &str) -> LiveState {
    match status {
        "waiting" => LiveState::Asking,
        "busy" => LiveState::Working,
        _ => LiveState::Open,
    }
}

fn recent_state(s: &Session) -> LiveState {
    let age = chrono::Utc::now().signed_duration_since(s.updated_at);
    if age.num_seconds() < 90 {
        LiveState::Working
    } else {
        LiveState::Open
    }
}

/// State from the transcript file, and whether it is exact (Codex writes turn events; for the others it is a
/// guess from how recently the file changed).
fn file_state(s: &Session) -> (LiveState, bool) {
    match (s.harness, &s.file) {
        (Harness::Codex, Some(f)) => (kl_parsers::codex::work_state(f), true),
        _ => (recent_state(s), false),
    }
}

fn same_dir(a: &Path, b: &str) -> bool {
    if b.is_empty() {
        return false;
    }
    let b = Path::new(b);
    a == b || a.canonicalize().ok().zip(b.canonicalize().ok()).is_some_and(|(x, y)| x == y)
}

/// Live Claude sessions with no transcript yet (started, nothing sent): add them so the phone can
/// see and message them. Their transcript replaces the entry once it exists.
pub fn add_new_live_sessions(sessions: &mut Vec<Session>, probe: &LiveProbe) {
    for rec in probe.claude.values() {
        if sessions.iter().any(|s| s.harness == Harness::Claude && s.native_id == rec.session_id) {
            continue;
        }
        let at = chrono::DateTime::from_timestamp_millis(rec.status_updated_at).unwrap_or_else(chrono::Utc::now);
        let mut s = Session::new(Harness::Claude, rec.session_id.clone(), at);
        s.title = if rec.name.is_empty() { "New session".into() } else { rec.name.clone() };
        s.cwd = rec.cwd.clone();
        sessions.push(s);
    }
}

/// Set `live_state`, `tty` and `pid` on each session. `sessions` may be in any order.
pub fn apply_live_state(sessions: &mut [Session], probe: &LiveProbe) {
    let mut order: Vec<usize> = (0..sessions.len()).collect();
    order.sort_by(|&a, &b| sessions[b].updated_at.cmp(&sessions[a].updated_at));
    let mut used: HashSet<i32> = HashSet::new();

    // Pass 1: exact signals.
    for &i in &order {
        let s = &mut sessions[i];
        s.live_state = LiveState::History;
        s.tty.clear();
        s.pid = None;
        s.pid_start = None;
        s.live_exact = false;
        if s.harness == Harness::Claude {
            if let Some(rec) = probe.claude.get(&s.native_id) {
                s.live_state = claude_state(&rec.status);
                s.live_exact = true;
                s.pid = Some(rec.pid);
                s.pid_start = probe.agent(rec.pid).map(|a| a.info.start);
                s.tty = probe.agent(rec.pid).map(|a| a.info.tty.clone()).unwrap_or_default();
                used.insert(rec.pid);
                continue;
            }
        }
        if let Some(&pid) = s.file.as_ref().and_then(|f| probe.open.get(f)) {
            if probe.agent(pid).is_some_and(|a| a.harness == s.harness) {
                (s.live_state, s.live_exact) = file_state(s);
                s.pid = Some(pid);
                s.pid_start = probe.agent(pid).map(|a| a.info.start);
                s.tty = probe.agent(pid).map(|a| a.info.tty.clone()).unwrap_or_default();
                used.insert(pid);
            }
        }
    }
    // Pass 2: cwd match for agent processes not yet tied to a session; newest session wins.
    for &i in &order {
        let s = &mut sessions[i];
        if s.live_state != LiveState::History {
            continue;
        }
        let candidate = probe.agents.iter().find(|a| {
            a.harness == s.harness
                && !used.contains(&a.info.pid)
                && a.info.cwd.as_deref().is_some_and(|c| same_dir(c, &s.cwd))
                && s.updated_at.timestamp() + 5 >= a.info.start as i64
                // A Claude with a sessions record is already placed; don't guess for it.
                && !(a.harness == Harness::Claude && probe.claude.values().any(|r| r.pid == a.info.pid))
        });
        if let Some(a) = candidate {
            (s.live_state, s.live_exact) = file_state(s);
            s.pid = Some(a.info.pid);
            s.pid_start = Some(a.info.start);
            s.tty = a.info.tty.clone();
            used.insert(a.info.pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc::ProcInfo;
    use chrono::{Duration, Utc};

    fn agent(pid: i32, h: Harness, cwd: &str, start: i64, tty: &str) -> AgentProc {
        AgentProc { harness: h, info: ProcInfo { pid, cwd: Some(cwd.into()), start: start as u64, tty: tty.into(), ..Default::default() } }
    }

    fn session(h: Harness, id: &str, cwd: &str, age_secs: i64) -> Session {
        let mut s = Session::new(h, id, Utc::now() - Duration::seconds(age_secs));
        s.cwd = cwd.into();
        s.file = Some(format!("/t/{id}.jsonl").into());
        s
    }

    #[test]
    fn claude_record_maps_status() {
        let mut probe = LiveProbe { agents: vec![agent(10, Harness::Claude, "/w", 0, "ttys001")], ..Default::default() };
        probe.claude.insert(
            "c1".into(),
            ClaudeLive {
                pid: 10,
                session_id: "c1".into(),
                status: "waiting".into(),
                status_updated_at: 0,
                cwd: String::new(),
                name: String::new(),
            },
        );
        let mut s = vec![session(Harness::Claude, "c1", "/w", 5), session(Harness::Claude, "c2", "/w", 1)];
        apply_live_state(&mut s, &probe);
        assert_eq!(s[0].live_state, LiveState::Asking);
        assert!(s[0].live_exact, "from Claude's own record");
        assert_eq!(s[0].tty, "ttys001");
        assert_eq!(s[1].live_state, LiveState::History, "pid already placed by its record is not guessed again");
        // The same Claude without its record: placed by cwd, its state a guess from file activity.
        let probe = LiveProbe { agents: vec![agent(11, Harness::Claude, "/w", 0, "ttys002")], ..Default::default() };
        let mut s = vec![session(Harness::Claude, "c3", "/w", 5)];
        apply_live_state(&mut s, &probe);
        assert_eq!(s[0].live_state, LiveState::Working);
        assert!(!s[0].live_exact, "a guess: no 'finished' notification for it");
    }

    #[test]
    fn cwd_fallback_picks_newest_session_started_after_process() {
        let now = Utc::now().timestamp();
        let probe = LiveProbe { agents: vec![agent(20, Harness::Pi, "/w/api", now - 600, "pts/1")], ..Default::default() };
        let mut s = vec![
            session(Harness::Pi, "old", "/w/api", 3600), // before the process started
            session(Harness::Pi, "new", "/w/api", 300),
            session(Harness::Pi, "other", "/w/web", 10),
        ];
        apply_live_state(&mut s, &probe);
        let state = |id: &str| s.iter().find(|x| x.native_id == id).unwrap().live_state;
        assert_eq!(state("new"), LiveState::Open);
        assert_eq!(state("old"), LiveState::History);
        assert_eq!(state("other"), LiveState::History);
    }

    #[test]
    fn open_transcript_wins_over_cwd() {
        let now = Utc::now().timestamp();
        let mut probe = LiveProbe { agents: vec![agent(30, Harness::Pi, "/w", now - 60, "pts/2")], ..Default::default() };
        probe.open.insert("/t/a.jsonl".into(), 30);
        let mut s = vec![session(Harness::Pi, "a", "/w", 30), session(Harness::Pi, "b", "/w", 1)];
        apply_live_state(&mut s, &probe);
        assert_eq!(s[0].live_state, LiveState::Working, "recent write = working");
        assert_eq!(s[1].live_state, LiveState::History);
    }

    #[test]
    fn new_claude_session_without_transcript_is_listed() {
        let mut probe = LiveProbe { agents: vec![agent(40, Harness::Claude, "/w", 0, "ttys009")], ..Default::default() };
        let rec = ClaudeLive {
            pid: 40,
            session_id: "fresh".into(),
            status: "idle".into(),
            status_updated_at: 0,
            cwd: "/w".into(),
            name: String::new(),
        };
        probe.claude.insert("fresh".into(), rec);
        let mut s = vec![session(Harness::Claude, "old", "/w", 500)];
        add_new_live_sessions(&mut s, &probe);
        add_new_live_sessions(&mut s, &probe);
        assert_eq!(s.len(), 2, "added once");
        apply_live_state(&mut s, &probe);
        let fresh = s.iter().find(|x| x.native_id == "fresh").unwrap();
        assert_eq!((fresh.live_state, fresh.tty.as_str(), fresh.title.as_str()), (LiveState::Open, "ttys009", "New session"));
    }

    #[test]
    fn reads_claude_session_files() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("111.json"), r#"{"pid":111,"sessionId":"s1","status":"busy","extra":1}"#).unwrap();
        fs::write(d.path().join("222.json"), r#"{"pid":222,"sessionId":"s2","status":"idle"}"#).unwrap();
        fs::write(d.path().join("bad.json"), "{").unwrap();
        let m = read_claude_sessions(d.path(), |pid| pid == 111);
        assert_eq!(m.len(), 1);
        assert_eq!(m["s1"].status, "busy");
    }
}
