//! End-to-end API tests against an in-memory router with fixture transcripts.

use std::fs;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use kl_core::{Config, Paths};
use kl_server::auth::AuthFiles;
use kl_server::{router, App};
use serde_json::{json, Value};
use tower::ServiceExt;

struct Env {
    _dir: tempfile::TempDir,
    app: Arc<App>,
    files: AuthFiles,
    home: std::path::PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let paths = Paths::with(home.join("data"), &home);
    paths.ensure().unwrap();
    let project = home.join(".claude/projects/-work-app");
    fs::create_dir_all(&project).unwrap();
    let rows = [
        json!({"type":"user","sessionId":"abc","cwd":"/work/app","timestamp":"2026-11-05T10:00:00Z","message":{"role":"user","content":"Make the tests pass please"}}),
        json!({"type":"assistant","sessionId":"abc","timestamp":"2026-11-05T10:00:05Z","message":{"role":"assistant","model":"claude-opus-5-5","content":[{"type":"text","text":"All **green** now."}]}}),
    ];
    fs::write(project.join("abc.jsonl"), rows.iter().map(|r| r.to_string() + "\n").collect::<String>()).unwrap();
    let config = Config { history_days: 0, ..Config::default() };
    let mut app = App::new(paths.clone(), config);
    {
        let a = Arc::get_mut(&mut app).unwrap();
        a.probe_processes = false;
        a.discovery.get_mut().unwrap().opencode_enabled = false;
    }
    app.rescan();
    Env { _dir: dir, files: AuthFiles::new(&paths), app, home }
}

fn svc(app: &Arc<App>, peer: &str) -> Router {
    router(app.clone(), false).layer(MockConnectInfo(peer.parse::<SocketAddr>().unwrap()))
}

async fn call(r: &Router, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Value) {
    let res = r.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, headers, body)
}

fn get(path: &str, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::get(path).header(header::HOST, "kl.test");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, format!("kl_session={c}"));
    }
    b.body(Body::empty()).unwrap()
}

fn post(path: &str, body: Value) -> Request<Body> {
    Request::post(path)
        .header(header::HOST, "kl.test")
        .header(header::ORIGIN, "https://kl.test")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn cookie_from(h: &axum::http::HeaderMap) -> String {
    let v = h.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert!(v.contains("HttpOnly") && v.contains("SameSite=Strict"), "{v}");
    v.split(';').next().unwrap().trim_start_matches("kl_session=").to_string()
}

#[tokio::test]
async fn full_pairing_and_session_flow() {
    let e = env();
    let r = svc(&e.app, "203.0.113.5:4000");

    // Nothing without a session.
    let (s, _, _) = call(&r, get("/api/sessions", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // No password yet.
    let (s, _, b) = call(&r, post("/api/auth", json!({"password":"whatever123"}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");

    e.files.set_password("correct horse").unwrap();
    let (s, _, _) = call(&r, post("/api/auth", json!({"password":"wrong horse"}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Correct password, no pair code → pending until approved on the computer.
    let (s, h, b) = call(&r, post("/api/auth", json!({"password":"correct horse"}))).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{b}");
    assert_eq!(b["status"], "pending");
    let pending = cookie_from(&h);
    let (s, _, b) = call(&r, get("/api/sessions", Some(&pending))).await;
    assert_eq!((s, b["error"].as_str()), (StatusCode::FORBIDDEN, Some("pending")));
    let (_, _, st) = call(&r, get("/api/auth/status", Some(&pending))).await;
    assert_eq!(st["device"]["status"], "pending");
    std::thread::sleep(std::time::Duration::from_millis(20));
    e.files.approve(b["device"].as_str().unwrap_or(&pending[..6])).unwrap();

    let (s, _, b) = call(&r, get("/api/sessions", Some(&pending))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let list = b["sessions"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], "claude:abc");
    assert_eq!(list[0]["title"], "Make the tests pass please");
    assert_eq!(list[0]["liveState"], "history");
    let text = b.to_string();
    assert!(!text.contains(e.home.to_str().unwrap()), "transcript path must not reach the phone");

    // Unchanged → {same:true}.
    let v = b["v"].as_str().unwrap();
    let (_, _, b) = call(&r, get(&format!("/api/sessions?v={v}"), Some(&pending))).await;
    assert_eq!(b["same"], true);

    // Conversation view renders Markdown text and skips nothing user-visible.
    let (s, _, b) = call(&r, get("/api/sessions/claude:abc", Some(&pending))).await;
    assert_eq!(s, StatusCode::OK);
    let msgs = b["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1]["text"], "All **green** now.");
    let (s, _, _) = call(&r, get("/api/sessions/claude:nope", Some(&pending))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Sign out removes the device.
    let mut out = post("/api/auth/logout", json!({}));
    out.headers_mut().insert(header::COOKIE, format!("kl_session={pending}").parse().unwrap());
    call(&r, out).await;
    let (s, _, _) = call(&r, get("/api/sessions", Some(&pending))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn pair_code_approves_immediately_once() {
    let e = env();
    let r = svc(&e.app, "203.0.113.9:4000");
    e.files.set_password("correct horse").unwrap();
    let code = e.files.new_pair_code().unwrap();
    let (s, h, b) = call(&r, post("/api/auth", json!({"password":"correct horse","pairCode":code}))).await;
    assert_eq!((s, b["status"].as_str()), (StatusCode::OK, Some("approved")));
    let c = cookie_from(&h);
    let (s, _, _) = call(&r, get("/api/sessions", Some(&c))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = call(&r, post("/api/auth", json!({"password":"correct horse","pairCode":code}))).await;
    assert_eq!(s, StatusCode::ACCEPTED, "code is single use");
    let (_, _, d) = call(&r, get("/api/devices", Some(&c))).await;
    assert_eq!(d["devices"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn pair_code_alone_signs_in_once_and_wrong_code_does_not() {
    let e = env();
    let r = svc(&e.app, "203.0.113.10:4000");
    e.files.set_password("correct horse").unwrap();
    let (s, _, _) = call(&r, post("/api/auth", json!({"password":"","pairCode":"made-up-code"}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "unknown code");
    let (s, _, _) = call(&r, post("/api/auth", json!({"password":""}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "no code, no password");
    let code = e.files.new_pair_code().unwrap();
    let (s, h, b) = call(&r, post("/api/auth", json!({"password":"","pairCode":code}))).await;
    assert_eq!((s, b["status"].as_str()), (StatusCode::OK, Some("approved")));
    let c = cookie_from(&h);
    assert_eq!(call(&r, get("/api/sessions", Some(&c))).await.0, StatusCode::OK);
    let (s, _, _) = call(&r, post("/api/auth", json!({"password":"","pairCode":code}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "single use");
}

#[tokio::test]
async fn pair_code_alone_refused_when_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::with(dir.path().join("data"), dir.path());
    paths.ensure().unwrap();
    let mut app = App::new(paths.clone(), Config { pair_without_password: false, ..Config::default() });
    Arc::get_mut(&mut app).unwrap().probe_processes = false;
    let files = AuthFiles::new(&paths);
    files.set_password("correct horse").unwrap();
    let code = files.new_pair_code().unwrap();
    let r = svc(&app, "203.0.113.11:4000");
    let (s, _, _) = call(&r, post("/api/auth", json!({"password":"","pairCode":code}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "password still required");
    let (s, _, b) = call(&r, post("/api/auth", json!({"password":"correct horse","pairCode":code}))).await;
    assert_eq!((s, b["status"].as_str()), (StatusCode::OK, Some("approved")), "code was not consumed by the refused try");
}

#[tokio::test]
async fn cross_origin_and_headers() {
    let e = env();
    let r = svc(&e.app, "127.0.0.1:4000");
    let mut req = post("/api/auth", json!({"password":"x"}));
    req.headers_mut().insert(header::ORIGIN, "https://evil.example".parse().unwrap());
    let (s, _, _) = call(&r, req).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    let (s, h, _) = call(&r, get("/", None)).await;
    assert_eq!(s, StatusCode::OK);
    for k in ["content-security-policy", "x-frame-options", "x-content-type-options", "referrer-policy", "x-kiteline-version"] {
        assert!(h.contains_key(k), "missing {k}");
    }
    let (_, h, _) = call(&r, get("/api/health", None)).await;
    assert_eq!(h.get(header::CACHE_CONTROL).unwrap(), "no-store");
    let (s, _, _) = call(&r, get("/../../etc/passwd", None)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn web_app_serves_fonts_and_styles() {
    let e = env();
    let r = svc(&e.app, "127.0.0.1:4000");
    for (path, mime) in [
        ("/fonts/commit-mono-latin-400-normal.woff2", "font/woff2"),
        ("/fonts/schibsted-grotesk-latin-wght-normal.woff2", "font/woff2"),
        ("/fonts/schibsted-grotesk-latin-ext-wght-normal.woff2", "font/woff2"),
        ("/styles.css", "text/css"),
    ] {
        let res = r.clone().oneshot(get(path, None)).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        assert_eq!(res.headers().get(header::CONTENT_TYPE).unwrap(), mime, "{path}");
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        assert!(!bytes.is_empty(), "{path} is empty");
        if mime == "font/woff2" {
            assert_eq!(&bytes[..4], b"wOF2", "{path} is a woff2 file");
        }
    }
    for path in ["/fonts/CommitMono-OFL.txt", "/fonts/SchibstedGrotesk-OFL.txt"] {
        let (s, _, _) = call(&r, get(path, None)).await;
        assert_eq!(s, StatusCode::OK, "licence text ships with the font: {path}");
    }
    for path in ["/test/ui.test.js", "/test/package.json"] {
        let (s, _, _) = call(&r, get(path, None)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path} is not served");
    }
}

#[tokio::test]
async fn tunnel_request_is_not_local_and_cookie_is_secure_over_https() {
    let e = env();
    e.files.set_password("correct horse").unwrap();
    let r = svc(&e.app, "127.0.0.1:4000");
    let mut req = post("/api/auth", json!({"password":"correct horse"}));
    req.headers_mut().insert("x-forwarded-proto", "https".parse().unwrap());
    req.headers_mut().insert("cf-connecting-ip", "198.51.100.7".parse().unwrap());
    let (s, h, _) = call(&r, req).await;
    assert_eq!(s, StatusCode::ACCEPTED, "loopback via tunnel is still a new pending device");
    assert!(h.get(header::SET_COOKIE).unwrap().to_str().unwrap().contains("Secure"));
    let ip = e.files.devices().unwrap()[0].last_ip.clone();
    assert_eq!(ip, "198.51.100.7");
}

#[tokio::test]
async fn rate_limit_kicks_in() {
    let e = env();
    e.files.set_password("correct horse").unwrap();
    let r = svc(&e.app, "203.0.113.77:1");
    let mut last = StatusCode::OK;
    for _ in 0..9 {
        last = call(&r, post("/api/auth", json!({"password":"wrong horse"}))).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn proxy_that_rewrites_host_is_accepted_only_from_loopback() {
    let e = env();
    let mk = || {
        let mut req = post("/api/auth", json!({"password":"x"}));
        let h = req.headers_mut();
        h.insert(header::HOST, "127.0.0.1:4390".parse().unwrap());
        h.insert(header::ORIGIN, "https://box.tailnet.ts.net".parse().unwrap());
        h.insert("x-forwarded-host", "box.tailnet.ts.net".parse().unwrap());
        req
    };
    let (s, _, _) = call(&svc(&e.app, "127.0.0.1:5000"), mk()).await;
    assert_ne!(s, StatusCode::FORBIDDEN, "local proxy with X-Forwarded-Host passes the origin check");
    let (s, _, _) = call(&svc(&e.app, "203.0.113.1:5000"), mk()).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "X-Forwarded-Host from the network is ignored");
}
