//! Read coding-agent transcripts into [`kl_core::Session`]s and [`kl_core::Message`]s.
//!
//! Each agent already writes its own transcript; Kiteline only reads them. Parsing reads the first
//! 256 KB (title, cwd) and the last 128 KB (last prompt, model, mode) of each file and is cached by
//! `(mtime, size)`, so rescans of hundreds of transcripts are cheap.

pub mod claude;
pub mod codex;
pub mod gemini;
pub mod opencode;
pub mod pi;
pub mod read;
pub mod text;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use kl_core::{Harness, Message, Paths, Session};

pub(crate) const HEAD_BYTES: u64 = 256 * 1024;
pub(crate) const TAIL_BYTES: u64 = 128 * 1024;
pub(crate) const MESSAGES_BYTES: u64 = 2 * 1024 * 1024;
pub(crate) const MESSAGE_LIMIT: usize = 12_000;
/// Messages returned for a conversation view.
pub const MESSAGES_KEPT: usize = 60;

pub(crate) fn mtime(path: &Path) -> Option<DateTime<Utc>> {
    fs::metadata(path).ok()?.modified().ok().map(DateTime::<Utc>::from)
}

pub(crate) fn keep_last(mut v: Vec<Message>) -> Vec<Message> {
    if v.len() > MESSAGES_KEPT {
        v.drain(..v.len() - MESSAGES_KEPT);
    }
    v
}

/// Files under `dir` (depth-limited) accepted by `accept`.
fn walk(dir: &Path, max_depth: usize, accept: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
    fn go(dir: &Path, depth: usize, max: usize, accept: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
        if depth > max {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let p = e.path();
            if ft.is_dir() {
                go(&p, depth + 1, max, accept, out);
            } else if ft.is_file() && accept(&p) {
                out.push(p);
            }
        }
    }
    go(dir, 0, max_depth, accept, out);
}

fn ext_is(p: &Path, ext: &str) -> bool {
    p.extension().and_then(|e| e.to_str()) == Some(ext)
}

/// Transcript files for one harness.
pub fn transcript_files(paths: &Paths, harness: Harness) -> Vec<PathBuf> {
    let mut out = Vec::new();
    match harness {
        Harness::Claude => {
            walk(&paths.claude_projects(), 3, &|p| ext_is(p, "jsonl") && !p.components().any(|c| c.as_os_str() == "subagents"), &mut out)
        }
        Harness::Codex => walk(&paths.codex_sessions(), 5, &|p| ext_is(p, "jsonl"), &mut out),
        Harness::Gemini => walk(
            &paths.gemini_tmp(),
            4,
            &|p| ext_is(p, "json") && p.parent().and_then(|d| d.file_name()) == Some("chats".as_ref()),
            &mut out,
        ),
        Harness::Pi => walk(&paths.pi_sessions(), 3, &|p| ext_is(p, "jsonl"), &mut out),
        Harness::Opencode => {}
    }
    out
}

fn parse(harness: Harness, path: &Path) -> Option<Session> {
    match harness {
        Harness::Claude => claude::record(path),
        Harness::Codex => codex::record(path),
        Harness::Gemini => gemini::record(path),
        Harness::Pi => pi::record(path),
        Harness::Opencode => None,
    }
}

/// Conversation for a session (last [`MESSAGES_KEPT`] messages).
pub fn messages(session: &Session) -> Vec<Message> {
    match (session.harness, &session.file) {
        (Harness::Opencode, _) => opencode::messages(&session.native_id),
        (Harness::Claude, Some(f)) => claude::messages(f),
        (Harness::Codex, Some(f)) => codex::messages(f),
        (Harness::Gemini, Some(f)) => gemini::messages(f),
        (Harness::Pi, Some(f)) => pi::messages(f),
        _ => vec![],
    }
}

#[derive(Clone)]
struct Cached {
    modified: SystemTime,
    size: u64,
    session: Option<Session>,
}

/// Incremental session discovery across all agents.
pub struct Discovery {
    paths: Paths,
    cache: HashMap<PathBuf, Cached>,
    opencode: Option<(Instant, Vec<Session>)>,
    opencode_ttl: Duration,
    /// Set to false in tests or when OpenCode is not installed.
    pub opencode_enabled: bool,
    /// Skip transcripts not modified within this long (not parsed at all).
    pub max_age: Option<Duration>,
    opencode_job: Option<std::thread::JoinHandle<Vec<Session>>>,
}

impl Discovery {
    pub fn new(paths: Paths) -> Self {
        let opencode_enabled = which("opencode");
        Discovery {
            paths,
            cache: HashMap::new(),
            opencode: None,
            opencode_ttl: Duration::from_secs(60),
            opencode_enabled,
            max_age: None,
            opencode_job: None,
        }
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// All sessions, newest first. Only files whose `(mtime, size)` changed are re-parsed,
    /// in parallel. OpenCode's list (its CLI takes seconds) refreshes in the background.
    pub fn scan(&mut self) -> Vec<Session> {
        let cutoff = self.max_age.and_then(|a| SystemTime::now().checked_sub(a));
        let mut seen: HashMap<PathBuf, Cached> = HashMap::new();
        let mut todo: Vec<(Harness, PathBuf, SystemTime, u64)> = Vec::new();
        for harness in [Harness::Claude, Harness::Codex, Harness::Gemini, Harness::Pi] {
            for file in transcript_files(&self.paths, harness) {
                let Ok(meta) = fs::metadata(&file) else { continue };
                let (modified, size) = (meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len());
                if cutoff.is_some_and(|c| modified < c) {
                    continue;
                }
                match self.cache.get(&file) {
                    Some(c) if c.modified == modified && c.size == size => {
                        seen.insert(file, c.clone());
                    }
                    _ => todo.push((harness, file, modified, size)),
                }
            }
        }
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
        let chunk = todo.len().div_ceil(threads).max(1);
        let parsed: Vec<(PathBuf, Cached)> = std::thread::scope(|sc| {
            let handles: Vec<_> = todo
                .chunks(chunk)
                .map(|part| {
                    sc.spawn(move || {
                        part.iter()
                            .map(|(h, f, m, sz)| (f.clone(), Cached { modified: *m, size: *sz, session: parse(*h, f) }))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        });
        seen.extend(parsed);
        self.cache = seen;
        let mut sessions: Vec<Session> = self.cache.values().filter_map(|c| c.session.clone()).collect();
        if self.opencode_enabled {
            sessions.extend(self.opencode_sessions());
        }
        // Same native id can appear twice (e.g. a resumed Claude session copied into a new file): keep newest.
        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        let mut ids = std::collections::HashSet::new();
        sessions.retain(|s| ids.insert(s.id.clone()));
        sessions
    }

    /// Last OpenCode list; starts a background refresh when stale (never blocks a scan).
    fn opencode_sessions(&mut self) -> Vec<Session> {
        let stale = !matches!(&self.opencode, Some((at, _)) if at.elapsed() < self.opencode_ttl);
        if stale && self.opencode_job.as_ref().is_none_or(|j| j.is_finished()) {
            if let Some(job) = self.opencode_job.take() {
                if let Ok(list) = job.join() {
                    self.opencode = Some((Instant::now(), list));
                }
            }
            let still_stale = !matches!(&self.opencode, Some((at, _)) if at.elapsed() < self.opencode_ttl);
            if still_stale {
                self.opencode_job = Some(std::thread::spawn(opencode::list));
            }
        }
        self.opencode.as_ref().map(|(_, s)| s.clone()).unwrap_or_default()
    }

    /// Wait for a pending OpenCode refresh (one-shot CLI commands).
    pub fn settle(&mut self) {
        if let Some(job) = self.opencode_job.take() {
            if let Ok(list) = job.join() {
                self.opencode = Some((Instant::now(), list));
            }
        }
    }
}

/// Is `program` on PATH?
pub fn which(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|d| d.join(program).is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn discovery_finds_and_caches_sessions_across_agents() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::with(home.path().join("data"), home.path());
        let claude_dir = home.path().join(".claude/projects/-work-app");
        fs::create_dir_all(claude_dir.join("abc/subagents")).unwrap();
        let mut f = fs::File::create(claude_dir.join("abc.jsonl")).unwrap();
        writeln!(f, r#"{{"type":"user","sessionId":"abc","cwd":"/work/app","message":{{"content":"Make the tests pass please"}}}}"#)
            .unwrap();
        fs::write(
            claude_dir.join("abc/subagents/agent-1.jsonl"),
            r#"{"type":"user","sessionId":"sub","cwd":"/x","message":{"content":"subagent work here"}}"#,
        )
        .unwrap();
        let codex_dir = home.path().join(".codex/sessions/2026/11/05");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(
            codex_dir.join("rollout-2026-11-05T10-00-00-019a0c3e-1111-7222-8333-444455556666.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"/work/api\"}}\n{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"Speed up the API tests\"}]}}\n",
        )
        .unwrap();

        let mut d = Discovery::new(paths);
        d.opencode_enabled = false;
        let s = d.scan();
        let ids: Vec<_> = s.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(s.len(), 2, "subagent transcripts are skipped: {ids:?}");
        assert!(ids.contains(&"claude:abc"));
        assert!(ids.contains(&"codex:019a0c3e-1111-7222-8333-444455556666"));
        // Second scan hits the cache and gives the same result.
        assert_eq!(d.scan().len(), 2);
        // Appending changes the size → reparsed.
        writeln!(f, r#"{{"type":"user","sessionId":"abc","message":{{"content":"and update the README"}}}}"#).unwrap();
        let s = d.scan();
        let c = s.iter().find(|s| s.id == "claude:abc").unwrap();
        assert_eq!(c.last_prompt, "and update the README");
        assert_eq!(messages(c).len(), 2);
    }
}
