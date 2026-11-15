//! Talking to a running `kl serve`.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use chrono::{DateTime, Utc};
use kl_core::Paths;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Runtime {
    pub port: u16,
    pub pid: u32,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_url: Option<String>,
    /// Fixed `https://<machine>.<tailnet>.ts.net` address, when `kl serve --tailscale` set it up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_url: Option<String>,
}

impl Runtime {
    pub fn write(&self, paths: &Paths) -> anyhow::Result<()> {
        kl_core::store::write_json(&paths.runtime_file(), self)
    }

    /// Runtime file of a live server (stale files from a crashed server are ignored).
    pub fn read(paths: &Paths) -> Option<Self> {
        let r: Option<Runtime> = serde_json::from_slice(&std::fs::read(paths.runtime_file()).ok()?).ok();
        r.filter(|r| kl_platform::pid_alive(r.pid as i32))
    }
}

/// `GET /api/health` on 127.0.0.1; returns the server version.
pub fn health(port: u16) -> anyhow::Result<String> {
    let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2))?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    write!(s, "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")?;
    let mut buf = String::new();
    s.read_to_string(&mut buf)?;
    let body = buf.split("\r\n\r\n").nth(1).unwrap_or("");
    // Body may be chunked; find the JSON object.
    let json = body.find('{').and_then(|a| body.rfind('}').map(|b| &body[a..=b])).unwrap_or("");
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|_| anyhow::anyhow!("port {port} is in use by something that is not Kiteline"))?;
    Ok(v["version"].as_str().unwrap_or("?").to_string())
}
