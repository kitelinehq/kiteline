//! Start a new agent session from the phone (`POST /api/sessions`) or with `kl new`.
//!
//! The agent runs in a new Kiteline-managed tmux session (`kl-new-<agent>-<id>`), in a folder under your
//! home folder (or a configured `new_session_roots` folder). Its environment is the server's minus terminal
//! markers and inherited `CLAUDE_CODE_*` variables; it goes to the pane through a `0600` file read by the
//! hidden `kl takeover-exec` helper (never on a command line), and the pane keeps its own `TMUX`,
//! `TMUX_PANE` and `TERM`. Then your login shell starts as an interactive login shell (zsh, bash) and
//! `exec`s the agent program, as a new terminal window would. No flags, never the first message: that goes
//! through the normal send path once the agent shows its input line.
//!
//! A start runs in its own task: a dropped phone connection doesn't stop it. The phone gets an answer as
//! soon as the session is listed; how the first message went comes on the event stream (`start`) and from
//! asking again with the same `startId`. Any failure after tmux started closes that tmux session.

use std::collections::{HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kl_core::{Config, Harness, LiveState, Session};
use kl_platform::live::LiveProbe;
use kl_platform::term;
use serde_json::{json, Value};
use tokio::sync::{broadcast, watch};

use crate::send::Refused;
use crate::state::App;

/// New sessions allowed per minute (all devices together).
pub const MAX_STARTS_PER_MINUTE: usize = 6;
/// Refused start requests allowed per minute (folder probing, typos) before all starts wait a minute.
pub const MAX_REFUSALS_PER_MINUTE: usize = 30;
/// Kiteline-started tmux sessions (`kl-new-*`) that may run at once.
pub const MAX_LIVE: usize = 8;
/// How long the new agent has to appear in the session list.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the first message waits for the agent's input line.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(25);
/// How long a new agent listed only as a placeholder may take to be listed under its own id.
const PLACEHOLDER_GRACE: Duration = Duration::from_secs(2);
/// Recent folders offered by `GET /api/folders`.
pub const MAX_FOLDERS: usize = 20;
/// Start results kept for `startId` repeats.
const REMEMBERED: usize = 64;
/// Name prefix of the tmux sessions Kiteline starts.
pub const PREFIX: &str = "kl-new-";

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

/// Events in the last minute.
#[derive(Debug, Default)]
struct Limiter(Mutex<VecDeque<Instant>>);

impl Limiter {
    fn recent(&self) -> std::sync::MutexGuard<'_, VecDeque<Instant>> {
        let mut q = self.0.lock().unwrap();
        while q.front().is_some_and(|t| t.elapsed() > Duration::from_secs(60)) {
            q.pop_front();
        }
        q
    }
    fn count(&self) -> usize {
        self.recent().len()
    }
    fn add(&self) {
        self.recent().push_back(Instant::now());
    }
    /// One more, unless `max` are used up.
    fn take(&self, max: usize) -> bool {
        let mut q = self.recent();
        if q.len() >= max {
            return false;
        }
        q.push_back(Instant::now());
        true
    }
}

/// A folder new sessions may start under, as configured and with symlinks resolved.
#[derive(Debug, Clone)]
pub struct Root {
    given: PathBuf,
    real: PathBuf,
}

/// A tmux pane Kiteline started, until its agent is gone: lets the scan list the agent before it has a
/// transcript, and never mistake it for an older session.
#[derive(Debug)]
struct Pane {
    tty: String,
    harness: Harness,
    /// Unix seconds just before tmux ran: the agent process started at or after this.
    launched: u64,
    at: Instant,
    /// Sessions listed before the start: the new agent is none of them.
    before: HashSet<String>,
}

/// How a start is going. `Listed` and `Finished(Ok)` carry `{id, tmux, attach, startId, prompt?}`.
#[derive(Debug, Clone)]
pub enum Progress {
    Starting,
    /// Listed; the first message (if any) is still on its way (`prompt: {status: "pending"}`).
    Listed(Value),
    Finished(Result<Value, Refused>),
}

/// Agent programs, allowed folders, limits and starts in progress. Overrides come from
/// `KL_AGENT_BIN_CLAUDE` / `KL_AGENT_BIN_CODEX`; tests may set the public fields directly.
#[derive(Debug)]
pub struct Launcher {
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    /// tmux override (tests only).
    pub tmux: Option<PathBuf>,
    /// The program that has the `takeover-exec` helper (default: this program).
    pub helper: Option<PathBuf>,
    /// Login shell override (default: `$SHELL`, else the user database).
    pub shell: Option<PathBuf>,
    pub list_timeout: Duration,
    /// Allowed folders, checked once at startup.
    pub roots: Vec<Root>,
    starts: Limiter,
    refusals: Limiter,
    panes: Mutex<Vec<Pane>>,
    /// Placeholder id → the id of the session it became.
    aliases: Mutex<VecDeque<(String, String)>>,
    results: Mutex<VecDeque<(String, watch::Receiver<Progress>)>>,
    cancelled: AtomicBool,
    /// Held from counting the `kl-new-*` sessions until tmux made the new one, so starts at the same time
    /// can't pass the cap together.
    launching: Mutex<()>,
    /// First-message outcomes, for the event stream: `{startId, id, prompt}`.
    pub events: broadcast::Sender<Value>,
}

impl Launcher {
    pub fn new(home: &Path, config: &Config) -> Self {
        let get = |a: Agent| std::env::var_os(a.override_var()).filter(|v| !v.is_empty()).map(PathBuf::from);
        Launcher {
            claude: get(Agent::Claude),
            codex: get(Agent::Codex),
            tmux: None,
            helper: None,
            shell: None,
            list_timeout: LIST_TIMEOUT,
            roots: allowed_roots(home, config),
            starts: Limiter::default(),
            refusals: Limiter::default(),
            panes: Mutex::new(Vec::new()),
            aliases: Mutex::new(VecDeque::new()),
            results: Mutex::new(VecDeque::new()),
            cancelled: AtomicBool::new(false),
            launching: Mutex::new(()),
            events: broadcast::channel(16).0,
        }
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

    /// Stop starts that are still waiting for their agent (`kl new` on Ctrl-C); their tmux sessions close.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// The session a placeholder id became, once its transcript exists.
    pub fn alias(&self, id: &str) -> Option<String> {
        self.aliases.lock().unwrap().iter().find(|(k, _)| k == id).map(|(_, v)| v.clone())
    }

    /// How a start with this `startId` is going, if it is remembered.
    pub fn progress(&self, start_id: &str) -> Option<Progress> {
        self.results.lock().unwrap().iter().find(|(k, _)| k == start_id).map(|(_, rx)| rx.borrow().clone())
    }

    /// A start refused before it reached [`begin`] (a folder that isn't a path): counts towards the
    /// refusal limit.
    pub fn note_refusal(&self) {
        self.refusals.add();
    }

    /// After the live-state pass: list each agent in a pane we started even before it has a transcript
    /// (a placeholder keyed by pid + start time), and never let it stand for a session that existed before.
    pub fn place_new_panes(&self, sessions: &mut Vec<Session>, probe: &LiveProbe) {
        let mut panes = self.panes.lock().unwrap();
        let ours = |p: &Pane, a: &kl_platform::AgentProc| {
            !p.tty.is_empty() && a.harness == p.harness && a.info.tty == p.tty && a.info.start + 1 >= p.launched
        };
        panes.retain(|p| p.at.elapsed() < self.list_timeout + Duration::from_secs(30) || probe.agents.iter().any(|a| ours(p, a)));
        let new_pid = |pid: i32| panes.iter().any(|p| probe.agents.iter().any(|a| a.info.pid == pid && ours(p, a)));
        for p in panes.iter() {
            for a in probe.agents.iter().filter(|a| ours(p, a)) {
                let (pid, start) = (a.info.pid, a.info.start);
                // Only a folder guess is undone: the agent's own record (Claude) or its open transcript says
                // exactly which session it runs, e.g. an older session resumed in this pane.
                let exact = |s: &Session| {
                    probe.claude.get(&s.native_id).is_some_and(|r| r.pid == pid)
                        || s.file.as_ref().and_then(|f| probe.open.get(f)) == Some(&pid)
                };
                let older: Vec<usize> = (0..sessions.len())
                    .filter(|&i| sessions[i].pid == Some(pid) && p.before.contains(&sessions[i].id) && !exact(&sessions[i]))
                    .collect();
                for i in older {
                    tracing::debug!(session = %sessions[i].id, pid, "new session: not tying the new agent to an older session");
                    // The folder guess picked the new agent; the older session's own agent, if it still runs, is
                    // another process in that folder that no session holds.
                    let used: HashSet<i32> = sessions.iter().filter_map(|s| s.pid).collect();
                    let s = &sessions[i];
                    let own = probe.agents.iter().find(|o| {
                        o.harness == s.harness
                            && !used.contains(&o.info.pid)
                            && !new_pid(o.info.pid)
                            && s.updated_at.timestamp() + 5 >= o.info.start as i64
                            && o.info.cwd.as_deref().is_some_and(|c| same_dir(c, &s.cwd))
                    });
                    let s = &mut sessions[i];
                    match own {
                        Some(o) => {
                            s.live_state = match (s.harness, &s.file) {
                                (Harness::Codex, Some(f)) => kl_parsers::codex::work_state(f),
                                _ => LiveState::Open,
                            };
                            s.pid = Some(o.info.pid);
                            s.pid_start = Some(o.info.start);
                            s.tty = o.info.tty.clone();
                        }
                        None => {
                            s.live_state = LiveState::History;
                            s.pid = None;
                            s.pid_start = None;
                            s.tty.clear();
                        }
                    }
                    s.live_exact = false;
                }
                let at = chrono::DateTime::from_timestamp(start as i64, 0).unwrap_or_else(chrono::Utc::now);
                let mut ph = Session::new(a.harness, format!("new-{pid}-{start}"), at);
                match sessions.iter().find(|s| s.pid == Some(pid) && s.pid_start == Some(start)) {
                    Some(s) if s.id != ph.id => {
                        let mut al = self.aliases.lock().unwrap();
                        if !al.iter().any(|(k, _)| *k == ph.id) {
                            if al.len() >= REMEMBERED {
                                al.pop_front();
                            }
                            al.push_back((ph.id.clone(), s.id.clone()));
                        }
                    }
                    Some(_) => {}
                    None => {
                        ph.title = "New session".into();
                        ph.cwd = a.info.cwd.as_ref().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
                        ph.live_state = LiveState::Open;
                        ph.pid = Some(pid);
                        ph.pid_start = Some(start);
                        ph.tty = a.info.tty.clone();
                        sessions.push(ph);
                    }
                }
            }
        }
    }
}

fn same_dir(a: &Path, b: &str) -> bool {
    !b.is_empty() && (a == Path::new(b) || a.canonicalize().ok().zip(Path::new(b).canonicalize().ok()).is_some_and(|(x, y)| x == y))
}

fn expand_tilde(p: &Path, home: &Path) -> PathBuf {
    match p.strip_prefix("~") {
        Ok(rest) => home.join(rest),
        Err(_) => p.to_path_buf(),
    }
}

/// Folders new sessions may start under: home and `new_session_roots`. Missing roots are skipped (logged
/// once, here).
pub fn allowed_roots(home: &Path, config: &Config) -> Vec<Root> {
    let mut out = Vec::new();
    for r in std::iter::once(home.to_path_buf()).chain(config.new_session_roots.iter().map(|r| PathBuf::from(r.trim()))) {
        let given = expand_tilde(&r, home);
        match given.canonicalize() {
            Ok(real) if given.is_absolute() && real.is_dir() => out.push(Root { given: lexical(&given), real }),
            _ => tracing::warn!(root = ?r, "new_session_roots: not an existing absolute folder, ignored"),
        }
    }
    out
}

/// `..` and `.` resolved without touching the disk.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// What the phone typed, as a path: `~`, `~/…` or absolute. The caller trims it.
pub fn folder_input(input: &str, home: &Path) -> Result<PathBuf, Refused> {
    if input.is_empty() {
        return Err(refuse(400, "no_folder", "Choose a folder."));
    }
    if input.len() > 4096 || input.contains('\0') {
        return Err(refuse(400, "bad_folder", "That folder path is not valid."));
    }
    let p = Path::new(input);
    if !(p.is_absolute() || p.starts_with("~")) {
        return Err(refuse(400, "bad_folder", "Use a full path, starting with / or ~/."));
    }
    Ok(expand_tilde(p, home))
}

fn folder_refused() -> Refused {
    refuse(
        403,
        "folder_refused",
        "Kiteline only starts agents in folders inside your home folder (or a folder listed in new_session_roots in config.toml).",
    )
}

/// The folder to start in: an existing directory under one of `roots`, symlinks resolved. A path outside
/// the roots is refused before anything about it is looked up, so the answer never says what exists there.
pub fn check_folder(path: &Path, roots: &[Root]) -> Result<PathBuf, Refused> {
    if !path.is_absolute() {
        return Err(refuse(400, "bad_folder", "Use a full path, starting with / or ~/."));
    }
    let lex = lexical(path);
    if !roots.iter().any(|r| lex.starts_with(&r.given) || lex.starts_with(&r.real)) {
        return Err(folder_refused());
    }
    let real =
        path.canonicalize().map_err(|_| refuse(404, "no_folder", format!("There is no folder {} on the computer.", path.display())))?;
    if !roots.iter().any(|r| real.starts_with(&r.real)) {
        return Err(folder_refused());
    }
    if !real.is_dir() {
        return Err(refuse(400, "not_a_folder", format!("{} is a file, not a folder.", path.display())));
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
pub fn recent_folders(sessions: &[Session], home: &Path, roots: &[Root]) -> Vec<Value> {
    let mut by_time: Vec<&Session> = sessions.iter().filter(|s| !s.cwd.is_empty()).collect();
    by_time.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
    let mut seen_raw = HashSet::new();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for s in by_time {
        if out.len() >= MAX_FOLDERS {
            break;
        }
        if !seen_raw.insert(s.cwd.as_str()) {
            continue;
        }
        let Ok(real) = check_folder(Path::new(&s.cwd), roots) else { continue };
        if seen.insert(real.clone()) {
            out.push(json!({ "path": real.to_string_lossy(), "label": label(&real, home) }));
        }
    }
    out
}

/// Environment for the new agent, as `K=V` entries: this process's environment without terminal markers
/// and nested-agent variables (as for take over), our test overrides and `TERM` dropped (the pane's own
/// `TERM` from tmux is kept by the helper), and the program's folder on PATH (an npm-installed agent finds
/// `node` next to it even under a service's short PATH). Values need not be UTF-8.
pub fn agent_env(vars: impl IntoIterator<Item = (OsString, OsString)>, program: &Path) -> Vec<OsString> {
    let mut path = None;
    let mut out: Vec<OsString> = Vec::new();
    for (k, v) in vars {
        let name = k.to_string_lossy();
        if name.is_empty() || name.contains('=') || crate::takeover::drop_var(&name) || name == "TERM" || name.starts_with("KL_AGENT_BIN_")
        {
            continue;
        }
        if name == "PATH" {
            path = Some(v);
            continue;
        }
        let mut e = k.clone();
        e.push("=");
        e.push(&v);
        out.push(e);
    }
    let mut dirs: Vec<PathBuf> =
        path.as_deref().map(|p| std::env::split_paths(p).collect()).unwrap_or_else(|| vec!["/usr/bin".into(), "/bin".into()]);
    if let Some(dir) = program.parent() {
        if !dirs.iter().any(|d| d == dir) {
            dirs.insert(0, dir.to_path_buf());
        }
    }
    let mut e = OsString::from("PATH=");
    e.push(std::env::join_paths(dirs).unwrap_or_default());
    out.push(e);
    out
}

/// The user's login shell when it is a POSIX-style one we can hand `-c 'exec "$0"'` to.
pub fn login_shell() -> Option<PathBuf> {
    let from_env = std::env::var_os("SHELL").map(PathBuf::from);
    let from_passwd = || unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_shell.is_null() {
            return None;
        }
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(OsStr::from_bytes(std::ffi::CStr::from_ptr((*pw).pw_shell).to_bytes())))
    };
    let shell = from_env.filter(|p| p.is_absolute()).or_else(from_passwd)?;
    let name = shell.file_name()?.to_str()?;
    (matches!(name, "sh" | "bash" | "zsh" | "ksh" | "dash") && shell.is_file()).then_some(shell)
}

/// `<shell> -l [-i] -c 'exec "$0"'`: a login shell, interactive for zsh and bash so `.zshrc` (and a
/// `.bash_profile` that sources `.bashrc`) run as in a new terminal window. `$0` is the agent program.
pub fn shell_args(shell: &Path) -> Vec<OsString> {
    let mut v: Vec<OsString> = vec![shell.into(), "-l".into()];
    if matches!(shell.file_name().and_then(OsStr::to_str), Some("zsh" | "bash")) {
        v.push("-i".into());
    }
    v.extend(["-c".into(), "exec \"$0\"".into()]);
    v
}

/// The pane command: `<kl> takeover-exec <env file> -- [<shell> -l -i -c 'exec "$0"'] <program>`.
/// No environment, no flags, no prompt.
pub fn pane_argv(helper: &Path, env_file: &Path, shell: Option<&Path>, program: &Path) -> Vec<OsString> {
    let mut v: Vec<OsString> = vec![helper.into(), crate::takeover::ENV_HELPER.into(), env_file.into(), "--".into()];
    if let Some(sh) = shell {
        v.extend(shell_args(sh));
    }
    v.push(program.into());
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
pub fn plan(app: &App, agent: &str, folder: &Path, prompt: Option<&str>) -> Result<Plan, Refused> {
    let agent = Agent::parse(agent).ok_or_else(|| refuse(400, "bad_agent", "Choose Claude Code or Codex."))?;
    let prompt = match prompt.map(term::sanitize) {
        Some(p) if p.len() > term::MAX_PROMPT_BYTES => return Err(refuse(413, "too_long", "First message too long (100 KB max).")),
        Some(p) if !p.trim().is_empty() => Some(p),
        _ => None,
    };
    let folder = check_folder(folder, &app.launcher.roots)?;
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
    check_cap(&tmux)?;
    Ok(Plan { agent, program, tmux, folder, prompt })
}

/// At most [`MAX_LIVE`] `kl-new-*` tmux sessions.
fn check_cap(tmux: &Path) -> Result<(), Refused> {
    let live = live_new_sessions(tmux);
    if live.len() >= MAX_LIVE {
        return Err(refuse(
            429,
            "too_many",
            format!(
                "{} sessions started from Kiteline are still running ({}…). Close one at the computer first (tmux kill-session -t <name>).",
                live.len(),
                live[0]
            ),
        ));
    }
    Ok(())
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
    c.stdin(Stdio::null());
    c
}

/// Names of the running `kl-new-*` tmux sessions.
fn live_new_sessions(tmux: &Path) -> Vec<String> {
    let Ok(out) = tmux_cmd(tmux).args(["list-sessions", "-F", "#{session_name}"]).stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.starts_with(PREFIX)).map(str::to_string).collect()
}

/// Closes the tmux session when dropped, unless disarmed: every failure after launch (not listed, a
/// panic, a cancelled start) leaves nothing running.
pub struct KillGuard {
    tmux: PathBuf,
    name: String,
    armed: bool,
}

impl KillGuard {
    pub fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for KillGuard {
    fn drop(&mut self) {
        if self.armed {
            let ok = tmux_cmd(&self.tmux)
                .args(["kill-session", "-t", &format!("={}", self.name)])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            tracing::info!(tmux = %self.name, closed = ok, "new session: start failed, tmux session closed");
        }
    }
}

/// Blocking. Create the tmux session running the agent. The guard closes it on any later failure.
pub fn launch(app: &App, p: &Plan) -> Result<(Started, KillGuard), Refused> {
    let suffix: String = format!("{:08x}", rand::random::<u32>()).chars().take(6).collect();
    let name = format!("{PREFIX}{}-{suffix}", p.agent.id());
    let helper = match &app.launcher.helper {
        Some(h) => h.clone(),
        None => std::env::current_exe().map_err(|e| refuse(500, "no_helper", format!("Can't find Kiteline's own program: {e}")))?,
    };
    let shell = app.launcher.shell.clone().or_else(login_shell);
    let env = agent_env(std::env::vars_os(), &p.program);
    let env_file = crate::takeover::write_env_file(&app.paths.data, &env)
        .map_err(|e| refuse(500, "env_file", format!("Can't save the environment: {e}")))?;
    if app.snapshot.read().unwrap().scanned_at.is_none() {
        app.rescan(); // `kl new`: nothing scanned yet, and the new agent must not be taken for a listed session
    }
    let before: HashSet<String> = app.snapshot.read().unwrap().sessions.iter().map(|s| s.id.clone()).collect();
    let launched = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut cmd = tmux_cmd(&p.tmux);
    cmd.args(["new-session", "-d", "-P", "-F", "#{pane_tty}", "-s", &name, "-x", "160", "-y", "45", "-c"]).arg(&p.folder);
    cmd.args(pane_argv(&helper, &env_file, shell.as_deref(), &p.program));
    let one_at_a_time = app.launcher.launching.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(r) = check_cap(&p.tmux) {
        let _ = std::fs::remove_file(&env_file);
        return Err(r);
    }
    let out = cmd.output();
    drop(one_at_a_time);
    let failed = match &out {
        Ok(o) if o.status.success() => None,
        Ok(o) => Some(format!("tmux: {}", String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => Some(format!("tmux failed: {e}")),
    };
    if let Some(m) = failed {
        let _ = std::fs::remove_file(&env_file);
        return Err(refuse(500, "tmux", m));
    }
    let guard = KillGuard { tmux: p.tmux.clone(), name: name.clone(), armed: true };
    let tty = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().trim_start_matches("/dev/").to_string()).unwrap_or_default();
    if tty.is_empty() {
        let _ = std::fs::remove_file(&env_file);
        return Err(refuse(500, "no_tty", "tmux did not say which terminal the new session has, so it was closed."));
    }
    app.launcher.panes.lock().unwrap().push(Pane { tty: tty.clone(), harness: p.agent.harness(), launched, at: Instant::now(), before });
    // The helper deletes the file before it starts the shell; don't leave it behind if it never ran.
    let t0 = Instant::now();
    while env_file.exists() && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
    if std::fs::remove_file(&env_file).is_ok() {
        return Err(refuse(500, "no_helper", "Kiteline's start helper did not run in the new tmux session, so it was closed."));
    }
    tracing::info!(agent = p.agent.id(), tmux = %name, folder = ?p.folder, tty = ?tty, "new session: agent started in tmux");
    Ok((Started { tmux_name: name, tty }, guard))
}

fn tmux_alive(tmux: &Path, name: &str) -> bool {
    tmux_cmd(tmux)
        .args(["has-session", "-t", &format!("={name}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// `<agent>:new-<pid>-<start>`: an agent in a new pane, listed before it has a transcript.
pub fn is_placeholder(id: &str) -> bool {
    id.split_once(':').is_some_and(|(_, n)| n.starts_with("new-"))
}

/// Blocking. Rescan until a live session runs on the new pane's tty (a placeholder until the agent writes
/// its transcript; never a session that was listed before the start).
pub fn wait_listed(app: &App, p: &Plan, st: &Started) -> Result<String, Refused> {
    let t0 = Instant::now();
    let timeout = app.launcher.list_timeout;
    let mut placeholder_since = None;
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
        match found {
            Some(id) if !is_placeholder(&id) => return Ok(id),
            // An agent that writes its own record soon (Claude) gets a moment to be listed under its own id.
            Some(id) if placeholder_since.get_or_insert_with(Instant::now).elapsed() >= PLACEHOLDER_GRACE => return Ok(id),
            _ => {}
        }
        if app.launcher.cancelled.load(Ordering::SeqCst) {
            return Err(refuse(409, "cancelled", "Start cancelled; the new tmux session was closed."));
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
                    "{} started, but did not show up in the session list within {} s, so its tmux session was closed. Run `{}` in that folder on the computer to see why.",
                    p.agent.harness().display_name(),
                    timeout.as_secs(),
                    p.agent.id()
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

/// Type the first message through the normal send path, waiting while the agent is still drawing its input
/// line. `{status}` or `{error, code}` (`needs_answer`: a question with numbered choices is on screen).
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

/// A start request. `folder` is a full path (the HTTP layer trims and expands `~` first).
#[derive(Debug, Clone)]
pub struct Request {
    pub agent: String,
    pub folder: PathBuf,
    pub prompt: Option<String>,
    pub start_id: Option<String>,
    /// The phone that asked, for the log.
    pub device: Option<String>,
}

/// Start in its own task: nothing here waits, so a dropped phone connection can't leave a start half
/// done. The receiver says how it goes; a repeat with the same `startId` gets the same receiver (never a
/// second agent).
pub fn begin(app: &Arc<App>, req: Request) -> Result<watch::Receiver<Progress>, Refused> {
    let l = &app.launcher;
    if let Some(id) = &req.start_id {
        if !crate::send::valid_delivery_id(id) {
            return Err(refuse(400, "bad_request", "startId: 8–64 letters, digits, - or _"));
        }
    }
    if l.refusals.count() >= MAX_REFUSALS_PER_MINUTE {
        return Err(refuse(429, "rate_limited", "Too many refused starts in the last minute. Wait a minute."));
    }
    let (tx, rx) = watch::channel(Progress::Starting);
    if let Some(id) = &req.start_id {
        let mut r = l.results.lock().unwrap();
        if let Some((_, earlier)) = r.iter().find(|(k, _)| k == id) {
            return Ok(earlier.clone());
        }
        if r.len() >= REMEMBERED {
            r.pop_front();
        }
        r.push_back((id.clone(), rx.clone()));
    }
    tokio::spawn(run(app.clone(), req, tx));
    Ok(rx)
}

async fn run(app: Arc<App>, req: Request, tx: watch::Sender<Progress>) {
    let l = &app.launcher;
    let device = req.device.clone().unwrap_or_default();
    // Refused before anything ran: not remembered, so the phone can fix it and try again.
    let refused = |r: Refused| {
        if let Some(id) = &req.start_id {
            l.results.lock().unwrap().retain(|(k, _)| k != id);
        }
        tracing::info!(device = %device, code = r.code, status = r.status, "new session refused");
        tx.send_replace(Progress::Finished(Err(r)));
    };
    let (a2, r2) = (app.clone(), req.clone());
    let checked = tokio::task::spawn_blocking(move || plan(&a2, &r2.agent, &r2.folder, r2.prompt.as_deref()))
        .await
        .unwrap_or_else(|_| Err(refuse(500, "internal", "start check failed")));
    let plan = match checked {
        Ok(p) => p,
        Err(r) => {
            l.refusals.add();
            return refused(r);
        }
    };
    if !l.starts.take(MAX_STARTS_PER_MINUTE) {
        return refused(refuse(429, "rate_limited", "Too many new sessions in the last minute. Wait a minute."));
    }
    let a2 = app.clone();
    let res = tokio::task::spawn_blocking(move || {
        let (st, guard) = launch(&a2, &plan)?;
        let id = wait_listed(&a2, &plan, &st)?; // on an error the guard closes the tmux session
        guard.disarm();
        Ok::<_, Refused>((plan, st, id))
    })
    .await;
    let (plan, st, id) = match res {
        Ok(Ok(v)) => v,
        Ok(Err(r)) if r.code == "too_many" => return refused(r),
        Ok(Err(r)) => {
            tracing::warn!(device = %device, code = r.code, status = r.status, "new session: start failed");
            tx.send_replace(Progress::Finished(Err(r)));
            return;
        }
        Err(e) => {
            tracing::error!(device = %device, "new session: start task failed: {e}");
            tx.send_replace(Progress::Finished(Err(refuse(500, "internal", "The start failed; its tmux session was closed."))));
            return;
        }
    };
    app.wake.notify_one();
    tracing::info!(device = %device, session = %id, tmux = %st.tmux_name, "new session started");
    let start_id = req.start_id;
    let mut body = json!({ "id": id, "tmux": st.tmux_name, "attach": format!("tmux attach -t {}", st.tmux_name), "startId": start_id });
    let Some(text) = &plan.prompt else {
        tx.send_replace(Progress::Finished(Ok(body)));
        return;
    };
    body["prompt"] = json!({ "status": "pending" });
    tx.send_replace(Progress::Listed(body.clone()));
    let outcome = deliver_first(&app, &id, text).await;
    // Status or code only: a refusal's text can quote what was typed at the desk.
    tracing::info!(device = %device, session = %id, status = ?outcome["status"], code = ?outcome["code"], "new session: first message");
    body["prompt"] = outcome.clone();
    let _ = app.launcher.events.send(json!({ "startId": start_id, "id": id, "prompt": outcome }));
    tx.send_replace(Progress::Finished(Ok(body)));
}

/// Wait until the session is listed (or the start failed).
pub async fn until_listed(mut rx: watch::Receiver<Progress>) -> Result<Value, Refused> {
    let gone = || refuse(500, "internal", "The start stopped unexpectedly.");
    let p = rx.wait_for(|p| !matches!(p, Progress::Starting)).await.map_err(|_| gone())?.clone();
    match p {
        Progress::Listed(v) => Ok(v),
        Progress::Finished(r) => r,
        Progress::Starting => Err(gone()),
    }
}

/// Wait until the first message went in too.
pub async fn until_finished(mut rx: watch::Receiver<Progress>) -> Result<Value, Refused> {
    let p = rx
        .wait_for(|p| matches!(p, Progress::Finished(_)))
        .await
        .map_err(|_| refuse(500, "internal", "The start stopped unexpectedly."))?
        .clone();
    match p {
        Progress::Finished(r) => r,
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    fn s(v: &[OsString]) -> Vec<String> {
        v.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn pane_command_is_helper_env_file_shell_and_program() {
        let (kl, file) = (Path::new("/opt/kl"), Path::new("/data/takeover-1.env"));
        assert_eq!(
            s(&pane_argv(kl, file, Some(Path::new("/bin/zsh")), Path::new("/opt/claude"))),
            ["/opt/kl", "takeover-exec", "/data/takeover-1.env", "--", "/bin/zsh", "-l", "-i", "-c", "exec \"$0\"", "/opt/claude"]
        );
        assert_eq!(
            s(&pane_argv(kl, file, None, Path::new("/opt/codex"))),
            ["/opt/kl", "takeover-exec", "/data/takeover-1.env", "--", "/opt/codex"]
        );
        assert_eq!(s(&shell_args(Path::new("/usr/local/bin/bash"))), ["/usr/local/bin/bash", "-l", "-i", "-c", "exec \"$0\""]);
        assert_eq!(s(&shell_args(Path::new("/bin/sh"))), ["/bin/sh", "-l", "-c", "exec \"$0\""], "-i only for zsh and bash");
    }

    #[test]
    fn env_drops_markers_and_term_and_puts_the_program_dir_on_path() {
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
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let env = agent_env(vars, Path::new("/opt/node/bin/claude"));
        assert_eq!(s(&env), ["HOME=/h", "ANTHROPIC_API_KEY=k", "PATH=/opt/node/bin:/usr/bin:/bin"]);
        let env = agent_env([("PATH".into(), "/opt/node/bin:/bin".into())], Path::new("/opt/node/bin/claude"));
        assert_eq!(s(&env)[0], "PATH=/opt/node/bin:/bin", "not added twice");
    }

    #[test]
    fn env_keeps_values_that_are_not_utf8() {
        let raw = OsString::from_vec(b"caf\xe9".to_vec());
        let env =
            agent_env([(OsString::from("LANG_NAME"), raw.clone()), (OsString::from_vec(b"K\xff".to_vec()), raw)], Path::new("/bin/x"));
        assert_eq!(env[0].as_bytes(), b"LANG_NAME=caf\xe9");
        assert_eq!(env[1].as_bytes(), b"K\xff=caf\xe9");
    }

    #[test]
    fn folders_must_exist_and_stay_under_a_root() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let outside = t.path().join("outside");
        std::fs::create_dir_all(home.join("proj/sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(home.join("file.txt"), "x").unwrap();
        std::fs::write(outside.join("secret.txt"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, home.join("escape")).unwrap();
        std::os::unix::fs::symlink(home.join("proj"), home.join("link-in")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), home.join("file-link")).unwrap();
        let roots = allowed_roots(&home, &Config::default());
        let real = |p: &Path| p.canonicalize().unwrap();
        let check = |input: &str| folder_input(input, &home).and_then(|p| check_folder(&p, &roots));
        let code = |input: &str| check(input).unwrap_err().code;
        assert_eq!(check("~/proj").unwrap(), real(&home.join("proj")));
        assert_eq!(check(home.join("proj/sub").to_str().unwrap()).unwrap(), real(&home.join("proj/sub")));
        assert_eq!(check(real(&home).join("proj").to_str().unwrap()).unwrap(), real(&home.join("proj")), "resolved home works too");
        assert_eq!(check("~").unwrap(), real(&home));
        assert_eq!(check("~/link-in").unwrap(), real(&home.join("proj")), "symlink inside home is fine");
        assert_eq!(code("~/escape"), "folder_refused", "symlink out of home");
        assert_eq!(code("~/file-link"), "folder_refused", "a file outside home is refused, not described");
        assert_eq!(code("~/proj/../../outside"), "folder_refused");
        assert_eq!(code(outside.to_str().unwrap()), "folder_refused");
        assert_eq!(code("/"), "folder_refused");
        // Outside the roots, nothing is looked up: a missing path and a file get the same answer.
        assert_eq!(code(outside.join("nope").to_str().unwrap()), "folder_refused");
        assert_eq!(code(outside.join("secret.txt").to_str().unwrap()), "folder_refused");
        assert_eq!(code("~/nope"), "no_folder");
        assert_eq!(code("~/file.txt"), "not_a_folder");
        assert_eq!(code("proj"), "bad_folder", "relative paths are refused");
        assert_eq!(code("~alice/proj"), "bad_folder");
        assert_eq!(code(""), "no_folder");
        // A configured root opens another tree.
        let cfg = Config { new_session_roots: vec![outside.to_string_lossy().into_owned()], ..Config::default() };
        let roots = allowed_roots(&home, &cfg);
        assert_eq!(check_folder(&home.join("escape"), &roots).unwrap(), real(&outside));
        // Roots that don't exist are dropped once, at startup.
        let cfg = Config { new_session_roots: vec!["/no/such/root".into(), "relative".into()], ..Config::default() };
        assert_eq!(allowed_roots(&home, &cfg).len(), 1);
    }

    #[test]
    fn folder_paths_need_not_be_utf8() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let roots = allowed_roots(&home, &Config::default());
        let odd = home.join(OsStr::from_bytes(b"proj-\xff"));
        assert_eq!(check_folder(&odd, &roots).unwrap_err().code, "no_folder");
        assert_eq!(check_folder(&t.path().join(OsStr::from_bytes(b"\xfe")), &roots).unwrap_err().code, "folder_refused");
        // Linux file systems take any bytes; APFS refuses names that aren't UTF-8.
        if std::fs::create_dir(&odd).is_ok() {
            assert_eq!(check_folder(&odd, &roots).unwrap(), odd.canonicalize().unwrap());
        }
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
    fn limiters() {
        let l = Launcher::new(Path::new("/nonexistent"), &Config::default());
        for _ in 0..MAX_STARTS_PER_MINUTE {
            assert!(l.starts.take(MAX_STARTS_PER_MINUTE));
        }
        assert!(!l.starts.take(MAX_STARTS_PER_MINUTE));
        assert_eq!(l.refusals.count(), 0, "a separate budget");
    }

    fn agent(pid: i32, h: Harness, tty: &str, start: u64, cwd: &str) -> kl_platform::AgentProc {
        kl_platform::AgentProc {
            harness: h,
            info: kl_platform::ProcInfo { pid, tty: tty.into(), start, cwd: Some(cwd.into()), ..Default::default() },
        }
    }

    /// Codex writes its transcript only after the first message: until then the new pane's agent is listed
    /// as a placeholder (pid + start time). An older session in the same folder is never taken for it, and
    /// once the real transcript is tied to the process, the placeholder id finds it.
    #[test]
    fn agents_in_new_panes_are_listed_before_they_have_a_transcript() {
        let l = Launcher::new(Path::new("/nonexistent"), &Config::default());
        let old_id = "codex:019a0c3e-1111-7222-8333-444455556666";
        l.panes.lock().unwrap().push(Pane {
            tty: "ttys009".into(),
            harness: Harness::Codex,
            launched: 1_000,
            at: Instant::now(),
            before: [old_id.to_string()].into(),
        });
        let mut older = Session::new(Harness::Codex, "019a0c3e-1111-7222-8333-444455556666", chrono::Utc::now());
        older.cwd = "/w/app".into();
        // The cwd guess tied the new process to the older session.
        older.live_state = LiveState::Open;
        older.pid = Some(42);
        older.pid_start = Some(1_001);
        older.tty = "ttys009".into();
        let probe = LiveProbe {
            agents: vec![
                agent(42, Harness::Codex, "ttys009", 1_001, "/w/app"),
                agent(43, Harness::Codex, "ttys009", 900, "/w/other"), // started before the launch: not ours
                agent(44, Harness::Codex, "ttys002", 1_001, "/w/other"), // another terminal
            ],
            ..Default::default()
        };
        let mut sessions = vec![older.clone()];
        l.place_new_panes(&mut sessions, &probe);
        assert_eq!(sessions[0].live_state, LiveState::History, "the older session is not the new agent");
        assert_eq!(sessions[0].pid, None);
        // If the older session's own agent still runs in that folder, it gets it back.
        let mut with_own = probe.clone();
        with_own.agents.push(agent(41, Harness::Codex, "ttys001", 500, "/w/app"));
        let mut both = vec![older];
        l.place_new_panes(&mut both, &with_own);
        assert_eq!((both[0].live_state, both[0].pid, both[0].tty.as_str()), (LiveState::Open, Some(41), "ttys001"));
        assert_eq!(both[1].id, "codex:new-42-1001");

        // An older session resumed in the new pane is that agent's exact session (its own record): kept.
        let mut resumed = Session::new(Harness::Claude, "older-claude", chrono::Utc::now());
        resumed.live_state = LiveState::Open;
        resumed.pid = Some(52);
        resumed.pid_start = Some(1_002);
        resumed.tty = "ttys010".into();
        l.panes.lock().unwrap().push(Pane {
            tty: "ttys010".into(),
            harness: Harness::Claude,
            launched: 1_000,
            at: Instant::now(),
            before: ["claude:older-claude".to_string()].into(),
        });
        let mut rprobe = LiveProbe { agents: vec![agent(52, Harness::Claude, "ttys010", 1_002, "/w/app")], ..Default::default() };
        let rec = |pid| kl_platform::ClaudeLive {
            pid,
            session_id: "older-claude".into(),
            status: "idle".into(),
            status_updated_at: 0,
            cwd: "/w/app".into(),
            name: String::new(),
        };
        rprobe.claude.insert("older-claude".into(), rec(52));
        let mut rs = vec![resumed.clone()];
        l.place_new_panes(&mut rs, &rprobe);
        assert_eq!(rs.len(), 1, "no placeholder for a resumed session");
        assert_eq!((rs[0].live_state, rs[0].pid), (LiveState::Open, Some(52)));
        // Its open transcript counts the same (Codex, Pi).
        rprobe.claude.clear();
        let mut by_file = resumed;
        by_file.file = Some("/h/.claude/projects/x/older-claude.jsonl".into());
        rprobe.open.insert("/h/.claude/projects/x/older-claude.jsonl".into(), 52);
        let mut rs = vec![by_file];
        l.place_new_panes(&mut rs, &rprobe);
        assert_eq!((rs.len(), rs[0].pid), (1, Some(52)));
        assert_eq!(sessions.len(), 2);
        let ph = &sessions[1];
        assert_eq!((ph.id.as_str(), ph.title.as_str(), ph.cwd.as_str()), ("codex:new-42-1001", "New session", "/w/app"));
        assert_eq!((ph.live_state, ph.pid, ph.pid_start, ph.tty.as_str()), (LiveState::Open, Some(42), Some(1_001), "ttys009"));

        // The first message makes the transcript; the live pass ties it to pid 42.
        let mut real = Session::new(Harness::Codex, "019b0000-1111-7222-8333-444455556666", chrono::Utc::now());
        real.live_state = LiveState::Open;
        real.pid = Some(42);
        real.pid_start = Some(1_001);
        real.tty = "ttys009".into();
        let mut sessions = vec![real];
        l.place_new_panes(&mut sessions, &probe);
        assert_eq!(sessions.len(), 1, "no placeholder once the real session is listed");
        assert_eq!(l.alias("codex:new-42-1001").as_deref(), Some("codex:019b0000-1111-7222-8333-444455556666"));
    }

    #[test]
    fn kill_guard_closes_the_tmux_session_unless_disarmed() {
        let t = tempfile::tempdir().unwrap();
        let log = t.path().join("log");
        let tmux = t.path().join("tmux");
        std::fs::write(&tmux, format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display())).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
        drop(KillGuard { tmux: tmux.clone(), name: "kl-new-claude-aaaaaa".into(), armed: true });
        KillGuard { tmux: tmux.clone(), name: "kl-new-claude-bbbbbb".into(), armed: true }.disarm();
        let r = std::panic::catch_unwind(|| {
            let _g = KillGuard { tmux: tmux.clone(), name: "kl-new-claude-cccccc".into(), armed: true };
            panic!("start task panicked");
        });
        assert!(r.is_err());
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "-u kill-session -t =kl-new-claude-aaaaaa\n-u kill-session -t =kl-new-claude-cccccc\n"
        );
    }
}
