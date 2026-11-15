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

/// Cross-site requests to the API are refused: `Origin` must be absent or match `Host`
/// (or `X-Forwarded-Host` from a local proxy that rewrites `Host`).
pub async fn same_origin(req: Request, next: Next) -> Response {
    if req.uri().path().starts_with("/api/") {
        if let Some(origin) = req.headers().get(header::ORIGIN) {
            let hv = |n: header::HeaderName| req.headers().get(n).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
            let host = hv(header::HOST);
            let peer = req
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0)
                .or_else(|| req.extensions().get::<axum::extract::connect_info::MockConnectInfo<SocketAddr>>().map(|m| m.0));
            let from_loopback = peer.is_some_and(|p| p.ip().is_loopback());
            let fwd_host = if from_loopback { hv(header::HeaderName::from_static("x-forwarded-host")) } else { String::new() };
            let origin_host = origin.to_str().ok().and_then(|o| o.split_once("://").map(|(_, rest)| rest.trim_end_matches('/')));
            let ok = origin_host.is_some_and(|o| (!host.is_empty() && o == host) || (!fwd_host.is_empty() && o == fwd_host));
            if !ok {
                return (StatusCode::FORBIDDEN, axum::Json(serde_json::json!({"error": "cross-origin request refused"}))).into_response();
            }
        } else if req.method() != Method::GET && req.method() != Method::HEAD {
            // Browsers always send Origin on POST/DELETE; scripts without it must still be same-site.
            let site = req.headers().get("sec-fetch-site").and_then(|v| v.to_str().ok());
            if matches!(site, Some("cross-site") | Some("same-site")) {
                return (StatusCode::FORBIDDEN, axum::Json(serde_json::json!({"error": "cross-site request refused"}))).into_response();
            }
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
}
