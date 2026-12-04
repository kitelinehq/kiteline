//! Where Kiteline keeps its own state, and where agents keep theirs.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Kiteline's own directories. Everything lives under `data` (mode 0700).
#[derive(Debug, Clone)]
pub struct Paths {
    /// Settings, devices, certs, logs.
    pub data: PathBuf,
    /// User home used to find agent transcripts.
    pub home: PathBuf,
}

impl Paths {
    /// `$KITELINE_HOME`, else `~/Library/Application Support/Kiteline` (macOS)
    /// or `$XDG_DATA_HOME/kiteline` (`~/.local/share/kiteline`, Linux).
    pub fn discover() -> io::Result<Self> {
        let home = std::env::var_os("KITELINE_AGENT_HOME")
            .map(PathBuf::from)
            .or_else(dirs::home_dir)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory"))?;
        let data = match std::env::var_os("KITELINE_HOME") {
            Some(p) => PathBuf::from(p),
            None => default_data_dir(&home),
        };
        Ok(Paths { data, home })
    }

    pub fn with(data: impl Into<PathBuf>, home: impl Into<PathBuf>) -> Self {
        Paths { data: data.into(), home: home.into() }
    }

    /// Create the data directory with owner-only permissions.
    pub fn ensure(&self) -> io::Result<()> {
        fs::create_dir_all(&self.data)?;
        set_mode(&self.data, 0o700)?;
        fs::create_dir_all(self.logs())?;
        set_mode(&self.logs(), 0o700)?;
        Ok(())
    }

    pub fn config_file(&self) -> PathBuf {
        self.data.join("config.toml")
    }
    pub fn settings_file(&self) -> PathBuf {
        self.data.join("settings.json")
    }
    pub fn devices_file(&self) -> PathBuf {
        self.data.join("devices.json")
    }
    /// This install's VAPID signing key (Web Push), 0600.
    pub fn push_key_file(&self) -> PathBuf {
        self.data.join("push-vapid.key")
    }
    /// Written by the server for `kl doctor`: per-device result of the last push (no endpoints).
    pub fn push_status_file(&self) -> PathBuf {
        self.data.join("push-status.json")
    }
    pub fn tls_dir(&self) -> PathBuf {
        self.data.join("tls")
    }
    pub fn logs(&self) -> PathBuf {
        self.data.join("logs")
    }
    /// Written while `kl serve` runs: `{port, pid, startedAt}`; lets the CLI talk to the daemon.
    pub fn runtime_file(&self) -> PathBuf {
        self.data.join("runtime.json")
    }
    /// Unix socket the agent hooks (`kl hook`) write events to. Owner-only, inside the 0700 data dir.
    pub fn socket(&self) -> PathBuf {
        self.data.join("kl.sock")
    }
    /// Shared `codex app-server` socket (`kl codex` connects the desk TUI here).
    pub fn codex_socket(&self) -> PathBuf {
        self.data.join("codex.sock")
    }
    /// Stable copy of the binary that the service runs (spike 9: TCC keys bare binaries by real path).
    pub fn service_bin(&self) -> PathBuf {
        self.data.join("bin").join("kiteline")
    }

    // Agent transcript roots.
    pub fn claude_projects(&self) -> PathBuf {
        self.home.join(".claude/projects")
    }
    pub fn claude_sessions(&self) -> PathBuf {
        self.home.join(".claude/sessions")
    }
    pub fn codex_sessions(&self) -> PathBuf {
        self.home.join(".codex/sessions")
    }
    pub fn gemini_tmp(&self) -> PathBuf {
        self.home.join(".gemini/tmp")
    }
    pub fn pi_sessions(&self) -> PathBuf {
        self.home.join(".pi/agent/sessions")
    }
}

fn default_data_dir(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Kiteline")
    } else {
        match std::env::var_os("XDG_DATA_HOME") {
            Some(x) if !x.is_empty() => PathBuf::from(x).join("kiteline"),
            _ => home.join(".local/share/kiteline"),
        }
    }
}

#[cfg(unix)]
pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
pub fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_creates_private_dir() {
        let t = tempfile::tempdir().unwrap();
        let p = Paths::with(t.path().join("kl"), t.path());
        p.ensure().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |d: &Path| fs::metadata(d).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&p.data), 0o700);
            assert_eq!(mode(&p.logs()), 0o700, "service logs can hold session titles and device ids");
            // An existing folder made with a loose umask is tightened.
            set_mode(&p.logs(), 0o755).unwrap();
            set_mode(&p.data, 0o755).unwrap();
            p.ensure().unwrap();
            assert_eq!((mode(&p.data), mode(&p.logs())), (0o700, 0o700));
        }
        assert!(p.logs().is_dir());
    }
}
