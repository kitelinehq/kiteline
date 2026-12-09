//! Session snapshot shared by API handlers, refreshed by a background scanner.

use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::Utc;
use kl_core::{Config, LiveState, Paths, Session};
use kl_parsers::Discovery;
use kl_platform::{add_new_live_sessions, apply_live_state, LiveProbe};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, Notify};

use crate::auth::AuthState;
use crate::hooks::Hub;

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
    /// Hook events and pending approvals.
    pub hub: Hub,
    /// Rescan now (a hook said something changed).
    pub wake: Notify,
    /// Phone → terminal deliveries (idempotency + one at a time per session).
    pub deliveries: crate::send::Deliveries,
    /// Link to the shared Codex app-server.
    pub codex: crate::codex::Codex,
    /// Web Push keys, presence and delivery results. Sending runs only in `serve` (`push::run`).
    pub push: crate::push::Push,
    /// Host names requests may carry (DNS-rebinding defence); `serve` adds the Tailscale/tunnel names.
    pub hosts: crate::security::Hosts,
    /// Agent programs and the start limit for new sessions from the phone.
    pub launcher: crate::newsession::Launcher,
}

pub fn version_of<T: serde::Serialize>(value: &T) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    hex::encode(&Sha256::digest(&bytes)[..8])
}

impl App {
    pub fn new(paths: Paths, config: Config) -> Arc<Self> {
        let (changes, _) = broadcast::channel(16);
        let mut discovery = Discovery::new(paths.clone());
        if config.history_days > 0 {
            discovery.max_age = Some(Duration::from_secs(config.history_days as u64 * 86_400));
        }
        let launcher = crate::newsession::Launcher::new(&paths.home, &config);
        Arc::new(App {
            auth: Mutex::new(AuthState::new(&paths)),
            push: crate::push::Push::new(&paths, &config),
            hosts: crate::security::Hosts::new(&crate::hostname(), &config.allowed_hosts),
            discovery: Mutex::new(discovery),
            paths,
            config,
            snapshot: RwLock::new(Snapshot::default()),
            changes,
            probe_processes: true,
            hub: Hub::default(),
            wake: Notify::new(),
            deliveries: Default::default(),
            codex: Default::default(),
            launcher,
        })
    }

    /// One discovery + live-state pass (blocking: run on a blocking thread).
    pub fn rescan(&self) -> bool {
        let t0 = std::time::Instant::now();
        let mut sessions = self.discovery.lock().unwrap().scan();
        let t1 = t0.elapsed();
        if self.probe_processes {
            let probe = LiveProbe::collect(&self.paths);
            add_new_live_sessions(&mut sessions, &probe);
            apply_live_state(&mut sessions, &probe);
            self.launcher.place_new_panes(&mut sessions, &probe);
        }
        tracing::debug!(
            sessions = sessions.len(),
            discovery_ms = t1.as_millis() as u64,
            probe_ms = (t0.elapsed() - t1).as_millis() as u64,
            "rescan"
        );
        if std::env::var_os("KL_TIMING").is_some() {
            eprintln!("rescan: {} sessions, discovery {:?}, live probe {:?}", sessions.len(), t1, t0.elapsed() - t1);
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

    /// Rescan, wait for slow background sources (OpenCode), rescan again (cache hits). For one-shot CLI use.
    pub fn rescan_settled(&self) {
        self.rescan();
        self.discovery.lock().unwrap().settle();
        self.rescan();
    }

    /// A session by id; a placeholder id of a new session also finds the session it became.
    pub fn session(&self, id: &str) -> Option<Session> {
        let snap = self.snapshot.read().unwrap();
        let find = |id: &str| snap.sessions.iter().find(|s| s.id == id).cloned();
        find(id).or_else(|| self.launcher.alias(id).and_then(|real| find(&real)))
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
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            // Hooks fire in bursts; a short pause lets the agent finish writing before we read.
            _ = app.wake.notified() => tokio::time::sleep(Duration::from_millis(150)).await,
        }
    }
}
