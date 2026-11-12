//! macOS Terminal.app and iTerm2 adapters (spike 4): one persistent JXA worker
//! (`osascript -l JavaScript`), JSON lines in and out. Tabs/sessions are found by tty.
//!
//! - Terminal.app: `do script` pastes and presses Return in one step, so every safety check must
//!   happen before the call; no single keys.
//! - iTerm2: `write text … newline NO` sends raw input, so paste, pause, re-check, then Return,
//!   like tmux; single keys work.
//!
//! Needs the Automation permission for the terminal app (asked once by macOS). Never launches it.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

const WORKER_JS: &str = r#"
ObjC.import('Foundation');
const APPS = { terminal: Application('com.apple.Terminal'), iterm: Application('com.googlecode.iterm2') };
function out(o){ const s = JSON.stringify(o) + "\n"; $.NSFileHandle.fileHandleWithStandardOutput.writeData($(s).dataUsingEncoding($.NSUTF8StringEncoding)); }
function findTerminal(tty){ for (const w of APPS.terminal.windows()) { for (const t of w.tabs()) { if (t.tty() === tty) return t; } } return null; }
function findIterm(tty){ for (const w of APPS.iterm.windows()) { for (const t of w.tabs()) { for (const s of t.sessions()) { if (s.tty() === tty) return s; } } } return null; }
function handle(m){
  const A = APPS[m.app];
  if (!A) return {ok:false, err:'bad app'};
  if (!A.running()) return {ok:false, err:'not running', none:true};
  const tty = '/dev/' + m.tty;
  if (m.app === 'terminal') {
    const tab = findTerminal(tty);
    if (!tab) return {ok:false, err:'no Terminal tab for ' + m.tty, none:true};
    if (m.op === 'find') return {ok:true};
    if (m.op === 'read') return {ok:true, text: tab.contents()};
    if (m.op === 'type') { A.doScript(m.text, {in: tab}); return {ok:true}; }
  } else {
    const s = findIterm(tty);
    if (!s) return {ok:false, err:'no iTerm2 session for ' + m.tty, none:true};
    if (m.op === 'find') return {ok:true};
    if (m.op === 'read') return {ok:true, text: s.contents()};
    if (m.op === 'write') { s.write({text: m.text, newline: !!m.newline}); return {ok:true}; }
  }
  return {ok:false, err:'bad op'};
}
const stdin = $.NSFileHandle.fileHandleWithStandardInput;
let buf = '';
while (true) {
  const d = stdin.availableData;
  // EOF (Kiteline exited or died): stop. JXA gives NSData.length as a *string*, so compare as a number,
  // and also stop on empty decoded text. (A strict `=== 0` never matched and the loop spun at full CPU.)
  if (Number(d.length) === 0) break;
  const chunk = $.NSString.alloc.initWithDataEncoding(d, $.NSUTF8StringEncoding).js;
  if (!chunk) break;
  buf += chunk;
  let i;
  while ((i = buf.indexOf("\n")) >= 0) {
    const line = buf.slice(0, i); buf = buf.slice(i + 1);
    let r; try { r = handle(JSON.parse(line)); } catch (e) { r = {ok:false, err:String(e)}; }
    out(r);
  }
}
"#;

struct Worker {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Worker {
    fn spawn() -> anyhow::Result<Self> {
        let mut child = Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", WORKER_JS])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Worker { child, stdin, lines })
    }
}

static WORKER: Mutex<Option<Worker>> = Mutex::new(None);

/// Stop the bridge now (statics are never dropped at exit). It also exits by itself on EOF when
/// Kiteline dies, but stopping it explicitly keeps shutdown clean.
pub fn shutdown() {
    if let Ok(mut w) = WORKER.lock() {
        *w = None;
    }
}

fn call(msg: Value, timeout: Duration) -> anyhow::Result<Value> {
    let mut guard = WORKER.lock().unwrap();
    if guard.is_none() {
        *guard = Some(Worker::spawn()?);
    }
    let w = guard.as_mut().unwrap();
    let mut line = serde_json::to_vec(&msg)?;
    line.push(b'\n');
    let sent = w.stdin.write_all(&line).and_then(|_| w.stdin.flush());
    let reply = sent.ok().and_then(|_| w.lines.recv_timeout(timeout).ok());
    match reply {
        Some(r) => Ok(serde_json::from_str(&r)?),
        None => {
            *guard = None; // hung or dead: kill it, next call respawns (as Shed does)
            anyhow::bail!("Terminal did not answer (is the Automation permission for Terminal allowed?)")
        }
    }
}

/// Which macOS terminal app hosts a tty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacApp {
    Terminal,
    Iterm,
}

impl MacApp {
    fn key(self) -> &'static str {
        match self {
            MacApp::Terminal => "terminal",
            MacApp::Iterm => "iterm",
        }
    }
    fn exe_suffix(self) -> &'static str {
        match self {
            MacApp::Terminal => "/Terminal.app/Contents/MacOS/Terminal",
            MacApp::Iterm => "/Contents/MacOS/iTerm2",
        }
    }
}

/// Which app (if any) has a tab/session on this tty. Only asks apps that are running.
pub fn find(tty: &str) -> Option<MacApp> {
    let procs = crate::processes();
    [MacApp::Iterm, MacApp::Terminal].into_iter().find(|app| {
        procs.iter().any(|p| p.exe.ends_with(app.exe_suffix()))
            && call(json!({ "app": app.key(), "op": "find", "tty": tty }), Duration::from_secs(10)).is_ok_and(|r| r["ok"] == true)
    })
}

pub fn has_tab(tty: &str) -> bool {
    find(tty) == Some(MacApp::Terminal)
}

pub fn read_app(app: MacApp, tty: &str) -> anyhow::Result<String> {
    let r = call(json!({ "app": app.key(), "op": "read", "tty": tty }), Duration::from_secs(10))?;
    anyhow::ensure!(r["ok"] == true, "{}", r["err"].as_str().unwrap_or("read failed"));
    Ok(r["text"].as_str().unwrap_or_default().to_string())
}

/// iTerm2: raw write without Return.
pub fn iterm_write(tty: &str, text: &str, newline: bool) -> anyhow::Result<()> {
    let secs = 10 + (text.len() / 8_000) as u64;
    let r = call(json!({ "app": "iterm", "op": "write", "tty": tty, "text": text, "newline": newline }), Duration::from_secs(secs))?;
    anyhow::ensure!(r["ok"] == true, "{}", r["err"].as_str().unwrap_or("write failed"));
    Ok(())
}

pub fn read(tty: &str) -> anyhow::Result<String> {
    let r = call(json!({ "app": "terminal", "op": "read", "tty": tty }), Duration::from_secs(10))?;
    anyhow::ensure!(r["ok"] == true, "{}", r["err"].as_str().unwrap_or("read failed"));
    Ok(r["text"].as_str().unwrap_or_default().to_string())
}

/// Bracketed paste + Terminal's own Return. Empty `text` = just Return. ~10 KB/s (spike 4).
pub fn paste_and_submit(tty: &str, text: &str) -> anyhow::Result<()> {
    let payload = if text.is_empty() { String::new() } else { format!("\x1b[200~{text}\x1b[201~") };
    let secs = 10 + (text.len() / 8_000) as u64;
    let r = call(json!({ "app": "terminal", "op": "type", "tty": tty, "text": payload }), Duration::from_secs(secs))?;
    anyhow::ensure!(r["ok"] == true, "{}", r["err"].as_str().unwrap_or("type failed"));
    Ok(())
}

/// Raw characters (no paste markers); Terminal still appends its Return.
pub fn type_raw(tty: &str, text: &str) -> anyhow::Result<()> {
    let r = call(json!({ "app": "terminal", "op": "type", "tty": tty, "text": text }), Duration::from_secs(10))?;
    anyhow::ensure!(r["ok"] == true, "{}", r["err"].as_str().unwrap_or("type failed"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bridge must exit when its input closes (parent exited or crashed), not spin.
    #[test]
    fn bridge_exits_when_parent_goes_away() {
        let mut child = Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", WORKER_JS])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(800));
        drop(child.stdin.take()); // what a dying parent does
        let t0 = std::time::Instant::now();
        let exited = loop {
            if child.try_wait().unwrap().is_some() {
                break true;
            }
            if t0.elapsed() > Duration::from_secs(3) {
                break false;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let _ = child.kill();
        let _ = child.wait();
        assert!(exited, "osascript bridge still running 3 s after EOF");
    }
}
