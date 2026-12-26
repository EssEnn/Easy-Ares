//! Running Easy-Ares: the HTTP listener, Ares at launch and the orderly stop.
//! `easy-ares serve` and the desktop app both run it.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};

use crate::state::AppState;
use crate::store::{Store, parse_listen};
use crate::update::Relaunch;

/// Serves until `stop` completes, the state is shut down or an update asks for
/// a restart, then stops Ares. `ready` gets the address once the listener is
/// bound. Returns how to start again when an update asked for it.
pub async fn run<S, R>(store: Arc<Store>, stop: S, ready: R) -> Result<Option<Relaunch>>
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
    // Read before Ares can start: with no VRAM limit in Settings, Ares gets
    // 92% of each GPU (`preset::server_vram`).
    if let Ok(Some(vram)) = tokio::task::spawn_blocking(crate::hardware::init_default_vram).await {
        tracing::info!(
            "without a VRAM limit in Settings, Ares may use {vram} (92% of each GPU's memory)"
        );
    }
    // An update's restart leaves Ares as it was: running, or stopped by the
    // user.
    let start_ares = crate::update::resumed_ares().unwrap_or(data.ares.start_on_launch);
    // With every configuration deleted, the applied one would only serve
    // what was deleted.
    if start_ares && data.applied.is_some() && !data.configs.is_empty() {
        let supervisor = state.supervisor.clone();
        tokio::spawn(async move {
            if let Err(error) = supervisor.start().await {
                tracing::error!("starting Ares: {error}");
            }
        });
    }
    ready(local);
    remove_old_source(&state);
    tokio::spawn(
        state
            .updates
            .clone()
            .run_automatic(state.clone(), crate::update::Timing::default()),
    );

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
    tokio::pin!(stop);
    let mut stopped = false;
    let ended = tokio::select! {
        result = &mut server => Some(result.context("serving HTTP")),
        _ = &mut stop => {
            stopped = true;
            None
        }
        _ = state.updates.restart_requested() => None,
    };
    let ares_ran = state.supervisor.is_running();
    // Ares, a test run and a release download are stopped however the server
    // ended: Ares runs in its own process group and would outlive Easy-Ares.
    state.shutdown();
    let serving = ended.is_none();
    let close = async {
        let drain = tokio::time::timeout(std::time::Duration::from_secs(10), &mut server);
        if serving && drain.await.is_err() {
            tracing::warn!("HTTP server did not drain within 10 seconds");
        }
        tokio::join!(
            state.releases.shutdown(),
            state.updates.shutdown(),
            state.tests.shutdown(&state),
            state.supervisor.shutdown()
        );
    };
    tokio::pin!(close);
    // Asked to stop while it stops for an update: it does not start again.
    loop {
        tokio::select! {
            _ = &mut close => break,
            _ = &mut stop, if !stopped => stopped = true,
        }
    }
    ended.unwrap_or(Ok(()))?;
    let restart = state.updates.restart_wanted() && !stopped;
    Ok(restart.then(|| state.updates.relaunch(ares_ran)))
}

/// Removes, in the background, what is left of the Ares checkout Easy-Ares
/// built from before releases (`releases::remove_old_source`).
fn remove_old_source(state: &AppState) {
    let Some(source) = state
        .store
        .paths
        .releases_dir
        .parent()
        .map(|data| data.join("source"))
    else {
        return;
    };
    let record = state.store.paths.state_dir.join("source.json");
    let build_sources: Vec<String> = state
        .builds
        .list()
        .into_iter()
        .map(|b| b.source_path)
        .collect();
    tokio::task::spawn_blocking(move || {
        match crate::releases::remove_old_source(&source, &record, &build_sources) {
            Ok(crate::releases::OldSource::Nothing) => {}
            Ok(crate::releases::OldSource::BuildOutput) => tracing::info!(
                "removed the build output of the old Ares checkout {}; its sources stay for a stored build",
                source.display()
            ),
            Ok(crate::releases::OldSource::All) => tracing::info!(
                "removed the old Ares checkout {}: Ares comes from its releases now",
                source.display()
            ),
            Err(error) => tracing::warn!("cleaning up the old Ares checkout: {error:#}"),
        }
    });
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
