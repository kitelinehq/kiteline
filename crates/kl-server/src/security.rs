//! Request classification and response hardening.

use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, Request};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// Headers a proxy or tunnel adds. Their presence means the request did not come from a local browser.
const FORWARD_HEADERS: &[&str] = &[
    "cf-connecting-ip",
    "cf-ray",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "forwarded",
    "x-real-ip",
    "tailscale-user-login",
];

pub fn is_forwarded(headers: &HeaderMap) -> bool {
    FORWARD_HEADERS.iter().any(|h| headers.contains_key(*h))
}

/// Typed on this machine: loopback socket and no proxy headers.
pub fn is_direct_local(peer: &SocketAddr, headers: &HeaderMap) -> bool {
    peer.ip().is_loopback() && !is_forwarded(headers)
}

/// Set by [`allowed_host`]: the request came from a loopback socket with a `Host` or `X-Forwarded-Host`
/// that is a proxy name Kiteline set up or was told about (Tailscale Serve, the quick tunnel,
/// `allowed_hosts`). Only then are `X-Forwarded-For` / `CF-Connecting-IP` believed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Proxied(pub bool);

/// Client IP. Proxy headers are trusted only from a recognised local proxy ([`Proxied`]); anything else
/// (a local process, a browser on this computer) is keyed by its socket address.
pub fn client_ip(peer: &SocketAddr, headers: &HeaderMap, proxied: Proxied) -> String {
    if proxied.0 && peer.ip().is_loopback() {
        let hv = |h: &str| headers.get(h).and_then(|v| v.to_str().ok()).map(str::to_string);
        if let Some(ip) =
            hv("cf-connecting-ip").or_else(|| hv("x-forwarded-for").and_then(|v| v.split(',').next().map(|s| s.trim().to_string())))
        {
            if ip.parse::<IpAddr>().is_ok() {
                return ip;
            }
        }
    }
    peer.ip().to_string()
}

/// Request arrived over HTTPS (our TLS listener, or a tunnel that says so).
#[derive(Clone, Copy, Debug)]
pub struct Https(pub bool);

pub fn is_https(req_https: Https, peer: &SocketAddr, headers: &HeaderMap) -> bool {
    req_https.0 || (peer.ip().is_loopback() && headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https"))
}

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; \
manifest-src 'self'; worker-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// Security headers on every response; `no-store` on the API.
pub async fn harden(req: Request, next: Next) -> Response {
    let api = req.uri().path().starts_with("/api/");
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert("permissions-policy", HeaderValue::from_static("camera=(), microphone=(), geolocation=()"));
    h.insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    h.insert("x-kiteline-version", HeaderValue::from_static(kl_core::VERSION));
    if api {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    res
}

/// `(scheme, host[:port])` of a serialized origin (`scheme://host[:port]`), or `None` for anything else:
/// the opaque origin `null`, a path, userinfo, an empty host, or a scheme other than http/https.
fn origin_parts(origin: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = origin.split_once("://")?;
    if !matches!(scheme, "http" | "https") || rest.is_empty() || rest.contains(['/', '@', '?', '#', ' ']) {
        return None;
    }
    Some((scheme, rest))
}

fn refuse(msg: &str) -> Response {
    (StatusCode::FORBIDDEN, axum::Json(serde_json::json!({ "error": msg }))).into_response()
}

fn peer_in(req: &Request) -> Option<SocketAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0)
        .or_else(|| req.extensions().get::<axum::extract::connect_info::MockConnectInfo<SocketAddr>>().map(|m| m.0))
}

/// `Host`, or `:authority` on HTTP/2 (the LAN HTTPS listener), which lives in the URI.
fn host_of(req: &Request) -> &str {
    match req.headers().get(header::HOST).and_then(|h| h.to_str().ok()) {
        Some(h) if !h.is_empty() => h,
        _ => req.uri().authority().map_or("", |a| a.as_str()),
    }
}

/// Strict Origin check (CSRF defence; the session cookie is also `SameSite=Strict`).
///
/// - Every state-changing request (any method other than GET/HEAD, any path) must carry an `Origin`
///   whose `host[:port]` equals `Host`, or `X-Forwarded-Host` when the socket is loopback (Tailscale
///   Serve / our tunnel rewrite or forward the host), **and whose scheme is the one the page was served
///   over**: `https` on the LAN HTTPS listener and behind a proxy that terminates TLS (Tailscale Serve,
///   the tunnel: `X-Forwarded-Proto: https` or a recognised proxy name), `http` on the plain loopback
///   listener otherwise. A missing Origin, `Origin: null` or any other origin gets 403. Browsers send
///   Origin on every same-origin `fetch()` POST/PUT/DELETE.
/// - API reads (`/api/` GET/HEAD) that carry an Origin must match too; without one they pass
///   (plain navigations and `curl` health checks send none).
///
/// There is no exception for local tools: the `kl` CLI only reads `GET /api/health` over HTTP, and
/// agent hooks talk to the daemon over the 0600 Unix socket (`hooks.rs`), never over HTTP.
pub async fn same_origin(req: Request, next: Next) -> Response {
    let writes = req.method() != Method::GET && req.method() != Method::HEAD;
    let api = req.uri().path().starts_with("/api/");
    let origin = req.headers().get(header::ORIGIN).map(|o| o.to_str().unwrap_or(""));
    if writes || (api && origin.is_some()) {
        let Some(origin) = origin else { return refuse("missing Origin header: request refused") };
        let hv = |n: &'static str| req.headers().get(n).and_then(|h| h.to_str().ok()).unwrap_or("");
        let host = host_of(&req);
        let peer = peer_in(&req);
        let from_loopback = peer.is_some_and(|p| p.ip().is_loopback());
        let fwd_host = if from_loopback { hv("x-forwarded-host") } else { "" };
        let listener_https = req.extensions().get::<Https>().copied().unwrap_or(Https(false));
        let proxied = req.extensions().get::<Proxied>().copied().unwrap_or_default();
        let https = proxied.0 || peer.is_some_and(|p| is_https(listener_https, &p, req.headers())) || listener_https.0;
        let scheme = if https { "https" } else { "http" };
        let ok = origin_parts(origin).is_some_and(|(s, o)| {
            s == scheme
                && ((!host.is_empty() && o.eq_ignore_ascii_case(host)) || (!fwd_host.is_empty() && o.eq_ignore_ascii_case(fwd_host)))
        });
        if !ok {
            return refuse("cross-origin request refused");
        }
    }
    next.run(req).await
}

/// Names the daemon may be addressed by (DNS-rebinding defence): see [`host_allowed`].
#[derive(Debug, Default)]
pub struct Hosts {
    /// This machine's name and `<name>.local` (LAN listener).
    pub lan_names: Vec<String>,
    /// Proxy names: Tailscale Serve, the quick tunnel, `allowed_hosts` in config.toml. Added at run time.
    extra: std::sync::RwLock<Vec<String>>,
}

impl Hosts {
    pub fn new(machine: &str, configured: &[String]) -> Self {
        let m = machine.trim_end_matches('.').to_ascii_lowercase();
        let h = Hosts { lan_names: vec![m.clone(), format!("{m}.local")], extra: Default::default() };
        for c in configured {
            h.allow(c);
        }
        h
    }

    /// Accept requests whose `Host` is this name (a URL or a bare host; the port is ignored).
    pub fn allow(&self, url_or_host: &str) {
        let rest = url_or_host.split_once("://").map_or(url_or_host, |(_, r)| r);
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let (name, _) = split_host(authority);
        if name.is_empty() {
            return;
        }
        let mut extra = self.extra.write().unwrap();
        if !extra.contains(&name) {
            tracing::info!("accepting requests for host {name}");
            extra.push(name);
        }
    }

    pub fn is_proxy_name(&self, host: &str) -> bool {
        let (name, _) = split_host(host);
        !name.is_empty() && self.extra.read().unwrap().contains(&name)
    }
}

/// `(lower-case name without brackets or trailing dot, port)` of a `Host` value.
fn split_host(host: &str) -> (String, Option<u16>) {
    let host = host.trim();
    let (name, port) = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((n, p)) => (n, p.strip_prefix(':')),
            None => return (String::new(), None),
        }
    } else {
        match host.rsplit_once(':') {
            Some((n, p)) if !n.contains(':') => (n, Some(p)),
            Some(_) => return (String::new(), None), // bare IPv6 without brackets is not a valid Host
            None => (host, None),
        }
    };
    let port = match port {
        Some(p) => match p.parse() {
            Ok(p) => Some(p),
            Err(_) => return (String::new(), None),
        },
        None => None,
    };
    (name.trim_end_matches('.').to_ascii_lowercase(), port)
}

/// DNS-rebinding defence: is `host` a name this listener is really reached by?
///
/// - Proxy names (Tailscale Serve, the quick tunnel, `allowed_hosts`): any port.
/// - Plain-HTTP loopback listener: `127.0.0.1`, `localhost` or `[::1]` on its own port.
/// - LAN HTTPS listener: those, the machine's name, `<name>.local` or any IP address, on its own port.
///
/// A web page whose DNS name was re-pointed at this computer sends its own name as `Host` (browsers
/// don't let pages set `Host`), so it is refused.
pub fn host_allowed(hosts: &Hosts, host: &str, https_listener: bool, port: u16) -> bool {
    let (name, p) = split_host(host);
    if name.is_empty() {
        return false;
    }
    if hosts.extra.read().unwrap().contains(&name) {
        return true;
    }
    if p != Some(port) {
        return false;
    }
    let loopback = matches!(name.as_str(), "127.0.0.1" | "localhost" | "::1");
    loopback || (https_listener && (hosts.lan_names.contains(&name) || name.parse::<IpAddr>().is_ok()))
}

/// Middleware: refuse requests for unknown host names (421) and mark requests from a recognised local
/// proxy ([`Proxied`]).
pub async fn allowed_host(
    axum::extract::State(app): axum::extract::State<std::sync::Arc<crate::App>>,
    mut req: Request,
    next: Next,
) -> Response {
    let https = req.extensions().get::<Https>().copied().unwrap_or(Https(false)).0;
    let port = if https { app.config.lan_port } else { app.config.port };
    let host = host_of(&req).to_string();
    if !host_allowed(&app.hosts, &host, https, port) {
        tracing::warn!(host = %host.chars().take(100).collect::<String>(), "request for an unknown host name refused");
        return (
            StatusCode::MISDIRECTED_REQUEST,
            axum::Json(serde_json::json!({
                "error": "unknown host name: open Kiteline by the address `kl pair` shows, or add this name to allowed_hosts in config.toml"
            })),
        )
            .into_response();
    }
    let loopback = peer_in(&req).is_some_and(|p| p.ip().is_loopback());
    let fwd = req.headers().get("x-forwarded-host").and_then(|h| h.to_str().ok()).unwrap_or("");
    let proxied = loopback && (app.hosts.is_proxy_name(&host) || app.hosts.is_proxy_name(fwd.split(',').next().unwrap_or("")));
    req.extensions_mut().insert(Proxied(proxied));
    next.run(req).await
}

/// Peer address, falling back to a non-loopback placeholder when unknown (never "trusted").
pub fn peer_of(ci: Option<&ConnectInfo<SocketAddr>>) -> SocketAddr {
    ci.map(|c| c.0).unwrap_or_else(|| SocketAddr::from(([192, 0, 2, 1], 0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_vs_tunnel() {
        let lo: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let lan: SocketAddr = "192.168.1.9:5000".parse().unwrap();
        let mut h = HeaderMap::new();
        assert!(is_direct_local(&lo, &h));
        assert!(!is_direct_local(&lan, &h));
        h.insert("cf-connecting-ip", "8.8.8.8".parse().unwrap());
        assert!(!is_direct_local(&lo, &h), "tunnel traffic also arrives on loopback");
        assert_eq!(client_ip(&lo, &h, Proxied(true)), "8.8.8.8");
        assert_eq!(client_ip(&lan, &h, Proxied(true)), "192.168.1.9", "proxy headers from non-loopback are ignored");
        // Not a recognised proxy (a local process sending its own X-Forwarded-For): keyed by the socket.
        h.insert("x-forwarded-for", "203.0.113.9".parse().unwrap());
        assert_eq!(client_ip(&lo, &h, Proxied(false)), "127.0.0.1");
    }

    /// What `tailscale serve` sends to 127.0.0.1 (ipn/ipnlocal/serve.go): Host kept, X-Forwarded-Host,
    /// X-Forwarded-Proto: https, X-Forwarded-For with the tailnet IP, identity headers for tailnet users.
    fn tailscale_headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "kiteline-mac.tail1234.ts.net".parse().unwrap());
        h.insert("x-forwarded-host", "kiteline-mac.tail1234.ts.net".parse().unwrap());
        h.insert("x-forwarded-proto", "https".parse().unwrap());
        h.insert("x-forwarded-for", "100.101.102.103".parse().unwrap());
        h.insert("tailscale-user-login", "person%40example.com".parse().unwrap());
        h
    }

    #[test]
    fn tailscale_serve_requests() {
        let lo: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let h = tailscale_headers();
        assert!(!is_direct_local(&lo, &h), "Tailscale traffic is never treated as typed on this machine");
        assert!(is_https(Https(false), &lo, &h), "cookie gets Secure behind Tailscale's TLS");
        assert_eq!(client_ip(&lo, &h, Proxied(true)), "100.101.102.103");
        let mut tagged = h.clone();
        tagged.remove("tailscale-user-login"); // tagged nodes get no identity headers; X-Forwarded-For still marks it
        assert!(!is_direct_local(&lo, &tagged));
    }

    #[tokio::test]
    async fn ts_net_origin_is_accepted_and_others_refused() {
        use axum::body::Body;
        use axum::routing::post;
        use tower::ServiceExt;
        let lo: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let app = axum::Router::new()
            .route("/api/x", post(|| async { "ok" }))
            .layer(axum::middleware::from_fn(same_origin))
            .layer(axum::extract::connect_info::MockConnectInfo(lo));
        let call = |origin: &'static str| {
            let mut req = axum::http::Request::post("/api/x").header(header::ORIGIN, origin).body(Body::empty()).unwrap();
            *req.headers_mut() = {
                let mut h = tailscale_headers();
                h.insert(header::ORIGIN, origin.parse().unwrap());
                h
            };
            app.clone().oneshot(req)
        };
        assert_eq!(call("https://kiteline-mac.tail1234.ts.net").await.unwrap().status(), StatusCode::OK);
        assert_eq!(call("https://evil.example").await.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(call("https://other-mac.tail1234.ts.net").await.unwrap().status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn origin_parts_only_accepts_serialized_http_origins() {
        assert_eq!(origin_parts("https://kl.test"), Some(("https", "kl.test")));
        assert_eq!(origin_parts("http://127.0.0.1:4390"), Some(("http", "127.0.0.1:4390")));
        for bad in ["null", "", "kl.test", "https://", "https://kl.test/", "https://a@kl.test", "file://kl.test", "https://kl.test?x"] {
            assert_eq!(origin_parts(bad), None, "{bad}");
        }
    }

    #[test]
    fn host_allow_list() {
        let hosts = Hosts::new("Kiteline-Mac", &["proxy.example.com".into()]);
        hosts.allow("https://kiteline-mac.tail1234.ts.net");
        hosts.allow("https://abc-def.trycloudflare.com/");
        let lo = |h: &str| host_allowed(&hosts, h, false, 4390);
        let lan = |h: &str| host_allowed(&hosts, h, true, 4391);
        for h in ["127.0.0.1:4390", "localhost:4390", "LOCALHOST:4390", "[::1]:4390", "localhost.:4390"] {
            assert!(lo(h), "{h}");
        }
        for h in ["kiteline-mac.tail1234.ts.net", "abc-def.trycloudflare.com", "proxy.example.com", "proxy.example.com:8443"] {
            assert!(lo(h), "proxy name {h}");
        }
        for h in [
            "",
            "127.0.0.1",
            "127.0.0.1:4391",
            "localhost",
            "evil.example:4390",
            "evil.example",
            "127.0.0.1.evil.example:4390",
            "kiteline-mac:4390",
            "192.168.1.5:4390",
            "other-mac.tail1234.ts.net",
            "::1",
            "[::1",
            "localhost:x",
        ] {
            assert!(!lo(h), "{h:?} on the loopback listener");
        }
        for h in ["kiteline-mac:4391", "Kiteline-Mac.local:4391", "192.168.1.5:4391", "[fe80::1]:4391", "localhost:4391"] {
            assert!(lan(h), "{h}");
        }
        for h in ["kiteline-mac.local", "kiteline-mac.local:4390", "evil.example:4391", "evil.local:4391"] {
            assert!(!lan(h), "{h:?} on the LAN listener");
        }
        assert!(hosts.is_proxy_name("kiteline-mac.tail1234.ts.net") && !hosts.is_proxy_name("127.0.0.1:4390"));
    }

    /// The whole router: DNS rebinding (a foreign Host on loopback) gets 421; HTTP Origin on the HTTPS
    /// listener 403; forwarded client IPs only from a recognised proxy name.
    #[tokio::test]
    async fn router_refuses_unknown_hosts_and_wrong_schemes() {
        use axum::body::Body;
        use tower::ServiceExt;
        let dir = tempfile::tempdir().unwrap();
        let paths = kl_core::Paths::with(dir.path().join("d"), dir.path());
        paths.ensure().unwrap();
        let app = crate::App::new(paths, kl_core::Config::default());
        app.hosts.allow("https://box.example.ts.net");
        let machine = crate::hostname();
        let r = |https: bool, peer: &str| {
            crate::router(app.clone(), https).layer(axum::extract::connect_info::MockConnectInfo(peer.parse::<SocketAddr>().unwrap()))
        };
        let req = |host: &str, origin: Option<&str>| {
            let mut b = axum::http::Request::post("/api/auth/logout").header(header::HOST, host);
            if let Some(o) = origin {
                b = b.header(header::ORIGIN, o);
            }
            b.body(Body::empty()).unwrap()
        };
        let st = |r: Result<Response, std::convert::Infallible>| r.unwrap().status();
        let lo = "127.0.0.1:1";
        assert_eq!(st(r(false, lo).oneshot(req("127.0.0.1:4390", Some("http://127.0.0.1:4390"))).await), StatusCode::OK);
        assert_eq!(
            st(r(false, lo).oneshot(req("rebound.example:4390", Some("http://rebound.example:4390"))).await),
            StatusCode::MISDIRECTED_REQUEST,
            "DNS rebinding"
        );
        let get = axum::http::Request::get("/api/health").header(header::HOST, "rebound.example:4390").body(Body::empty()).unwrap();
        assert_eq!(st(r(false, lo).oneshot(get).await), StatusCode::MISDIRECTED_REQUEST, "reads too");
        assert_eq!(
            st(r(false, lo).oneshot(req("127.0.0.1:4390", Some("https://127.0.0.1:4390"))).await),
            StatusCode::FORBIDDEN,
            "https Origin on the HTTP listener"
        );
        // Through Tailscale Serve: https Origin on the loopback listener is right.
        assert_eq!(st(r(false, lo).oneshot(req("box.example.ts.net", Some("https://box.example.ts.net"))).await), StatusCode::OK);
        assert_eq!(st(r(false, lo).oneshot(req("box.example.ts.net", Some("http://box.example.ts.net"))).await), StatusCode::FORBIDDEN);
        // LAN HTTPS listener.
        let lan = "192.168.1.9:5";
        let lan_host = format!("{machine}.local:4391");
        assert_eq!(st(r(true, lan).oneshot(req(&lan_host, Some(&format!("https://{lan_host}")))).await), StatusCode::OK);
        assert_eq!(
            st(r(true, lan).oneshot(req(&lan_host, Some(&format!("http://{lan_host}")))).await),
            StatusCode::FORBIDDEN,
            "http Origin on the HTTPS listener"
        );
        assert_eq!(
            st(r(true, lan).oneshot(req("192.168.1.5:4391", Some("http://192.168.1.5:4391"))).await),
            StatusCode::FORBIDDEN,
            "http Origin on the HTTPS listener"
        );
        assert_eq!(st(r(true, lan).oneshot(req("192.168.1.5:4391", Some("https://192.168.1.5:4391"))).await), StatusCode::OK);
        assert_eq!(
            st(r(true, lan).oneshot(req("rebound.example:4391", Some("https://rebound.example:4391"))).await),
            StatusCode::MISDIRECTED_REQUEST
        );
    }

    /// Writes without Origin used to pass unless `Sec-Fetch-Site` said cross-site.
    #[tokio::test]
    async fn writes_need_a_matching_origin() {
        use axum::body::Body;
        use axum::routing::post;
        use tower::ServiceExt;
        let app = |peer: &str| {
            axum::Router::new()
                .route("/api/x", post(|| async { "ok" }).get(|| async { "ok" }))
                .route("/x", post(|| async { "ok" }))
                .layer(axum::middleware::from_fn(same_origin))
                .layer(axum::extract::connect_info::MockConnectInfo(peer.parse::<SocketAddr>().unwrap()))
        };
        let send = |peer: &str, method: &str, path: &str, hs: &[(&str, &str)]| {
            let mut b = axum::http::Request::builder().method(method).uri(path).header(header::HOST, "127.0.0.1:4390");
            for (k, v) in hs {
                b = b.header(*k, *v);
            }
            app(peer).oneshot(b.body(Body::empty()).unwrap())
        };
        let lo = "127.0.0.1:1";
        let st = |r: Result<Response, std::convert::Infallible>| r.unwrap().status();
        assert_eq!(st(send(lo, "POST", "/api/x", &[]).await), StatusCode::FORBIDDEN, "no Origin");
        assert_eq!(st(send(lo, "POST", "/x", &[]).await), StatusCode::FORBIDDEN, "no Origin, outside /api");
        assert_eq!(st(send(lo, "POST", "/api/x", &[("sec-fetch-site", "same-origin")]).await), StatusCode::FORBIDDEN);
        assert_eq!(st(send(lo, "POST", "/api/x", &[("origin", "null")]).await), StatusCode::FORBIDDEN);
        assert_eq!(st(send(lo, "POST", "/api/x", &[("origin", "http://127.0.0.1:4391")]).await), StatusCode::FORBIDDEN, "other port");
        assert_eq!(st(send(lo, "POST", "/api/x", &[("origin", "http://127.0.0.1:4390")]).await), StatusCode::OK);
        assert_eq!(st(send(lo, "POST", "/x", &[("origin", "http://127.0.0.1:4390")]).await), StatusCode::OK);
        let fwd = [("origin", "https://box.example.ts.net"), ("x-forwarded-host", "box.example.ts.net"), ("x-forwarded-proto", "https")];
        assert_eq!(st(send(lo, "POST", "/api/x", &fwd).await), StatusCode::OK, "local proxy");
        assert_eq!(st(send(lo, "POST", "/api/x", &fwd[..2]).await), StatusCode::FORBIDDEN, "https Origin, plain-HTTP request");
        assert_eq!(st(send("192.0.2.7:1", "POST", "/api/x", &fwd).await), StatusCode::FORBIDDEN, "forwarded host from the network");
        assert_eq!(st(send(lo, "GET", "/api/x", &[]).await), StatusCode::OK, "reads need no Origin");
        // HTTP/2 on the HTTPS listener: no Host header, the authority is in the URI.
        let h2 = |origin: &str| {
            let req =
                axum::http::Request::post("https://192.168.1.5:4391/api/x").header(header::ORIGIN, origin).body(Body::empty()).unwrap();
            app("192.168.1.9:1").layer(axum::Extension(Https(true))).oneshot(req)
        };
        assert_eq!(st(h2("https://192.168.1.5:4391").await), StatusCode::OK, "HTTP/2 same origin");
        assert_eq!(st(h2("https://evil.example").await), StatusCode::FORBIDDEN, "HTTP/2 other origin");
        assert_eq!(st(h2("http://192.168.1.5:4391").await), StatusCode::FORBIDDEN, "http Origin on the HTTPS listener");
        assert_eq!(st(send(lo, "GET", "/api/x", &[("origin", "https://evil.example")]).await), StatusCode::FORBIDDEN);
    }
}
