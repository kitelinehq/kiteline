//! User-editable `config.toml`.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 4390;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Port for the local HTTP listener (127.0.0.1). Tunnels and Tailscale Serve point here.
    pub port: u16,
    /// Also listen on all interfaces with HTTPS (self-signed cert) on `lan_port`.
    pub lan: bool,
    pub lan_port: u16,
    /// Seconds between session rescans for live updates.
    pub scan_interval_secs: u64,
    /// Hide sessions not updated for this many days (0 = show all).
    pub history_days: u32,
    /// How long a tool approval waits for the phone before the desk dialog is left to decide alone.
    pub approval_wait_secs: u64,
    /// A one-time pairing QR/link signs the phone in without the password (scanning a code shown on
    /// this computer's screen already proves presence). Set false to also require the password.
    pub pair_without_password: bool,
    /// Run a shared `codex app-server` (when Codex is installed) so `kl codex` sessions get phone
    /// approvals and sending without typing.
    pub codex_server: bool,
    /// Serve the phone app on this machine's Tailscale name (`https://<machine>.<tailnet>.ts.net`) through
    /// `tailscale serve`, as `kl serve --tailscale` does. Lets the background service use it too.
    pub tailscale: bool,
    /// Extra Web Push service hosts the server may POST to, besides the built-in browser push services
    /// (matched on a dot boundary, like the built-in ones).
    pub push_extra_hosts: Vec<String>,
    /// Extra host names the phone app may be opened on, for a reverse proxy of your own (requests for
    /// any other name are refused: DNS-rebinding defence). Tailscale Serve and quick-tunnel names
    /// are added automatically.
    pub allowed_hosts: Vec<String>,
    /// Folders, besides your home folder, where the phone may start a new agent session (`~` allowed).
    pub new_session_roots: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            port: DEFAULT_PORT,
            lan: false,
            lan_port: DEFAULT_PORT + 1,
            scan_interval_secs: 3,
            history_days: 30,
            approval_wait_secs: 570,
            pair_without_password: true,
            codex_server: true,
            tailscale: false,
            push_extra_hosts: Vec::new(),
            allowed_hosts: Vec::new(),
            new_session_roots: Vec::new(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        crate::store::write_atomic(path, toml::to_string_pretty(self)?.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_gives_defaults_and_partial_file_merges() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("config.toml");
        assert_eq!(Config::load(&p).unwrap(), Config::default());
        fs::write(&p, "port = 5000\n").unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!(c.port, 5000);
        assert_eq!(c.history_days, 30);
        assert!(c.push_extra_hosts.is_empty());
    }

    #[test]
    fn push_extra_hosts_load() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("config.toml");
        fs::write(&p, "push_extra_hosts = [\"push.example.net\"]\n").unwrap();
        assert_eq!(Config::load(&p).unwrap().push_extra_hosts, vec!["push.example.net".to_string()]);
        fs::write(&p, "push_test_endpoint = \"http://127.0.0.1:9000\"\n").unwrap();
        assert!(Config::load(&p).is_err(), "the test-only push endpoint is an environment variable, never a config key");
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("config.toml");
        fs::write(&p, "prot = 5000\n").unwrap();
        assert!(Config::load(&p).is_err());
    }
}
