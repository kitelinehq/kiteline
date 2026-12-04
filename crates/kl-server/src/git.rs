//! Git for the Changes view: what an agent changed in its working tree, and committing or pushing it.
//!
//! git always runs from an argument list (never a shell) in the repository root, with a timeout and capped
//! output. Reads (status, diff) never run code from the repository's config: no fsmonitor, no external diff,
//! no textconv, no clean/smudge filters, no pager, no prompts, no optional locks. Writes (add, commit, push) use
//! the person's normal config and their login environment (taken from the agent's process when it is running),
//! so hooks run (never `--no-verify`), credential helpers and the SSH agent work, and LFS filters apply.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

pub const READ_TIMEOUT: Duration = Duration::from_secs(20);
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(180);
/// Bytes read from one git command; the rest is drained and dropped.
pub const READ_CAP: usize = 4 << 20;
/// Files listed in a summary.
pub const MAX_FILES: usize = 500;
/// A diff longer than this is cut, with a note.
pub const MAX_DIFF_BYTES: usize = 256 << 10;
pub const MAX_DIFF_LINES: usize = 3000;
/// Hook and push output shown on the phone (the end of it, where the error usually is).
pub const MAX_OUTPUT: usize = 8 << 10;
/// Untracked files larger than this are not read to count their lines.
const MAX_COUNT_BYTES: u64 = 1 << 20;
const MAX_MESSAGE: usize = 10_000;

/// Why a git action was refused or failed. `output`: what git (and its hooks) printed, cut to the end.
#[derive(Debug, Clone, PartialEq)]
pub struct Fail {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    pub output: String,
}

fn refuse(status: u16, code: &'static str, message: impl Into<String>) -> Fail {
    Fail { status, code, message: message.into(), output: String::new() }
}

/// Environment variables kept from the login environment for git (and the hooks it runs).
const KEEP_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "TERM",
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "SSH_ASKPASS",
    "GPG_AGENT_INFO",
    "GPG_TTY",
    "GNUPGHOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "GH_CONFIG_DIR",
    "GIT_ASKPASS",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

/// The variables git may see, from a login environment (`KEY=value` entries or pairs). Everything that would
/// point git at another repository, index or config injection (`GIT_DIR`, `GIT_INDEX_FILE`, `GIT_CONFIG_*`
/// parameters, `GIT_EXTERNAL_DIFF`…) is dropped.
pub fn login_env<I, S>(vars: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    vars.into_iter()
        .filter_map(|e| e.as_ref().split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .filter(|(k, _)| KEEP_ENV.contains(&k.as_str()))
        .collect()
}

/// The login environment for git: the agent's own (it was started from the person's shell), else this server's.
pub fn env_for(pid: Option<i32>, pid_start: Option<u64>) -> Vec<(String, String)> {
    if let (Some(pid), Some(start)) = (pid, pid_start) {
        if kl_platform::proc_info(pid).is_some_and(|p| p.start == start) {
            let env = login_env(kl_platform::environ(pid));
            if env.iter().any(|(k, _)| k == "PATH") {
                return env;
            }
        }
    }
    login_env(std::env::vars().map(|(k, v)| format!("{k}={v}")))
}

fn find_git(env: &[(String, String)]) -> Option<PathBuf> {
    let from_env =
        env.iter().find(|(k, _)| k == "PATH").and_then(|(_, p)| std::env::split_paths(p).map(|d| d.join("git")).find(|p| p.is_file()));
    from_env.or_else(|| kl_platform::term::find_program("git"))
}

/// What one git command returned.
#[derive(Debug, Default)]
pub struct Out {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// stdout or stderr went over the cap and was cut.
    pub cut: bool,
    pub timed_out: bool,
}

impl Out {
    pub fn ok(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    /// stdout then stderr, for showing a hook's output.
    pub fn combined(&self) -> String {
        let mut s = String::from_utf8_lossy(&self.stdout).into_owned();
        let e = String::from_utf8_lossy(&self.stderr);
        if !s.is_empty() && !e.is_empty() && !s.ends_with('\n') {
            s.push('\n');
        }
        s.push_str(&e);
        s
    }
}

fn drain<R: Read + Send + 'static>(mut r: R, cap: usize) -> std::thread::JoinHandle<(Vec<u8>, bool)> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 16 << 10];
        let mut cut = false;
        loop {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = cap.saturating_sub(out.len());
                    if n > room {
                        cut = true;
                    }
                    out.extend_from_slice(&buf[..n.min(room)]);
                }
            }
        }
        (out, cut)
    })
}

/// Run a prepared command: own process group (a timeout kills hooks too), capped output, a deadline.
pub fn run(mut cmd: Command, stdin: Option<&[u8]>, cap: usize, timeout: Duration) -> std::io::Result<Out> {
    use std::os::unix::process::CommandExt;
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.process_group(0);
    let mut child = cmd.spawn()?;
    if let (Some(data), Some(mut w)) = (stdin, child.stdin.take()) {
        let _ = w.write_all(data);
    }
    let out = drain(child.stdout.take().expect("piped"), cap);
    let err = drain(child.stderr.take().expect("piped"), cap);
    let t0 = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if t0.elapsed() > timeout {
            timed_out = true;
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.kill();
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let (stdout, c1) = out.join().unwrap_or_default();
    let (stderr, c2) = err.join().unwrap_or_default();
    Ok(Out { code: status.and_then(|s| s.code()), stdout, stderr, cut: c1 || c2, timed_out })
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    /// added | modified | deleted | untracked | conflict | typechange
    pub status: &'static str,
    /// Something of it is in the index (staged).
    pub staged: bool,
    /// Something of it differs between the index and the working tree.
    pub unstaged: bool,
    /// Lines added/removed against HEAD; absent for binary or very large files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed: Option<u64>,
    pub binary: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    /// Branch name; empty when HEAD is detached.
    pub branch: String,
    pub detached: bool,
    /// No commit yet.
    pub initial: bool,
    /// e.g. `origin/main`; empty without an upstream.
    pub upstream: String,
    pub ahead: u64,
    pub behind: u64,
    pub files: Vec<FileChange>,
    /// More files changed than are listed.
    pub more_files: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    pub path: String,
    pub status: &'static str,
    pub binary: bool,
    /// Unified diff text (possibly cut).
    pub diff: String,
    /// Set when the diff was cut: says how much is shown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A repository, found from a session's folder.
pub struct Repo {
    pub root: PathBuf,
    git: PathBuf,
    env: Vec<(String, String)>,
}

/// Read-only overrides: nothing configured in the repository may run code while we only look.
const READ_CONFIG: &[&str] = &[
    "core.fsmonitor=false",
    "core.pager=cat",
    "core.quotePath=false",
    "diff.external=",
    "diff.ignoreSubmodules=all",
    "color.ui=false",
    "status.showUntrackedFiles=all",
    "status.relativePaths=false",
];

impl Repo {
    /// The repository that contains `cwd`. `env` is the login environment (see [`env_for`]).
    pub fn open(cwd: &str, env: Vec<(String, String)>) -> Result<Repo, Fail> {
        let dir = Path::new(cwd);
        if cwd.is_empty() || !dir.is_absolute() || !dir.is_dir() {
            return Err(refuse(404, "no_folder", "This session's folder isn't on this computer any more."));
        }
        let git = find_git(&env).ok_or_else(|| refuse(409, "no_git", "git isn't installed on the computer."))?;
        let probe = Repo { root: dir.to_path_buf(), git, env };
        let out = probe.read(&["rev-parse", "--show-toplevel"])?;
        let top = out.text().trim_end_matches('\n').to_string();
        if !out.ok() || top.is_empty() {
            return Err(refuse(404, "not_repo", "This session's folder is not in a git repository."));
        }
        let root = std::fs::canonicalize(&top).map_err(|e| refuse(500, "git", format!("Can't open the repository: {e}")))?;
        Ok(Repo { root, ..probe })
    }

    fn base(&self, write: bool) -> Command {
        let mut cmd = Command::new(&self.git);
        cmd.current_dir(&self.root).env_clear();
        for (k, v) in &self.env {
            if !write && matches!(k.as_str(), "LANG" | "LC_ALL" | "LC_CTYPE") {
                continue;
            }
            cmd.env(k, v);
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0").env("GIT_PAGER", "cat").env("PAGER", "cat").env("GIT_EDITOR", "true");
        cmd.env("GIT_LITERAL_PATHSPECS", "1");
        if !write {
            // Messages git prints ("Binary files … differ") are parsed: no translations.
            cmd.env("LC_ALL", "C").env("GIT_OPTIONAL_LOCKS", "0");
        }
        cmd
    }

    /// Filter drivers configured for this repository: their clean/smudge/process commands are blanked for reads.
    fn filter_overrides(&self) -> Result<Vec<String>, Fail> {
        let mut cmd = self.base(false);
        cmd.args(["config", "--null", "--get-regexp", r"^filter\."]);
        let out = run(cmd, None, 1 << 20, READ_TIMEOUT).map_err(|e| refuse(500, "git", format!("git failed to start: {e}")))?;
        let mut names = HashSet::new();
        for entry in out.stdout.split(|&b| b == 0).filter(|e| !e.is_empty()) {
            let entry = String::from_utf8_lossy(entry);
            let key = entry.split('\n').next().unwrap_or_default();
            let Some(rest) = key.strip_prefix("filter.") else { continue };
            let Some((name, _)) = rest.rsplit_once('.') else { continue };
            if name.contains('=') {
                return Err(refuse(
                    409,
                    "unsafe_config",
                    "This repository's filter settings can't be neutralised; look at it on the computer.",
                ));
            }
            names.insert(name.to_string());
        }
        let mut v = Vec::new();
        for n in names {
            for var in ["clean", "smudge", "process"] {
                v.push(format!("filter.{n}.{var}="));
            }
            v.push(format!("filter.{n}.required=false"));
        }
        Ok(v)
    }

    /// A read: hardened config, hardened env, read timeout.
    fn read(&self, args: &[&str]) -> Result<Out, Fail> {
        self.read_capped(args, READ_CAP)
    }

    fn read_capped(&self, args: &[&str], cap: usize) -> Result<Out, Fail> {
        let mut cmd = self.base(false);
        // Only status and diff look at file contents (and so could run a filter).
        let filters = if matches!(args.first(), Some(&"status") | Some(&"diff")) { self.filter_overrides()? } else { Vec::new() };
        for c in READ_CONFIG.iter().map(|s| s.to_string()).chain(filters) {
            cmd.arg("-c").arg(c);
        }
        cmd.arg("--no-optional-locks").args(args);
        let out = run(cmd, None, cap, READ_TIMEOUT).map_err(|e| refuse(500, "git", format!("git failed to start: {e}")))?;
        if out.timed_out {
            return Err(refuse(504, "timeout", "git took too long."));
        }
        Ok(out)
    }

    /// A write: the person's config (hooks run), the login environment, a longer timeout.
    fn write(&self, args: &[OsString]) -> Result<Out, Fail> {
        let mut cmd = self.base(true);
        cmd.args(args);
        run(cmd, None, READ_CAP, WRITE_TIMEOUT).map_err(|e| refuse(500, "git", format!("git failed to start: {e}")))
    }

    /// The tree to compare the working tree with: HEAD, or the empty tree before the first commit.
    fn base_tree(&self) -> Result<(String, bool), Fail> {
        let head = self.read(&["rev-parse", "--verify", "-q", "HEAD^{commit}"])?;
        if head.ok() {
            return Ok(("HEAD".into(), false));
        }
        let empty = self.read(&["hash-object", "-t", "tree", "/dev/null"])?;
        let t = empty.text().trim().to_string();
        if !empty.ok() || t.is_empty() {
            return Err(refuse(500, "git", "Can't read this repository."));
        }
        Ok((t, true))
    }

    /// Branch, upstream, ahead/behind and the changed files (staged, unstaged, untracked) with +/- counts.
    pub fn summary(&self) -> Result<Summary, Fail> {
        let out =
            self.read(&["status", "--porcelain=v2", "-z", "--branch", "--untracked-files=all", "--no-renames", "--ignore-submodules=all"])?;
        if !out.ok() {
            return Err(refuse(500, "git", format!("git status failed: {}", tail(&String::from_utf8_lossy(&out.stderr), 300))));
        }
        let mut s = parse_status(&out.stdout);
        let (base, initial) = self.base_tree()?;
        s.initial = initial;
        let num = self.read(&["diff", "--numstat", "-z", "--no-renames", "--no-ext-diff", "--no-textconv", &base, "--"])?;
        let counts = parse_numstat(&num.stdout);
        let mut budget: u64 = 8 << 20;
        for f in &mut s.files {
            if f.status == "untracked" {
                let (n, bin) = count_lines(&self.root.join(&f.path), &mut budget);
                f.added = n;
                f.removed = n.map(|_| 0);
                f.binary = bin;
            } else if let Some(c) = counts.get(&f.path) {
                match c {
                    Some((a, r)) => {
                        f.added = Some(*a);
                        f.removed = Some(*r);
                    }
                    None => f.binary = true,
                }
            }
        }
        if s.files.len() > MAX_FILES {
            s.more_files = s.files.len() - MAX_FILES;
            s.files.truncate(MAX_FILES);
        }
        Ok(s)
    }

    /// All changed paths (no cap), for checking what the phone asks about.
    fn changed(&self) -> Result<HashMap<String, FileChange>, Fail> {
        let out = self.read(&["status", "--porcelain=v2", "-z", "--untracked-files=all", "--no-renames", "--ignore-submodules=all"])?;
        if !out.ok() {
            return Err(refuse(500, "git", "git status failed."));
        }
        Ok(parse_status(&out.stdout).files.into_iter().map(|f| (f.path.clone(), f)).collect())
    }

    /// The diff of one changed file against HEAD (an untracked file: as a new file).
    pub fn file_diff(&self, path: &str) -> Result<FileDiff, Fail> {
        safe_path(&self.root, path)?;
        let changed = self.changed()?;
        let f = changed.get(path).ok_or_else(|| refuse(404, "not_changed", "That file has no changes."))?;
        let common = ["--no-ext-diff", "--no-textconv", "--no-color", "--no-renames", "--submodule=short"];
        let out = if f.status == "untracked" {
            let mut a = vec!["diff", "--no-index"];
            a.extend(common);
            a.extend(["--", "/dev/null", path]);
            self.read_capped(&a, MAX_DIFF_BYTES * 2)?
        } else {
            let (base, _) = self.base_tree()?;
            let mut a = vec!["diff"];
            a.extend(common);
            a.extend([base.as_str(), "--", path]);
            self.read_capped(&a, MAX_DIFF_BYTES * 2)?
        };
        // --no-index exits 1 when the files differ.
        if !matches!(out.code, Some(0) | Some(1)) {
            return Err(refuse(500, "git", format!("git diff failed: {}", tail(&String::from_utf8_lossy(&out.stderr), 300))));
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let binary = text.lines().any(|l| l.starts_with("Binary files ") && l.ends_with(" differ"));
        let (diff, note) = cut_diff(&text, out.cut);
        Ok(FileDiff { path: path.to_string(), status: f.status, binary, diff, note })
    }

    /// Stage exactly `paths` and commit them with `message`. Hooks run; their output comes back on failure.
    pub fn commit(&self, paths: &[String], message: &str) -> Result<serde_json::Value, Fail> {
        let message = message.replace("\r\n", "\n");
        let message: String = message.chars().filter(|c| *c == '\n' || *c == '\t' || !c.is_control()).collect();
        if message.trim().is_empty() {
            return Err(refuse(400, "bad_request", "Write a commit message."));
        }
        if message.len() > MAX_MESSAGE {
            return Err(refuse(413, "too_long", "Commit message too long (10 KB max)."));
        }
        if paths.is_empty() {
            return Err(refuse(400, "bad_request", "Choose at least one file to commit."));
        }
        let changed = self.changed()?;
        let mut seen = HashSet::new();
        for p in paths {
            safe_path(&self.root, p)?;
            if !changed.contains_key(p) {
                return Err(refuse(409, "not_changed", format!("{p} has no changes (anymore). Reload the list.")));
            }
            if changed[p].status == "conflict" {
                return Err(refuse(409, "conflict", format!("{p} has a merge conflict; resolve it on the computer.")));
            }
            seen.insert(p.as_str());
        }
        let _busy = Busy::take(&self.root)?;
        // New files must be known to git first; `commit --only` takes every other chosen path (modified,
        // deleted, already staged or a staged `git rm`) straight from the working tree.
        let new: Vec<&str> = seen.iter().copied().filter(|p| changed[*p].status == "untracked").collect();
        if !new.is_empty() {
            let mut add: Vec<OsString> = ["add", "--"].iter().map(OsString::from).collect();
            add.extend(new.iter().map(OsString::from));
            let out = self.write(&add)?;
            if !out.ok() {
                return Err(failed("add_failed", "Staging the new files failed.", &out));
            }
        }
        // `--only` (the default with paths): commit exactly these files; anything else staged stays staged.
        let mut commit: Vec<OsString> = ["commit", "--only", "-m"].iter().map(OsString::from).collect();
        commit.push(message.into());
        commit.push("--".into());
        commit.extend(seen.iter().map(OsString::from));
        let out = self.write(&commit)?;
        if !out.ok() {
            return Err(failed("commit_failed", "The commit did not go through (a hook may have stopped it).", &out));
        }
        let head = self.read(&["rev-parse", "--short", "HEAD"])?.text().trim().to_string();
        let subject = self.read(&["log", "-1", "--format=%s"])?.text().trim().to_string();
        Ok(serde_json::json!({ "ok": true, "commit": head, "subject": subject, "output": tail(&out.combined(), MAX_OUTPUT) }))
    }

    /// `git push` of the current branch to its upstream: never forced, refused when detached or without one.
    pub fn push(&self) -> Result<serde_json::Value, Fail> {
        let head = self.read(&["symbolic-ref", "-q", "HEAD"])?;
        let full = head.text().trim().to_string();
        let Some(branch) = full.strip_prefix("refs/heads/").filter(|_| head.ok()) else {
            return Err(refuse(409, "detached", "Not on a branch (detached HEAD): push from the computer."));
        };
        let cfg = |key: String| -> Result<String, Fail> {
            let o = self.read(&["config", "--get", &key])?;
            Ok(if o.ok() { o.text().trim().to_string() } else { String::new() })
        };
        let remote = cfg(format!("branch.{branch}.remote"))?;
        let merge = cfg(format!("branch.{branch}.merge"))?;
        if remote.is_empty() || merge.is_empty() {
            return Err(refuse(
                409,
                "no_upstream",
                format!("{branch} has no upstream branch. Push it once from the computer (git push -u)."),
            ));
        }
        if remote == "." || remote.starts_with('-') || !merge.starts_with("refs/heads/") || merge.contains(':') {
            return Err(refuse(409, "no_upstream", format!("{branch}'s upstream isn't a branch on a remote; push from the computer.")));
        }
        let _busy = Busy::take(&self.root)?;
        let args: Vec<OsString> = vec!["push".into(), "--porcelain".into(), remote.clone().into(), format!("{full}:{merge}").into()];
        let out = self.write(&args)?;
        if out.timed_out {
            return Err(failed("push_failed", "The push took too long and was stopped.", &out));
        }
        if !out.ok() {
            return Err(failed("push_failed", "The push did not go through.", &out));
        }
        let to = format!("{remote}/{}", merge.trim_start_matches("refs/heads/"));
        Ok(serde_json::json!({ "ok": true, "branch": branch, "upstream": to, "output": tail(&out.combined(), MAX_OUTPUT) }))
    }
}

/// A failed write with its output (hook messages), cut to the end.
fn failed(code: &'static str, message: &str, out: &Out) -> Fail {
    let mut o = tail(&out.combined(), MAX_OUTPUT);
    if o.trim().is_empty() && out.timed_out {
        o = "(stopped after the time limit)".into();
    }
    Fail { output: o, ..refuse(422, code, message) }
}

/// The last `max` bytes of `s` (on a char boundary), marked when cut.
pub fn tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("[… earlier output cut]\n{}", &s[start..])
}

/// One git write at a time per repository (commits and pushes from two phones never interleave).
struct Busy(PathBuf);

impl Busy {
    fn set() -> &'static Mutex<HashSet<PathBuf>> {
        static S: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
        S.get_or_init(Default::default)
    }
    fn take(root: &Path) -> Result<Busy, Fail> {
        if !Self::set().lock().unwrap().insert(root.to_path_buf()) {
            return Err(refuse(409, "busy", "A commit or push in this repository is still running."));
        }
        Ok(Busy(root.to_path_buf()))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        Self::set().lock().unwrap().remove(&self.0);
    }
}

/// A path from the phone: relative, plain components only, not into `.git`, and no symlinked folder on the way
/// (so it can't lead outside the repository).
pub fn safe_path(root: &Path, rel: &str) -> Result<PathBuf, Fail> {
    let bad = || refuse(400, "bad_path", "That path is not inside the repository.");
    if rel.is_empty() || rel.len() > 4096 || rel.contains('\0') || rel.contains('\\') {
        return Err(bad());
    }
    let p = Path::new(rel);
    let mut cur = root.to_path_buf();
    let comps: Vec<_> = p.components().collect();
    let mut on_disk = true;
    for (i, c) in comps.iter().enumerate() {
        let Component::Normal(name) = c else { return Err(bad()) };
        if i == 0 && name.eq_ignore_ascii_case(".git") {
            return Err(bad());
        }
        cur.push(name);
        if on_disk && i + 1 < comps.len() {
            match std::fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => return Err(refuse(400, "bad_path", "That path goes through a symbolic link.")),
                Ok(m) if !m.is_dir() => return Err(bad()),
                Ok(_) => {}
                Err(_) => on_disk = false, // deleted folder: nothing on disk to follow
            }
        }
    }
    if let Some(parent) = cur.parent().and_then(|p| std::fs::canonicalize(p).ok()) {
        if !parent.starts_with(root) {
            return Err(bad());
        }
    }
    Ok(cur)
}

/// Lines in an untracked file (not following symlinks), and whether it looks binary. `None`: too large to count.
fn count_lines(path: &Path, budget: &mut u64) -> (Option<u64>, bool) {
    let Ok(m) = std::fs::symlink_metadata(path) else { return (None, false) };
    if m.file_type().is_symlink() {
        return (Some(1), false);
    }
    if !m.is_file() || m.len() > MAX_COUNT_BYTES || m.len() > *budget {
        return (None, false);
    }
    *budget -= m.len();
    let Ok(data) = std::fs::read(path) else { return (None, false) };
    if data[..data.len().min(8000)].contains(&0) {
        return (None, true);
    }
    let mut n = data.iter().filter(|&&b| b == b'\n').count() as u64;
    if data.last().is_some_and(|&b| b != b'\n') {
        n += 1;
    }
    (Some(n), false)
}

/// Cut a long diff at a line boundary; the note says what is shown.
fn cut_diff(text: &str, already_cut: bool) -> (String, Option<String>) {
    let total = text.lines().count();
    let mut end = 0;
    let mut lines = 0;
    for l in text.split_inclusive('\n') {
        if lines >= MAX_DIFF_LINES || end + l.len() > MAX_DIFF_BYTES {
            break;
        }
        end += l.len();
        lines += 1;
    }
    if end == text.len() && !already_cut {
        return (text.to_string(), None);
    }
    let note = if already_cut {
        format!("Large diff: showing the first {lines} lines. See the rest on the computer.")
    } else {
        format!("Large diff: showing the first {lines} of {total} lines. See the rest on the computer.")
    };
    (text[..end].to_string(), Some(note))
}

fn status_word(x: u8, y: u8) -> &'static str {
    let pick = if y != b'.' { y } else { x };
    match pick {
        b'A' => "added",
        b'D' => "deleted",
        b'T' => "typechange",
        _ => {
            if x == b'A' {
                "added"
            } else if x == b'D' || y == b'D' {
                "deleted"
            } else {
                "modified"
            }
        }
    }
}

/// `git status --porcelain=v2 -z [--branch]`.
pub fn parse_status(raw: &[u8]) -> Summary {
    let mut s = Summary::default();
    let mut it = raw.split(|&b| b == 0).filter(|e| !e.is_empty()).map(|e| String::from_utf8_lossy(e).into_owned());
    while let Some(e) = it.next() {
        if let Some(h) = e.strip_prefix("# ") {
            let (k, v) = h.split_once(' ').unwrap_or((h, ""));
            match k {
                "branch.head" if v == "(detached)" => s.detached = true,
                "branch.head" => s.branch = v.to_string(),
                "branch.oid" => s.initial = v == "(initial)",
                "branch.upstream" => s.upstream = v.to_string(),
                "branch.ab" => {
                    for part in v.split(' ') {
                        if let Some(n) = part.strip_prefix('+') {
                            s.ahead = n.parse().unwrap_or(0);
                        } else if let Some(n) = part.strip_prefix('-') {
                            s.behind = n.parse().unwrap_or(0);
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        let kind = e.as_bytes()[0];
        let (xy, path) = match kind {
            b'1' => {
                let f: Vec<&str> = e.splitn(9, ' ').collect();
                (f.get(1).copied().unwrap_or(".."), f.get(8).copied())
            }
            b'2' => {
                let f: Vec<&str> = e.splitn(10, ' ').collect();
                let _orig = it.next();
                (f.get(1).copied().unwrap_or(".."), f.get(9).copied())
            }
            b'u' => {
                let f: Vec<&str> = e.splitn(11, ' ').collect();
                (f.get(1).copied().unwrap_or(".."), f.get(10).copied())
            }
            b'?' => ("??", e.get(2..)),
            _ => continue,
        };
        let Some(path) = path.filter(|p| !p.is_empty()) else { continue };
        let b = xy.as_bytes();
        let (x, y) = (b.first().copied().unwrap_or(b'.'), b.get(1).copied().unwrap_or(b'.'));
        let status = match kind {
            b'?' => "untracked",
            b'u' => "conflict",
            _ => status_word(x, y),
        };
        s.files.push(FileChange {
            path: path.to_string(),
            status,
            staged: kind != b'?' && x != b'.',
            unstaged: kind == b'?' || y != b'.',
            added: None,
            removed: None,
            binary: false,
        });
    }
    s
}

/// `git diff --numstat -z`: path → Some((added, removed)), None for binary.
pub fn parse_numstat(raw: &[u8]) -> HashMap<String, Option<(u64, u64)>> {
    let mut m = HashMap::new();
    for e in raw.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let e = String::from_utf8_lossy(e);
        let mut f = e.splitn(3, '\t');
        let (Some(a), Some(r), Some(p)) = (f.next(), f.next(), f.next()) else { continue };
        let v = match (a.parse(), r.parse()) {
            (Ok(a), Ok(r)) => Some((a, r)),
            _ => None,
        };
        m.insert(p.to_string(), v);
    }
    m
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    /// A synthetic repository under the system temp dir, with git isolated from this machine's config.
    pub struct TestRepo {
        pub dir: tempfile::TempDir,
        pub env: Vec<(String, String)>,
    }

    impl TestRepo {
        pub fn new() -> TestRepo {
            let dir = tempfile::Builder::new().prefix("kl-git-").tempdir_in("/tmp").unwrap();
            let home = dir.path().join("home");
            fs::create_dir_all(&home).unwrap();
            let env = vec![
                ("PATH".to_string(), std::env::var("PATH").unwrap_or_default()),
                ("HOME".to_string(), home.display().to_string()),
                ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            ];
            let t = TestRepo { dir, env };
            fs::create_dir_all(t.root()).unwrap();
            t.git(&["init", "-q", "-b", "main"]);
            t.git(&["config", "user.email", "alice@example.com"]);
            t.git(&["config", "user.name", "alice"]);
            t.git(&["config", "commit.gpgsign", "false"]);
            t
        }
        pub fn root(&self) -> PathBuf {
            fs::canonicalize(self.dir.path()).unwrap().join("work")
        }
        pub fn git_in(&self, dir: &Path, args: &[&str]) -> String {
            let out = Command::new("git").current_dir(dir).env_clear().envs(self.env.iter().cloned()).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        }
        pub fn git(&self, args: &[&str]) -> String {
            self.git_in(&self.root(), args)
        }
        pub fn write(&self, rel: &str, body: &str) {
            let p = self.root().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        }
        pub fn repo(&self) -> Repo {
            Repo::open(&self.root().display().to_string(), self.env.clone()).unwrap()
        }
        /// main with one commit (a.txt, gone.txt, bin.dat).
        pub fn seeded() -> TestRepo {
            let t = TestRepo::new();
            t.write("a.txt", "one\ntwo\nthree\n");
            t.write("gone.txt", "bye\n");
            fs::write(t.root().join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
            t.git(&["add", "-A"]);
            t.git(&["commit", "-q", "-m", "init"]);
            t
        }
        /// A bare repository next to the work tree as `origin`, with main pushed and tracked.
        pub fn with_remote(&self) -> PathBuf {
            let bare = self.dir.path().join("remote.git");
            self.git_in(self.dir.path(), &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]);
            self.git(&["remote", "add", "origin", bare.to_str().unwrap()]);
            self.git(&["push", "-q", "-u", "origin", "main"]);
            bare
        }
        pub fn hook(&self, name: &str, body: &str) {
            use std::os::unix::fs::PermissionsExt;
            let p = self.root().join(".git/hooks").join(name);
            fs::write(&p, body).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn by_path(s: &Summary) -> HashMap<String, FileChange> {
        s.files.iter().map(|f| (f.path.clone(), f.clone())).collect()
    }

    #[test]
    fn status_staged_unstaged_untracked_with_counts() {
        let t = TestRepo::seeded();
        t.write("a.txt", "one\n2\nthree\nfour\n");
        t.write("new dir/n é.txt", "x\ny\n");
        t.write("staged.txt", "s\n");
        t.git(&["add", "staged.txt"]);
        fs::remove_file(t.root().join("gone.txt")).unwrap();
        fs::write(t.root().join("bin.dat"), [0u8, 9, 9, 9, 9]).unwrap();
        let s = t.repo().summary().unwrap();
        assert_eq!((s.branch.as_str(), s.detached, s.initial, s.upstream.as_str()), ("main", false, false, ""));
        let f = by_path(&s);
        assert_eq!(f.len(), 5, "{f:?}");
        let a = &f["a.txt"];
        assert_eq!((a.status, a.staged, a.unstaged, a.added, a.removed), ("modified", false, true, Some(2), Some(1)));
        let n = &f["new dir/n é.txt"];
        assert_eq!((n.status, n.staged, n.added, n.removed), ("untracked", false, Some(2), Some(0)), "spaces and UTF-8 kept as-is");
        let st = &f["staged.txt"];
        assert_eq!((st.status, st.staged, st.unstaged, st.added), ("added", true, false, Some(1)));
        assert_eq!((f["gone.txt"].status, f["gone.txt"].removed), ("deleted", Some(1)));
        assert!(f["bin.dat"].binary && f["bin.dat"].added.is_none());
    }

    #[test]
    fn no_commit_yet_and_detached_head() {
        let t = TestRepo::new();
        t.write("first.txt", "a\n");
        t.write("idx.txt", "b\nc\n");
        t.git(&["add", "idx.txt"]);
        let s = t.repo().summary().unwrap();
        assert!(s.initial);
        assert_eq!(by_path(&s)["idx.txt"].added, Some(2));
        let d = t.repo().file_diff("idx.txt").unwrap();
        assert!(d.diff.contains("+b\n+c"), "{}", d.diff);

        let t = TestRepo::seeded();
        let head = t.git(&["rev-parse", "HEAD"]);
        t.git(&["checkout", "-q", head.trim()]);
        let s = t.repo().summary().unwrap();
        assert!(s.detached && s.branch.is_empty());
    }

    #[test]
    fn file_diffs_tracked_untracked_binary_and_long() {
        let t = TestRepo::seeded();
        t.write("a.txt", "one\nTWO\nthree\n");
        t.write("u.txt", "hello\n");
        fs::write(t.root().join("bin.dat"), [0u8, 7]).unwrap();
        let r = t.repo();
        let d = r.file_diff("a.txt").unwrap();
        assert!(d.diff.contains("-two\n+TWO\n") && d.diff.contains("@@ -1,3 +1,3 @@"), "{}", d.diff);
        assert!(!d.binary && d.note.is_none());
        let u = r.file_diff("u.txt").unwrap();
        assert_eq!(u.status, "untracked");
        assert!(u.diff.contains("+hello"), "{}", u.diff);
        let b = r.file_diff("bin.dat").unwrap();
        assert!(b.binary, "{}", b.diff);
        let big: String = (0..MAX_DIFF_LINES + 500).map(|i| format!("line {i}\n")).collect();
        t.write("big.txt", &big);
        let g = r.file_diff("big.txt").unwrap();
        assert!(g.diff.lines().count() <= MAX_DIFF_LINES);
        assert!(g.note.as_deref().unwrap().starts_with("Large diff: showing the first"), "{:?}", g.note);
        assert_eq!(r.file_diff("not-changed.txt").unwrap_err().code, "not_changed");
    }

    #[test]
    fn traversal_and_symlink_escape_refused() {
        let t = TestRepo::seeded();
        let outside = t.dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "top secret\n").unwrap();
        std::os::unix::fs::symlink(&outside, t.root().join("link")).unwrap();
        let r = t.repo();
        for p in ["../outside/secret.txt", "/etc/passwd", "a/../../x", "./a.txt", ".git/config", "", "a\\b"] {
            assert_eq!(safe_path(&r.root, p).unwrap_err().code, "bad_path", "{p}");
            assert!(r.file_diff(p).is_err(), "{p}");
        }
        assert_eq!(safe_path(&r.root, "link/secret.txt").unwrap_err().code, "bad_path");
        assert!(r.file_diff("link/secret.txt").is_err());
        // The link itself is an untracked change; its diff is the link, never the folder behind it.
        let d = r.file_diff("link").unwrap();
        assert!(!d.diff.contains("top secret"), "{}", d.diff);
        assert!(r.commit(&["link/secret.txt".into()], "x").is_err());
        assert!(r.commit(&["../outside/secret.txt".into()], "x").is_err());
    }

    #[test]
    fn reads_never_run_repo_config_commands() {
        let t = TestRepo::seeded();
        let marker = t.dir.path().join("ran");
        let m = marker.display().to_string();
        t.git(&["config", "filter.evil.clean", &format!("touch {m}; cat")]);
        t.git(&["config", "filter.evil.required", "true"]);
        t.git(&["config", "diff.evil.textconv", &format!("touch {m}; cat")]);
        t.git(&["config", "diff.evil.command", &format!("touch {m}; true")]);
        t.git(&["config", "core.fsmonitor", &format!("touch {m}; true")]);
        t.git(&["config", "core.pager", &format!("touch {m}; cat")]);
        t.write(".gitattributes", "*.txt filter=evil diff=evil\n");
        t.write("a.txt", "changed\n");
        let r = t.repo();
        let s = r.summary().unwrap();
        assert!(s.files.iter().any(|f| f.path == "a.txt"));
        let d = r.file_diff("a.txt").unwrap();
        assert!(d.diff.contains("+changed"), "{}", d.diff);
        assert!(!marker.exists(), "a repository config command ran during a read");
    }

    #[test]
    fn failing_pre_commit_hook_blocks_commit_and_returns_its_output() {
        let t = TestRepo::seeded();
        t.hook("pre-commit", "#!/bin/sh\necho 'lint: 2 problems in a.txt' >&2\nexit 1\n");
        t.write("a.txt", "bad\n");
        let before = t.git(&["rev-parse", "HEAD"]);
        let e = t.repo().commit(&["a.txt".into()], "try").unwrap_err();
        assert_eq!((e.status, e.code), (422, "commit_failed"));
        assert!(e.output.contains("lint: 2 problems in a.txt"), "{}", e.output);
        assert_eq!(t.git(&["rev-parse", "HEAD"]), before, "nothing committed");
    }

    #[test]
    fn passing_hook_commits_only_the_selected_files() {
        let t = TestRepo::seeded();
        let marker = t.dir.path().join("hook-ran");
        t.hook("pre-commit", &format!("#!/bin/sh\necho checked > '{}'\n", marker.display()));
        t.write("a.txt", "new a\n");
        t.write("u.txt", "untracked\n");
        t.write("other.txt", "leave me\n");
        t.write("staged-other.txt", "staged but not chosen\n");
        t.git(&["add", "staged-other.txt"]);
        fs::remove_file(t.root().join("gone.txt")).unwrap();
        t.git(&["rm", "-q", "bin.dat"]); // a staged deletion
        let chosen = ["a.txt", "u.txt", "gone.txt", "bin.dat"].map(String::from);
        let v = t.repo().commit(&chosen, "Fix a\n\nfrom the phone").unwrap();
        assert!(marker.exists(), "the hook ran (no --no-verify)");
        assert_eq!(v["subject"], "Fix a");
        let files = t.git(&["show", "--name-status", "--format=", "HEAD"]);
        assert_eq!(files, "M\ta.txt\nD\tbin.dat\nD\tgone.txt\nA\tu.txt\n");
        let left = t.repo().summary().unwrap();
        let left: HashSet<_> = left.files.iter().map(|f| (f.path.as_str(), f.staged)).collect();
        assert_eq!(left, HashSet::from([("other.txt", false), ("staged-other.txt", true)]));
        assert_eq!(t.repo().commit(&["a.txt".into()], "again").unwrap_err().code, "not_changed");
        assert_eq!(t.repo().commit(&["other.txt".into()], "  \n").unwrap_err().code, "bad_request");
    }

    #[test]
    fn push_to_upstream_and_refusals() {
        let t = TestRepo::seeded();
        let bare = t.with_remote();
        t.write("a.txt", "pushed\n");
        t.repo().commit(&["a.txt".into()], "to push").unwrap();
        let s = t.repo().summary().unwrap();
        assert_eq!((s.upstream.as_str(), s.ahead, s.behind), ("origin/main", 1, 0));
        let v = t.repo().push().unwrap();
        assert_eq!(v["upstream"], "origin/main");
        let remote_head = t.git_in(&bare, &["rev-parse", "main"]);
        assert_eq!(remote_head, t.git(&["rev-parse", "HEAD"]));
        assert_eq!(t.repo().summary().unwrap().ahead, 0);

        // Remote moved on: a plain push is rejected, never forced.
        let other = t.dir.path().join("other");
        t.git_in(t.dir.path(), &["clone", "-q", bare.to_str().unwrap(), other.to_str().unwrap()]);
        fs::write(other.join("o.txt"), "o\n").unwrap();
        t.git_in(&other, &["add", "o.txt"]);
        t.git_in(&other, &["-c", "user.name=bob", "-c", "user.email=bob@example.com", "commit", "-q", "-m", "o"]);
        t.git_in(&other, &["push", "-q"]);
        t.write("a.txt", "diverged\n");
        t.repo().commit(&["a.txt".into()], "diverge").unwrap();
        let e = t.repo().push().unwrap_err();
        assert_eq!(e.code, "push_failed");
        assert!(e.output.contains("rejected"), "{}", e.output);
        assert_ne!(t.git_in(&bare, &["rev-parse", "main"]), t.git(&["rev-parse", "HEAD"]));

        t.git(&["checkout", "-q", "-b", "topic"]);
        assert_eq!(t.repo().push().unwrap_err().code, "no_upstream");
        let head = t.git(&["rev-parse", "HEAD"]);
        t.git(&["checkout", "-q", head.trim()]);
        assert_eq!(t.repo().push().unwrap_err().code, "detached");
    }

    #[test]
    fn failing_pre_push_hook_output_comes_back() {
        let t = TestRepo::seeded();
        let bare = t.with_remote();
        t.hook("pre-push", "#!/bin/sh\necho 'tests failed, not pushing' >&2\nexit 1\n");
        t.write("a.txt", "x\n");
        t.repo().commit(&["a.txt".into()], "x").unwrap();
        let e = t.repo().push().unwrap_err();
        assert!(e.output.contains("tests failed, not pushing"), "{}", e.output);
        assert_ne!(t.git_in(&bare, &["rev-parse", "main"]), t.git(&["rev-parse", "HEAD"]));
    }

    #[test]
    fn not_a_repo_and_missing_folder() {
        let d = tempfile::tempdir_in("/tmp").unwrap();
        let env = TestRepo::new().env;
        assert_eq!(Repo::open(&d.path().display().to_string(), env.clone()).err().unwrap().code, "not_repo");
        assert_eq!(Repo::open("/nonexistent/kl-x", env.clone()).err().unwrap().code, "no_folder");
        assert_eq!(Repo::open("relative/path", env).err().unwrap().code, "no_folder");
    }

    #[test]
    fn login_env_keeps_credentials_and_drops_repo_redirects() {
        let e = login_env([
            "PATH=/usr/bin",
            "SSH_AUTH_SOCK=/tmp/agent.sock",
            "GIT_ASKPASS=/usr/bin/ask",
            "GIT_DIR=/elsewhere",
            "GIT_INDEX_FILE=/x",
            "GIT_CONFIG_PARAMETERS='core.pager=evil'",
            "GIT_EXTERNAL_DIFF=evil",
            "NOEQUALS",
        ]);
        let keys: Vec<_> = e.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["PATH", "SSH_AUTH_SOCK", "GIT_ASKPASS"]);
    }

    #[test]
    fn timeouts_kill_the_whole_group_and_output_is_capped() {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "sleep 30 & sleep 30"]);
        let t0 = Instant::now();
        let o = run(c, None, 100, Duration::from_millis(300)).unwrap();
        assert!(o.timed_out && t0.elapsed() < Duration::from_secs(5));
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "yes | head -c 100000"]);
        let o = run(c, None, 1000, READ_TIMEOUT).unwrap();
        assert!(o.ok() && o.cut && o.stdout.len() == 1000);
        assert!(tail(&"é".repeat(100), 51).starts_with("[… earlier output cut]\n"));
    }

    #[test]
    fn parse_status_v2_entries() {
        let raw = b"# branch.oid abc\0# branch.head topic\0# branch.upstream origin/topic\0# branch.ab +3 -2\0\
1 .M N... 100644 100644 100644 h1 h2 sp ace.txt\0u UU N... 100644 100644 100644 100644 h1 h2 h3 c.txt\0\
2 R. N... 100644 100644 100644 h1 h2 R100 new.txt\0old.txt\0? un.txt\0";
        let s = parse_status(raw);
        assert_eq!((s.branch.as_str(), s.upstream.as_str(), s.ahead, s.behind), ("topic", "origin/topic", 3, 2));
        let p: Vec<_> = s.files.iter().map(|f| (f.path.as_str(), f.status)).collect();
        assert_eq!(p, [("sp ace.txt", "modified"), ("c.txt", "conflict"), ("new.txt", "modified"), ("un.txt", "untracked")]);
    }
}
