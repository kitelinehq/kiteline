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

/// Client IP; proxy headers are trusted only when the socket is loopback (our own tunnel).
pub fn client_ip(peer: &SocketAddr, headers: &HeaderMap) -> String {
    if peer.ip().is_loopback() {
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

/// The `host[:port]` of a serialized origin (`scheme://host[:port]`), or `None` for anything else:
/// the opaque origin `null`, a path, userinfo, or an empty host.
fn origin_authority(origin: &str) -> Option<&str> {
    let (scheme, rest) = origin.split_once("://")?;
    if !matches!(scheme, "http" | "https") || rest.is_empty() || rest.contains(['/', '@', '?', '#', ' ']) {
        return None;
    }
    Some(rest)
}

fn refuse(msg: &str) -> Response {
    (StatusCode::FORBIDDEN, axum::Json(serde_json::json!({ "error": msg }))).into_response()
}

/// Strict Origin check (CSRF defence; the session cookie is also `SameSite=Strict`).
///
/// - Every state-changing request (any method other than GET/HEAD, any path) must carry an `Origin`
///   whose `host[:port]` equals `Host`, or `X-Forwarded-Host` when the socket is loopback (Tailscale
///   Serve / our tunnel rewrite or forward the host). A missing Origin, `Origin: null` or any other
///   origin gets 403. Browsers send Origin on every same-origin `fetch()` POST/PUT/DELETE.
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
        // HTTP/2 (the LAN HTTPS listener) carries the host in `:authority`, i.e. the URI, not in `Host`.
        let host = match hv("host") {
            "" => req.uri().authority().map_or("", |a| a.as_str()),
            h => h,
        };
        let peer = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0)
            .or_else(|| req.extensions().get::<axum::extract::connect_info::MockConnectInfo<SocketAddr>>().map(|m| m.0));
        let from_loopback = peer.is_some_and(|p| p.ip().is_loopback());
        let fwd_host = if from_loopback { hv("x-forwarded-host") } else { "" };
        let ok = origin_authority(origin).is_some_and(|o| {
            (!host.is_empty() && o.eq_ignore_ascii_case(host)) || (!fwd_host.is_empty() && o.eq_ignore_ascii_case(fwd_host))
        });
        if !ok {
            return refuse("cross-origin request refused");
        }
    }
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
        assert_eq!(client_ip(&lo, &h), "8.8.8.8");
        assert_eq!(client_ip(&lan, &h), "192.168.1.9", "proxy headers from non-loopback are ignored");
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
        assert_eq!(client_ip(&lo, &h), "100.101.102.103");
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
    fn origin_authority_only_accepts_serialized_http_origins() {
        assert_eq!(origin_authority("https://kl.test"), Some("kl.test"));
        assert_eq!(origin_authority("http://127.0.0.1:4390"), Some("127.0.0.1:4390"));
        for bad in ["null", "", "kl.test", "https://", "https://kl.test/", "https://a@kl.test", "file://kl.test", "https://kl.test?x"] {
            assert_eq!(origin_authority(bad), None, "{bad}");
        }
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
        let fwd = [("origin", "https://box.example.ts.net"), ("x-forwarded-host", "box.example.ts.net")];
        assert_eq!(st(send(lo, "POST", "/api/x", &fwd).await), StatusCode::OK, "local proxy");
        assert_eq!(st(send("192.0.2.7:1", "POST", "/api/x", &fwd).await), StatusCode::FORBIDDEN, "forwarded host from the network");
        assert_eq!(st(send(lo, "GET", "/api/x", &[]).await), StatusCode::OK, "reads need no Origin");
        // HTTP/2: no Host header, the authority is in the URI.
        let h2 = |origin: &str| {
            let req =
                axum::http::Request::post("https://192.168.1.5:4391/api/x").header(header::ORIGIN, origin).body(Body::empty()).unwrap();
            app("192.168.1.9:1").oneshot(req)
        };
        assert_eq!(st(h2("https://192.168.1.5:4391").await), StatusCode::OK, "HTTP/2 same origin");
        assert_eq!(st(h2("https://evil.example").await), StatusCode::FORBIDDEN, "HTTP/2 other origin");
        assert_eq!(st(send(lo, "GET", "/api/x", &[("origin", "https://evil.example")]).await), StatusCode::FORBIDDEN);
    }
}
