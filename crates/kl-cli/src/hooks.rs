//! `kl hook` (runs inside Claude Code as a hook) and `kl hooks install|uninstall|status`.
//!
//! The hook must never get in the agent's way: any problem → exit 0 with no output, which leaves
//! Claude's normal behaviour (and its desk permission dialog) in charge.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use kl_core::{Config, Paths};
use serde_json::{json, Map, Value};

/// Marks the hook entries Kiteline owns inside the user's settings file (a shell comment).
const MARK: &str = "# kiteline";
/// Claude Code events Kiteline listens to.
pub const EVENTS: &[&str] = &["SessionStart", "SessionEnd", "UserPromptSubmit", "Stop", "Notification", "PermissionRequest", "PostToolUse"];
const MAX_EVENT_BYTES: u64 = 1 << 20;

/// Body of `kl hook`. Always succeeds.
pub fn run_hook() {
    let _ = try_hook();
}

fn try_hook() -> anyhow::Result<()> {
    let mut input = Vec::new();
    std::io::stdin().take(MAX_EVENT_BYTES + 1).read_to_end(&mut input)?;
    anyhow::ensure!(input.len() as u64 <= MAX_EVENT_BYTES, "event too large");
    let v: Value = serde_json::from_slice(&input)?;
    let waits = v.get("hook_event_name").and_then(Value::as_str) == Some("PermissionRequest");
    let paths = Paths::discover()?;
    let mut sock = UnixStream::connect(paths.socket())?;
    sock.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut line = serde_json::to_vec(&v)?;
    line.push(b'\n');
    sock.write_all(&line)?;
    if !waits {
        return Ok(());
    }
    // Do not shut down our write side: the daemon reads EOF as "the hook went away".
    let wait = Config::load(&paths.config_file()).map(|c| c.approval_wait_secs).unwrap_or(570);
    sock.set_read_timeout(Some(Duration::from_secs(wait + 5)))?;
    let mut reply = Vec::new();
    sock.take(64 * 1024).read_to_end(&mut reply)?;
    let reply: Value = serde_json::from_slice(&reply)?; // must be valid JSON, else print nothing
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, &reply)?;
    out.write_all(b"\n")?;
    Ok(())
}

/// The command line Claude runs. Uses the service copy of the binary when installed (stable path).
pub fn hook_command(paths: &Paths) -> anyhow::Result<String> {
    let bin = if paths.service_bin().exists() { paths.service_bin() } else { std::env::current_exe()?.canonicalize()? };
    let mut cmd = String::new();
    if let Some(home) = std::env::var_os("KITELINE_HOME") {
        cmd.push_str(&format!("KITELINE_HOME={} ", sh_quote(&home.to_string_lossy())));
    }
    if let Some(home) = std::env::var_os("KITELINE_AGENT_HOME") {
        cmd.push_str(&format!("KITELINE_AGENT_HOME={} ", sh_quote(&home.to_string_lossy())));
    }
    cmd.push_str(&format!("{} hook {MARK}", sh_quote(&bin.to_string_lossy())));
    Ok(cmd)
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn is_ours(hook: &Value) -> bool {
    hook.get("command").and_then(Value::as_str).is_some_and(|c| c.trim_end().ends_with(MARK))
}

/// Remove Kiteline's entries, keeping everything else exactly. Returns how many were removed.
pub fn strip(settings: &mut Value) -> usize {
    let mut removed = 0;
    let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) else { return 0 };
    for groups in hooks.values_mut() {
        let Some(groups) = groups.as_array_mut() else { continue };
        for g in groups.iter_mut() {
            if let Some(list) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                let n = list.len();
                list.retain(|h| !is_ours(h));
                removed += n - list.len();
            }
        }
        groups.retain(|g| g.get("hooks").and_then(Value::as_array).is_none_or(|l| !l.is_empty()));
    }
    hooks.retain(|_, v| v.as_array().is_none_or(|a| !a.is_empty()));
    if hooks.is_empty() {
        settings.as_object_mut().map(|o| o.remove("hooks"));
    }
    removed
}

/// Add Kiteline's entries (after removing old ones).
pub fn merge(settings: &mut Value, command: &str, approval_timeout: u64) -> anyhow::Result<()> {
    strip(settings);
    let root = settings.as_object_mut().ok_or_else(|| anyhow::anyhow!("settings file is not a JSON object"))?;
    let hooks = root.entry("hooks").or_insert_with(|| Value::Object(Map::new()));
    let hooks = hooks.as_object_mut().ok_or_else(|| anyhow::anyhow!("\"hooks\" is not an object"))?;
    for ev in EVENTS {
        let timeout = if *ev == "PermissionRequest" { approval_timeout } else { 10 };
        let group = json!({ "matcher": "*", "hooks": [{ "type": "command", "command": command, "timeout": timeout }] });
        let list = hooks.entry(ev.to_string()).or_insert_with(|| Value::Array(vec![]));
        list.as_array_mut().ok_or_else(|| anyhow::anyhow!("hooks.{ev} is not a list"))?.push(group);
    }
    Ok(())
}

pub fn default_settings(paths: &Paths) -> PathBuf {
    paths.home.join(".claude/settings.json")
}

fn read_settings(path: &Path) -> anyhow::Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(t) if t.trim().is_empty() => Ok(json!({})),
        Ok(t) => serde_json::from_str(&t).map_err(|e| anyhow::anyhow!("{} is not valid JSON ({e}); not touching it", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e.into()),
    }
}

fn write_settings(path: &Path, after: &Value) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if path.exists() {
        let backup = path.with_extension(format!("json.kiteline-backup-{}", chrono::Utc::now().format("%Y%m%d-%H%M%S")));
        std::fs::copy(path, &backup)?;
        println!("Backup: {}", backup.display());
    }
    let mut text = serde_json::to_string_pretty(after)?;
    text.push('\n');
    kl_core::store::write_atomic(path, text.as_bytes())?;
    Ok(())
}

pub fn install(paths: &Paths, config: &Config, settings: Option<PathBuf>, dry_run: bool) -> anyhow::Result<()> {
    let file = settings.unwrap_or_else(|| default_settings(paths));
    let before = read_settings(&file)?;
    let mut after = before.clone();
    let cmd = hook_command(paths)?;
    merge(&mut after, &cmd, config.approval_wait_secs + 30)?;
    if before == after {
        println!("Hooks already installed in {}.", file.display());
        return Ok(());
    }
    println!("Claude Code hooks → {}\n  events:  {}\n  command: {cmd}", file.display(), EVENTS.join(", "));
    if dry_run {
        println!("\n(dry run: nothing written)");
        return Ok(());
    }
    write_settings(&file, &after)?;
    println!(
        "Installed. Your other hooks and settings are unchanged.\n\
         New Claude sessions pick this up; sessions already running need a restart to send approvals to the phone.\n\
         Approvals only reach the phone when Claude asks (default/manual permission mode); auto mode decides by itself.\n\
         Undo: kl hooks uninstall"
    );
    Ok(())
}

pub fn uninstall(paths: &Paths, settings: Option<PathBuf>, dry_run: bool) -> anyhow::Result<()> {
    let file = settings.unwrap_or_else(|| default_settings(paths));
    let before = read_settings(&file)?;
    let mut after = before.clone();
    let n = strip(&mut after);
    if n == 0 {
        println!("No Kiteline hooks in {}.", file.display());
        return Ok(());
    }
    if dry_run {
        println!("Would remove {n} Kiteline hook entries from {} (dry run).", file.display());
        return Ok(());
    }
    write_settings(&file, &after)?;
    println!("Removed {n} Kiteline hook entries from {}.", file.display());
    Ok(())
}

/// Which events have a Kiteline hook in this settings file.
pub fn installed_events(file: &Path) -> Vec<String> {
    let Ok(v) = read_settings(file) else { return vec![] };
    let Some(hooks) = v.get("hooks").and_then(Value::as_object) else { return vec![] };
    hooks
        .iter()
        .filter(|(_, groups)| {
            groups.as_array().into_iter().flatten().any(|g| g.get("hooks").and_then(Value::as_array).into_iter().flatten().any(is_ours))
        })
        .map(|(k, _)| k.clone())
        .collect()
}

pub fn status(paths: &Paths, settings: Option<PathBuf>) -> anyhow::Result<()> {
    let file = settings.unwrap_or_else(|| default_settings(paths));
    let have = installed_events(&file);
    let missing: Vec<_> = EVENTS.iter().filter(|e| !have.iter().any(|h| h == *e)).collect();
    if have.is_empty() {
        println!("Not installed in {}. Run `kl hooks install`.", file.display());
    } else if missing.is_empty() {
        println!("Installed in {} ({} events).", file.display(), have.len());
    } else {
        println!("Partly installed in {}: missing {:?}. Run `kl hooks install` again.", file.display(), missing);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_user_hooks_and_is_idempotent() {
        let mut s = json!({
            "model": "opus",
            "hooks": {
                "Stop": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "say done" }] }],
                "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "guard.sh" }] }]
            }
        });
        let user = s.clone();
        merge(&mut s, "'/x/kl' hook # kiteline", 600).unwrap();
        let once = s.clone();
        merge(&mut s, "'/x/kl' hook # kiteline", 600).unwrap();
        assert_eq!(s, once, "second install changes nothing");
        assert_eq!(s["model"], "opus");
        assert_eq!(s["hooks"]["Stop"].as_array().unwrap().len(), 2, "user's Stop hook kept");
        assert_eq!(s["hooks"]["Stop"][0], user["hooks"]["Stop"][0]);
        assert_eq!(s["hooks"]["PreToolUse"], user["hooks"]["PreToolUse"]);
        assert_eq!(s["hooks"]["PermissionRequest"][0]["hooks"][0]["timeout"], 600);
        assert_eq!(strip(&mut s), EVENTS.len());
        assert_eq!(s, user, "uninstall restores the original exactly");
    }

    #[test]
    fn strip_on_empty_or_foreign_settings() {
        let mut s = json!({});
        assert_eq!(strip(&mut s), 0);
        let mut s = json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "kl hook"}]}]}});
        assert_eq!(strip(&mut s), 0, "only entries carrying our marker are removed");
    }

    #[test]
    fn quoting() {
        assert_eq!(sh_quote("/a b/it's"), r"'/a b/it'\''s'");
    }

    #[test]
    fn install_writes_backup_and_refuses_bad_json() {
        let t = tempfile::tempdir().unwrap();
        let paths = Paths::with(t.path().join("data"), t.path());
        let f = t.path().join("settings.json");
        std::fs::write(&f, "{ not json").unwrap();
        assert!(install(&paths, &Config::default(), Some(f.clone()), false).is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "{ not json", "bad file untouched");
        std::fs::write(&f, r#"{"theme":"dark"}"#).unwrap();
        install(&paths, &Config::default(), Some(f.clone()), false).unwrap();
        assert_eq!(installed_events(&f).len(), EVENTS.len());
        let backups =
            std::fs::read_dir(t.path()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains("kiteline-backup")).count();
        assert_eq!(backups, 1);
        uninstall(&paths, Some(f.clone()), false).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v, json!({"theme": "dark"}));
    }
}
