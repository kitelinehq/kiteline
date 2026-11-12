//! macOS Terminal.app adapter (spike 4): one persistent JXA worker (`osascript -l JavaScript`),
//! JSON lines in and out. Tabs are found by tty. `do script` pastes and presses Return in one step,
//! so every safety check must happen before the call.
//!
//! Needs the Automation permission for Terminal (asked once by macOS). Never launches Terminal.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

const WORKER_JS: &str = r#"
ObjC.import('Foundation');
const T = Application('Terminal');
function out(o){ const s = JSON.stringify(o) + "\n"; $.NSFileHandle.fileHandleWithStandardOutput.writeData($(s).dataUsingEncoding($.NSUTF8StringEncoding)); }
function findTab(tty){ for (const w of T.windows()) { for (const t of w.tabs()) { if (t.tty() === tty) return t; } } return null; }
function handle(m){
  if (!T.running()) return {ok:false, err:'Terminal is not running', none:true};
  const tab = findTab('/dev/' + m.tty);
  if (!tab) return {ok:false, err:'no Terminal tab for ' + m.tty, none:true};
  if (m.op === 'find') return {ok:true};
  if (m.op === 'read') return {ok:true, text: tab.contents()};
  if (m.op === 'type') { T.doScript(m.text, {in: tab}); return {ok:true}; }
  return {ok:false, err:'bad op'};
}
const stdin = $.NSFileHandle.fileHandleWithStandardInput;
let buf = '';
while (true) {
  const d = stdin.availableData;
  if (d.length === 0) break;
  buf += $.NSString.alloc.initWithDataEncoding(d, $.NSUTF8StringEncoding).js;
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

fn terminal_running() -> bool {
    crate::processes().iter().any(|p| p.exe.ends_with("/Terminal.app/Contents/MacOS/Terminal"))
}

pub fn has_tab(tty: &str) -> bool {
    terminal_running() && call(json!({ "op": "find", "tty": tty }), Duration::from_secs(10)).is_ok_and(|r| r["ok"] == true)
}

pub fn read(tty: &str) -> anyhow::Result<String> {
    let r = call(json!({ "op": "read", "tty": tty }), Duration::from_secs(10))?;
    anyhow::ensure!(r["ok"] == true, "{}", r["err"].as_str().unwrap_or("read failed"));
    Ok(r["text"].as_str().unwrap_or_default().to_string())
}

/// Bracketed paste + Terminal's own Return. Empty `text` = just Return. ~10 KB/s (spike 4).
pub fn paste_and_submit(tty: &str, text: &str) -> anyhow::Result<()> {
    let payload = if text.is_empty() { String::new() } else { format!("\x1b[200~{text}\x1b[201~") };
    let secs = 10 + (text.len() / 8_000) as u64;
    let r = call(json!({ "op": "type", "tty": tty, "text": payload }), Duration::from_secs(secs))?;
    anyhow::ensure!(r["ok"] == true, "{}", r["err"].as_str().unwrap_or("type failed"));
    Ok(())
}

/// Raw characters (no paste markers); Terminal still appends its Return.
pub fn type_raw(tty: &str, text: &str) -> anyhow::Result<()> {
    let r = call(json!({ "op": "type", "tty": tty, "text": text }), Duration::from_secs(10))?;
    anyhow::ensure!(r["ok"] == true, "{}", r["err"].as_str().unwrap_or("type failed"));
    Ok(())
}
