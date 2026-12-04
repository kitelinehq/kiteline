//! Start a new agent session from the phone (`POST /api/sessions`) or with `kl new`.
//!
//! The agent runs in a new Kiteline-managed tmux session (`kl-new-<agent>-<id>`), in a folder under your
//! home folder (or a configured `new_session_roots` folder), with your login environment: the server's
//! environment minus terminal markers and inherited `CLAUDE_CODE_*` variables, through your login shell.
//! The command line is only the agent program: no flags, never the first message. The first message goes
//! through the normal send path once the agent shows its input line.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kl_core::{Config, Harness, LiveState, Session};
use kl_platform::term;
use serde_json::{json, Value};

use crate::send::Refused;
use crate::state::App;

/// New sessions allowed per minute (all devices together).
pub const MAX_STARTS_PER_MINUTE: usize = 6;
/// How long the new agent has to appear in the session list.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the first message waits for the agent's input line.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(25);
/// Recent folders offered by `GET /api/folders`.
pub const MAX_FOLDERS: usize = 20;

fn refuse(status: u16, code: &'static str, message: impl Into<String>) -> Refused {
    Refused { status, code, message: message.into() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    pub const ALL: [Agent; 2] = [Agent::Claude, Agent::Codex];

    pub fn parse(s: &str) -> Option<Agent> {
        match s {
            "claude" => Some(Agent::Claude),
            "codex" => Some(Agent::Codex),
            _ => None,
        }
    }
    /// Program name, also the API id.
    pub fn id(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
        }
    }
    pub fn harness(self) -> Harness {
        match self {
            Agent::Claude => Harness::Claude,
            Agent::Codex => Harness::Codex,
        }
    }
    /// Environment variable that points at another program for this agent (tests, unusual installs).
    pub fn override_var(self) -> &'static str {
        match self {
            Agent::Claude => "KL_AGENT_BIN_CLAUDE",
            Agent::Codex => "KL_AGENT_BIN_CODEX",
        }
    }
}

/// Programs and the start limit. Overrides come from `KL_AGENT_BIN_CLAUDE` / `KL_AGENT_BIN_CODEX`; tests may
/// set the fields directly.
#[derive(Debug, Default)]
pub struct Launcher {
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    /// tmux override (tests only).
    pub tmux: Option<PathBuf>,
    starts: Mutex<VecDeque<Instant>>,
}

impl Launcher {
    pub fn from_env() -> Self {
        let get = |a: Agent| std::env::var_os(a.override_var()).filter(|v| !v.is_empty()).map(PathBuf::from);
        Launcher { claude: get(Agent::Claude), codex: get(Agent::Codex), ..Default::default() }
    }

    /// The agent program, if installed (an override that doesn't exist means "not installed").
    pub fn program(&self, agent: Agent) -> Option<PathBuf> {
        let over = match agent {
            Agent::Claude => &self.claude,
            Agent::Codex => &self.codex,
        };
        match over {
            Some(p) => p.is_file().then(|| p.clone()),
            None => term::find_program(agent.id()),
        }
    }

    pub fn tmux(&self) -> Option<PathBuf> {
        match &self.tmux {
            Some(p) => p.is_file().then(|| p.clone()),
            None => term::find_program("tmux"),
        }
    }

    pub fn installed(&self) -> Vec<Agent> {
        Agent::ALL.into_iter().filter(|a| self.program(*a).is_some()).collect()
    }

    /// One more start, unless the minute's budget is used up.
    fn take_start(&self) -> bool {
        let mut q = self.starts.lock().unwrap();
        let now = Instant::now();
        while q.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60)) {
            q.pop_front();
        }
        if q.len() >= MAX_STARTS_PER_MINUTE {
            return false;
        }
        q.push_back(now);
        true
    }
}

fn expand_tilde(p: &str, home: &Path) -> Option<PathBuf> {
    if p == "~" {
        Some(home.to_path_buf())
    } else if let Some(rest) = p.strip_prefix("~/") {
        Some(home.join(rest))
    } else if p.starts_with('/') {
        Some(PathBuf::from(p))
    } else {
        None
    }
}

/// Folders new sessions may start under: home and `new_session_roots`, symlinks resolved. Missing roots are skipped.
pub fn allowed_roots(home: &Path, config: &Config) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for r in std::iter::once(home.to_string_lossy().into_owned()).chain(config.new_session_roots.iter().cloned()) {
        match expand_tilde(r.trim(), home).map(|p| p.canonicalize()) {
            Some(Ok(p)) => out.push(p),
            _ => tracing::warn!(root = %r, "new_session_roots: not an existing absolute folder, ignored"),
        }
    }
    out
}

/// The folder to start in: an existing directory under one of `roots`, symlinks resolved first.
pub fn check_folder(input: &str, home: &Path, roots: &[PathBuf]) -> Result<PathBuf, Refused> {
    let input = input.trim();
    if input.is_empty() {
        return Err(refuse(400, "no_folder", "Choose a folder."));
    }
    if input.len() > 4096 || input.contains('\0') {
        return Err(refuse(400, "bad_folder", "That folder path is not valid."));
    }
    let path = expand_tilde(input, home).ok_or_else(|| refuse(400, "bad_folder", "Use a full path, starting with / or ~/."))?;
    let real = path.canonicalize().map_err(|_| refuse(404, "no_folder", format!("There is no folder {input} on the computer.")))?;
    if !real.is_dir() {
        return Err(refuse(400, "not_a_folder", format!("{input} is a file, not a folder.")));
    }
    if !roots.iter().any(|r| real.starts_with(r)) {
        return Err(refuse(
            403,
            "folder_refused",
            "Kiteline only starts agents in folders inside your home folder (or a folder listed in new_session_roots in config.toml).",
        ));
    }
    Ok(real)
}

/// `~/…` for a folder under home, else the full path.
pub fn label(path: &Path, home: &Path) -> String {
    let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Recent session folders that would be accepted, most recent first, without repeats.
pub fn recent_folders(sessions: &[Session], home: &Path, roots: &[PathBuf]) -> Vec<Value> {
    let mut by_time: Vec<&Session> = sessions.iter().filter(|s| !s.cwd.is_empty()).collect();
    by_time.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
    let mut seen_raw = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for s in by_time {
        if out.len() >= MAX_FOLDERS {
            break;
        }
        if !seen_raw.insert(s.cwd.as_str()) {
            continue;
        }
        let Ok(real) = check_folder(&s.cwd, home, roots) else { continue };
        if seen.insert(real.clone()) {
            out.push(json!({ "path": real.to_string_lossy(), "label": label(&real, home) }));
        }
    }
    out
}

/// Environment for the new agent: this process's environment without terminal markers and nested-agent
/// variables (as for take over), our test overrides dropped, a TERM for tmux, and the program's folder on PATH
/// (an npm-installed agent finds `node` next to it even under a service's short PATH).
pub fn agent_env(vars: impl IntoIterator<Item = (String, String)>, program: &Path) -> Vec<String> {
    let mut path = None;
    let mut out: Vec<String> = Vec::new();
    for (k, v) in vars {
        if k.is_empty() || k.contains('=') || crate::takeover::drop_var(&k) || k == "TERM" || k.starts_with("KL_AGENT_BIN_") {
            continue;
        }
        if k == "PATH" {
            path = Some(v);
            continue;
        }
        out.push(format!("{k}={v}"));
    }
    let mut dirs: Vec<PathBuf> =
        path.as_deref().map(|p| std::env::split_paths(p).collect()).unwrap_or_else(|| vec!["/usr/bin".into(), "/bin".into()]);
    if let Some(dir) = program.parent() {
        if !dirs.iter().any(|d| d == dir) {
            dirs.insert(0, dir.to_path_buf());
        }
    }
    let joined = std::env::join_paths(dirs).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    out.push(format!("PATH={joined}"));
    out.push("TERM=xterm-256color".into());
    out
}

/// The user's login shell when it is a POSIX-style one we can hand `-l -c 'exec "$0"'` to.
pub fn login_shell() -> Option<PathBuf> {
    let from_env = std::env::var_os("SHELL").map(PathBuf::from);
    let from_passwd = || unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_shell.is_null() {
            return None;
        }
        Some(PathBuf::from(std::ffi::CStr::from_ptr((*pw).pw_shell).to_string_lossy().into_owned()))
    };
    let shell = from_env.filter(|p| p.is_absolute()).or_else(from_passwd)?;
    let name = shell.file_name()?.to_str()?;
    (matches!(name, "sh" | "bash" | "zsh" | "ksh" | "dash") && shell.is_file()).then_some(shell)
}

/// The pane command: `env -i <env> [<shell> -l -c 'exec "$0"'] <program>`. Nothing else: no flags, no prompt.
pub fn launch_argv(env: &[String], shell: Option<&Path>, program: &Path) -> Vec<OsString> {
    let mut v: Vec<OsString> = vec!["/usr/bin/env".into(), "-i".into()];
    v.extend(env.iter().map(OsString::from));
    if let Some(sh) = shell {
        v.extend([sh.as_os_str().to_owned(), "-l".into(), "-c".into(), "exec \"$0\"".into()]);
    }
    v.push(program.as_os_str().to_owned());
    v
}

/// What a start request asks for, checked.
#[derive(Debug)]
pub struct Plan {
    pub agent: Agent,
    pub program: PathBuf,
    pub tmux: PathBuf,
    pub folder: PathBuf,
    pub prompt: Option<String>,
}

/// All checks before anything runs, in the order the phone should hear about them.
pub fn plan(app: &App, agent: &str, folder: &str, prompt: Option<&str>) -> Result<Plan, Refused> {
    let agent = Agent::parse(agent).ok_or_else(|| refuse(400, "bad_agent", "Choose Claude Code or Codex."))?;
    let prompt = match prompt.map(term::sanitize) {
        Some(p) if p.len() > term::MAX_PROMPT_BYTES => return Err(refuse(413, "too_long", "First message too long (100 KB max).")),
        Some(p) if !p.trim().is_empty() => Some(p),
        _ => None,
    };
    let roots = allowed_roots(&app.paths.home, &app.config);
    let folder = check_folder(folder, &app.paths.home, &roots)?;
    let program = app.launcher.program(agent).ok_or_else(|| {
        refuse(
            409,
            "not_installed",
            format!("{} is not installed on the computer (no `{}` found).", agent.harness().display_name(), agent.id()),
        )
    })?;
    let tmux = app
        .launcher
        .tmux()
        .ok_or_else(|| refuse(409, "no_tmux", "Install tmux on the computer first (brew install tmux / apt install tmux)."))?;
    Ok(Plan { agent, program, tmux, folder, prompt })
}

/// A started agent: its tmux session and pane tty (`ttys004`, `pts/3`).
#[derive(Debug, Clone)]
pub struct Started {
    pub tmux_name: String,
    pub tty: String,
}

fn tmux_cmd(bin: &Path) -> Command {
    let mut c = Command::new(bin);
    c.arg("-u"); // UTF-8 client even without a UTF-8 locale (D21)
                 // Inside another tmux, `TMUX` would pick that server; the default server is the one `tmux attach` uses.
    c.env_remove("TMUX").env_remove("TMUX_PANE");
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("CLAUDE_CODE_") {
            c.env_remove(k);
        }
    }
    c
}

/// Blocking. Create the tmux session running the agent.
pub fn launch(p: &Plan) -> Result<Started, Refused> {
    let suffix: String = format!("{:08x}", rand::random::<u32>()).chars().take(6).collect();
    let name = format!("kl-new-{}-{suffix}", p.agent.id());
    let env = agent_env(std::env::vars(), &p.program);
    let shell = login_shell();
    let mut cmd = tmux_cmd(&p.tmux);
    cmd.args(["new-session", "-d", "-P", "-F", "#{pane_tty}", "-s", &name, "-x", "160", "-y", "45", "-c"]).arg(&p.folder);
    cmd.args(launch_argv(&env, shell.as_deref(), &p.program));
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| refuse(500, "tmux", format!("tmux failed: {e}")))?;
    if !out.status.success() {
        return Err(refuse(500, "tmux", format!("tmux: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    let tty = String::from_utf8_lossy(&out.stdout).trim().trim_start_matches("/dev/").to_string();
    tracing::info!(agent = p.agent.id(), tmux = %name, tty = %tty, "new session: agent started in tmux");
    Ok(Started { tmux_name: name, tty })
}

fn tmux_alive(tmux: &Path, name: &str) -> bool {
    tmux_cmd(tmux)
        .args(["has-session", "-t", &format!("={name}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Blocking. Rescan until a live session runs on the new pane's tty.
pub fn wait_listed(app: &App, p: &Plan, st: &Started, timeout: Duration) -> Result<String, Refused> {
    let t0 = Instant::now();
    loop {
        app.rescan();
        let found = app
            .snapshot
            .read()
            .unwrap()
            .sessions
            .iter()
            .find(|s| s.live_state != LiveState::History && !st.tty.is_empty() && s.tty == st.tty && s.harness == p.agent.harness())
            .map(|s| s.id.clone());
        if let Some(id) = found {
            return Ok(id);
        }
        if !tmux_alive(&p.tmux, &st.tmux_name) {
            return Err(refuse(
                502,
                "exited",
                format!(
                    "{} exited right after starting. Run `{}` in that folder on the computer to see why.",
                    p.agent.harness().display_name(),
                    p.agent.id()
                ),
            ));
        }
        if t0.elapsed() > timeout {
            return Err(refuse(
                504,
                "not_listed",
                format!(
                    "{} started, but did not show up in the session list within {} s. At the computer: tmux attach -t {}",
                    p.agent.harness().display_name(),
                    timeout.as_secs(),
                    st.tmux_name
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

/// Type the first message through the normal send path, waiting while the agent is still drawing its input line.
pub async fn deliver_first(app: &Arc<App>, id: &str, text: &str) -> Value {
    let delivery = format!("new-{:016x}", rand::random::<u64>());
    let t0 = Instant::now();
    loop {
        match crate::send::send(app.clone(), id, text.to_string(), &delivery).await {
            Ok(v) => return json!({ "status": v["status"] }),
            Err(r) if matches!(r.code, "no_prompt" | "not_foreground") && t0.elapsed() < PROMPT_TIMEOUT => {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(r) => return json!({ "error": r.message, "code": r.code }),
        }
    }
}

/// The whole start: rate limit, checks, tmux, wait for the session, first message.
/// `Ok` is `{id, tmux, attach, prompt?}`; `prompt` is `{status}` or `{error, code}`.
pub async fn start(app: Arc<App>, agent: &str, folder: &str, prompt: Option<&str>) -> Result<Value, Refused> {
    let plan = plan(&app, agent, folder, prompt)?;
    if !app.launcher.take_start() {
        return Err(refuse(429, "rate_limited", "Too many new sessions in the last minute. Wait a minute."));
    }
    let a2 = app.clone();
    let (plan, st, id) = tokio::task::spawn_blocking(move || {
        let st = launch(&plan)?;
        let id = wait_listed(&a2, &plan, &st, LIST_TIMEOUT)?;
        Ok::<_, Refused>((plan, st, id))
    })
    .await
    .map_err(|_| refuse(500, "internal", "start task failed"))??;
    app.wake.notify_one();
    let mut body = json!({ "id": id, "tmux": st.tmux_name, "attach": format!("tmux attach -t {}", st.tmux_name) });
    if let Some(text) = &plan.prompt {
        body["prompt"] = deliver_first(&app, &id, text).await;
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[OsString]) -> Vec<String> {
        v.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn argv_is_only_env_shell_and_program() {
        let env = vec!["HOME=/h".to_string(), "PATH=/bin".to_string()];
        assert_eq!(
            s(&launch_argv(&env, Some(Path::new("/bin/zsh")), Path::new("/opt/claude"))),
            ["/usr/bin/env", "-i", "HOME=/h", "PATH=/bin", "/bin/zsh", "-l", "-c", "exec \"$0\"", "/opt/claude"]
        );
        assert_eq!(s(&launch_argv(&env, None, Path::new("/opt/codex"))), ["/usr/bin/env", "-i", "HOME=/h", "PATH=/bin", "/opt/codex"]);
    }

    #[test]
    fn env_drops_markers_and_puts_the_program_dir_on_path() {
        let vars = [
            ("CLAUDE_CODE_ENTRYPOINT", "cli"),
            ("CLAUDECODE", "1"),
            ("TMUX", "/tmp/x,1,0"),
            ("TERM_PROGRAM", "vscode"),
            ("TERM", "dumb"),
            ("KL_AGENT_BIN_CLAUDE", "/x"),
            ("HOME", "/h"),
            ("ANTHROPIC_API_KEY", "k"),
            ("PATH", "/usr/bin:/bin"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let env = agent_env(vars, Path::new("/opt/node/bin/claude"));
        assert_eq!(env, ["HOME=/h", "ANTHROPIC_API_KEY=k", "PATH=/opt/node/bin:/usr/bin:/bin", "TERM=xterm-256color"]);
        let env = agent_env([("PATH".to_string(), "/opt/node/bin:/bin".to_string())], Path::new("/opt/node/bin/claude"));
        assert_eq!(env[0], "PATH=/opt/node/bin:/bin", "not added twice");
    }

    #[test]
    fn folders_must_exist_and_stay_under_a_root() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let outside = t.path().join("outside");
        std::fs::create_dir_all(home.join("proj/sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(home.join("file.txt"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, home.join("escape")).unwrap();
        std::os::unix::fs::symlink(home.join("proj"), home.join("link-in")).unwrap();
        let roots = allowed_roots(&home, &Config::default());
        let real = |p: &Path| p.canonicalize().unwrap();
        assert_eq!(check_folder("~/proj", &home, &roots).unwrap(), real(&home.join("proj")));
        assert_eq!(check_folder(home.join("proj/sub").to_str().unwrap(), &home, &roots).unwrap(), real(&home.join("proj/sub")));
        assert_eq!(check_folder("~", &home, &roots).unwrap(), real(&home));
        assert_eq!(check_folder("~/link-in", &home, &roots).unwrap(), real(&home.join("proj")), "symlink inside home is fine");
        assert_eq!(check_folder("~/escape", &home, &roots).unwrap_err().code, "folder_refused", "symlink out of home");
        assert_eq!(check_folder("~/proj/../../outside", &home, &roots).unwrap_err().code, "folder_refused");
        assert_eq!(check_folder(outside.to_str().unwrap(), &home, &roots).unwrap_err().code, "folder_refused");
        assert_eq!(check_folder("/", &home, &roots).unwrap_err().code, "folder_refused");
        assert_eq!(check_folder("~/nope", &home, &roots).unwrap_err().code, "no_folder");
        assert_eq!(check_folder("~/file.txt", &home, &roots).unwrap_err().code, "not_a_folder");
        assert_eq!(check_folder("proj", &home, &roots).unwrap_err().code, "bad_folder", "relative paths are refused");
        assert_eq!(check_folder("  ", &home, &roots).unwrap_err().code, "no_folder");
        // A configured root opens another tree.
        let cfg = Config { new_session_roots: vec![outside.to_string_lossy().into_owned()], ..Config::default() };
        let roots = allowed_roots(&home, &cfg);
        assert_eq!(check_folder("~/escape", &home, &roots).unwrap(), real(&outside));
    }

    #[test]
    fn recent_folders_are_deduped_newest_first_and_valid() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        for d in ["a", "b", "c"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        let at = |m: i64| chrono::Utc::now() - chrono::Duration::minutes(m);
        let mk = |cwd: String, m: i64| {
            let mut s = Session::new(Harness::Claude, format!("{cwd}{m}"), at(m));
            s.cwd = cwd;
            s
        };
        let p = |d: &str| home.join(d).to_string_lossy().into_owned();
        let sessions = vec![
            mk(p("a"), 30),
            mk(p("b"), 5),
            mk(p("a"), 1),
            mk("/etc".into(), 0),
            mk(p("gone"), 2),
            mk(p("c"), 50),
            mk(String::new(), 0),
        ];
        let roots = allowed_roots(&home, &Config::default());
        let got: Vec<String> = recent_folders(&sessions, &home, &roots).iter().map(|v| v["label"].as_str().unwrap().to_string()).collect();
        assert_eq!(got, ["~/a", "~/b", "~/c"]);
    }

    #[test]
    fn start_limit() {
        let l = Launcher::default();
        for _ in 0..MAX_STARTS_PER_MINUTE {
            assert!(l.take_start());
        }
        assert!(!l.take_start());
    }
}
