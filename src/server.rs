//! Running Easy-Ares: the HTTP listener, Ares at launch and the orderly stop.
//! `easy-ares serve` and the desktop app both run it.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};

use crate::state::AppState;
use crate::store::{Store, parse_listen};

/// Serves until `stop` completes or the state is shut down, then stops Ares.
/// `ready` gets the address once the listener is bound.
pub async fn run<S, R>(store: Arc<Store>, stop: S, ready: R) -> Result<()>
where
    S: Future<Output = ()>,
    R: FnOnce(SocketAddr),
{
    let data = store.snapshot();
    let listen = parse_listen(&data.server.listen)?;
    let state = AppState::new(store.clone());
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| {
            format!(
                "binding http://{listen}: another program uses this address; change \
                 server.listen in {}",
                store.paths.config_file.display()
            )
        })?;
    let local = listener.local_addr().unwrap_or(listen);
    tracing::info!("Easy-Ares listening on http://{local}");
    if data.server.admin_auth == "localhost" {
        tracing::info!(
            "admin access is tokenless on loopback; remote access needs the admin token"
        );
    }
    if data.ares.start_on_launch && data.applied.is_some() {
        let supervisor = state.supervisor.clone();
        tokio::spawn(async move {
            if let Err(error) = supervisor.start().await {
                tracing::error!("starting Ares: {error}");
            }
        });
    }
    ready(local);

    let app = crate::app(state.clone());
    let mut shutdown = state.shutdown_receiver();
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        while !*shutdown.borrow_and_update() {
            if shutdown.changed().await.is_err() {
                break;
            }
        }
    })
    .into_future();
    tokio::pin!(server);
    let served = tokio::select! {
        result = &mut server => result.context("serving HTTP"),
        _ = stop => {
            state.shutdown();
            if tokio::time::timeout(std::time::Duration::from_secs(10), &mut server)
                .await
                .is_err()
            {
                tracing::warn!("HTTP server did not drain within 10 seconds");
            }
            Ok(())
        }
    };
    // Ares and a build in progress are stopped however the server ended: git
    // and cargo run in their own process group and would outlive Easy-Ares.
    tokio::join!(state.releases.shutdown(), state.supervisor.shutdown());
    served
}

/// Ctrl-C or SIGTERM.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = async {
                if let Some(term) = term.as_mut() {
                    term.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    tracing::info!("shutting down");
}
