//! JSON API.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::{Stream, StreamExt};

use crate::auth::{Device, DeviceStatus, SignIn, COOKIE, SESSION_DAYS};
use crate::hooks::Decision;
use crate::security::{client_ip, is_https, peer_of, Https, Proxied};
use crate::state::{version_of, App};

pub type AppState = Arc<App>;

pub fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn cookie_value(headers: &HeaderMap) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == COOKIE).then(|| v.to_string())
    })
}

fn set_cookie(value: &str, https: bool, max_age: i64) -> HeaderValue {
    let secure = if https { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}")).unwrap()
}

/// An approved device (extractor). Pending devices get 403 `pending`.
pub struct Authed(pub Device);

impl FromRequestParts<AppState> for Authed {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, Self::Rejection> {
        let peer = peer_of(parts.extensions.get::<ConnectInfo<SocketAddr>>());
        let ip = client_ip(&peer, &parts.headers, parts.extensions.get::<Proxied>().copied().unwrap_or_default());
        let cookie = cookie_value(&parts.headers).ok_or_else(|| err(StatusCode::UNAUTHORIZED, "sign in first"))?;
        let device = app.auth.lock().unwrap().device(&cookie, &ip).ok_or_else(|| err(StatusCode::UNAUTHORIZED, "sign in first"))?;
        if device.status != DeviceStatus::Approved {
            return Err(err(StatusCode::FORBIDDEN, "pending"));
        }
        Ok(Authed(device))
    }
}

pub async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "version": kl_core::VERSION }))
}

pub async fn auth_status(
    State(app): State<AppState>,
    proxied: Option<Extension<Proxied>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Json<Value> {
    let ip = client_ip(&peer, &headers, proxied.map(|e| e.0).unwrap_or_default());
    let mut auth = app.auth.lock().unwrap();
    let device = cookie_value(&headers).and_then(|c| auth.device(&c, &ip));
    Json(json!({
        "passwordSet": auth.password_set(),
        "pairWithoutPassword": app.config.pair_without_password,
        "device": device.map(|d| json!({ "id": d.id, "name": d.name, "status": d.status })),
        "version": kl_core::VERSION,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInBody {
    password: String,
    #[serde(default)]
    pair_code: Option<String>,
    #[serde(default)]
    name: String,
}

pub async fn sign_in(
    State(app): State<AppState>,
    Extension(https): Extension<Https>,
    proxied: Option<Extension<Proxied>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<SignInBody>,
) -> Response {
    let ip = client_ip(&peer, &headers, proxied.map(|e| e.0).unwrap_or_default());
    if body.password.len() > 1024 {
        return err(StatusCode::BAD_REQUEST, "password too long");
    }
    let name = if body.name.trim().is_empty() { device_name(&headers) } else { body.name.clone() };
    let app2 = app.clone();
    let ip2 = ip.clone();
    // Argon2 is deliberately slow: keep it off the async workers.
    let code_alone = app.config.pair_without_password;
    let result = tokio::task::spawn_blocking(move || {
        app2.auth.lock().unwrap().sign_in_with(&body.password, body.pair_code.as_deref(), &name, &ip2, code_alone)
    })
    .await;
    let secure = is_https(https, &peer, &headers);
    match result {
        Ok(SignIn::Approved(c)) => {
            tracing::info!(%ip, device = %c.split('.').next().unwrap_or_default(), "device signed in (approved)");
            ([(header::SET_COOKIE, set_cookie(&c, secure, SESSION_DAYS * 86400))], Json(json!({ "status": "approved" }))).into_response()
        }
        Ok(SignIn::Pending(c)) => {
            let id = c.split('.').next().unwrap_or_default().to_string();
            tracing::info!(%ip, device = %id, "new device waiting for approval: run `kl devices approve {id}`");
            (
                StatusCode::ACCEPTED,
                [(header::SET_COOKIE, set_cookie(&c, secure, SESSION_DAYS * 86400))],
                Json(json!({ "status": "pending", "device": id })),
            )
                .into_response()
        }
        Ok(SignIn::BadPassword) => {
            tracing::warn!(%ip, "wrong password");
            err(StatusCode::UNAUTHORIZED, "wrong password")
        }
        Ok(SignIn::BadPairCode) => {
            tracing::warn!(%ip, "pairing code used, expired or unknown");
            err(
                StatusCode::UNAUTHORIZED,
                "this QR code was already used or has expired: sign in with the password, or run `kl pair` for a new one",
            )
        }
        Ok(SignIn::NoPassword) => err(StatusCode::CONFLICT, "no password yet: run `kl setup` on the computer"),
        Ok(SignIn::RateLimited) => err(StatusCode::TOO_MANY_REQUESTS, "too many attempts, wait a minute"),
        Ok(SignIn::Unavailable) => err(StatusCode::SERVICE_UNAVAILABLE, "couldn't save this device on the computer; try again"),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "sign-in failed"),
    }
}

fn device_name(headers: &HeaderMap) -> String {
    let ua = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("");
    for (needle, name) in
        [("iPhone", "iPhone"), ("iPad", "iPad"), ("Android", "Android"), ("Macintosh", "Mac"), ("Linux", "Linux"), ("Windows", "Windows")]
    {
        if ua.contains(needle) {
            return name.to_string();
        }
    }
    "Browser".into()
}

pub async fn sign_out(
    State(app): State<AppState>,
    Extension(https): Extension<Https>,
    proxied: Option<Extension<Proxied>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let ip = client_ip(&peer, &headers, proxied.map(|e| e.0).unwrap_or_default());
    let mut auth = app.auth.lock().unwrap();
    if let Some(d) = cookie_value(&headers).and_then(|c| auth.device(&c, &ip)) {
        auth.sign_out(&d.id); // the push subscription lives on the device record and goes with it
        app.push.forget_device(&d.id);
    }
    ([(header::SET_COOKIE, set_cookie("", is_https(https, &peer, &headers), 0))], Json(json!({ "ok": true }))).into_response()
}

#[derive(Deserialize)]
pub struct VersionQuery {
    v: Option<String>,
}

pub async fn sessions(State(app): State<AppState>, Authed(_): Authed, Query(q): Query<VersionQuery>) -> Response {
    let snap = app.snapshot.read().unwrap();
    if q.v.as_deref() == Some(snap.version.as_str()) {
        return Json(json!({ "same": true, "v": snap.version })).into_response();
    }
    Json(json!({ "v": snap.version, "scannedAt": snap.scanned_at, "sessions": snap.sessions })).into_response()
}

pub async fn session_detail(
    State(app): State<AppState>,
    Authed(_): Authed,
    Path(id): Path<String>,
    Query(q): Query<VersionQuery>,
) -> Response {
    let Some(session) = app.session(&id) else { return err(StatusCode::NOT_FOUND, "no such session") };
    let s2 = session.clone();
    let a2 = app.clone();
    let (messages, terminal) = tokio::task::spawn_blocking(move || (kl_parsers::messages(&s2), crate::send::session_info(&a2, &s2)))
        .await
        .unwrap_or_else(|_| (Vec::new(), Value::Null));
    let body = json!({ "session": session, "messages": messages, "terminal": terminal });
    let v = version_of(&body);
    if q.v.as_deref() == Some(v.as_str()) {
        return Json(json!({ "same": true, "v": v })).into_response();
    }
    let mut body = body;
    body["v"] = json!(v);
    Json(body).into_response()
}

pub async fn devices(State(app): State<AppState>, Authed(me): Authed) -> Json<Value> {
    let list: Vec<Value> = app
        .auth
        .lock()
        .unwrap()
        .devices()
        .into_iter()
        .map(|d| json!({ "id": d.id, "name": d.name, "status": d.status, "lastSeenAt": d.last_seen_at, "createdAt": d.created_at, "current": d.id == me.id, "mayCommit": d.may_commit }))
        .collect();
    Json(json!({ "devices": list }))
}

fn refused(r: crate::send::Refused) -> Response {
    let status = StatusCode::from_u16(r.status).unwrap_or(StatusCode::CONFLICT);
    (status, Json(json!({ "error": r.message, "code": r.code }))).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendBody {
    text: String,
    delivery_id: String,
}

/// Type a message into the session's terminal and submit it.
pub async fn send(State(app): State<AppState>, Authed(me): Authed, Path(id): Path<String>, Json(body): Json<SendBody>) -> Response {
    tracing::info!(device = %me.id, session = %id, "send from phone");
    match crate::send::send(app, &id, body.text, &body.delivery_id).await {
        Ok(v) => Json(v).into_response(),
        Err(r) => refused(r),
    }
}

pub async fn screen(State(app): State<AppState>, Authed(_): Authed, Path(id): Path<String>) -> Response {
    let Some(s) = app.session(&id) else { return err(StatusCode::NOT_FOUND, "no such session") };
    match tokio::task::spawn_blocking(move || crate::send::screen(&s)).await {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(r)) => refused(r),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "screen read failed"),
    }
}

#[derive(Deserialize)]
pub struct KeyBody {
    key: String,
}

pub async fn key(State(app): State<AppState>, Authed(me): Authed, Path(id): Path<String>, Json(body): Json<KeyBody>) -> Response {
    let Some(k) = kl_platform::term::Key::parse(&body.key) else { return err(StatusCode::BAD_REQUEST, "unknown key") };
    let Some(s) = app.session(&id) else { return err(StatusCode::NOT_FOUND, "no such session") };
    tracing::info!(device = %me.id, session = %id, key = %body.key, "key from phone");
    match tokio::task::spawn_blocking(move || crate::send::key(&s, k)).await {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(r)) => refused(r),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "key failed"),
    }
}

/// Move an idle session into tmux so the phone can type into it.
pub async fn take_over(State(app): State<AppState>, Authed(me): Authed, Path(id): Path<String>) -> Response {
    let Some(s) = app.session(&id) else { return err(StatusCode::NOT_FOUND, "no such session") };
    tracing::info!(device = %me.id, session = %id, "take over requested from phone");
    let a2 = app.clone();
    match tokio::task::spawn_blocking(move || crate::takeover::take_over(&a2, &s)).await {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(r)) => refused(r),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "take over failed"),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionBody {
    agent: String,
    folder: String,
    #[serde(default)]
    prompt: Option<String>,
    /// Client id for this start: a repeat gets the earlier result, never a second agent.
    #[serde(default)]
    start_id: Option<String>,
}

/// Start an agent in a new tmux session (see `newsession`). 201 `{id, tmux, attach, startId, prompt?}` as
/// soon as the session is listed; `prompt` is `{status: "pending"}` until the first message went in (then
/// a `start` event).
pub async fn new_session(State(app): State<AppState>, Authed(me): Authed, Json(body): Json<NewSessionBody>) -> Response {
    let shown: String = body.folder.chars().take(200).collect(); // the 4096-byte limit is checked below
    let agent: String = body.agent.chars().take(20).collect();
    tracing::info!(device = %me.id, agent = ?agent, folder = ?shown, "new session requested from phone");
    let res = match crate::newsession::folder_input(body.folder.trim(), &app.paths.home) {
        Ok(folder) => {
            let req = crate::newsession::Request {
                agent: body.agent,
                folder,
                prompt: body.prompt,
                start_id: body.start_id,
                device: Some(me.id.clone()),
            };
            match crate::newsession::begin(&app, req) {
                Ok(rx) => crate::newsession::until_listed(rx).await,
                Err(r) => Err(r),
            }
        }
        Err(r) => {
            app.launcher.note_refusal();
            Err(r)
        }
    };
    match res {
        Ok(v) => {
            tracing::info!(device = %me.id, session = ?v["id"], tmux = ?v["tmux"], "new session started from phone");
            (StatusCode::CREATED, Json(v)).into_response()
        }
        Err(r) => {
            tracing::warn!(device = %me.id, code = r.code, status = r.status, "new session not started");
            refused(r)
        }
    }
}

/// How a start with this `startId` went (`kl` never starts anything here): 200 with the start's body
/// (`prompt.status` is `pending` until the first message went in), its refusal, 202 while it is still
/// starting, or 404 if this server doesn't know it (e.g. it restarted).
pub async fn start_status(State(app): State<AppState>, Authed(_): Authed, Path(id): Path<String>) -> Response {
    use crate::newsession::Progress;
    match app.launcher.progress(&id) {
        Some(Progress::Starting) => (StatusCode::ACCEPTED, Json(json!({ "startId": id, "starting": true }))).into_response(),
        Some(Progress::Listed(v) | Progress::Finished(Ok(v))) => Json(v).into_response(),
        Some(Progress::Finished(Err(r))) => refused(r),
        None => err(StatusCode::NOT_FOUND, "no such start"),
    }
}

/// For the New session sheet: recent project folders and the agents installed here.
pub async fn folders(State(app): State<AppState>, Authed(_): Authed) -> Response {
    let a2 = app.clone();
    let res = tokio::task::spawn_blocking(move || {
        let sessions = a2.snapshot.read().unwrap().sessions.clone();
        let folders = crate::newsession::recent_folders(&sessions, &a2.paths.home, &a2.launcher.roots);
        let agents: Vec<Value> =
            a2.launcher.installed().into_iter().map(|a| json!({ "id": a.id(), "name": a.harness().display_name() })).collect();
        json!({ "folders": folders, "agents": agents })
    })
    .await;
    match res {
        Ok(v) => Json(v).into_response(),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "folders failed"),
    }
}

pub async fn approvals(State(app): State<AppState>, Authed(_): Authed) -> Json<Value> {
    let list = app.hub.list();
    Json(json!({ "v": crate::state::version_of(&list), "approvals": list }))
}

#[derive(Deserialize)]
pub struct DecideBody {
    decision: String,
    #[serde(default)]
    message: String,
}

/// Allow or deny a pending tool call. Only approved devices reach this (the hook socket cannot answer).
pub async fn decide(State(app): State<AppState>, Authed(me): Authed, Path(id): Path<String>, Json(body): Json<DecideBody>) -> Response {
    let decision = match body.decision.as_str() {
        "allow" => Decision::Allow,
        "deny" => {
            let msg = body.message.trim();
            let msg = if msg.is_empty() { "Denied from phone." } else { msg };
            Decision::Deny(kl_parsers::text::truncate_chars(msg, 2000))
        }
        _ => return err(StatusCode::BAD_REQUEST, "decision must be allow or deny"),
    };
    match app.hub.decide(&id, decision.clone()) {
        Ok(a) => {
            tracing::info!(device = %me.id, session = %a.session_id, tool = %a.tool, allow = matches!(decision, Decision::Allow), "approval answered from phone");
            Json(json!({ "ok": true })).into_response()
        }
        Err(_) => err(StatusCode::GONE, "already answered on the computer, or expired"),
    }
}

/// Server-sent events: `sessions` (snapshot version) and `approvals` (approvals-list version) on change;
/// `start` (`{startId, id, prompt}`) when the first message of a new session went in or failed.
pub async fn events(State(app): State<AppState>, Authed(_): Authed) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let current = app.snapshot.read().unwrap().version.clone();
    let first = tokio_stream::iter([
        Ok(Event::default().event("sessions").data(current)),
        Ok(Event::default().event("approvals").data(app.hub.version())),
    ]);
    let sessions =
        BroadcastStream::new(app.changes.subscribe()).filter_map(|v| v.ok()).map(|v| Ok(Event::default().event("sessions").data(v)));
    let approvals =
        BroadcastStream::new(app.hub.changes.subscribe()).filter_map(|v| v.ok()).map(|v| Ok(Event::default().event("approvals").data(v)));
    let starts = BroadcastStream::new(app.launcher.events.subscribe())
        .filter_map(|v| v.ok())
        .map(|v| Ok(Event::default().event("start").data(v.to_string())));
    Sse::new(first.chain(sessions.merge(approvals).merge(starts)))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20)).text("ping"))
}
