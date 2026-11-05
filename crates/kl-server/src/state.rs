//! Session snapshot shared by API handlers, refreshed by a background scanner.

use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::Utc;
use kl_core::{Config, LiveState, Paths, Session};
use kl_parsers::Discovery;
use kl_platform::{apply_live_state, LiveProbe};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

use crate::auth::AuthState;

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub sessions: Vec<Session>,
    /// Hash of the public JSON; clients send it back as `?v=` to skip unchanged bodies.
    pub version: String,
    pub scanned_at: Option<chrono::DateTime<Utc>>,
}

pub struct App {
    pub paths: Paths,
    pub config: Config,
    pub auth: Mutex<AuthState>,
    pub snapshot: RwLock<Snapshot>,
    pub discovery: Mutex<Discovery>,
    /// Broadcasts the new snapshot version after each change.
    pub changes: broadcast::Sender<String>,
    /// Optional: skip the process probe (tests).
    pub probe_processes: bool,
}

pub fn version_of<T: serde::Serialize>(value: &T) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    hex::encode(&Sha256::digest(&bytes)[..8])
}

impl App {
    pub fn new(paths: Paths, config: Config) -> Arc<Self> {
        let (changes, _) = broadcast::channel(16);
        Arc::new(App {
            auth: Mutex::new(AuthState::new(&paths)),
            discovery: Mutex::new(Discovery::new(paths.clone())),
            paths,
            config,
            snapshot: RwLock::new(Snapshot::default()),
            changes,
            probe_processes: true,
        })
    }

    /// One discovery + live-state pass (blocking: run on a blocking thread).
    pub fn rescan(&self) -> bool {
        let mut sessions = self.discovery.lock().unwrap().scan();
        if self.probe_processes {
            let probe = LiveProbe::collect(&self.paths);
            apply_live_state(&mut sessions, &probe);
        }
        if self.config.history_days > 0 {
            let cutoff = Utc::now() - chrono::Duration::days(self.config.history_days as i64);
            sessions.retain(|s| s.live_state != LiveState::History || s.updated_at >= cutoff);
        }
        // Live sessions first, then newest.
        sessions.sort_by(|a, b| {
            let rank = |s: &Session| if s.live_state == LiveState::History { 1 } else { 0 };
            rank(a).cmp(&rank(b)).then(b.updated_at.cmp(&a.updated_at))
        });
        let version = version_of(&sessions);
        let mut snap = self.snapshot.write().unwrap();
        let changed = snap.version != version;
        *snap = Snapshot { sessions, version: version.clone(), scanned_at: Some(Utc::now()) };
        drop(snap);
        if changed {
            let _ = self.changes.send(version);
        }
        changed
    }

    pub fn session(&self, id: &str) -> Option<Session> {
        self.snapshot.read().unwrap().sessions.iter().find(|s| s.id == id).cloned()
    }
}

/// Rescan forever at the configured interval.
pub async fn scanner(app: Arc<App>) {
    let every = Duration::from_secs(app.config.scan_interval_secs.max(1));
    loop {
        let a = app.clone();
        let started = std::time::Instant::now();
        match tokio::task::spawn_blocking(move || a.rescan()).await {
            Ok(changed) => tracing::debug!(changed, ms = started.elapsed().as_millis() as u64, "scan"),
            Err(e) => tracing::error!("scan panicked: {e}"),
        }
        tokio::time::sleep(every).await;
    }
}
