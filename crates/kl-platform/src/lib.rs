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

/// Environment (`K=V`) of a process owned by this user.
pub fn environ(pid: i32) -> Vec<String> {
    #[cfg(target_os = "macos")]
    return macos::environ(pid);
    #[cfg(target_os = "linux")]
    return linux::environ(pid);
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

/// Does `pid` run in another PID or mount namespace than this process (on Linux: a container, or a
/// sandbox like bwrap)? `None` when it can't be told: not Linux, or the `/proc/<pid>/ns` links are
/// unreadable.
pub fn other_namespace(pid: i32) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        let link = |p: String| std::fs::read_link(p).ok();
        let pairs: Vec<_> =
            ["pid", "mnt"].iter().map(|ns| (link(format!("/proc/self/ns/{ns}")), link(format!("/proc/{pid}/ns/{ns}")))).collect();
        return compare_namespaces(&pairs);
    }
    #[allow(unreachable_code)]
    {
        let _ = pid;
        None
    }
}

/// `(ours, theirs)` namespace links: any readable pair that differs → `Some(true)`; all readable pairs
/// equal → `Some(false)`; none readable → `None` (unknown).
pub fn compare_namespaces(pairs: &[(Option<std::path::PathBuf>, Option<std::path::PathBuf>)]) -> Option<bool> {
    let mut known = None;
    for (a, b) in pairs {
        if let (Some(a), Some(b)) = (a, b) {
            if a != b {
                return Some(true);
            }
            known = Some(false);
        }
    }
    known
}

/// Is `pid` alive (or alive but not ours)?
pub fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(test)]
mod ns_tests {
    use std::path::PathBuf;

    #[test]
    fn namespaces_compare_and_unknown_is_not_different() {
        let p = |s: &str| Some(PathBuf::from(s));
        assert_eq!(super::compare_namespaces(&[(p("pid:[1]"), p("pid:[1]")), (p("mnt:[2]"), p("mnt:[2]"))]), Some(false));
        assert_eq!(super::compare_namespaces(&[(p("pid:[1]"), p("pid:[9]")), (p("mnt:[2]"), p("mnt:[2]"))]), Some(true));
        assert_eq!(super::compare_namespaces(&[(p("pid:[1]"), None), (p("mnt:[2]"), p("mnt:[7]"))]), Some(true));
        assert_eq!(super::compare_namespaces(&[(p("pid:[1]"), None), (None, p("mnt:[7]"))]), None, "unreadable: unknown");
        assert_eq!(super::compare_namespaces(&[]), None);
        // Our own process is never "in another namespace".
        assert_ne!(super::other_namespace(std::process::id() as i32), Some(true));
    }
}

#[cfg(test)]
mod env_tests {
    #[test]
    fn reads_a_child_environment() {
        // Not a system binary: macOS hides the environment of platform binaries like /bin/sleep.
        let mut child =
            std::process::Command::new("node").args(["-e", "setTimeout(()=>{},5000)"]).env("KL_ENV_PROBE", "yes 42").spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let env = super::environ(child.id() as i32);
        let _ = child.kill();
        let _ = child.wait();
        assert!(env.iter().any(|e| e == "KL_ENV_PROBE=yes 42"), "{env:?}");
    }
}
