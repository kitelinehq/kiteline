//! Changes API against a synthetic repository in /tmp: summary, one file's diff, path checks, the per-device
//! "May commit and push" permission, commit (hooks run) and push to a local bare remote.

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use kl_core::{Config, Paths};
use kl_server::auth::{AuthFiles, AuthState, SignIn};
use kl_server::{router, App};
use serde_json::{json, Value};
use tower::ServiceExt;

const SID: &str = "claude%3Aabc";

struct Env {
    dir: tempfile::TempDir,
    app: Arc<App>,
    files: AuthFiles,
    repo: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env("HOME", "/tmp/kl-test-no-home")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn hook(repo: &Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let p = repo.join(".git/hooks").join(name);
    fs::write(&p, body).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A session whose folder is a fresh repository (one commit on main, pushed to a bare `origin`).
fn env() -> Env {
    let dir = tempfile::Builder::new().prefix("kl-changes-").tempdir_in("/tmp").unwrap();
    let home = fs::canonicalize(dir.path()).unwrap();
    let repo = home.join("work/app");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    // Repository-local settings win over whatever this machine's global config says.
    for (k, v) in
        [("user.email", "alice@example.com"), ("user.name", "alice"), ("commit.gpgsign", "false"), ("core.hooksPath", ".git/hooks")]
    {
        git(&repo, &["config", k, v]);
    }
    fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let bare = home.join("remote.git");
    git(&home, &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]);
    git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&repo, &["push", "-q", "-u", "origin", "main"]);

    let paths = Paths::with(home.join("data"), &home);
    paths.ensure().unwrap();
    let project = home.join(".claude/projects/-work-app");
    fs::create_dir_all(&project).unwrap();
    let row =
        json!({"type":"user","sessionId":"abc","cwd":repo,"timestamp":"2026-11-05T10:00:00Z","message":{"role":"user","content":"Fix it"}});
    fs::write(project.join("abc.jsonl"), format!("{row}\n")).unwrap();
    let config = Config { history_days: 0, allowed_hosts: vec!["kl.test".into()], ..Config::default() };
    let mut app = App::new(paths.clone(), config);
    {
        let a = Arc::get_mut(&mut app).unwrap();
        a.probe_processes = false;
        a.discovery.get_mut().unwrap().opencode_enabled = false;
    }
    app.rescan();
    let files = AuthFiles::new(&paths);
    files.set_password("correct horse").unwrap();
    Env { dir, app, files, repo }
}

/// A phone on the LAN: it reaches the HTTPS listener (only loopback reaches the plain-HTTP one).
fn svc(app: &Arc<App>) -> Router {
    router(app.clone(), true).layer(MockConnectInfo("203.0.113.5:4000".parse::<SocketAddr>().unwrap()))
}

async fn call(r: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let res = r.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into_owned())))
}

fn get(path: &str, cookie: &str) -> Request<Body> {
    Request::get(path).header(header::HOST, "kl.test").header(header::COOKIE, format!("kl_session={cookie}")).body(Body::empty()).unwrap()
}

fn send(method: &str, path: &str, cookie: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "kl.test")
        .header(header::ORIGIN, "https://kl.test")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, format!("kl_session={cookie}"))
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn device_id(cookie: &str) -> &str {
    &cookie[..cookie.find('.').unwrap()]
}

/// An approved phone's cookie (password + pair code).
fn phone(e: &Env) -> String {
    let code = e.files.new_pair_code().unwrap();
    let mut st = AuthState::new(&e.app.paths);
    match st.sign_in("correct horse", Some(&code), "phone", "203.0.113.5") {
        SignIn::Approved(c) => c,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn summary_and_file_diff() {
    let e = env();
    let r = svc(&e.app);
    let c = phone(&e);
    fs::write(e.repo.join("a.txt"), "one\nTWO\nthree\n").unwrap();
    fs::write(e.repo.join("new.txt"), "hello\n").unwrap();

    let (s, b) = call(&r, get(&format!("/api/sessions/{SID}/changes"), &c)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!((b["repo"].as_bool(), b["folder"].as_str(), b["branch"].as_str()), (Some(true), Some("app"), Some("main")));
    assert_eq!((b["upstream"].as_str(), b["ahead"].as_u64(), b["behind"].as_u64()), (Some("origin/main"), Some(0), Some(0)));
    assert_eq!(b["mayCommit"], false, "off by default");
    let files = b["files"].as_array().unwrap();
    let a = files.iter().find(|f| f["path"] == "a.txt").unwrap();
    assert_eq!((a["status"].as_str(), a["added"].as_u64(), a["removed"].as_u64()), (Some("modified"), Some(2), Some(1)));
    let n = files.iter().find(|f| f["path"] == "new.txt").unwrap();
    assert_eq!((n["status"].as_str(), n["added"].as_u64()), (Some("untracked"), Some(1)));
    assert!(!b.to_string().contains(e.dir.path().to_str().unwrap()), "no absolute paths in the summary");

    let (s, d) = call(&r, get(&format!("/api/sessions/{SID}/changes/file?path=a.txt"), &c)).await;
    assert_eq!(s, StatusCode::OK, "{d}");
    assert!(d["diff"].as_str().unwrap().contains("-two\n+TWO\n+three"), "{d}");
    assert_eq!(d["binary"], false);

    // Not signed in, unknown session.
    let (s, _) =
        call(&r, Request::get(format!("/api/sessions/{SID}/changes")).header(header::HOST, "kl.test").body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = call(&r, get("/api/sessions/claude%3Anope/changes", &c)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn traversal_and_symlink_escape_refused() {
    let e = env();
    let r = svc(&e.app);
    let c = phone(&e);
    let outside = e.dir.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "top secret\n").unwrap();
    std::os::unix::fs::symlink(&outside, e.repo.join("link")).unwrap();
    for p in ["..%2Foutside%2Fsecret.txt", "%2Fetc%2Fpasswd", "link%2Fsecret.txt", ".git%2Fconfig", "a.txt%2F..%2F..%2Fx", ""] {
        let (s, b) = call(&r, get(&format!("/api/sessions/{SID}/changes/file?path={p}"), &c)).await;
        assert!(s == StatusCode::BAD_REQUEST || s == StatusCode::NOT_FOUND, "{p}: {s} {b}");
        assert!(!b.to_string().contains("top secret"), "{p}");
    }
    let (s, b) = call(&r, get(&format!("/api/sessions/{SID}/changes/file?path=a.txt"), &c)).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::NOT_FOUND, Some("not_changed")), "unchanged files have no diff");
}

#[tokio::test]
async fn not_a_repository_is_said_plainly() {
    let e = env();
    fs::remove_dir_all(e.repo.join(".git")).unwrap();
    let (s, b) = call(&svc(&e.app), get(&format!("/api/sessions/{SID}/changes"), &phone(&e))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!((b["repo"].as_bool(), b["code"].as_str()), (Some(false), Some("not_repo")));
}

#[tokio::test]
async fn only_the_computer_allows_commit_and_push_and_the_phone_can_turn_it_off() {
    let e = env();
    let r = svc(&e.app);
    let c = phone(&e);
    let other = phone(&e);
    fs::write(e.repo.join("a.txt"), "changed\n").unwrap();
    let body = json!({"message": "x", "paths": ["a.txt"], "confirm": true});
    let allow = format!("kl devices allow-commit {}", device_id(&c));
    let (s, b) = call(&r, send("POST", &format!("/api/sessions/{SID}/commit"), &c, body.clone())).await;
    assert_eq!((s, b["code"].as_str(), b["command"].as_str()), (StatusCode::FORBIDDEN, Some("not_allowed"), Some(allow.as_str())), "{b}");
    assert!(b["error"].as_str().unwrap().contains(&allow), "{b}");
    let (s, _) = call(&r, send("POST", &format!("/api/sessions/{SID}/push"), &c, json!({"confirm": true}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (_, sum) = call(&r, get(&format!("/api/sessions/{SID}/changes"), &c)).await;
    assert_eq!((sum["mayCommit"].as_bool(), sum["allowCommand"].as_str()), (Some(false), Some(allow.as_str())));
    assert_eq!(git(&e.repo, &["rev-list", "--count", "HEAD"]).trim(), "1");

    // The phone can't give itself the permission: it is told the command for the computer.
    let (s, b) = call(&r, send("PUT", "/api/device/permissions", &c, json!({"mayCommit": true}))).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::FORBIDDEN, Some("on_computer")), "{b}");
    assert!(b["error"].as_str().unwrap().contains(&allow), "{b}");
    assert!(!e.files.devices().unwrap().iter().any(|d| d.may_commit), "nothing changed");

    // On the computer (what `kl devices allow-commit` does): this phone only.
    e.files.set_may_commit(&device_id(&c)[..6], true).unwrap();
    let (_, list) = call(&r, get("/api/devices", &c)).await;
    let mine: Vec<_> =
        list["devices"].as_array().unwrap().iter().map(|d| (d["current"].as_bool().unwrap(), d["mayCommit"].as_bool().unwrap())).collect();
    assert!(mine.contains(&(true, true)) && mine.contains(&(false, false)), "only the phone allowed: {mine:?}");
    let (_, sum) = call(&r, get(&format!("/api/sessions/{SID}/changes"), &c)).await;
    assert_eq!((sum["mayCommit"].as_bool(), sum.get("allowCommand")), (Some(true), None));
    let (s, _) = call(&r, send("POST", &format!("/api/sessions/{SID}/commit"), &other, body.clone())).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "the other phone is still off");
    // Without the confirm step, nothing happens.
    let (s, b) = call(&r, send("POST", &format!("/api/sessions/{SID}/commit"), &c, json!({"message": "x", "paths": ["a.txt"]}))).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::BAD_REQUEST, Some("confirm")));
    assert_eq!(git(&e.repo, &["rev-list", "--count", "HEAD"]).trim(), "1");

    // Cross-site requests never reach the switch.
    let mut req = send("PUT", "/api/device/permissions", &c, json!({"mayCommit": false}));
    req.headers_mut().insert(header::ORIGIN, "https://evil.example".parse().unwrap());
    assert_eq!(call(&r, req).await.0, StatusCode::FORBIDDEN);
    assert!(e.files.devices().unwrap().iter().any(|d| d.may_commit));
    // The phone turns it off for itself.
    let (s, b) = call(&r, send("PUT", "/api/device/permissions", &c, json!({"mayCommit": false}))).await;
    assert_eq!((s, b["mayCommit"].as_bool()), (StatusCode::OK, Some(false)));
    assert!(!e.files.devices().unwrap().iter().any(|d| d.may_commit), "stored with the device");
    let (s, _) = call(&r, send("POST", &format!("/api/sessions/{SID}/commit"), &c, body)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn commit_with_hooks_then_push_to_bare_remote() {
    let e = env();
    let r = svc(&e.app);
    let c = phone(&e);
    e.files.set_may_commit(device_id(&c), true).unwrap();
    fs::write(e.repo.join("a.txt"), "fixed\n").unwrap();
    fs::write(e.repo.join("keep.txt"), "not chosen\n").unwrap();

    // A failing pre-commit hook blocks the commit; its output comes back.
    hook(&e.repo, "pre-commit", "#!/bin/sh\necho 'pre-commit: trailing whitespace in a.txt' >&2\nexit 1\n");
    let body = json!({"message": "Fix a", "paths": ["a.txt"], "confirm": true});
    let (s, b) = call(&r, send("POST", &format!("/api/sessions/{SID}/commit"), &c, body.clone())).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("commit_failed")), "{b}");
    assert!(b["output"].as_str().unwrap().contains("pre-commit: trailing whitespace in a.txt"), "{b}");
    assert_eq!(git(&e.repo, &["rev-list", "--count", "HEAD"]).trim(), "1");

    // A passing hook: committed, only the chosen file.
    let ran = e.dir.path().join("hook-ran");
    hook(&e.repo, "pre-commit", &format!("#!/bin/sh\ntouch '{}'\n", ran.display()));
    let (s, b) = call(&r, send("POST", &format!("/api/sessions/{SID}/commit"), &c, body)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["subject"], "Fix a");
    assert!(ran.exists(), "hooks run");
    assert_eq!(git(&e.repo, &["show", "--name-only", "--format=", "HEAD"]), "a.txt\n");
    let (_, sum) = call(&r, get(&format!("/api/sessions/{SID}/changes"), &c)).await;
    assert_eq!(sum["ahead"], 1);
    assert_eq!(sum["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect::<Vec<_>>(), ["keep.txt"]);

    let (s, b) = call(&r, send("POST", &format!("/api/sessions/{SID}/push"), &c, json!({"confirm": true}))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["upstream"], "origin/main");
    let bare = e.dir.path().join("remote.git");
    assert_eq!(git(&bare, &["rev-parse", "main"]), git(&e.repo, &["rev-parse", "HEAD"]));

    // No upstream: refused.
    git(&e.repo, &["checkout", "-q", "-b", "topic"]);
    let (s, b) = call(&r, send("POST", &format!("/api/sessions/{SID}/push"), &c, json!({"confirm": true}))).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::CONFLICT, Some("no_upstream")), "{b}");
}

#[tokio::test]
async fn changes_view_assets_are_served_and_linked() {
    let e = env();
    let r = svc(&e.app);
    for (path, mime) in [("/changes.js", "text/javascript"), ("/changes.css", "text/css")] {
        let res = r.clone().oneshot(Request::get(path).header(header::HOST, "kl.test").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        assert_eq!(res.headers().get(header::CONTENT_TYPE).unwrap(), mime, "{path}");
    }
    let (_, index) = call(&r, Request::get("/").header(header::HOST, "kl.test").body(Body::empty()).unwrap()).await;
    let index = index.as_str().unwrap().to_string();
    assert!(index.contains(r#"<script src="/changes.js" defer></script>"#) && index.contains(r#"href="/changes.css""#));
}

#[tokio::test]
async fn changes_routes_follow_the_host_and_origin_rules() {
    let e = env();
    let r = svc(&e.app);
    let c = phone(&e);
    e.files.set_may_commit(device_id(&c), true).unwrap();
    fs::write(e.repo.join("a.txt"), "changed\n").unwrap();
    let commit = json!({"message": "x", "paths": ["a.txt"], "confirm": true});
    let urls = [
        ("GET", format!("/api/sessions/{SID}/changes")),
        ("GET", format!("/api/sessions/{SID}/changes/file?path=a.txt")),
        ("POST", format!("/api/sessions/{SID}/commit")),
        ("POST", format!("/api/sessions/{SID}/push")),
        ("PUT", "/api/device/permissions".to_string()),
    ];
    for (m, u) in &urls {
        let body = if *m == "PUT" { json!({"mayCommit": false}) } else { commit.clone() };
        // A rebound DNS name: 421 before anything runs.
        let mut req = send(m, u, &c, body.clone());
        req.headers_mut().insert(header::HOST, "evil.example".parse().unwrap());
        req.headers_mut().insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        assert_eq!(call(&r, req).await.0, StatusCode::MISDIRECTED_REQUEST, "{m} {u}");
        // The right host over the wrong scheme, or another origin: 403.
        for origin in ["http://kl.test", "https://evil.example", "null"] {
            let mut req = send(m, u, &c, body.clone());
            req.headers_mut().insert(header::ORIGIN, origin.parse().unwrap());
            assert_eq!(call(&r, req).await.0, StatusCode::FORBIDDEN, "{m} {u} {origin}");
        }
        if *m != "GET" {
            let mut req = send(m, u, &c, body.clone());
            req.headers_mut().remove(header::ORIGIN);
            assert_eq!(call(&r, req).await.0, StatusCode::FORBIDDEN, "{m} {u} without Origin");
        }
    }
    assert_eq!(git(&e.repo, &["rev-list", "--count", "HEAD"]).trim(), "1", "nothing committed");
}
