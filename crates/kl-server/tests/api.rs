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
    let config = Config { history_days: 0, allowed_hosts: vec!["kl.test".into()], ..Config::default() };
    let mut app = App::new(paths.clone(), config);
    {
        let a = Arc::get_mut(&mut app).unwrap();
        a.probe_processes = false;
        a.discovery.get_mut().unwrap().opencode_enabled = false;
    }
    app.rescan();
    Env { _dir: dir, files: AuthFiles::new(&paths), app, home }
}

/// The router a request from `peer` reaches: only loopback can reach the plain-HTTP listener; everything
/// else arrives on the LAN HTTPS one.
fn svc(app: &Arc<App>, peer: &str) -> Router {
    let peer = peer.parse::<SocketAddr>().unwrap();
    router(app.clone(), !peer.ip().is_loopback()).layer(MockConnectInfo(peer))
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
    let mut app =
        App::new(paths.clone(), Config { pair_without_password: false, allowed_hosts: vec!["kl.test".into()], ..Config::default() });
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

/// Every state-changing route refuses a missing, `null` or foreign Origin, even with a valid approved
/// cookie, from loopback and from the network; the same request with the right Origin gets through.
#[tokio::test]
async fn strict_origin_on_every_state_changing_route() {
    let e = env();
    e.files.set_password("correct horse").unwrap();
    let code = e.files.new_pair_code().unwrap();
    let net = svc(&e.app, "203.0.113.40:4000");
    let (s, h, _) = call(&net, post("/api/auth", json!({"password":"correct horse","pairCode":code}))).await;
    assert_eq!(s, StatusCode::OK);
    let c = cookie_from(&h);
    let routes = [
        ("POST", "/api/auth"),
        ("POST", "/api/sessions/claude:abc/send"),
        ("POST", "/api/sessions/claude:abc/key"),
        ("POST", "/api/sessions/claude:abc/takeover"),
        ("POST", "/api/approvals/x"),
        ("PUT", "/api/push/subscription"),
        ("DELETE", "/api/push/subscription"),
        ("PUT", "/api/push/settings"),
        ("POST", "/api/push/test"),
        ("POST", "/api/presence"),
        ("POST", "/"),
        ("PATCH", "/api/sessions"),
        ("POST", "/api/auth/logout"), // last: it signs the cookie out
    ];
    let mk = |m: &str, p: &str, origin: Option<&str>, site: Option<&str>| {
        let mut b = Request::builder()
            .method(m)
            .uri(p)
            .header(header::HOST, "kl.test")
            .header(header::COOKIE, format!("kl_session={c}"))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        if let Some(s) = site {
            b = b.header("sec-fetch-site", s);
        }
        b.body(Body::from("{}")).unwrap()
    };
    for peer in ["127.0.0.1:4000", "203.0.113.40:4000"] {
        let r = svc(&e.app, peer);
        for (m, p) in routes {
            for (origin, site) in [
                (None, None),
                (None, Some("same-origin")),
                (None, Some("none")),
                (Some("null"), None),
                (Some("https://evil.example"), None),
                (Some("https://kl.test.evil.example"), None),
                (Some("https://evil.example/https://kl.test"), None),
                (Some("https://kl.test/"), None),
                (Some("https://user@kl.test"), None),
                (Some("ftp://kl.test"), None),
                (Some("kl.test"), None),
                (Some(""), None),
            ] {
                let (s, _, b) = call(&r, mk(m, p, origin, site)).await;
                assert_eq!(s, StatusCode::FORBIDDEN, "{peer} {m} {p} origin={origin:?} sec-fetch-site={site:?}: {b}");
            }
        }
    }
    // Same origin passes the check (whatever the handler then says).
    let r = svc(&e.app, "203.0.113.40:4000");
    for (m, p) in routes {
        let (s, _, b) = call(&r, mk(m, p, Some("https://kl.test"), None)).await;
        assert!(b.get("error").and_then(Value::as_str).is_none_or(|e| !e.contains("refused")), "{m} {p}: {s} {b}");
    }
    // Reads: no Origin is fine (navigations, health checks); a foreign one is not.
    let mut req = get("/api/sessions", None);
    req.headers_mut().insert(header::ORIGIN, "null".parse().unwrap());
    assert_eq!(call(&r, req).await.0, StatusCode::FORBIDDEN);
    assert_eq!(call(&r, get("/api/health", None)).await.0, StatusCode::OK);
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

/// A local process can't dodge the per-IP limit by inventing X-Forwarded-For: forwarded addresses count
/// only through a recognised proxy name (Tailscale, the tunnel, `allowed_hosts`).
#[tokio::test]
async fn forged_forwarded_for_does_not_dodge_the_rate_limit() {
    let e = env();
    e.files.set_password("correct horse").unwrap();
    let r = svc(&e.app, "127.0.0.1:5000");
    let attempt = |i: usize, host: &str| {
        let mut req = post("/api/auth", json!({"password":"wrong horse"}));
        let h = req.headers_mut();
        h.insert(header::HOST, host.parse().unwrap());
        let origin = if host == "kl.test" { "https://kl.test".to_string() } else { format!("http://{host}") };
        h.insert(header::ORIGIN, origin.parse().unwrap());
        h.insert("x-forwarded-for", format!("198.51.100.{i}").parse().unwrap());
        if host == "kl.test" {
            h.insert("x-forwarded-proto", "https".parse().unwrap());
        }
        req
    };
    let mut last = StatusCode::OK;
    for i in 0..9 {
        last = call(&r, attempt(i, "127.0.0.1:4390")).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS, "keyed by the socket address, not the forged header");
    // Through a recognised proxy name each forwarded address has its own budget.
    let (s, _, _) = call(&r, attempt(50, "kl.test")).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn proxy_that_rewrites_host_is_accepted_only_from_loopback() {
    let e = env();
    let mk = |host: &str| {
        let mut req = post("/api/auth", json!({"password":"x"}));
        let h = req.headers_mut();
        h.insert(header::HOST, host.parse().unwrap());
        h.insert(header::ORIGIN, "https://box.tailnet.ts.net".parse().unwrap());
        h.insert("x-forwarded-host", "box.tailnet.ts.net".parse().unwrap());
        h.insert("x-forwarded-proto", "https".parse().unwrap());
        req
    };
    let (s, _, _) = call(&svc(&e.app, "127.0.0.1:5000"), mk("127.0.0.1:4390")).await;
    assert_ne!(s, StatusCode::FORBIDDEN, "local proxy with X-Forwarded-Host passes the origin check");
    let (s, _, _) = call(&svc(&e.app, "203.0.113.1:5000"), mk("127.0.0.1:4391")).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "X-Forwarded-Host from the network is ignored");
}

// ---------- Web Push ----------

mod push {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::time::Duration;

    use aes_gcm::aead::{Aead, KeyInit};
    use axum::http::HeaderMap;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    use base64::Engine;
    use hkdf::Hkdf;
    use kl_server::hooks::Approval;
    use kl_server::push::{deliver, Kind, Note, Outcome};
    use p256::elliptic_curve::sec1::ToEncodedPoint;
    use p256::SecretKey;
    use sha2::Sha256;

    /// A push service on 127.0.0.1 that answers from a script and keeps what it got.
    #[derive(Default)]
    struct Mock {
        script: Mutex<VecDeque<(u16, Option<&'static str>, &'static str)>>,
        got: Mutex<Vec<(HeaderMap, Vec<u8>, std::time::Instant)>>,
    }

    async fn mock() -> (Arc<Mock>, String) {
        let m = Arc::new(Mock::default());
        let m2 = m.clone();
        let app = Router::new().route(
            "/push/{id}",
            axum::routing::post(move |headers: HeaderMap, body: axum::body::Bytes| {
                let m = m2.clone();
                async move {
                    m.got.lock().unwrap().push((headers, body.to_vec(), std::time::Instant::now()));
                    let (status, after, text) = m.script.lock().unwrap().pop_front().unwrap_or((201, None, ""));
                    let mut res = axum::response::Response::new(axum::body::Body::from(text));
                    *res.status_mut() = StatusCode::from_u16(status).unwrap();
                    if let Some(a) = after {
                        res.headers_mut().insert("retry-after", a.parse().unwrap());
                    }
                    res
                }
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (m, origin)
    }

    impl Mock {
        fn script(&self, steps: &[(u16, Option<&'static str>, &'static str)]) {
            self.script.lock().unwrap().extend(steps.iter().copied());
        }
        fn count(&self) -> usize {
            self.got.lock().unwrap().len()
        }
        async fn wait(&self, n: usize) {
            for _ in 0..200 {
                if self.count() >= n {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("mock push service got {} of {n} messages", self.count());
        }
    }

    /// A browser's side of a subscription.
    struct Phone {
        key: SecretKey,
        auth: [u8; 16],
        endpoint: String,
    }

    impl Phone {
        fn new(origin: &str, id: &str) -> Self {
            Phone { key: SecretKey::random(&mut rand::rngs::OsRng), auth: rand::random(), endpoint: format!("{origin}/push/{id}") }
        }
        fn body(&self) -> Value {
            json!({ "endpoint": self.endpoint, "keys": {
                "p256dh": B64.encode(self.key.public_key().to_encoded_point(false).as_bytes()), "auth": B64.encode(self.auth) } })
        }
        /// RFC 8291, receiving side.
        fn open(&self, body: &[u8]) -> Value {
            assert_eq!(u32::from_be_bytes(body[16..20].try_into().unwrap()), 4096);
            assert_eq!(body[20], 65);
            let (salt, sender, sealed) = (&body[..16], &body[21..86], &body[86..]);
            let sender_key = p256::PublicKey::from_sec1_bytes(sender).unwrap();
            let shared = p256::ecdh::diffie_hellman(self.key.to_nonzero_scalar(), sender_key.as_affine());
            let mut info = b"WebPush: info\0".to_vec();
            info.extend_from_slice(self.key.public_key().to_encoded_point(false).as_bytes());
            info.extend_from_slice(sender);
            let mut ikm = [0u8; 32];
            Hkdf::<Sha256>::new(Some(&self.auth), shared.raw_secret_bytes()).expand(&info, &mut ikm).unwrap();
            let prk = Hkdf::<Sha256>::new(Some(salt), &ikm);
            let (mut cek, mut nonce) = ([0u8; 16], [0u8; 12]);
            prk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).unwrap();
            prk.expand(b"Content-Encoding: nonce\0", &mut nonce).unwrap();
            let plain = aes_gcm::Aes128Gcm::new(&cek.into()).decrypt(aes_gcm::Nonce::from_slice(&nonce), sealed).unwrap();
            assert_eq!(plain.len() % 256, 0, "padded to a multiple of 256");
            let end = plain.iter().rposition(|&b| b != 0).unwrap();
            assert_eq!(plain[end], 2, "single-record delimiter");
            serde_json::from_slice(&plain[..end]).unwrap()
        }
    }

    fn req(method: &str, path: &str, cookie: Option<&str>, origin: &str, body: Option<Value>) -> Request<Body> {
        let mut b = Request::builder().method(method).uri(path).header(header::HOST, "kl.test").header(header::ORIGIN, origin);
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, format!("kl_session={c}"));
        }
        b.header(header::CONTENT_TYPE, "application/json").body(body.map_or(Body::empty(), |v| Body::from(v.to_string()))).unwrap()
    }
    const SELF: &str = "https://kl.test";

    async fn paired(e: &Env, r: &Router) -> (String, String) {
        let code = e.files.new_pair_code().unwrap();
        let (s, h, _) = call(r, post("/api/auth", json!({"password":"","pairCode":code}))).await;
        assert_eq!(s, StatusCode::OK);
        let c = cookie_from(&h);
        let id = c.split('.').next().unwrap().to_string();
        (c, id)
    }

    fn with_mock(origin: &str) -> Env {
        let mut e = env();
        let a = Arc::get_mut(&mut e.app).unwrap();
        a.push.test_origin = Some(origin.to_string());
        a.push.retry_delays = [Duration::from_millis(20); 3];
        e
    }

    #[tokio::test]
    async fn api_needs_a_device_and_the_same_origin_and_good_input() {
        let (_m, origin) = mock().await;
        let e = with_mock(&origin);
        e.files.set_password("correct horse").unwrap();
        let r = svc(&e.app, "203.0.113.20:4000");
        for (m, p) in [
            ("GET", "/api/push"),
            ("PUT", "/api/push/subscription"),
            ("DELETE", "/api/push/subscription"),
            ("PUT", "/api/push/settings"),
            ("POST", "/api/push/test"),
            ("POST", "/api/presence"),
        ] {
            let (s, _, _) = call(&r, req(m, p, None, SELF, Some(json!({})))).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "{m} {p} without a cookie");
        }
        let (c, _) = paired(&e, &r).await;
        let phone = Phone::new(&origin, "a");
        for (m, p) in [
            ("PUT", "/api/push/subscription"),
            ("DELETE", "/api/push/subscription"),
            ("PUT", "/api/push/settings"),
            ("POST", "/api/push/test"),
            ("POST", "/api/presence"),
        ] {
            let (s, _, _) = call(&r, req(m, p, Some(&c), "https://evil.example", Some(phone.body()))).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{m} {p} from another site");
        }
        let bad = |endpoint: &str| json!({ "endpoint": endpoint, "keys": phone.body()["keys"] });
        for body in [
            json!("nope"),
            json!({ "endpoint": phone.endpoint }),
            bad("https://push.example.com/x"),
            bad("http://fcm.googleapis.com/x"),
            bad(&format!("{origin}9/push/a")),
            json!({ "endpoint": phone.endpoint, "keys": { "p256dh": "AAAA", "auth": phone.body()["keys"]["auth"] } }),
            json!({ "endpoint": phone.endpoint, "keys": { "p256dh": phone.body()["keys"]["p256dh"], "auth": "AAAA" } }),
        ] {
            let (s, _, b) = call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(body.clone()))).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{body} → {b}");
            assert!(b["error"].as_str().is_some_and(|e| !e.is_empty()));
        }
        let (s, _, _) = call(&r, req("PUT", "/api/push/settings", Some(&c), SELF, Some(json!({"showDetails": true})))).await;
        assert_eq!(s, StatusCode::CONFLICT, "settings need a subscription");
        let (s, _, _) = call(&r, req("POST", "/api/presence", Some(&c), SELF, Some(json!({"visible": "yes"})))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _, _) = call(&r, req("POST", "/api/presence", Some(&c), SELF, Some(json!({"visible": true})))).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn test_endpoint_is_refused_unless_set() {
        let (_m, origin) = mock().await;
        let e = env();
        e.files.set_password("correct horse").unwrap();
        let r = svc(&e.app, "203.0.113.21:4000");
        let (c, _) = paired(&e, &r).await;
        let (s, _, b) = call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(Phone::new(&origin, "a").body()))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    }

    #[tokio::test]
    async fn subscriptions_are_per_device_private_and_go_with_sign_out_and_revoke() {
        let (m, origin) = mock().await;
        let e = with_mock(&origin);
        e.files.set_password("correct horse").unwrap();
        let r = svc(&e.app, "203.0.113.22:4000");
        let (a, a_id) = paired(&e, &r).await;
        let (b, b_id) = paired(&e, &r).await;
        let pa = Phone::new(&origin, "phone-a");
        let (s, _, body) = call(&r, req("PUT", "/api/push/subscription", Some(&a), SELF, Some(pa.body()))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let (_, _, st) = call(&r, get("/api/push", Some(&a))).await;
        assert_eq!(
            (st["subscribed"].as_bool(), st["showDetails"].as_bool(), st["finished"].as_bool()),
            (Some(true), Some(false), Some(true))
        );
        assert_eq!(st["endpointHash"], body["endpointHash"]);
        assert!(st["publicKey"].as_str().unwrap().len() > 80);
        let (_, _, st_b) = call(&r, get("/api/push", Some(&b))).await;
        assert_eq!(st_b["subscribed"], false, "device B sees only its own state");
        call(&r, req("DELETE", "/api/push/subscription", Some(&b), SELF, None)).await;
        for (path, who) in [("/api/push", &a), ("/api/devices", &a), ("/api/push", &b), ("/api/auth/status", &a)] {
            let (_, _, v) = call(&r, get(path, Some(who))).await;
            assert!(!v.to_string().contains("phone-a"), "{path} must never carry an endpoint: {v}");
        }
        let (s, _, _) =
            call(&r, req("PUT", "/api/push/settings", Some(&a), SELF, Some(json!({"showDetails": true, "finished": false})))).await;
        assert_eq!(s, StatusCode::OK);
        let (_, _, st) = call(&r, get("/api/push", Some(&a))).await;
        assert_eq!(
            (st["subscribed"].as_bool(), st["showDetails"].as_bool(), st["finished"].as_bool()),
            (Some(true), Some(true), Some(false)),
            "B's DELETE did not touch A"
        );

        // Revoked on the computer: the sender re-checks the device and sends nothing.
        let pb = Phone::new(&origin, "phone-b");
        call(&r, req("PUT", "/api/push/subscription", Some(&b), SELF, Some(pb.body()))).await;
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(e.files.revoke(&b_id).unwrap(), 1);
        let out = deliver(
            e.app.clone(),
            b_id.clone(),
            Note { kind: Kind::Test, session_id: String::new(), harness: None, approval_id: None, detail: None },
            false,
        )
        .await;
        assert!(matches!(out, Outcome::Failed(_)), "{out:?}");
        assert_eq!(m.count(), 0);
        assert!(!fs::read_to_string(e.home.join("data/devices.json")).unwrap().contains("phone-b"), "revoke removes the subscription");

        // Sign-out removes it too.
        let mut out = post("/api/auth/logout", json!({}));
        out.headers_mut().insert(header::COOKIE, format!("kl_session={a}").parse().unwrap());
        call(&r, out).await;
        assert!(!fs::read_to_string(e.home.join("data/devices.json")).unwrap().contains("phone-a"));
        let _ = a_id;
    }

    #[tokio::test]
    async fn sending_404_410_413_and_retries_against_a_local_push_service() {
        let (m, origin) = mock().await;
        let e = with_mock(&origin);
        e.files.set_password("correct horse").unwrap();
        let r = svc(&e.app, "203.0.113.23:4000");
        let (c, id) = paired(&e, &r).await;
        let phone = Phone::new(&origin, "p1");
        call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(phone.body()))).await;

        // Test notification: headers, VAPID, encryption.
        let (s, _, b) = call(&r, req("POST", "/api/push/test", Some(&c), SELF, None)).await;
        assert_eq!((s, b["status"].as_str()), (StatusCode::OK, Some("sent")), "{b}");
        let (h, body, _) = m.got.lock().unwrap()[0].clone();
        assert_eq!(h["ttl"], "600");
        assert_eq!(h["urgency"], "high");
        assert_eq!(h["content-encoding"], "aes128gcm");
        assert!(h.get("topic").is_none());
        let (_, _, st) = call(&r, get("/api/push", Some(&c))).await;
        let auth = h["authorization"].to_str().unwrap().to_string();
        assert!(auth.starts_with("vapid t=") && auth.ends_with(&format!(", k={}", st["publicKey"].as_str().unwrap())), "{auth}");
        let jwt = auth.trim_start_matches("vapid t=").split(',').next().unwrap();
        let claims: Value = serde_json::from_slice(&B64.decode(jwt.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!(claims["aud"].as_str(), Some(origin.as_str()));
        assert_eq!(claims["sub"], "https://kiteline.dev");
        let p = phone.open(&body);
        assert_eq!((p["kind"].as_str(), p["v"].as_i64()), (Some("test"), Some(1)));
        assert!(p["title"].as_str().unwrap().starts_with("Sent from "));
        assert!(st["lastOkAt"].is_string() && st["lastError"].is_null());
        let (s, _, _) = call(&r, req("POST", "/api/push/test", Some(&c), SELF, None)).await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "one test per 5 s");

        let note = || Note { kind: Kind::Test, session_id: String::new(), harness: None, approval_id: None, detail: None };
        // 5xx twice, then OK: retried.
        m.script(&[(503, None, ""), (500, None, ""), (201, None, "")]);
        let n = m.count();
        assert_eq!(deliver(e.app.clone(), id.clone(), note(), true).await, Outcome::Sent);
        assert_eq!(m.count(), n + 3);
        // Retry-After is honoured.
        m.script(&[(429, Some("1"), ""), (201, None, "")]);
        let n = m.count();
        assert_eq!(deliver(e.app.clone(), id.clone(), note(), true).await, Outcome::Sent);
        let gap = {
            let got = m.got.lock().unwrap();
            got[n + 1].2.duration_since(got[n].2)
        };
        assert!(gap >= Duration::from_millis(950), "waited for Retry-After");
        // Other 4xx: kept, with the reason shown to the app (never the raw answer).
        m.script(&[(413, None, "secret raw body")]);
        assert!(matches!(deliver(e.app.clone(), id.clone(), note(), true).await, Outcome::Failed(_)));
        let (_, _, st) = call(&r, get("/api/push", Some(&c))).await;
        assert_eq!(st["subscribed"], true);
        let why = st["lastError"].as_str().unwrap();
        assert!(why.contains("too large") && !why.contains("secret"), "{why}");
        // 410: dropped, and the same endpoint is refused afterwards.
        m.script(&[(410, None, "")]);
        assert!(matches!(deliver(e.app.clone(), id.clone(), note(), true).await, Outcome::Gone(_)));
        let (_, _, st) = call(&r, get("/api/push", Some(&c))).await;
        assert_eq!(st["subscribed"], false);
        let (s, _, b) = call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(phone.body()))).await;
        assert_eq!((s, b["code"].as_str()), (StatusCode::CONFLICT, Some("gone")));
        // 404 the same, for a new subscription.
        let fresh = Phone::new(&origin, "p2");
        let (s, _, _) = call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(fresh.body()))).await;
        assert_eq!(s, StatusCode::OK);
        m.script(&[(404, None, "")]);
        assert!(matches!(deliver(e.app.clone(), id.clone(), note(), true).await, Outcome::Gone(_)));
        assert_eq!(call(&r, get("/api/push", Some(&c))).await.2["subscribed"], false);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn revoke_sticks_while_the_device_keeps_writing() {
        let (_m, origin) = mock().await;
        let e = with_mock(&origin);
        e.files.set_password("correct horse").unwrap();
        let r = svc(&e.app, "203.0.113.30:4000");
        for trial in 0..6 {
            let (c, id) = paired(&e, &r).await;
            call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(Phone::new(&origin, &format!("race{trial}")).body()))).await;
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let writers: Vec<_> = (0..4)
                .map(|w| {
                    let (r, c, stop) = (r.clone(), c.clone(), stop.clone());
                    tokio::spawn(async move {
                        let mut on = w % 2 == 0;
                        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                            on = !on;
                            call(&r, req("PUT", "/api/push/settings", Some(&c), SELF, Some(json!({ "showDetails": on })))).await;
                            // In-process requests never wait on the network: let the timer driver run.
                            tokio::task::yield_now().await;
                        }
                    })
                })
                .collect();
            tokio::time::sleep(Duration::from_millis(30)).await;
            let files = AuthFiles::new(&kl_core::Paths::with(e.home.join("data"), &e.home));
            let id2 = id.clone();
            let n = tokio::task::spawn_blocking(move || files.revoke(&id2).unwrap()).await.unwrap();
            assert_eq!(n, 1);
            tokio::time::sleep(Duration::from_millis(100)).await;
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            for w in writers {
                w.await.unwrap();
            }
            assert!(!e.files.devices().unwrap().iter().any(|d| d.id == id), "trial {trial}: the revoked device came back");
            assert_eq!(call(&r, get("/api/push", Some(&c))).await.0, StatusCode::UNAUTHORIZED, "trial {trial}");
        }
    }

    #[tokio::test]
    async fn keys_are_stored_re_encoded_and_long_input_is_refused() {
        let (_m, origin) = mock().await;
        let e = with_mock(&origin);
        e.files.set_password("correct horse").unwrap();
        let r = svc(&e.app, "203.0.113.31:4000");
        let (c, id) = paired(&e, &r).await;
        let phone = Phone::new(&origin, "k");
        let raw = phone.key.public_key().to_encoded_point(false);
        let std_padded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
        let body = json!({ "endpoint": phone.endpoint, "keys": { "p256dh": std_padded, "auth": format!("{}==", B64.encode(phone.auth)) } });
        let (s, _, _) = call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(body))).await;
        assert_eq!(s, StatusCode::OK);
        let d = e.files.devices().unwrap().into_iter().find(|d| d.id == id).unwrap();
        let sub = d.push.unwrap();
        assert_eq!(sub.p256dh, B64.encode(raw.as_bytes()), "stored as unpadded base64url of the key");
        assert_eq!(sub.auth, B64.encode(phone.auth));
        let long = json!({ "endpoint": phone.endpoint, "keys": { "p256dh": format!("{}{}", B64.encode(raw.as_bytes()), "A".repeat(4000)), "auth": B64.encode(phone.auth) } });
        assert_eq!(call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(long))).await.0, StatusCode::BAD_REQUEST);
        let huge = json!({ "endpoint": phone.endpoint, "keys": { "p256dh": "A".repeat(20_000), "auth": "x" } });
        assert_eq!(call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(huge))).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn one_endpoint_one_device_the_last_put_wins() {
        let (_m, origin) = mock().await;
        let e = with_mock(&origin);
        e.files.set_password("correct horse").unwrap();
        let r = svc(&e.app, "203.0.113.32:4000");
        let (a, _) = paired(&e, &r).await;
        let (b, _) = paired(&e, &r).await;
        let phone = Phone::new(&origin, "shared");
        call(&r, req("PUT", "/api/push/subscription", Some(&a), SELF, Some(phone.body()))).await;
        let (s, _, _) = call(&r, req("PUT", "/api/push/subscription", Some(&b), SELF, Some(phone.body()))).await;
        assert_eq!(s, StatusCode::OK, "the same browser signed in again: the endpoint moves");
        assert_eq!(call(&r, get("/api/push", Some(&a))).await.2["subscribed"], false);
        assert_eq!(call(&r, get("/api/push", Some(&b))).await.2["subscribed"], true);
    }

    #[tokio::test]
    async fn devices_unseen_for_the_session_lifetime_get_nothing() {
        let (m, origin) = mock().await;
        let e = with_mock(&origin);
        e.files.set_password("correct horse").unwrap();
        let r = svc(&e.app, "203.0.113.33:4000");
        let (c, id) = paired(&e, &r).await;
        call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(Phone::new(&origin, "old").body()))).await;
        std::thread::sleep(Duration::from_millis(20));
        e.files
            .update_devices(|ds| {
                for d in ds.iter_mut() {
                    d.last_seen_at = chrono::Utc::now() - chrono::Duration::days(kl_server::auth::SESSION_DAYS + 1);
                }
            })
            .unwrap();
        let note = Note { kind: Kind::Test, session_id: String::new(), harness: None, approval_id: None, detail: None };
        assert!(matches!(deliver(e.app.clone(), id, note, false).await, Outcome::Failed(_)));
        tokio::spawn(kl_server::push::run(e.app.clone()));
        tokio::time::sleep(Duration::from_millis(1300)).await;
        let _rx = e.app.hub.add(approval("claude:abc", "ls")).unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(m.count(), 0, "an expired sign-in gets no push");
    }

    #[tokio::test]
    async fn an_approval_that_comes_before_the_first_scan_is_still_pushed() {
        let (m, origin) = mock().await;
        let e = with_mock(&origin);
        e.files.set_password("correct horse").unwrap();
        let r = svc(&e.app, "203.0.113.34:4000");
        let (c, _) = paired(&e, &r).await;
        let phone = Phone::new(&origin, "early");
        call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(phone.body()))).await;
        // A fresh server: no scan yet, a card already waiting.
        let fresh = App::new(e.app.paths.clone(), e.app.config.clone());
        let mut fresh = fresh;
        {
            let a = Arc::get_mut(&mut fresh).unwrap();
            a.probe_processes = false;
            a.discovery.get_mut().unwrap().opencode_enabled = false;
            a.push.test_origin = Some(origin.clone());
        }
        let _rx = fresh.hub.add(approval("claude:abc", "npm test")).unwrap();
        tokio::spawn(kl_server::push::run(fresh.clone()));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(m.count(), 0, "nothing before the first scan");
        fresh.rescan();
        m.wait(1).await;
        assert_eq!(phone.open(&m.got.lock().unwrap()[0].1)["kind"], "approval");
    }

    #[tokio::test]
    async fn a_held_push_that_expires_is_logged_not_sent() {
        let (m, origin) = mock().await;
        let mut e = with_mock(&origin);
        Arc::get_mut(&mut e.app).unwrap().push.held_max = Duration::from_millis(1500);
        e.files.set_password("correct horse").unwrap();
        let r = svc(&e.app, "203.0.113.35:4000");
        let (c, _) = paired(&e, &r).await;
        call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(Phone::new(&origin, "held").body()))).await;
        tokio::spawn(kl_server::push::run(e.app.clone()));
        tokio::time::sleep(Duration::from_millis(1300)).await;
        call(&r, req("POST", "/api/presence", Some(&c), SELF, Some(json!({"visible": true})))).await;
        let _rx = e.app.hub.add(approval("claude:abc", "make deploy")).unwrap();
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert_eq!(e.app.push.held_expired.load(std::sync::atomic::Ordering::Relaxed), 1);
        call(&r, req("POST", "/api/presence", Some(&c), SELF, Some(json!({"visible": false})))).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(m.count(), 0, "expired: not sent later");
    }

    fn approval(session: &str, cmd: &str) -> Approval {
        Approval {
            id: format!("ap-{}", rand::random::<u32>()),
            session_id: session.into(),
            harness: kl_core::Harness::Claude,
            tool: "Bash".into(),
            summary: cmd.into(),
            detail: String::new(),
            cwd: "/work/app".into(),
            mode: String::new(),
            created_at: chrono::Utc::now(),
            input_key: String::new(),
            push_key: String::new(),
            replay: false,
        }
    }

    #[tokio::test]
    async fn an_approval_is_pushed_without_the_command_unless_asked_and_held_while_the_app_is_open() {
        let (m, origin) = mock().await;
        let e = with_mock(&origin);
        e.files.set_password("correct horse").unwrap();
        let r = svc(&e.app, "203.0.113.24:4000");
        let (c, _) = paired(&e, &r).await;
        let phone = Phone::new(&origin, "p1");
        call(&r, req("PUT", "/api/push/subscription", Some(&c), SELF, Some(phone.body()))).await;
        tokio::spawn(kl_server::push::run(e.app.clone()));
        tokio::time::sleep(Duration::from_millis(1300)).await; // seeded on the first tick

        let _rx = e.app.hub.add(approval("claude:abc", "npm publish --tag next")).unwrap();
        m.wait(1).await;
        let p = phone.open(&m.got.lock().unwrap()[0].1);
        assert_eq!(
            (p["kind"].as_str(), p["sessionId"].as_str(), p["agent"].as_str()),
            (Some("approval"), Some("claude:abc"), Some("Claude Code"))
        );
        assert_eq!(p["title"], "Make the tests pass please");
        assert!(!p.to_string().contains("npm publish") && !p.to_string().contains("/work"), "{p}");

        call(&r, req("PUT", "/api/push/settings", Some(&c), SELF, Some(json!({"showDetails": true})))).await;
        let _rx2 = e.app.hub.add(approval("claude:abc", "npm publish --tag next")).unwrap();
        m.wait(2).await;
        assert_eq!(phone.open(&m.got.lock().unwrap()[1].1)["detail"], "Bash: npm publish --tag next");

        // On screen: held, then sent when the app goes away, because the card still waits.
        call(&r, req("POST", "/api/presence", Some(&c), SELF, Some(json!({"visible": true})))).await;
        let _rx3 = e.app.hub.add(approval("claude:abc", "make deploy")).unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(m.count(), 2, "no push while the app is on screen");
        call(&r, req("POST", "/api/presence", Some(&c), SELF, Some(json!({"visible": false})))).await;
        m.wait(3).await;
        // Held, and answered on the computer meanwhile: never sent.
        call(&r, req("POST", "/api/presence", Some(&c), SELF, Some(json!({"visible": true})))).await;
        let a = approval("claude:abc", "make clean");
        let id = a.id.clone();
        let _rx4 = e.app.hub.add(a).unwrap();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        e.app.hub.withdraw(&id);
        call(&r, req("POST", "/api/presence", Some(&c), SELF, Some(json!({"visible": false})))).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(m.count(), 3, "the card was answered while held");
    }
}
