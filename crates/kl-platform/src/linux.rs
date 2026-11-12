//! Linux process scan via `/proc` (spike 1).

use std::fs;
use std::path::PathBuf;

use crate::proc::ProcInfo;

fn clock_ticks() -> u64 {
    let t = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if t > 0 {
        t as u64
    } else {
        100
    }
}

fn boot_time() -> u64 {
    fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("btime ").and_then(|v| v.trim().parse().ok())))
        .unwrap_or(0)
}

/// Fields after `pid (comm) ` in `/proc/<pid>/stat` (comm may contain spaces and parens).
fn stat_fields(pid: i32) -> Option<Vec<String>> {
    let s = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &s[s.rfind(')')? + 2..];
    Some(rest.split_whitespace().map(str::to_string).collect())
}

pub fn processes() -> Vec<ProcInfo> {
    let (ticks, btime) = (clock_ticks(), boot_time());
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir("/proc") else { return out };
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
        let Some(f) = stat_fields(pid) else { continue };
        // f[0]=state f[1]=ppid f[2]=pgrp f[3]=session f[4]=tty_nr f[5]=tpgid … f[19]=starttime
        let ppid = f.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
        let pgrp: i64 = f.get(2).and_then(|v| v.parse().ok()).unwrap_or(-1);
        let tty_nr: i64 = f.get(4).and_then(|v| v.parse().ok()).unwrap_or(0);
        let tpgid: i64 = f.get(5).and_then(|v| v.parse().ok()).unwrap_or(-1);
        let start_ticks: u64 = f.get(19).and_then(|v| v.parse().ok()).unwrap_or(0);
        let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_string();
        let exe = fs::read_link(format!("/proc/{pid}/exe")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let argv = fs::read(format!("/proc/{pid}/cmdline"))
            .map(|b| b.split(|&c| c == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect())
            .unwrap_or_default();
        let tty = if tty_nr != 0 {
            fs::read_link(format!("/proc/{pid}/fd/0"))
                .ok()
                .map(|p| p.to_string_lossy().trim_start_matches("/dev/").to_string())
                .filter(|t| t.starts_with("pts/") || t.starts_with("tty"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        out.push(ProcInfo {
            pid,
            ppid,
            comm,
            exe,
            argv,
            foreground: tty_nr != 0 && pgrp == tpgid,
            tty,
            start: btime + start_ticks / ticks,
            cwd: fs::read_link(format!("/proc/{pid}/cwd")).ok(),
        });
    }
    out
}

/// Environment of a process of the same user (empty if not allowed).
pub fn environ(pid: i32) -> Vec<String> {
    fs::read(format!("/proc/{pid}/environ"))
        .map(|b| b.split(|&c| c == 0).filter(|e| e.contains(&b'=')).map(|e| String::from_utf8_lossy(e).into_owned()).collect())
        .unwrap_or_default()
}

pub fn open_files(pid: i32) -> Vec<PathBuf> {
    let Ok(dir) = fs::read_dir(format!("/proc/{pid}/fd")) else { return vec![] };
    dir.flatten()
        .filter_map(|e| fs::read_link(e.path()).ok())
        .filter(|p| p.is_absolute() && !p.starts_with("/dev") && p.is_file())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sees_itself() {
        let me = std::process::id() as i32;
        let f = tempfile::NamedTempFile::new().unwrap();
        let p = processes().into_iter().find(|p| p.pid == me).unwrap();
        assert!(!p.argv.is_empty());
        assert!(p.start > 1_600_000_000);
        assert!(open_files(me).iter().any(|o| o == f.path()));
    }
}
