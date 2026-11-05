//! "Bring your own" HTTPS: a Cloudflare quick tunnel (`*.trycloudflare.com`), as Shed does.
//! The URL is random and changes each run; anyone with it still needs the password and an approved device.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

pub struct Tunnel {
    pub url: String,
    _child: Child,
}

pub fn find_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let rest = &line[start..];
    let end = rest.find(|c: char| c.is_whitespace() || c == '|' || c == '"').unwrap_or(rest.len());
    let url = &rest[..end];
    url.ends_with(".trycloudflare.com").then(|| url.to_string())
}

pub async fn start(port: u16) -> anyhow::Result<Tunnel> {
    anyhow::ensure!(
        kl_parsers::which("cloudflared"),
        "cloudflared not found. Install it (brew install cloudflared) or use Tailscale; see `kl doctor`"
    );
    let mut child = Command::new("cloudflared")
        .args(["tunnel", "--no-autoupdate", "--url", &format!("http://127.0.0.1:{port}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stderr = child.stderr.take().unwrap();
    let mut lines = BufReader::new(stderr).lines();
    let url = tokio::time::timeout(Duration::from_secs(30), async {
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(u) = find_url(&line) {
                return Some(u);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| anyhow::anyhow!("cloudflared did not print a tunnel URL within 30 s"))?;
    // Keep draining stderr so cloudflared never blocks on a full pipe.
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    tracing::info!("tunnel ready: {url}");
    Ok(Tunnel { url, _child: child })
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_url_in_cloudflared_banner() {
        let l = "2026-11-05T16:23:39Z INF |  https://kills-flickr-starsmerchant-usually.trycloudflare.com                    |";
        assert_eq!(super::find_url(l).as_deref(), Some("https://kills-flickr-starsmerchant-usually.trycloudflare.com"));
        assert_eq!(super::find_url("INF Requesting new quick Tunnel on trycloudflare.com..."), None);
        assert_eq!(super::find_url("see https://developers.cloudflare.com/x"), None);
    }
}
