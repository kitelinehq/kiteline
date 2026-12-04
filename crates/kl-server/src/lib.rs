//! Kiteline HTTP server.
//!
//! Listeners: always `127.0.0.1:<port>` over HTTP (local browser, tunnels, Tailscale Serve point here);
//! optionally `0.0.0.0:<lan_port>` over HTTPS with a self-signed cert.

pub mod api;
pub mod auth;
pub mod changes;
pub mod codex;
pub mod git;
pub mod hooks;
pub mod newsession;
pub mod push;
pub mod security;
pub mod send;
pub mod state;
pub mod takeover;
pub mod tls;
pub mod web;
pub mod webpush;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::routing::{get, post, put};
use axum::{middleware, Extension, Router};
use tower_http::compression::CompressionLayer;

pub use state::App;

/// Router for one listener. `https` says whether this listener terminates TLS itself.
pub fn router(app: Arc<App>, https: bool) -> Router {
    let api = Router::new()
        .route("/api/health", get(api::health))
        .route("/api/auth/status", get(api::auth_status))
        .route("/api/auth", post(api::sign_in))
        .route("/api/auth/logout", post(api::sign_out))
        .route("/api/sessions", get(api::sessions).post(api::new_session))
        .route("/api/folders", get(api::folders))
        .route("/api/starts/{id}", get(api::start_status))
        .route("/api/sessions/{id}", get(api::session_detail))
        .route("/api/sessions/{id}/send", post(api::send))
        .route("/api/sessions/{id}/screen", get(api::screen))
        .route("/api/sessions/{id}/key", post(api::key))
        .route("/api/sessions/{id}/takeover", post(api::take_over))
        .route("/api/devices", get(api::devices))
        .route("/api/approvals", get(api::approvals))
        .route("/api/approvals/{id}", post(api::decide))
        .route("/api/events", get(api::events))
        .route("/api/push", get(push::status))
        .route("/api/push/subscription", put(push::subscribe).delete(push::unsubscribe))
        .route("/api/push/settings", put(push::settings))
        .route("/api/push/test", post(push::test))
        .route("/api/presence", post(push::presence))
        .merge(changes::routes());
    Router::new()
        .merge(api)
        .route("/", get(web::index))
        .route("/{*path}", get(web::asset))
        .layer(middleware::from_fn(security::same_origin))
        .layer(middleware::from_fn_with_state(app.clone(), security::allowed_host))
        // Outside both checks, so they see which listener this is.
        .layer(Extension(security::Https(https)))
        .layer(middleware::from_fn(security::harden))
        .layer(CompressionLayer::new().br(true).gzip(true))
        .with_state(app)
}

pub struct ServeOptions {
    pub port: u16,
    pub lan: bool,
    pub lan_port: u16,
}

/// Run until Ctrl-C / SIGTERM.
pub async fn serve(app: Arc<App>, opts: ServeOptions) -> anyhow::Result<()> {
    let app_socket = app.paths.socket();
    let hook_socket = hooks::bind(&app.paths.socket())?;
    tokio::spawn(hooks::serve(app.clone(), hook_socket));
    tokio::spawn(state::scanner(app.clone()));
    tokio::spawn(push::run(app.clone()));
    let codex_bin = if app.config.codex_server { kl_platform::term::find_program("codex") } else { None };
    let _codex_server = match codex_bin {
        Some(bin) => {
            let sock = app.paths.codex_socket();
            let child = codex::spawn_server(&bin, &sock).unwrap_or_else(|e| {
                tracing::warn!("Codex server not started: {e:#}");
                None
            });
            tokio::spawn(codex::run(app.clone(), sock.clone()));
            tracing::info!("Codex server on {} (start Codex with `kl codex` to use it from the phone)", sock.display());
            child
        }
        None => None,
    };
    let local: SocketAddr = ([127, 0, 0, 1], opts.port).into();
    let listener = tokio::net::TcpListener::bind(local)
        .await
        .map_err(|e| anyhow::anyhow!("cannot listen on {local}: {e} (is another kl running? see `kl status`)"))?;
    tracing::info!("listening on http://{local}");
    let local_srv = axum::serve(listener, router(app.clone(), false).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown());

    if opts.lan {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let host = hostname();
        let certs = tls::load_or_create(&app.paths.tls_dir(), &[host.clone(), format!("{host}.local")])?;
        let cfg = axum_server::tls_rustls::RustlsConfig::from_pem(certs.cert_pem.into_bytes(), certs.key_pem.into_bytes()).await?;
        let lan: SocketAddr = ([0, 0, 0, 0], opts.lan_port).into();
        tracing::info!("LAN HTTPS on https://{host}.local:{} (self-signed, SHA-256 {})", opts.lan_port, certs.fingerprint);
        let handle = axum_server::Handle::new();
        let h2 = handle.clone();
        tokio::spawn(async move {
            shutdown().await;
            h2.graceful_shutdown(Some(std::time::Duration::from_secs(2)));
        });
        let lan_srv =
            axum_server::bind_rustls(lan, cfg).handle(handle).serve(router(app, true).into_make_service_with_connect_info::<SocketAddr>());
        let (a, b) = tokio::join!(local_srv, lan_srv);
        a?;
        b?;
    } else {
        local_srv.await?;
    }
    let _ = std::fs::remove_file(app_socket);
    drop(_codex_server);
    kl_platform::term::shutdown();
    Ok(())
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0;
    let name = if ok { String::from_utf8_lossy(&buf[..buf.iter().position(|&b| b == 0).unwrap_or(0)]).into_owned() } else { String::new() };
    let name = name.trim_end_matches(".local").to_string();
    if name.is_empty() {
        "localhost".into()
    } else {
        name
    }
}

async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
    tracing::info!("shutting down");
}
