//! Web Push: a system notification on the phone when a session needs you or finishes, with the app closed.
//!
//! Privacy and safety rules:
//! - A message carries the agent, the kind and the session title (the start of your first message) and
//!   nothing else unless the device turned on "show the command". Never a path, folder or cwd.
//! - The endpoint URL is a capability: it is never returned by the API and never logged (host only).
//! - The server POSTs only to known browser push services (`check_endpoint`), never follows redirects,
//!   and re-checks the address and the device (approved, signed in) before every send.
//! - Pushes never replace the card: a device whose app is on screen gets no push until it goes away.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use http_body_util::{BodyExt, Full};
use kl_core::{Config, Harness, LiveState, Paths, Session};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::api::{err, AppState, Authed};
use crate::auth::{PushSub, SESSION_DAYS};
use crate::state::App;
use crate::webpush::{self, Vapid};
use p256::elliptic_curve::sec1::ToEncodedPoint;

/// Push services the server may POST to: (host, also its subdomains).
pub const PUSH_HOSTS: &[(&str, bool)] = &[
    ("fcm.googleapis.com", false),
    ("jmt17.google.com", false),
    ("push.apple.com", true),
    ("push.services.mozilla.com", true),
    ("notify.windows.com", true),
];
pub const MAX_ENDPOINT: usize = 2048;
/// Tests only: lets a local mock push service through (`http://127.0.0.1:<port>` or `http://[::1]:<port>`).
pub const TEST_ENDPOINT_ENV: &str = "KL_PUSH_TEST_ENDPOINT";
const VAPID_SUBJECT: &str = "https://kiteline.dev";
/// One lifetime for every kind: a notification older than this is stale anyway.
pub const TTL_SECS: u32 = 600;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// A device counts as looking at the app this long after its last "visible" report.
pub const PRESENT_FOR: Duration = Duration::from_secs(30);
/// Held while the app was on screen; dropped after this (the push TTL).
const DEFER_MAX: Duration = Duration::from_secs(TTL_SECS as u64);
const TEST_EVERY: Duration = Duration::from_secs(5);
const TITLE_CHARS: usize = 80;
const MAX_SESSION_ID: usize = 256;
/// Largest request body the push API reads (a subscription is well under 1 KB).
const MAX_BODY: usize = 8 * 1024;
const DETAIL_CHARS: usize = 160;

// ---------- Which endpoints the server will POST to ----------

/// The endpoint as a request URI, or a plain reason. `test_origin` is the exact origin from
/// `KL_PUSH_TEST_ENDPOINT` (tests only).
pub fn check_endpoint(endpoint: &str, extra_hosts: &[String], test_origin: Option<&str>) -> Result<Uri, &'static str> {
    if endpoint.len() > MAX_ENDPOINT {
        return Err("the push address is too long");
    }
    let uri: Uri = endpoint.parse().map_err(|_| "the push address is not a valid URL")?;
    let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else { return Err("the push address is not a valid URL") };
    if authority.as_str().contains('@') {
        return Err("the push address must not contain a user name");
    }
    let origin = format!("{}://{}", scheme.to_ascii_lowercase(), authority.as_str().to_ascii_lowercase());
    if test_origin.is_some_and(|t| t == origin) {
        return Ok(uri);
    }
    if scheme != "https" {
        return Err("the push address must use https");
    }
    if uri.port_u16().is_some_and(|p| p != 443) {
        return Err("the push address must use port 443");
    }
    let host = authority.host().to_ascii_lowercase();
    if host.starts_with('[') || host.parse::<IpAddr>().is_ok() || host.ends_with('.') || host.is_empty() {
        return Err("the push address is not a known browser push service");
    }
    let builtin = PUSH_HOSTS.iter().any(|(h, subs)| host == *h || (*subs && host.ends_with(&format!(".{h}"))));
    let extra = extra_hosts
        .iter()
        .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
        .any(|h| !h.is_empty() && (host == h || host.ends_with(&format!(".{h}"))));
    if !builtin && !extra {
        return Err("the push address is not a known browser push service");
    }
    // Rebuilt from the parsed parts with the host lowercased: what was checked is what gets requested.
    let path = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    format!("https://{host}{path}").parse().map_err(|_| "the push address is not a valid URL")
}

/// `KL_PUSH_TEST_ENDPOINT` accepted only as plain HTTP to loopback with an explicit port.
pub fn test_origin_from(value: &str) -> Option<String> {
    let uri: Uri = value.trim().trim_end_matches('/').parse().ok()?;
    let authority = uri.authority()?;
    let ok = uri.scheme_str() == Some("http")
        && !authority.as_str().contains('@')
        && matches!(authority.host(), "127.0.0.1" | "[::1]")
        && uri.port_u16().is_some()
        && uri.path_and_query().is_none_or(|p| p.as_str() == "/" || p.as_str().is_empty());
    ok.then(|| format!("http://{}", authority.as_str()))
}

/// What the app compares with its own subscription (the endpoint itself is never sent back).
pub fn endpoint_hash(endpoint: &str) -> String {
    hex::encode(&Sha256::digest(endpoint.as_bytes())[..8])
}

fn host_of(endpoint: &str) -> String {
    endpoint.parse::<Uri>().ok().and_then(|u| u.host().map(str::to_string)).unwrap_or_else(|| "?".into())
}

// ---------- What a notification says ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Approval,
    Asking,
    Finished,
    Test,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Approval => "approval",
            Kind::Asking => "asking",
            Kind::Finished => "finished",
            Kind::Test => "test",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub kind: Kind,
    pub session_id: String,
    pub harness: Option<Harness>,
    /// The card this is about (approvals).
    pub approval_id: Option<String>,
    /// "<tool>: <command>", sent only to devices that turned on "show the command".
    pub detail: Option<String>,
}

impl Note {
    fn new(kind: Kind, session_id: &str, harness: Option<Harness>) -> Self {
        Note { kind, session_id: session_id.to_string(), harness, approval_id: None, detail: None }
    }
}

fn folder_of(cwd: &str) -> &str {
    cwd.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// The session title as the phone may see it. The title is the start of the first prompt; parsers fall back
/// to the folder name when there is none, and a folder name never goes out.
pub fn session_title(s: Option<&Session>) -> String {
    let Some(s) = s else { return "a session".into() };
    let t = s.title.trim();
    if t.is_empty() || t == folder_of(&s.cwd) || t == s.cwd.trim() {
        return "a session".into();
    }
    one_line(t, TITLE_CHARS)
}

fn one_line(s: &str, max: usize) -> String {
    let flat: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    kl_parsers::text::truncate_chars(flat.split_whitespace().collect::<Vec<_>>().join(" ").as_str(), max)
}

pub fn detail_line(tool: &str, summary: &str) -> String {
    one_line(&format!("{tool}: {summary}"), DETAIL_CHARS)
}

/// The JSON the service worker gets. Default fields only: v, kind, sessionId, agent, title, ts.
pub fn payload(note: &Note, title: &str, show_details: bool, ts_ms: i64) -> Value {
    let mut v = json!({
        "v": 1,
        "kind": note.kind.as_str(),
        "agent": note.harness.map(|h| h.display_name()).unwrap_or("Your agent"),
        "title": title,
        "ts": ts_ms,
    });
    // Session ids are short (`claude:<uuid>`); a freak long one is left out (the tap then opens the list).
    if note.kind != Kind::Test && note.session_id.len() <= MAX_SESSION_ID {
        v["sessionId"] = json!(note.session_id);
    }
    if let (true, Some(d)) = (show_details, &note.detail) {
        v["detail"] = json!(d);
    }
    v
}

// ---------- When to send (pure; the caller passes the clock) ----------

pub const MERGE_WINDOW: Duration = Duration::from_secs(10);
pub const FINISHED_EVERY: Duration = Duration::from_secs(60);
pub const ASK_GRACE: Duration = Duration::from_secs(3);
pub const FINISH_HOLD: Duration = Duration::from_secs(5);
pub const MIN_TURN: Duration = Duration::from_secs(15);
const SEEN_APPROVALS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub harness: Harness,
    pub state: LiveState,
    /// The state comes from the agent (Claude's record, Codex's events), not a guess from file activity.
    pub exact: bool,
}

#[derive(Debug, Default)]
struct Track {
    state: LiveState,
    harness: Option<Harness>,
    exact: bool,
    /// Start of the current turn: working and asking count as one turn until the session is open.
    turn_start: Option<Instant>,
    asking_at: Option<Instant>,
    open_at: Option<Instant>,
    /// An approval push went out during this asking stint (the desk dialog may outlive the card).
    approval_pushed: bool,
    last_sent: Option<Instant>,
    last_finished: Option<Instant>,
    /// An "asking" or "finished" waiting for the merge window.
    pending: Option<(Note, Instant)>,
}

impl Track {
    fn queue(&mut self, now: Instant, note: Note) {
        if note.kind == Kind::Finished && self.last_finished.is_some_and(|f| now < f + FINISHED_EVERY) {
            return;
        }
        // The latest wins: a pending "asking" that is no longer true must not hide a "finished".
        match &mut self.pending {
            Some((p, _)) => *p = note,
            None => {
                let due = self.last_sent.map_or(now, |l| (l + MERGE_WINDOW).max(now));
                self.pending = Some((note, due));
            }
        }
    }
}

/// Turns approvals and live-state changes into notifications: an approval at once; "asking" when a
/// session asks with no card for 3 s; "finished" when a turn of 15 s or more ends and stays ended for 5 s
/// (Claude and Codex with an exact state only: the others' are guesses from file activity). At most one
/// "asking"/"finished" per session per 10 s (merged into the latest), "finished" at most once a minute.
#[derive(Debug, Default)]
pub struct Planner {
    tracks: HashMap<String, Track>,
    seen: VecDeque<String>,
    seen_set: HashSet<String>,
    seeded: bool,
}

fn finishes(t: &Track) -> bool {
    t.exact && matches!(t.harness, Some(Harness::Claude) | Some(Harness::Codex))
}

impl Planner {
    pub fn seeded(&self) -> bool {
        self.seeded
    }

    /// The sessions' state on the first scan: remembered, never notified. (Approvals are not seeded: the hub
    /// starts empty, so every card in it is new, except Codex re-deliveries, see `approval`.)
    pub fn seed(&mut self, now: Instant, sessions: &HashMap<String, Seen>) {
        for (id, s) in sessions {
            if s.state == LiveState::History {
                continue;
            }
            let working = matches!(s.state, LiveState::Working | LiveState::Asking);
            let t =
                Track { state: s.state, harness: Some(s.harness), exact: s.exact, turn_start: working.then_some(now), ..Track::default() };
            self.tracks.insert(id.clone(), t);
        }
        self.seeded = true;
    }

    fn remember(&mut self, key: &str) -> bool {
        if !self.seen_set.insert(key.to_string()) {
            return false;
        }
        self.seen.push_back(key.to_string());
        if self.seen.len() > SEEN_APPROVALS {
            if let Some(old) = self.seen.pop_front() {
                self.seen_set.remove(&old);
            }
        }
        true
    }

    /// A card appeared. Returns the notification to send now, unless this request was already notified.
    /// `replay`: a request the agent re-delivers after Kiteline (re)connects (Codex resends pending approvals):
    /// remembered as seen, not notified.
    pub fn approval(&mut self, now: Instant, key: &str, note: Note, replay: bool) -> Option<Note> {
        if !self.remember(key) || replay {
            return None;
        }
        let t = self.tracks.entry(note.session_id.clone()).or_default();
        if t.harness.is_none() {
            t.harness = note.harness;
        }
        t.last_sent = Some(now);
        t.approval_pushed = true;
        t.pending = None; // the approval says more than a pending "asking" or "finished"
        Some(note)
    }

    /// The whole snapshot; sessions missing from it count as ended.
    pub fn observe(&mut self, now: Instant, sessions: &HashMap<String, Seen>) {
        for (id, s) in sessions {
            if s.state == LiveState::History && !self.tracks.contains_key(id) {
                continue;
            }
            let t = self.tracks.entry(id.clone()).or_default();
            t.harness = Some(s.harness);
            t.exact = s.exact;
            Self::step(t, now, s.state);
        }
        for (id, t) in self.tracks.iter_mut() {
            if !sessions.contains_key(id) {
                Self::step(t, now, LiveState::History);
            }
        }
        self.tracks
            .retain(|_, t| t.state != LiveState::History || t.pending.is_some() || t.last_sent.is_some_and(|l| now < l + FINISHED_EVERY));
    }

    fn step(t: &mut Track, now: Instant, state: LiveState) {
        let prev = t.state;
        if prev == state {
            return;
        }
        t.state = state;
        let busy = |s: LiveState| matches!(s, LiveState::Working | LiveState::Asking);
        if state != LiveState::Asking {
            t.asking_at = None;
            if prev == LiveState::Asking {
                t.approval_pushed = false;
            }
        }
        match state {
            LiveState::Working | LiveState::Asking => {
                let flap = t.open_at.take().is_some(); // open for under 5 s: still the same turn
                if !flap && !busy(prev) {
                    t.turn_start = Some(now);
                    t.approval_pushed = false;
                }
                if state == LiveState::Asking {
                    t.asking_at = Some(now);
                }
            }
            LiveState::Open => {
                let long = t.turn_start.is_some_and(|s| now >= s + MIN_TURN);
                if busy(prev) && long && finishes(t) {
                    t.open_at = Some(now);
                } else {
                    t.turn_start = None;
                }
            }
            LiveState::History => {
                // The process ended: no "finished" for that, and nothing pending is true any more.
                t.turn_start = None;
                t.open_at = None;
                t.pending = None;
            }
        }
    }

    /// Notifications due at `now`. `has_card(session)`: an approval card is pending for that session.
    pub fn due(&mut self, now: Instant, has_card: &dyn Fn(&str) -> bool) -> Vec<Note> {
        let mut out = Vec::new();
        for (id, t) in self.tracks.iter_mut() {
            if t.asking_at.is_some_and(|a| now >= a + ASK_GRACE) {
                t.asking_at = None;
                if t.state == LiveState::Asking && !t.approval_pushed && !has_card(id) {
                    t.queue(now, Note::new(Kind::Asking, id, t.harness));
                }
            }
            if t.open_at.is_some_and(|o| now >= o + FINISH_HOLD) {
                t.open_at = None;
                t.turn_start = None;
                if t.state == LiveState::Open {
                    t.queue(now, Note::new(Kind::Finished, id, t.harness));
                }
            }
            if t.pending.as_ref().is_some_and(|(_, due)| now >= *due) {
                let (note, _) = t.pending.take().unwrap();
                let holds = match note.kind {
                    Kind::Asking => t.state == LiveState::Asking && !has_card(id),
                    Kind::Finished => t.state == LiveState::Open,
                    _ => true,
                };
                if holds {
                    t.last_sent = Some(now);
                    if note.kind == Kind::Finished {
                        t.last_finished = Some(now);
                    }
                    out.push(note);
                }
            }
        }
        out
    }
}

// ---------- Per-install state ----------

#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Delivery {
    pub last_ok_at: Option<DateTime<Utc>>,
    /// Why the last attempt failed, in plain words (never the service's raw answer).
    pub last_error: Option<String>,
}

type Client =
    hyper_util::client::legacy::Client<hyper_rustls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>, Full<Bytes>>;

pub struct Push {
    key_file: std::path::PathBuf,
    status_file: std::path::PathBuf,
    vapid: OnceLock<Result<Arc<Vapid>, String>>,
    extra_hosts: Vec<String>,
    /// Exact origin a local mock push service may use (tests only, from `KL_PUSH_TEST_ENDPOINT`).
    pub test_origin: Option<String>,
    /// Waits before the 2nd, 3rd and 4th attempt (a `Retry-After` replaces one, capped at 60 s).
    pub retry_delays: [Duration; 3],
    /// Device id → when its app last said it is on screen (`None`: it said it went away).
    presence: Mutex<HashMap<String, Option<Instant>>>,
    tests: Mutex<HashMap<String, Instant>>,
    deliveries: Mutex<HashMap<String, Delivery>>,
    jwts: Mutex<HashMap<String, (String, Instant)>>,
    client: OnceLock<Client>,
    /// How long a push held while the app is on screen may wait for it to go away (the push TTL).
    pub held_max: Duration,
    /// Held pushes that expired unsent (each one is also logged).
    pub held_expired: std::sync::atomic::AtomicUsize,
}

impl Push {
    pub fn new(paths: &Paths, config: &Config) -> Self {
        let test_origin = std::env::var(TEST_ENDPOINT_ENV).ok().filter(|v| !v.is_empty()).and_then(|v| {
            let o = test_origin_from(&v);
            if o.is_none() {
                tracing::warn!("{TEST_ENDPOINT_ENV} ignored: only http://127.0.0.1:<port> or http://[::1]:<port> is accepted");
            }
            o
        });
        Push {
            key_file: paths.push_key_file(),
            status_file: paths.push_status_file(),
            vapid: OnceLock::new(),
            extra_hosts: config.push_extra_hosts.clone(),
            test_origin,
            retry_delays: [Duration::from_secs(2), Duration::from_secs(10), Duration::from_secs(30)],
            presence: Mutex::new(HashMap::new()),
            tests: Mutex::new(HashMap::new()),
            deliveries: Mutex::new(HashMap::new()),
            jwts: Mutex::new(HashMap::new()),
            client: OnceLock::new(),
            held_max: DEFER_MAX,
            held_expired: Default::default(),
        }
    }

    /// The signing key, created on first use. A damaged key file turns push off until it is moved away.
    pub fn vapid(&self) -> Result<Arc<Vapid>, String> {
        self.vapid
            .get_or_init(|| {
                Vapid::load_or_create(&self.key_file).map(Arc::new).map_err(|e| {
                    tracing::error!("Web Push is off: {e:#}. Move the file away to make a new key (every phone must then turn notifications on again); see `kl doctor`");
                    format!("{e:#}")
                })
            })
            .clone()
    }

    pub fn check(&self, endpoint: &str) -> Result<Uri, &'static str> {
        check_endpoint(endpoint, &self.extra_hosts, self.test_origin.as_deref())
    }

    pub fn set_presence(&self, device: &str, visible: bool) {
        self.presence.lock().unwrap().insert(device.to_string(), visible.then(Instant::now));
    }

    pub fn forget_device(&self, device: &str) {
        self.presence.lock().unwrap().remove(device);
        let mut d = self.deliveries.lock().unwrap();
        d.remove(device);
        self.save_status(&d);
    }

    pub fn present(&self, device: &str) -> bool {
        self.presence.lock().unwrap().get(device).copied().flatten().is_some_and(|t| t.elapsed() < PRESENT_FOR)
    }

    pub fn delivery(&self, device: &str) -> Delivery {
        self.deliveries.lock().unwrap().get(device).cloned().unwrap_or_default()
    }

    fn record(&self, device: &str, result: Result<(), &str>) {
        let mut d = self.deliveries.lock().unwrap();
        let e = d.entry(device.to_string()).or_default();
        match result {
            Ok(()) => {
                e.last_ok_at = Some(Utc::now());
                e.last_error = None;
            }
            Err(why) => e.last_error = Some(why.to_string()),
        }
        self.save_status(&d);
    }

    fn clear_error(&self, device: &str) {
        let mut d = self.deliveries.lock().unwrap();
        if let Some(e) = d.get_mut(device) {
            e.last_error = None;
        }
        self.save_status(&d);
    }

    /// For `kl doctor` (no endpoints, no keys).
    pub fn write_status(&self) {
        let d = self.deliveries.lock().unwrap();
        self.save_status(&d);
    }

    /// Written while the deliveries lock is held, so two sends never write an older state last.
    fn save_status(&self, devices: &HashMap<String, Delivery>) {
        let key_error = self.vapid.get().and_then(|r| r.as_ref().err().cloned());
        let v = json!({ "devices": devices, "testEndpoint": self.test_origin.is_some(), "keyError": key_error });
        if let Err(e) = kl_core::store::write_json(&self.status_file, &v) {
            tracing::debug!("push status: {e:#}");
        }
    }

    fn client(&self) -> &Client {
        self.client.get_or_init(|| {
            // Mozilla's root list compiled in (webpki-roots): the same trust on every machine, no OpenSSL.
            let https = hyper_rustls::HttpsConnectorBuilder::new()
                .with_provider_and_webpki_roots(Arc::new(rustls::crypto::ring::default_provider()))
                .expect("ring supports the default TLS versions")
                .https_or_http() // plain HTTP only ever reaches the loopback test origin (check_endpoint)
                .enable_http1()
                .build();
            hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new()).build(https)
        })
    }

    /// VAPID JWT for an audience, reused for an hour (it is valid for 12).
    fn jwt(&self, vapid: &Vapid, aud: &str) -> String {
        let mut cache = self.jwts.lock().unwrap();
        if let Some((jwt, at)) = cache.get(aud) {
            if at.elapsed() < Duration::from_secs(3600) {
                return jwt.clone();
            }
        }
        let jwt = vapid.jwt(aud, Utc::now().timestamp() + 12 * 3600, VAPID_SUBJECT);
        cache.insert(aud.to_string(), (jwt.clone(), Instant::now()));
        jwt
    }
}

// ---------- Sending ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// The subscription is dead (404/410) or was made with another key: delete it.
    Gone(&'static str),
    /// Worth another try (429, 5xx, network, timeout).
    Retry(&'static str, Option<Duration>),
    Failed(&'static str),
}

/// Map the push service's answer to an outcome with a plain reason. The body is only searched for the
/// key-mismatch markers, never kept.
pub fn classify(status: u16, body: &str, retry_after: Option<&str>) -> Outcome {
    let body = body.to_ascii_lowercase();
    // Apple: {"reason":"VapidPkHashMismatch"}; FCM: "... do not correspond to the credentials used to create the subscriptions".
    let mismatch = body.contains("vapidpkhashmismatch") || body.contains("correspond");
    let after = retry_after.and_then(|v| v.trim().parse::<u64>().ok()).map(Duration::from_secs);
    match status {
        200..=299 => Outcome::Sent,
        404 | 410 => Outcome::Gone("the push service says this phone's subscription has expired"),
        400 | 403 if mismatch => Outcome::Gone("this phone was subscribed with another key"),
        429 => Outcome::Retry("the push service asked Kiteline to slow down", after),
        500..=599 => Outcome::Retry("the push service had an error", after),
        401 | 403 => Outcome::Failed("the push service refused Kiteline's signature"),
        413 => Outcome::Failed("the message was too large for the push service"),
        _ => Outcome::Failed("the push service refused the message"),
    }
}

pub fn retry_delay(attempt: usize, retry_after: Option<Duration>, schedule: &[Duration; 3]) -> Duration {
    retry_after.map(|d| d.min(Duration::from_secs(60))).unwrap_or(schedule[attempt.min(2)])
}

/// One POST to the push service.
async fn post(push: &Push, vapid: &Vapid, uri: &Uri, sub: &PushSub, plaintext: &[u8]) -> Outcome {
    let (Some(key), Some(auth)) = (webpush::parse_ua_key(&sub.p256dh), webpush::parse_auth(&sub.auth)) else {
        return Outcome::Gone("this phone's subscription keys are not valid");
    };
    let body = match webpush::encrypt_fresh(plaintext, webpush::pad_for(plaintext.len()), &key, &auth) {
        Ok(b) => b,
        Err(_) => return Outcome::Failed("the message could not be encrypted"),
    };
    let aud = format!("{}://{}", uri.scheme_str().unwrap_or("https"), uri.authority().map(|a| a.as_str()).unwrap_or(""));
    let req = axum::http::Request::post(uri.clone())
        .header("ttl", TTL_SECS.to_string())
        .header("urgency", "high")
        .header("content-encoding", "aes128gcm")
        .header("content-type", "application/octet-stream")
        .header("authorization", vapid.authorization(&push.jwt(vapid, &aud)))
        .body(Full::new(Bytes::from(body)));
    let Ok(req) = req else { return Outcome::Failed("the push address is not valid") };
    let res = match tokio::time::timeout(REQUEST_TIMEOUT, push.client().request(req)).await {
        Err(_) => return Outcome::Retry("the push service did not answer within 10 s", None),
        // The client error can name the URL: only a fixed reason goes on.
        Ok(Err(_)) => return Outcome::Retry("Kiteline could not reach the push service", None),
        Ok(Ok(r)) => r,
    };
    let status = res.status().as_u16();
    let retry_after = res.headers().get("retry-after").and_then(|v| v.to_str().ok()).map(str::to_string);
    let mut text = String::new();
    if matches!(status, 400 | 403) {
        let limited = http_body_util::Limited::new(res.into_body(), 4096);
        if let Ok(Ok(b)) = tokio::time::timeout(Duration::from_secs(3), limited.collect()).await {
            text = String::from_utf8_lossy(&b.to_bytes()).into_owned();
        }
    }
    classify(status, &text, retry_after.as_deref())
}

/// Whether a held or retried notification is still true: the card still waits, the session still asks,
/// the session is still open.
fn still_holds(app: &App, note: &Note) -> bool {
    match note.kind {
        Kind::Approval => note.approval_id.as_ref().is_none_or(|id| app.hub.list().iter().any(|a| &a.id == id)),
        Kind::Asking => app.session(&note.session_id).is_some_and(|s| s.live_state == LiveState::Asking),
        Kind::Finished => app.session(&note.session_id).is_some_and(|s| s.live_state == LiveState::Open),
        Kind::Test => true,
    }
}

/// Send one notification to one device, retrying when the service says so. Returns the outcome of the last try.
pub async fn deliver(app: Arc<App>, device_id: String, note: Note, retries: bool) -> Outcome {
    let push = &app.push;
    let vapid = match push.vapid() {
        Ok(v) => v,
        Err(_) => return Outcome::Failed("notifications are off on this computer (see `kl doctor`)"),
    };
    let mut attempt = 0;
    loop {
        let Some(device) = app.auth.lock().unwrap().push_target(&device_id) else {
            return Outcome::Failed("this device is no longer signed in");
        };
        let Some(sub) = device.push else { return Outcome::Failed("notifications are off for this device") };
        let uri = match push.check(&sub.endpoint) {
            Ok(u) => u,
            Err(why) => {
                push.record(&device_id, Err(why));
                return Outcome::Failed(why);
            }
        };
        // Not the computer's name: it shows on the lock screen and often contains a person's name.
        let title = if note.kind == Kind::Test {
            "Sent from Kiteline on your computer.".to_string()
        } else {
            session_title(app.session(&note.session_id).as_ref())
        };
        let body = payload(&note, &title, sub.show_details, Utc::now().timestamp_millis()).to_string();
        let outcome = post(push, &vapid, &uri, &sub, body.as_bytes()).await;
        let host = host_of(&sub.endpoint);
        match &outcome {
            Outcome::Sent => {
                tracing::info!(device = %device_id, %host, kind = note.kind.as_str(), "push sent");
                push.record(&device_id, Ok(()));
                return outcome;
            }
            Outcome::Gone(why) => {
                tracing::info!(device = %device_id, %host, "push subscription dropped: {why}");
                drop_subscription(&app, &device_id, &sub.endpoint);
                push.record(&device_id, Err(why));
                return outcome;
            }
            Outcome::Retry(why, after) if retries && attempt < 3 => {
                let wait = retry_delay(attempt, *after, &push.retry_delays);
                tracing::info!(device = %device_id, %host, "push failed ({why}); retrying in {} s", wait.as_secs());
                tokio::time::sleep(wait).await;
                attempt += 1;
                if !still_holds(&app, &note) {
                    return Outcome::Failed("no longer needed");
                }
            }
            Outcome::Retry(why, _) | Outcome::Failed(why) => {
                tracing::warn!(device = %device_id, %host, "push failed: {why}");
                push.record(&device_id, Err(why));
                return outcome;
            }
        }
    }
}

/// Forget a dead subscription, and remember its hash so the phone cannot put it back.
fn drop_subscription(app: &App, device_id: &str, endpoint: &str) {
    let hash = endpoint_hash(endpoint);
    app.auth.lock().unwrap().update_device(device_id, |d| {
        if d.push.as_ref().is_some_and(|p| p.endpoint == endpoint) {
            d.push = None;
        }
        if !d.push_gone.contains(&hash) {
            d.push_gone.push(hash.clone());
            let extra = d.push_gone.len().saturating_sub(8);
            d.push_gone.drain(..extra);
        }
    });
}

/// Start the push task (one per `kl serve`): prunes subscriptions of devices that may not receive pushes,
/// then follows approvals and live state.
pub async fn run(app: Arc<App>) {
    if let Some(o) = &app.push.test_origin {
        tracing::warn!("{TEST_ENDPOINT_ENV} is set: push subscriptions may point at {o}. This is for tests only");
    }
    let _ = app.push.vapid();
    app.push.write_status();
    prune(&app);
    let mut hub_rx = app.hub.changes.subscribe();
    let mut snap_rx = app.changes.subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut planner = Planner::default();
    let mut held: Vec<(String, Note, Instant)> = Vec::new();
    let mut version = String::new();
    loop {
        tokio::select! {
            r = hub_rx.recv() => if matches!(r, Err(tokio::sync::broadcast::error::RecvError::Closed)) { break },
            r = snap_rx.recv() => if matches!(r, Err(tokio::sync::broadcast::error::RecvError::Closed)) { break },
            _ = tick.tick() => {}
        }
        let now = Instant::now();
        let approvals = app.hub.list();
        let key = |a: &crate::hooks::Approval| if a.push_key.is_empty() { a.id.clone() } else { a.push_key.clone() };
        if !planner.seeded() {
            // Session states are a baseline on the first scan: a session already asking when the server started
            // is not notified. Approvals wait for it too, then go out (the hub starts empty: every card is new).
            if app.snapshot.read().unwrap().scanned_at.is_none() {
                continue;
            }
            planner.seed(now, &seen_sessions(&app, &mut version));
        }
        let mut notes = Vec::new();
        for a in &approvals {
            let note = Note {
                kind: Kind::Approval,
                session_id: a.session_id.clone(),
                harness: Some(a.harness),
                approval_id: Some(a.id.clone()),
                detail: Some(detail_line(&a.tool, &a.summary)),
            };
            notes.extend(planner.approval(now, &key(a), note, a.replay));
        }
        if app.snapshot.read().unwrap().version != version {
            planner.observe(now, &seen_sessions(&app, &mut version));
        }
        let carded: HashSet<String> = approvals.iter().map(|a| a.session_id.clone()).collect();
        notes.extend(planner.due(now, &|id| carded.contains(id)));
        for note in notes {
            fan_out(&app, note, &mut held);
        }
        // Held for a device that was looking at the app: sent once it looks away, if still true.
        held.retain(|(device, note, at)| {
            if now.duration_since(*at) > app.push.held_max {
                app.push.held_expired.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tracing::info!(device = %device, kind = note.kind.as_str(), "push held while the app was on screen expired unsent");
                return false;
            }
            if app.push.present(device) {
                return true;
            }
            if still_holds(&app, note) {
                tokio::spawn(deliver(app.clone(), device.clone(), note.clone(), true));
            }
            false
        });
    }
}

fn seen_sessions(app: &App, version: &mut String) -> HashMap<String, Seen> {
    let snap = app.snapshot.read().unwrap();
    version.clone_from(&snap.version);
    snap.sessions.iter().map(|s| (s.id.clone(), Seen { harness: s.harness, state: s.live_state, exact: s.live_exact })).collect()
}

fn fan_out(app: &Arc<App>, note: Note, held: &mut Vec<(String, Note, Instant)>) {
    let devices = app.auth.lock().unwrap().devices();
    let cutoff = Utc::now() - chrono::Duration::days(SESSION_DAYS);
    for d in devices {
        let Some(sub) = &d.push else { continue };
        if d.status != crate::auth::DeviceStatus::Approved || d.last_seen_at < cutoff {
            continue;
        }
        if note.kind == Kind::Finished && !sub.finished {
            continue;
        }
        if app.push.present(&d.id) && note.kind == Kind::Finished {
            tracing::debug!(device = %d.id, "app on screen: the turn ended in front of them, no push");
            continue;
        }
        if app.push.present(&d.id) {
            tracing::debug!(device = %d.id, kind = note.kind.as_str(), "app on screen: push held");
            held.push((d.id.clone(), note.clone(), Instant::now()));
            continue;
        }
        tokio::spawn(deliver(app.clone(), d.id.clone(), note.clone(), true));
    }
}

/// Drop subscriptions that can no longer be used: pending or expired devices, or endpoints that no
/// longer pass the check (e.g. the test origin is gone).
pub fn prune(app: &App) {
    let mut auth = app.auth.lock().unwrap();
    let cutoff = Utc::now() - chrono::Duration::days(SESSION_DAYS);
    for d in auth.devices() {
        let Some(sub) = &d.push else { continue };
        let usable = d.status == crate::auth::DeviceStatus::Approved && d.last_seen_at >= cutoff && app.push.check(&sub.endpoint).is_ok();
        if !usable {
            tracing::info!(device = %d.id, "removing a push subscription that can no longer be used");
            auth.update_device(&d.id, |d| d.push = None);
        }
    }
}

// ---------- API ----------

fn parse<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, String> {
    serde_json::from_slice(body).map_err(|e| format!("bad request: {e}"))
}

/// `GET /api/push`: this device's state only.
pub async fn status(State(app): State<AppState>, Authed(me): Authed) -> Response {
    let key = match app.push.vapid() {
        Ok(v) => v.public_key().to_string(),
        Err(_) => return err(StatusCode::SERVICE_UNAVAILABLE, "Notifications are off on this computer: run `kl doctor` there."),
    };
    let d = app.push.delivery(&me.id);
    let sub = me.push.as_ref();
    Json(json!({
        "publicKey": key,
        "subscribed": sub.is_some(),
        "endpointHash": sub.map(|s| endpoint_hash(&s.endpoint)),
        "showDetails": sub.is_some_and(|s| s.show_details),
        "finished": sub.is_none_or(|s| s.finished),
        "lastOkAt": d.last_ok_at,
        "lastError": d.last_error,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct SubKeys {
    p256dh: String,
    auth: String,
}

#[derive(Deserialize)]
struct SubBody {
    endpoint: String,
    keys: SubKeys,
}

/// `PUT /api/push/subscription`: replace this device's subscription.
pub async fn subscribe(State(app): State<AppState>, Authed(me): Authed, body: Bytes) -> Response {
    if body.len() > MAX_BODY {
        return err(StatusCode::PAYLOAD_TOO_LARGE, "the subscription is too large");
    }
    let b: SubBody = match parse(&body) {
        Ok(b) => b,
        Err(e) => return err(StatusCode::BAD_REQUEST, &e),
    };
    if let Err(why) = app.push.check(&b.endpoint) {
        return err(StatusCode::BAD_REQUEST, why);
    }
    // Long input is refused before decoding; what gets stored is the decoded bytes re-encoded, never the input.
    let Some(p256dh) = (b.keys.p256dh.len() <= 128).then(|| webpush::parse_ua_key(&b.keys.p256dh)).flatten() else {
        return err(StatusCode::BAD_REQUEST, "the subscription key (p256dh) is not a P-256 public key");
    };
    let Some(secret) = (b.keys.auth.len() <= 64).then(|| webpush::parse_auth(&b.keys.auth)).flatten() else {
        return err(StatusCode::BAD_REQUEST, "the subscription secret (auth) must be 16 bytes");
    };
    let p256dh = webpush::b64(p256dh.to_encoded_point(false).as_bytes());
    let secret = webpush::b64(&secret);
    let hash = endpoint_hash(&b.endpoint);
    if me.push_gone.contains(&hash) {
        return (StatusCode::CONFLICT, Json(json!({ "error": "the push service already said this subscription is gone", "code": "gone" })))
            .into_response();
    }
    // One mutation, under the devices lock. The same browser signed in again as a new device: the endpoint moves
    // to the device that PUT it last (one subscription, one notification per phone).
    let saved = app.auth.lock().unwrap().mutate(|ds| {
        for d in ds.iter_mut().filter(|d| d.id != me.id) {
            if d.push.as_ref().is_some_and(|p| p.endpoint == b.endpoint) {
                d.push = None;
            }
        }
        let Some(d) = ds.iter_mut().find(|d| d.id == me.id) else { return false };
        let (show_details, finished) = d.push.as_ref().map_or((false, true), |p| (p.show_details, p.finished));
        d.push = Some(PushSub { endpoint: b.endpoint.clone(), p256dh, auth: secret, created_at: Utc::now(), show_details, finished });
        true
    });
    let Ok(found) = saved else { return err(StatusCode::SERVICE_UNAVAILABLE, "couldn't save the subscription on the computer; try again") };
    if !found {
        return err(StatusCode::UNAUTHORIZED, "sign in first");
    }
    app.push.clear_error(&me.id);
    tracing::info!(device = %me.id, host = %host_of(&b.endpoint), "push subscription saved");
    Json(json!({ "ok": true, "endpointHash": hash })).into_response()
}

/// `DELETE /api/push/subscription`.
pub async fn unsubscribe(State(app): State<AppState>, Authed(me): Authed) -> Response {
    app.auth.lock().unwrap().update_device(&me.id, |d| d.push = None);
    app.push.forget_device(&me.id);
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SettingsBody {
    show_details: Option<bool>,
    finished: Option<bool>,
}

/// `PUT /api/push/settings`: `{ showDetails?, finished? }` for this device.
pub async fn settings(State(app): State<AppState>, Authed(me): Authed, body: Bytes) -> Response {
    let b: SettingsBody = match parse(&body) {
        Ok(b) => b,
        Err(e) => return err(StatusCode::BAD_REQUEST, &e),
    };
    if me.push.is_none() {
        return err(StatusCode::CONFLICT, "turn notifications on first");
    }
    app.auth.lock().unwrap().update_device(&me.id, |d| {
        if let Some(p) = d.push.as_mut() {
            p.show_details = b.show_details.unwrap_or(p.show_details);
            p.finished = b.finished.unwrap_or(p.finished);
        }
    });
    Json(json!({ "ok": true })).into_response()
}

/// `POST /api/push/test`: one notification to this device now, whether or not the app is on screen.
pub async fn test(State(app): State<AppState>, Authed(me): Authed) -> Response {
    if me.push.is_none() {
        return err(StatusCode::CONFLICT, "turn notifications on first");
    }
    {
        let mut t = app.push.tests.lock().unwrap();
        if t.get(&me.id).is_some_and(|at| at.elapsed() < TEST_EVERY) {
            return err(StatusCode::TOO_MANY_REQUESTS, "wait a few seconds before the next test");
        }
        t.insert(me.id.clone(), Instant::now());
    }
    let note = Note::new(Kind::Test, "", None);
    match deliver(app.clone(), me.id.clone(), note, false).await {
        Outcome::Sent => Json(json!({ "status": "sent" })).into_response(),
        Outcome::Gone(why) => (StatusCode::BAD_GATEWAY, Json(json!({ "status": "gone", "error": why }))).into_response(),
        Outcome::Retry(why, _) | Outcome::Failed(why) => {
            (StatusCode::BAD_GATEWAY, Json(json!({ "status": "failed", "error": why }))).into_response()
        }
    }
}

#[derive(Deserialize)]
struct PresenceBody {
    visible: bool,
}

/// `POST /api/presence`: the app is on screen (every 20 s) or went away (sent as a beacon).
pub async fn presence(State(app): State<AppState>, Authed(me): Authed, body: Bytes) -> Response {
    let b: PresenceBody = match parse(&body) {
        Ok(b) => b,
        Err(e) => return err(StatusCode::BAD_REQUEST, &e),
    };
    app.push.set_presence(&me.id, b.visible);
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FCM: &str = "https://fcm.googleapis.com/fcm/send/abc:def";

    #[test]
    fn endpoint_allowlist() {
        let none: &[String] = &[];
        for ok in [
            FCM,
            "https://jmt17.google.com/fcm/send/x",
            "https://web.push.apple.com/QGx",
            "https://push.apple.com/x",
            "https://updates.push.services.mozilla.com/wpush/v2/x",
            "https://wns2-par02p.notify.windows.com/w/?token=x",
            "https://FCM.googleapis.com:443/fcm/send/x",
        ] {
            assert!(check_endpoint(ok, none, None).is_ok(), "{ok}");
        }
        assert_eq!(check_endpoint("https://FCM.googleapis.com/x", none, None).unwrap().host(), Some("fcm.googleapis.com"));
        for (bad, why) in [
            ("http://fcm.googleapis.com/x", "https"),
            ("https://fcm.googleapis.com:8443/x", "port 443"),
            ("https://user@fcm.googleapis.com/x", "user name"),
            ("https://fcm.googleapis.com.evil.example/x", "known"),
            ("https://evilpush.apple.com/x", "known"),
            ("https://sub.fcm.googleapis.com/x", "known"),
            ("https://android.googleapis.com/gcm/send/x", "known"),
            ("https://push.apple.com./x", "known"),
            ("https://17.0.0.1/x", "known"),
            ("https://[::1]/x", "known"),
            ("https://127.0.0.1:443/x", "known"),
            ("http://127.0.0.1:9000/x", "https"),
            ("not a url", "valid"),
            ("", "valid"),
        ] {
            let e = check_endpoint(bad, none, None).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
        let long = format!("{FCM}{}", "a".repeat(MAX_ENDPOINT));
        assert!(check_endpoint(&long, none, None).unwrap_err().contains("too long"));
        let extra = vec!["push.example.net".to_string()];
        assert!(check_endpoint("https://eu.push.example.net/x", &extra, None).is_ok());
        assert!(check_endpoint("https://push.example.net.evil/x", &extra, None).is_err());
    }

    #[test]
    fn test_origin_is_loopback_http_only_and_exact() {
        assert_eq!(test_origin_from("http://127.0.0.1:9000").as_deref(), Some("http://127.0.0.1:9000"));
        assert_eq!(test_origin_from("http://[::1]:9000/").as_deref(), Some("http://[::1]:9000"));
        for bad in [
            "https://127.0.0.1:9000",
            "http://localhost:9000",
            "http://127.0.0.1",
            "http://10.0.0.2:9000",
            "http://127.0.0.1:9000/x",
            "http://a@127.0.0.1:9000",
        ] {
            assert_eq!(test_origin_from(bad), None, "{bad}");
        }
        let none: &[String] = &[];
        let t = Some("http://127.0.0.1:9000");
        assert!(check_endpoint("http://127.0.0.1:9000/push/1", none, t).is_ok());
        assert!(check_endpoint("http://127.0.0.1:9001/push/1", none, t).is_err(), "exact origin only");
        assert!(check_endpoint("http://127.0.0.1:9000/push/1", none, None).is_err(), "off unless set");
    }

    fn session(title: &str, cwd: &str) -> Session {
        serde_json::from_value(json!({
            "id": "claude:abc", "harness": "claude", "title": title, "lastPrompt": "", "cwd": cwd, "currentModel": "",
            "permissions": "unknown", "updatedAt": "2026-11-05T10:00:00Z"
        }))
        .unwrap()
    }

    #[test]
    fn payload_privacy() {
        let note = Note {
            kind: Kind::Approval,
            session_id: "claude:abc".into(),
            harness: Some(Harness::Claude),
            approval_id: Some("a1".into()),
            detail: Some(detail_line("Bash", "rm -rf /work/secret-project/build\nand more")),
        };
        let s = session("Fix flaky checkout test", "/work/secret-project");
        let title = session_title(Some(&s));
        let p = payload(&note, &title, false, 1);
        let keys: Vec<&str> = p.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["agent", "kind", "sessionId", "title", "ts", "v"]);
        assert_eq!(
            (p["agent"].as_str(), p["kind"].as_str(), p["title"].as_str()),
            (Some("Claude Code"), Some("approval"), Some("Fix flaky checkout test"))
        );
        let text = p.to_string();
        assert!(!text.contains("rm -rf") && !text.contains("secret-project") && !text.contains("/work"), "{text}");
        let with = payload(&note, &title, true, 1);
        assert_eq!(with["detail"], "Bash: rm -rf /work/secret-project/build and more", "one line");
        assert_eq!(detail_line("Bash", &"x".repeat(500)).chars().count(), DETAIL_CHARS);

        assert_eq!(session_title(Some(&session("secret-project", "/work/secret-project"))), "a session", "folder fallback never goes out");
        assert_eq!(session_title(Some(&session("  ", "/w"))), "a session");
        assert_eq!(session_title(None), "a session");
        assert_eq!(session_title(Some(&session(&"y".repeat(200), "/w"))).chars().count(), TITLE_CHARS);
        let test = payload(&Note::new(Kind::Test, "", None), "Sent from mac", true, 1);
        assert!(test.get("sessionId").is_none());
    }

    fn harness_of(session_id: &str) -> Option<Harness> {
        session_id.split_once(':').and_then(|(h, _)| h.parse().ok())
    }

    /// Claude and Codex sessions with exact states (their record / events), the others guessed.
    fn snap(states: &[(&str, LiveState)]) -> HashMap<String, Seen> {
        states
            .iter()
            .map(|(id, st)| {
                let harness = harness_of(id).unwrap();
                (id.to_string(), Seen { harness, state: *st, exact: matches!(harness, Harness::Claude | Harness::Codex) })
            })
            .collect()
    }

    fn approval_note(session: &str, id: &str) -> Note {
        Note { kind: Kind::Approval, session_id: session.into(), harness: harness_of(session), approval_id: Some(id.into()), detail: None }
    }

    fn kinds(v: &[Note]) -> Vec<Kind> {
        v.iter().map(|n| n.kind).collect()
    }

    const S: &str = "claude:s1";
    use LiveState::*;

    fn at(t0: Instant, s: u64) -> Instant {
        t0 + Duration::from_millis(s)
    }

    #[test]
    fn finished_needs_a_long_turn_held_open_and_only_claude_or_codex() {
        let t0 = Instant::now();
        let mut p = Planner::default();
        p.seed(t0, &snap(&[(S, Open), ("gemini:g1", Open)]));
        let none = |_: &str| false;
        p.observe(at(t0, 1000), &snap(&[(S, Working), ("gemini:g1", Working)]));
        p.observe(at(t0, 10_000), &snap(&[(S, Open), ("gemini:g1", Open)]));
        assert!(p.due(at(t0, 20_000), &none).is_empty(), "a 9 s turn is not worth a notification");
        p.observe(at(t0, 21_000), &snap(&[(S, Working), ("gemini:g1", Working)]));
        p.observe(at(t0, 30_000), &snap(&[(S, Asking), ("gemini:g1", Working)])); // the turn goes on through a question
        p.observe(at(t0, 33_000), &snap(&[(S, Working), ("gemini:g1", Working)]));
        p.observe(at(t0, 40_000), &snap(&[(S, Open), ("gemini:g1", Open)]));
        assert!(p.due(at(t0, 44_000), &none).is_empty(), "held open for 5 s first");
        p.observe(at(t0, 44_500), &snap(&[(S, Working), ("gemini:g1", Open)])); // flap
        p.observe(at(t0, 45_000), &snap(&[(S, Open), ("gemini:g1", Open)]));
        assert!(p.due(at(t0, 49_000), &none).is_empty());
        let out = p.due(at(t0, 50_000), &none);
        assert_eq!(kinds(&out), vec![Kind::Finished]);
        assert_eq!(out[0].session_id, S, "no 'finished' for Gemini: its state is a guess");
        // A second long turn within a minute: no second "finished".
        p.observe(at(t0, 51_000), &snap(&[(S, Working)]));
        p.observe(at(t0, 70_000), &snap(&[(S, Open)]));
        assert!(p.due(at(t0, 80_000), &none).is_empty(), "finished at most once a minute");
        // The process ends mid-turn: nothing.
        p.observe(at(t0, 200_000), &snap(&[(S, Working)]));
        p.observe(at(t0, 230_000), &snap(&[]));
        assert!(p.due(at(t0, 240_000), &none).is_empty(), "working → history is not 'finished'");
    }

    #[test]
    fn approvals_go_at_once_once_per_request_and_beat_a_pending_finished() {
        let t0 = Instant::now();
        let mut p = Planner::default();
        p.seed(t0, &snap(&[(S, Working)]));
        assert!(p.approval(t0, "codex:t:old", approval_note(S, "cx1"), true).is_none(), "a Codex re-delivery at start: not notified");
        assert!(p.approval(t0, "codex:t:old", approval_note(S, "cx2"), false).is_none(), "nor later, under a new id");
        assert!(
            p.approval(at(t0, 1000), "k1", approval_note(S, "a1"), false).is_some(),
            "a card that came before the first scan still goes"
        );
        assert!(p.approval(at(t0, 1200), "k1", approval_note(S, "a1b"), false).is_none(), "re-delivered request: once");
        assert!(p.approval(at(t0, 1500), "k2", approval_note(S, "a2"), false).is_some(), "a new card is never held back");
        // The turn (20 s) ends: "finished" once it has been open for 5 s.
        p.observe(at(t0, 20_000), &snap(&[(S, Open)]));
        let none = |_: &str| false;
        assert_eq!(kinds(&p.due(at(t0, 25_000), &none)), vec![Kind::Finished]);
        // An approval while "finished" waits in the merge window replaces it.
        let mut p2 = Planner::default();
        p2.seed(t0, &snap(&[(S, Working)]));
        assert!(p2.approval(at(t0, 19_000), "k3", approval_note(S, "a3"), false).is_some());
        p2.observe(at(t0, 20_000), &snap(&[(S, Open)]));
        assert!(p2.due(at(t0, 25_000), &none).is_empty(), "finished waits for the window after the approval");
        assert!(p2.approval(at(t0, 26_000), "k4", approval_note(S, "a4"), false).is_some());
        assert!(p2.due(at(t0, 30_000), &none).is_empty(), "the approval replaced the pending 'finished'");
        assert!(p2.due(at(t0, 40_000), &none).is_empty());
    }

    #[test]
    fn asking_without_a_card_after_3_s_merged_within_10_s() {
        let t0 = Instant::now();
        let mut p = Planner::default();
        p.seed(t0, &snap(&[(S, Asking), ("claude:s2", Working)]));
        let none = |_: &str| false;
        assert!(p.due(at(t0, 5000), &none).is_empty(), "asking at start: baseline, not notified");
        p.observe(at(t0, 6000), &snap(&[(S, Working), ("claude:s2", Asking)]));
        assert!(p.due(at(t0, 8000), &none).is_empty(), "3 s grace");
        let card = |id: &str| id == "claude:s2";
        assert!(p.due(at(t0, 9000), &card).is_empty(), "a card exists: the approval push covers it");
        p.observe(at(t0, 10_000), &snap(&[(S, Asking), ("claude:s2", Working)]));
        assert_eq!(kinds(&p.due(at(t0, 13_000), &none)), vec![Kind::Asking]);
        // Asks again 2 s later: merged, sent when the 10 s window ends, only if still asking.
        p.observe(at(t0, 14_000), &snap(&[(S, Working), ("claude:s2", Working)]));
        p.observe(at(t0, 15_000), &snap(&[(S, Asking), ("claude:s2", Working)]));
        assert!(p.due(at(t0, 18_000), &none).is_empty(), "within 10 s of the last one");
        assert_eq!(kinds(&p.due(at(t0, 23_000), &none)), vec![Kind::Asking]);
        // An approval push in this stint suppresses "asking" even after the card is withdrawn.
        p.observe(at(t0, 40_000), &snap(&[(S, Working), ("claude:s2", Working)]));
        p.approval(at(t0, 41_000), "k9", approval_note(S, "a9"), false);
        p.observe(at(t0, 41_500), &snap(&[(S, Asking), ("claude:s2", Working)]));
        assert!(p.due(at(t0, 60_000), &none).is_empty(), "the desk dialog outlived the card: no second push");
    }

    #[test]
    fn finished_is_not_hidden_by_an_asking_that_stopped_being_true() {
        // Approval → allowed → asks with no card → answered at the desk → open: "finished" still arrives.
        let t0 = Instant::now();
        let mut p = Planner::default();
        p.seed(t0, &snap(&[(S, Working)]));
        let none = |_: &str| false;
        p.observe(at(t0, 16_000), &snap(&[(S, Asking)]));
        assert!(p.approval(at(t0, 16_100), "k1", approval_note(S, "a1"), false).is_some());
        p.observe(at(t0, 17_000), &snap(&[(S, Working)])); // allowed
        p.observe(at(t0, 18_000), &snap(&[(S, Asking)])); // a question with no card
        assert!(p.due(at(t0, 21_000), &none).is_empty(), "'asking' waits for the window after the approval");
        p.observe(at(t0, 21_500), &snap(&[(S, Working)])); // answered at the desk
        p.observe(at(t0, 22_000), &snap(&[(S, Open)]));
        assert!(p.due(at(t0, 26_000), &none).is_empty(), "held open 5 s, and inside the window");
        assert_eq!(kinds(&p.due(at(t0, 27_000), &none)), vec![Kind::Finished]);
    }

    #[test]
    fn no_finished_for_a_guessed_state() {
        // A Claude session without its ~/.claude/sessions record: working/open is a guess from file writes.
        let t0 = Instant::now();
        let guessed = |st| HashMap::from([(S.to_string(), Seen { harness: Harness::Claude, state: st, exact: false })]);
        let mut p = Planner::default();
        p.seed(t0, &guessed(Open));
        p.observe(at(t0, 1000), &guessed(Working));
        p.observe(at(t0, 30_000), &guessed(Open));
        assert!(p.due(at(t0, 40_000), &|_: &str| false).is_empty());
    }

    #[test]
    fn classify_and_retry_delays() {
        assert_eq!(classify(201, "", None), Outcome::Sent);
        assert!(matches!(classify(410, "", None), Outcome::Gone(_)));
        assert!(matches!(classify(404, "", None), Outcome::Gone(_)));
        // The services' own words: Apple's reason and FCM's message for a subscription made with another key.
        assert!(matches!(classify(400, r#"{"reason":"VapidPkHashMismatch"}"#, None), Outcome::Gone(_)));
        assert!(matches!(classify(403, r#"{"reason":"VapidPkHashMismatch"}"#, None), Outcome::Gone(_)));
        assert!(matches!(
            classify(
                400,
                "authorization header and crypto-key header do not correspond to the credentials used to create the subscriptions",
                None
            ),
            Outcome::Gone(_)
        ));
        assert!(matches!(classify(403, "forbidden", None), Outcome::Failed(_)), "other 4xx keep the subscription");
        assert!(matches!(classify(400, "", None), Outcome::Failed(_)));
        assert_eq!(
            classify(429, "", Some("7")),
            Outcome::Retry("the push service asked Kiteline to slow down", Some(Duration::from_secs(7)))
        );
        assert!(matches!(classify(503, "", None), Outcome::Retry(_, None)));
        let s = [Duration::from_secs(2), Duration::from_secs(10), Duration::from_secs(30)];
        assert_eq!(retry_delay(0, None, &s), Duration::from_secs(2));
        assert_eq!(retry_delay(2, None, &s), Duration::from_secs(30));
        assert_eq!(retry_delay(1, Some(Duration::from_secs(120)), &s), Duration::from_secs(60), "Retry-After capped");
        assert_eq!(retry_delay(1, Some(Duration::from_secs(5)), &s), Duration::from_secs(5));
    }
}
