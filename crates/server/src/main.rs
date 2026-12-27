//! `cargo run -p server`: serves the API and the web build on `PORT` (8080).

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context;
use server::clock::SystemClock;
use server::config::Config;
use server::transport::Transports;
use server::{AppState, router};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = Config::from_env();
    let port: u16 = config.get_or("PORT", 8080);
    let state = AppState::new(
        &config,
        Transports::real().context("building HTTP clients")?,
        Arc::new(SystemClock),
    )?;
    tracing::info!(environment = config.environment(), static_dir = %state.static_dir.display(), "starting");
    let spotify = state.spotify.clone();
    tokio::spawn(async move { spotify.check_store().await });
    let app = router(Arc::new(state));

    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], port)))
        .await
        .with_context(|| format!("binding port {port}"))?;
    tracing::info!(port, "listening");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown())
    .await?;
    Ok(())
}

/// Cloud Run sends SIGTERM before it stops an instance.
async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
}
