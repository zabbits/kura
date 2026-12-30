use anyhow::Context;
use axum::serve::ListenerExt;
use kura::config::Config;
use std::{net::SocketAddr, time::Duration};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "kura=info".into()))
        .init();
    let cfg = Config::from_env()?;
    let address = cfg.bind;
    let origin = cfg.origin.clone();
    let server = kura::build(cfg).await?;
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .context("Listening on KURA_BIND")?
        .tap_io(|socket| {
            // Send the small HTML tail immediately after the manifest.
            if let Err(error) = socket.set_nodelay(true) {
                tracing::debug!(%error, "Could not enable TCP_NODELAY");
            }
        });
    tracing::info!("Kura listening on {address}. Gallery {origin}/ · Admin {origin}/platform/");
    let (shutdown, stop) = tokio::sync::oneshot::channel::<()>();
    let serve = axum::serve(
        listener,
        server
            .router
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = stop.await;
    });
    let future = std::future::IntoFuture::into_future(serve);
    tokio::pin!(future);
    tokio::select! {
        result = &mut future => result?,
        _ = signal() => {
            let _ = shutdown.send(());
            // Long-lived EventSource connections must not block container restarts.
            let _ = tokio::time::timeout(Duration::from_secs(4), future).await;
        }
    }
    Ok(())
}

async fn signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("register SIGTERM");
        tokio::select! {
            _ = terminate.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
