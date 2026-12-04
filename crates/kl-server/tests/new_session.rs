//! `POST /api/sessions` (new agent session) and `GET /api/folders`, against an in-memory router.
//! Nothing here starts a real agent: tmux and the agent are stand-in scripts.

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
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
    dir: tempfile::TempDir,
    app: Arc<App>,
    home: PathBuf,
    cookie: String,
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A signed-in, approved phone; `home/proj` and `outside/` exist; one transcript in `home/proj`.
/// `setup` adjusts the launcher (agent and tmux programs) before the app is shared.
async fn env(setup: impl FnOnce(&mut kl_server::newsession::Launcher, &Path)) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(home.join("proj")).unwrap();
    fs::create_dir_all(dir.path().join("outside")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("outside"), home.join("escape")).unwrap();
    let paths = Paths::with(dir.path().join("data"), &home);
    paths.ensure().unwrap();
    let project = home.join(".claude/projects/-proj");
    fs::create_dir_all(&project).unwrap();
    let cwd = home.join("proj").to_string_lossy().into_owned();
    let row =
        json!({"type":"user","sessionId":"abc","cwd":cwd,"timestamp":"2026-11-05T10:00:00Z","message":{"role":"user","content":"hi"}});
    fs::write(project.join("abc.jsonl"), format!("{row}\n")).unwrap();
    let config = Config { history_days: 0, allowed_hosts: vec!["kl.test".into()], ..Config::default() };
    let mut app = App::new(paths.clone(), config);
    {
        let a = Arc::get_mut(&mut app).unwrap();
        a.probe_processes = false;
        a.discovery.get_mut().unwrap().opencode_enabled = false;
        a.launcher.claude = None;
        a.launcher.codex = None;
        a.launcher.helper = Some(PathBuf::from("/opt/kiteline/kl"));
        a.launcher.shell = Some(PathBuf::from("/bin/zsh"));
        setup(&mut a.launcher, dir.path());
    }
    app.rescan();
    let files = AuthFiles::new(&paths);
    files.set_password("correct horse").unwrap();
    let code = files.new_pair_code().unwrap();
    let r = svc(&app);
    let (s, h, _) = call(&r, post("/api/auth", json!({"password":"","pairCode":code}), None)).await;
    assert_eq!(s, StatusCode::OK);
    let cookie =
        h.get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap().trim_start_matches("kl_session=").to_string();
    Env { dir, app, home, cookie }
}

/// A phone on the LAN: it reaches the HTTPS listener (only loopback reaches the plain-HTTP one).
fn svc(app: &Arc<App>) -> Router {
    router(app.clone(), true).layer(MockConnectInfo("203.0.113.20:4000".parse::<SocketAddr>().unwrap()))
}

async fn call(r: &Router, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Value) {
    let res = r.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn post(path: &str, body: Value, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::post(path)
        .header(header::HOST, "kl.test")
        .header(header::ORIGIN, "https://kl.test")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, format!("kl_session={c}"));
    }
    b.body(Body::from(body.to_string())).unwrap()
}

fn get(path: &str, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::get(path).header(header::HOST, "kl.test");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, format!("kl_session={c}"));
    }
    b.body(Body::empty()).unwrap()
}

impl Env {
    async fn start(&self, body: Value) -> (StatusCode, Value) {
        let (s, _, b) = call(&svc(&self.app), post("/api/sessions", body, Some(&self.cookie))).await;
        (s, b)
    }
}

/// An agent "program" that exists (never run by these tests).
fn fake_agent(l: &mut kl_server::newsession::Launcher, dir: &Path) {
    let p = dir.join("bin/claude");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    script(&p, "exit 0");
    l.claude = Some(p);
    l.codex = Some(dir.join("nowhere/codex")); // whatever this machine has installed
}

#[tokio::test]
async fn needs_an_approved_phone_and_same_origin() {
    let e = env(fake_agent).await;
    let r = svc(&e.app);
    let body = json!({"agent":"claude","folder":"~/proj"});
    let (s, _, _) = call(&r, post("/api/sessions", body.clone(), None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, _) = call(&r, post("/api/sessions", body.clone(), Some("forged.cookie"))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, _) = call(&r, get("/api/folders", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // A pending phone (password, no pairing code) is refused too.
    let (s, h, _) = call(&r, post("/api/auth", json!({"password":"correct horse"}), None)).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let pending =
        h.get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap().trim_start_matches("kl_session=").to_string();
    let (s, _, b) = call(&r, post("/api/sessions", body.clone(), Some(&pending))).await;
    assert_eq!((s, b["error"].as_str()), (StatusCode::FORBIDDEN, Some("pending")));
    // Another site's page can't start anything, even with the cookie.
    let mut req = post("/api/sessions", body, Some(&e.cookie));
    req.headers_mut().insert(header::ORIGIN, "https://evil.example".parse().unwrap());
    let (s, _, _) = call(&r, req).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn folder_must_exist_and_stay_under_home() {
    let e = env(fake_agent).await;
    let outside = e.dir.path().join("outside");
    for (folder, status, code) in [
        ("~/escape", 403, "folder_refused"),
        ("~/proj/../../outside", 403, "folder_refused"),
        (outside.to_str().unwrap(), 403, "folder_refused"),
        ("/", 403, "folder_refused"),
        ("~/does-not-exist", 404, "no_folder"),
        ("/no/such/place", 403, "folder_refused"),
        ("proj", 400, "bad_folder"),
        ("", 400, "no_folder"),
        ("  ", 400, "no_folder"),
    ] {
        let (s, b) = e.start(json!({"agent":"claude","folder":folder})).await;
        assert_eq!((s.as_u16(), b["code"].as_str()), (status, Some(code)), "{folder}: {b}");
        assert!(!b["error"].as_str().unwrap().is_empty());
    }
    let (s, b) = e.start(json!({"agent":"gemini","folder":"~/proj"})).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (400, Some("bad_agent")));
    let (s, _) = e.start(json!({"agent":"claude"})).await;
    assert_eq!(s.as_u16(), 422, "folder is required");
}

#[tokio::test]
async fn agent_not_installed_and_tmux_missing() {
    let e = env(|l, dir| {
        l.claude = Some(dir.join("nowhere/claude"));
        l.codex = Some(dir.join("nowhere/codex"));
    })
    .await;
    let (s, b) = e.start(json!({"agent":"claude","folder":"~/proj"})).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (409, Some("not_installed")), "{b}");
    assert_eq!(b["error"], "Claude Code is not installed on the computer (no `claude` found).");
    let (_, _, f) = call(&svc(&e.app), get("/api/folders", Some(&e.cookie))).await;
    assert_eq!(f["agents"], json!([]), "only installed agents are offered");

    let e = env(|l, dir| {
        fake_agent(l, dir);
        l.tmux = Some(dir.join("nowhere/tmux"));
    })
    .await;
    let (s, b) = e.start(json!({"agent":"claude","folder":"~/proj"})).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (409, Some("no_tmux")), "{b}");
}

/// A stand-in tmux. `new-session` records its arguments (one per line) and a copy of the environment file,
/// then deletes the file as the real helper would, adds the session to its list and prints a pane tty
/// (the contents of `tty` if that file exists); `has-session` answers `alive` (0/1); `list-sessions`
/// prints `sessions` plus the ones it made; `kill-session` is logged.
fn fake_tmux(dir: &Path, alive: bool, sessions: &[&str]) -> PathBuf {
    let tmux = dir.join("bin/tmux");
    fs::create_dir_all(tmux.parent().unwrap()).unwrap();
    let d = dir.display();
    script(
        &tmux,
        &format!(
            r#"cmd=$2
case "$cmd" in
  new-session)
    printf '%s\n' "$@" > '{d}/tmux-args'
    echo x >> '{d}/launches'
    prev=; for a in "$@"; do [ "$prev" = takeover-exec ] && {{ cp "$a" '{d}/env-copy'; ls -l "$a" > '{d}/env-mode'; rm -f "$a"; }}; [ "$prev" = -s ] && echo "$a" >> '{d}/made'; prev=$a; done
    if [ -f '{d}/tty' ]; then cat '{d}/tty'; else echo /dev/ttys999; fi;;
  has-session) exit {alive};;
  list-sessions) printf '{list}'; cat '{d}/made' 2>/dev/null;;
  kill-session) echo "$*" >> '{d}/killed';;
  *) exit 1;;
esac"#,
            alive = if alive { 0 } else { 1 },
            list = sessions.iter().map(|s| format!("{s}\\n")).collect::<String>()
        ),
    );
    tmux
}

/// The pane command is Kiteline's helper, an environment file, the login shell and the agent program: the
/// first message never goes on a command line, no permission flags are added, no environment variable is on
/// it. (The "agent" then "exits", so the start says so instead of waiting.)
#[tokio::test]
async fn pane_command_has_no_prompt_no_flags_no_environment() {
    let e = env(|l, dir| {
        fake_agent(l, dir);
        l.tmux = Some(fake_tmux(dir, false, &[]));
    })
    .await;
    let secret = "PROMPT-MUST-NOT-BE-IN-ARGV";
    let (s, b) = e.start(json!({"agent":"claude","folder":"~/proj","prompt":secret})).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (502, Some("exited")), "{b}");
    assert_eq!(b["error"], "Claude Code exited right after starting. Run `claude` in that folder on the computer to see why.");
    let args: Vec<String> = fs::read_to_string(e.dir.path().join("tmux-args")).unwrap().lines().map(String::from).collect();
    let all = args.join("\n");
    assert!(!all.contains(secret), "{all}");
    assert!(!all.contains("--dangerously") && !all.contains("--permission-mode") && !all.contains("--yolo"), "{all}");
    let program = e.dir.path().join("bin/claude");
    let c = args.iter().position(|a| a == "-c").unwrap();
    assert_eq!(PathBuf::from(&args[c + 1]), e.home.join("proj").canonicalize().unwrap(), "starts in the folder");
    let h = args.iter().position(|a| a == "/opt/kiteline/kl").expect("helper");
    assert_eq!(args[h + 1], "takeover-exec");
    assert!(args[h + 2].ends_with(".env") && Path::new(&args[h + 2]).starts_with(e.dir.path().join("data")), "{all}");
    assert_eq!(
        args[h + 3..].iter().map(String::as_str).collect::<Vec<_>>(),
        ["--", "/bin/zsh", "-l", "-i", "-c", "exec \"$0\"", program.to_str().unwrap()],
        "interactive login shell, then the program alone"
    );
    assert!(args.iter().any(|a| a.starts_with("kl-new-claude-")), "a Kiteline-managed tmux session name");
    assert!(args.iter().all(|a| !a.contains('=')), "no environment on the command line: {all}");
    // The environment went through a private file, which is gone.
    assert!(fs::read_to_string(e.dir.path().join("env-mode")).unwrap().starts_with("-rw-------"));
    let envs = fs::read(e.dir.path().join("env-copy")).unwrap();
    let envs: Vec<String> = envs.split(|b| *b == 0).map(|v| String::from_utf8_lossy(v).into_owned()).collect();
    assert!(envs.iter().any(|v| v.starts_with("PATH=")), "{envs:?}");
    assert!(envs.iter().all(|v| !v.starts_with("CLAUDE_CODE_") && !v.starts_with("TMUX=") && !v.starts_with("TERM=")), "{envs:?}");
    assert!(!Path::new(&args[h + 2]).exists());
    // Nothing is left running.
    let killed = fs::read_to_string(e.dir.path().join("killed")).unwrap();
    assert!(killed.contains("kill-session -t =kl-new-claude-"), "{killed}");
}

/// The start goes on after the phone's connection drops; if the agent never shows up its tmux session is
/// closed; asking again with the same startId returns that result and starts nothing new.
#[tokio::test]
async fn start_survives_a_dropped_connection_and_start_ids_never_start_twice() {
    let e = env(|l, dir| {
        fake_agent(l, dir);
        l.tmux = Some(fake_tmux(dir, true, &[]));
        l.list_timeout = std::time::Duration::from_millis(1200);
    })
    .await;
    let body = json!({"agent":"claude","folder":"~/proj","startId":"start-0000-0001"});
    let r = svc(&e.app);
    let req = post("/api/sessions", body.clone(), Some(&e.cookie));
    let phone = tokio::spawn(async move { r.oneshot(req).await });
    for _ in 0..50 {
        if e.dir.path().join("launches").exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    phone.abort(); // the phone went away while the agent was starting
    let killed = e.dir.path().join("killed");
    for _ in 0..50 {
        if killed.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        fs::read_to_string(&killed).unwrap_or_default().contains("kill-session -t =kl-new-claude-"),
        "not listed → tmux session closed"
    );
    let (s, b) = e.start(body.clone()).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (504, Some("not_listed")), "{b}");
    assert!(b["error"].as_str().unwrap().contains("did not show up in the session list"), "{b}");
    assert_eq!(fs::read_to_string(e.dir.path().join("launches")).unwrap(), "x\n", "one launch for one startId");
    let (s, _, b) = call(&svc(&e.app), get("/api/starts/start-0000-0001", Some(&e.cookie))).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (504, Some("not_listed")), "the outcome can be read back: {b}");
    let (s, _, _) = call(&svc(&e.app), get("/api/starts/start-0000-0002", Some(&e.cookie))).await;
    assert_eq!(s.as_u16(), 404);
    let (s, _, _) = call(&svc(&e.app), get("/api/starts/start-0000-0001", None)).await;
    assert_eq!(s.as_u16(), 401);
    let (s, b) = e.start(json!({"agent":"claude","folder":"~/proj","startId":"bad id!"})).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (400, Some("bad_request")), "{b}");
}

/// `kl new` interrupted (Ctrl-C) while the agent is starting: its tmux session is closed.
#[tokio::test]
async fn a_cancelled_start_closes_its_tmux_session() {
    let e = env(|l, dir| {
        fake_agent(l, dir);
        l.tmux = Some(fake_tmux(dir, true, &[]));
    })
    .await;
    let req = kl_server::newsession::Request {
        agent: "claude".into(),
        folder: e.home.join("proj"),
        prompt: Some("never typed".into()),
        start_id: None,
        device: None,
    };
    let rx = kl_server::newsession::begin(&e.app, req).unwrap();
    for _ in 0..50 {
        if e.dir.path().join("launches").exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    e.app.launcher.cancel();
    let r = kl_server::newsession::until_finished(rx).await.unwrap_err();
    assert_eq!(r.code, "cancelled");
    let killed = fs::read_to_string(e.dir.path().join("killed")).unwrap();
    assert!(killed.contains("kill-session -t =kl-new-claude-"), "{killed}");
}

/// Starts at the same moment can't pass the cap together: counting and making the session are one step.
#[tokio::test]
async fn simultaneous_starts_respect_the_cap() {
    let names: Vec<String> = (0..7).map(|i| format!("kl-new-claude-00000{i}")).collect();
    let list: Vec<&str> = names.iter().map(String::as_str).collect();
    let e = env(move |l, dir| {
        fake_agent(l, dir);
        l.tmux = Some(fake_tmux(dir, false, &list));
    })
    .await;
    let (a, b, c) = tokio::join!(
        e.start(json!({"agent":"claude","folder":"~/proj"})),
        e.start(json!({"agent":"claude","folder":"~/proj"})),
        e.start(json!({"agent":"claude","folder":"~/proj"}))
    );
    let codes: Vec<&str> = [&a, &b, &c].iter().map(|(_, b)| b["code"].as_str().unwrap_or_default()).collect();
    assert_eq!(fs::read_to_string(e.dir.path().join("launches")).unwrap(), "x\n", "one more, then the cap: {codes:?}");
    assert_eq!(codes.iter().filter(|c| **c == "too_many").count(), 2, "{codes:?}");
}

/// tmux that doesn't say which terminal the pane has: refused, and its session closed.
#[tokio::test]
async fn a_pane_without_a_terminal_is_closed() {
    let e = env(|l, dir| {
        fake_agent(l, dir);
        l.tmux = Some(fake_tmux(dir, true, &[]));
        fs::write(dir.join("tty"), "").unwrap();
    })
    .await;
    let (s, b) = e.start(json!({"agent":"claude","folder":"~/proj"})).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (500, Some("no_tty")), "{b}");
    assert!(fs::read_to_string(e.dir.path().join("killed")).unwrap().contains("kill-session -t =kl-new-claude-"));
}

/// A refused start is not remembered (fix it and retry with the same startId), and a phone that drops at
/// any moment never leaves a start stuck: its outcome is known or it never began.
#[tokio::test]
async fn start_ids_after_refusals_and_early_drops() {
    let e = env(|l, dir| {
        fake_agent(l, dir);
        l.tmux = Some(fake_tmux(dir, false, &[]));
    })
    .await;
    let (s, b) = e.start(json!({"agent":"claude","folder":"~/nope","startId":"start-0000-0003"})).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (404, Some("no_folder")));
    let (s, _, _) = call(&svc(&e.app), get("/api/starts/start-0000-0003", Some(&e.cookie))).await;
    assert_eq!(s.as_u16(), 404, "refusals are not remembered");
    fs::create_dir_all(e.home.join("nope")).unwrap();
    let (s, b) = e.start(json!({"agent":"claude","folder":"~/nope","startId":"start-0000-0003"})).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (502, Some("exited")), "the retry ran: {b}");
    for (n, polls) in [(4, 0), (5, 1), (6, 3)] {
        let id = format!("start-0000-000{n}");
        let r = svc(&e.app);
        let req = post("/api/sessions", json!({"agent":"claude","folder":"~/proj","startId":id}), Some(&e.cookie));
        let phone = tokio::spawn(async move { r.oneshot(req).await });
        for _ in 0..polls {
            tokio::task::yield_now().await;
        }
        phone.abort();
        let mut last = 0;
        for _ in 0..60 {
            last = call(&svc(&e.app), get(&format!("/api/starts/{id}"), Some(&e.cookie))).await.0.as_u16();
            if last != 202 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(last == 404 || last == 502, "start {n}: {last}");
        let (s, b) = e.start(json!({"agent":"claude","folder":"~/proj","startId":id})).await;
        assert_eq!((s.as_u16(), b["code"].as_str()), (502, Some("exited")), "start {n}: {b}");
    }
}

#[tokio::test]
async fn at_most_eight_kiteline_sessions_at_once() {
    let names: Vec<String> = (0..8).map(|i| format!("kl-new-claude-00000{i}")).collect();
    let mut list: Vec<&str> = names.iter().map(String::as_str).collect();
    list.push("work"); // the person's own tmux sessions don't count
    let e = env(move |l, dir| {
        fake_agent(l, dir);
        l.tmux = Some(fake_tmux(dir, false, &list));
    })
    .await;
    let (s, b) = e.start(json!({"agent":"claude","folder":"~/proj"})).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (429, Some("too_many")), "{b}");
    assert!(b["error"].as_str().unwrap().starts_with("8 sessions started from Kiteline are still running (kl-new-claude-000000…)"), "{b}");
    assert!(!e.dir.path().join("launches").exists());
}

/// Refused starts (folder probing) have their own, looser budget; when it is used up, every start waits.
#[tokio::test]
async fn refusals_are_rate_limited() {
    let e = env(|l, dir| {
        fake_agent(l, dir);
        l.tmux = Some(fake_tmux(dir, false, &[]));
    })
    .await;
    for i in 0..kl_server::newsession::MAX_REFUSALS_PER_MINUTE {
        let folder = if i % 2 == 0 { format!("/probe/{i}") } else { "relative".into() };
        let (s, _) = e.start(json!({"agent":"claude","folder":folder})).await;
        assert_ne!(s.as_u16(), 429, "refusal {i}");
    }
    let (s, b) = e.start(json!({"agent":"claude","folder":"~/proj"})).await;
    assert_eq!((s.as_u16(), b["code"].as_str()), (429, Some("rate_limited")), "{b}");
    assert!(!e.dir.path().join("launches").exists());
}

/// The new routes sit behind the Host allow-list (DNS rebinding) like the rest of the API.
#[tokio::test]
async fn new_routes_check_the_host() {
    let e = env(fake_agent).await;
    let r = svc(&e.app);
    let mut req = post("/api/sessions", json!({"agent":"claude","folder":"~/proj"}), Some(&e.cookie));
    req.headers_mut().insert(header::HOST, "rebind.example".parse().unwrap());
    let (s, _, _) = call(&r, req).await;
    assert_eq!(s, StatusCode::MISDIRECTED_REQUEST);
    let mut req = get("/api/folders", Some(&e.cookie));
    req.headers_mut().insert(header::HOST, "rebind.example".parse().unwrap());
    let (s, _, _) = call(&r, req).await;
    assert_eq!(s, StatusCode::MISDIRECTED_REQUEST);
    // http:// Origin on an https host is another origin.
    let mut req = post("/api/sessions", json!({"agent":"claude","folder":"~/proj"}), Some(&e.cookie));
    req.headers_mut().insert(header::ORIGIN, "http://kl.test".parse().unwrap());
    let (s, _, _) = call(&r, req).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn folders_lists_recent_valid_folders_and_installed_agents() {
    let e = env(fake_agent).await;
    let (s, _, b) = call(&svc(&e.app), get("/api/folders", Some(&e.cookie))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["folders"].as_array().unwrap().len(), 1, "{b}");
    assert_eq!(b["folders"][0]["label"], "~/proj");
    assert_eq!(b["agents"], json!([{"id":"claude","name":"Claude Code"}]));
}
