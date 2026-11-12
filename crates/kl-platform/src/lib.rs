//! Which agent sessions are live right now, and what are they doing.
//!
//! Process scan without `ps`/`lsof`: libproc on macOS (spike 4: 15 ms vs 440 ms), `/proc` on Linux
//! (spike 1). Agents are matched by `comm` ∪ `exe` ∪ `argv`, because npm/native installs and
//! title-setting Node CLIs each hide the name in a different place.

pub mod live;
pub mod proc;
pub mod term;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

pub use live::{add_new_live_sessions, apply_live_state, ClaudeLive, LiveProbe};
pub use proc::{classify, AgentProc, ProcInfo};

/// Every process on the host (best effort; processes we may not inspect are skipped).
pub fn processes() -> Vec<ProcInfo> {
    #[cfg(target_os = "macos")]
    return macos::processes();
    #[cfg(target_os = "linux")]
    return linux::processes();
    #[allow(unreachable_code)]
    Vec::new()
}

/// Files a process holds open (regular files only).
pub fn open_files(pid: i32) -> Vec<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    return macos::open_files(pid);
    #[cfg(target_os = "linux")]
    return linux::open_files(pid);
    #[allow(unreachable_code)]
    Vec::new()
}

/// Agent processes only.
pub fn agent_processes() -> Vec<AgentProc> {
    let me = std::process::id() as i32;
    processes().into_iter().filter(|p| p.pid != me).filter_map(|p| classify(&p).map(|h| AgentProc { harness: h, info: p })).collect()
}

/// Fresh info for one process (identity, tty, foreground).
pub fn proc_info(pid: i32) -> Option<ProcInfo> {
    processes().into_iter().find(|p| p.pid == pid)
}

/// Is `pid` alive (or alive but not ours)?
pub fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}
