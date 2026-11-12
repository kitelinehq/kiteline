//! macOS process scan via libproc + sysctl (no `ps`/`lsof`; spike 4).

use std::ffi::CStr;
use std::path::PathBuf;

use libproc::bsd_info::BSDInfo;
use libproc::file_info::{ListFDs, ProcFDType};
use libproc::proc_pid::{listpidinfo, pidinfo, pidpath};
use libproc::processes::{pids_by_type, ProcFilter};

use crate::proc::ProcInfo;

fn cstr(bytes: &[libc::c_char]) -> String {
    unsafe { CStr::from_ptr(bytes.as_ptr()) }.to_string_lossy().into_owned()
}

fn tty_name(dev: u32) -> String {
    if dev == 0 || dev == u32::MAX {
        return String::new();
    }
    let p = unsafe { libc::devname(dev as libc::dev_t, libc::S_IFCHR) };
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Offsets inside `struct vnode_info_path` (vnode_info is 152 bytes, then path[MAXPATHLEN]).
const VNODE_INFO: usize = 152;
const MAXPATH: usize = 1024;

fn path_at(buf: &[u8], offset: usize) -> Option<PathBuf> {
    let path = buf.get(offset..offset + MAXPATH)?;
    let end = path.iter().position(|&b| b == 0)?;
    (end > 0).then(|| PathBuf::from(String::from_utf8_lossy(&path[..end]).into_owned()))
}

fn cwd_of(pid: i32) -> Option<PathBuf> {
    // PROC_PIDVNODEPATHINFO = 9 → struct proc_vnodepathinfo { cdir; rdir }.
    let mut buf = vec![0u8; 2 * (VNODE_INFO + MAXPATH)];
    let n = unsafe { libc::proc_pidinfo(pid, 9, 0, buf.as_mut_ptr() as *mut _, buf.len() as i32) };
    if n <= 0 {
        return None;
    }
    path_at(&buf, VNODE_INFO)
}

fn vnode_path(pid: i32, fd: i32) -> Option<PathBuf> {
    // PROC_PIDFDVNODEPATHINFO = 2 → struct vnode_fdinfowithpath { proc_fileinfo (24); vnode_info_path }.
    let mut buf = vec![0u8; 24 + VNODE_INFO + MAXPATH];
    let n = unsafe { libc::proc_pidfdinfo(pid, fd, 2, buf.as_mut_ptr() as *mut _, buf.len() as i32) };
    if n <= 0 {
        return None;
    }
    path_at(&buf, 24 + VNODE_INFO)
}

/// Raw KERN_PROCARGS2: `[argc:i32][exec_path\0][\0 padding][argv0\0…argvN\0][env0\0…]`.
fn procargs(pid: i32) -> Option<Vec<u8>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    unsafe {
        if libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) != 0 {
            return None;
        }
    }
    let mut buf = vec![0u8; size];
    unsafe {
        if libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr() as *mut _, &mut size, std::ptr::null_mut(), 0) != 0 {
            return None;
        }
    }
    buf.truncate(size);
    (size >= 4).then_some(buf)
}

/// (argv, environment strings `K=V`).
fn split_procargs(buf: &[u8]) -> (Vec<String>, Vec<String>) {
    let size = buf.len();
    let argc = i32::from_ne_bytes(buf[0..4].try_into().unwrap()).max(0) as usize;
    let mut i = 4;
    while i < size && buf[i] != 0 {
        i += 1;
    }
    while i < size && buf[i] == 0 {
        i += 1;
    }
    let next = |i: &mut usize| -> Option<String> {
        if *i >= size {
            return None;
        }
        let st = *i;
        while *i < size && buf[*i] != 0 {
            *i += 1;
        }
        let s = String::from_utf8_lossy(&buf[st..*i]).into_owned();
        *i += 1;
        Some(s)
    };
    let mut argv = Vec::with_capacity(argc);
    while argv.len() < argc {
        match next(&mut i) {
            Some(a) => argv.push(a),
            None => break,
        }
    }
    let mut env = Vec::new();
    while let Some(e) = next(&mut i) {
        if e.is_empty() {
            break;
        }
        if e.contains('=') {
            env.push(e);
        }
    }
    (argv, env)
}

fn argv_of(pid: i32) -> Vec<String> {
    procargs(pid).map(|b| split_procargs(&b).0).unwrap_or_default()
}

/// Environment of a process of the same user (empty if not allowed).
pub fn environ(pid: i32) -> Vec<String> {
    procargs(pid).map(|b| split_procargs(&b).1).unwrap_or_default()
}

pub fn processes() -> Vec<ProcInfo> {
    let mut out = Vec::new();
    for pid in pids_by_type(ProcFilter::All).unwrap_or_default() {
        let pid = pid as i32;
        if pid <= 0 {
            continue;
        }
        let Ok(info) = pidinfo::<BSDInfo>(pid, 0) else { continue };
        let name = cstr(&info.pbi_name);
        let comm = if name.is_empty() { cstr(&info.pbi_comm) } else { name };
        let tty = tty_name(info.e_tdev);
        out.push(ProcInfo {
            pid,
            ppid: info.pbi_ppid as i32,
            comm,
            exe: pidpath(pid).unwrap_or_default(),
            argv: argv_of(pid),
            foreground: !tty.is_empty() && info.pbi_pgid == info.e_tpgid,
            tty,
            start: info.pbi_start_tvsec,
            cwd: cwd_of(pid),
        });
    }
    out
}

pub fn open_files(pid: i32) -> Vec<PathBuf> {
    let Ok(info) = pidinfo::<BSDInfo>(pid, 0) else { return vec![] };
    let Ok(fds) = listpidinfo::<ListFDs>(pid, info.pbi_nfiles as usize) else { return vec![] };
    fds.iter().filter(|f| matches!(ProcFDType::from(f.proc_fdtype), ProcFDType::VNode)).filter_map(|f| vnode_path(pid, f.proc_fd)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sees_itself_with_argv_cwd_and_open_file() {
        let me = std::process::id() as i32;
        let f = tempfile::NamedTempFile::new().unwrap();
        let all = processes();
        let p = all.iter().find(|p| p.pid == me).expect("own process listed");
        assert!(!p.argv.is_empty());
        assert_eq!(p.cwd.as_deref().map(|c| c.canonicalize().unwrap()), Some(std::env::current_dir().unwrap().canonicalize().unwrap()));
        let want = f.path().canonicalize().unwrap();
        assert!(open_files(me).iter().any(|o| o.canonicalize().ok().as_ref() == Some(&want)), "open temp file visible");
    }
}
