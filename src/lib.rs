pub mod admin;
pub mod ares;
pub mod bench;
pub mod builds;
pub mod capabilities;
pub mod companions;
pub mod compat;
#[cfg(feature = "desktop")]
pub mod desktop;
pub mod events;
pub mod gateway;
pub mod gguf;
pub mod hardware;
pub mod history;
pub mod idle;
pub mod logwatch;
pub mod mcp;
pub mod memory;
pub mod options;
pub mod preset;
pub mod recommend;
pub mod releases;
pub mod relocate;
pub mod requests;
pub mod sampling;
pub mod server;
pub mod service;
pub mod setup;
pub mod state;
pub mod stats;
pub mod store;
pub mod supervisor;
pub mod testbench;
pub mod update;
pub mod util;
pub mod web;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::get;

use crate::state::AppState;

pub fn app(state: AppState) -> Router {
    let admin = admin::router().layer(middleware::from_fn_with_state(state.clone(), admin::auth));
    Router::new()
        .route("/_easy/api/v1/bootstrap", get(admin::bootstrap))
        .nest("/_easy/api/v1", admin)
        .merge(web::router())
        .merge(gateway::router())
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .with_state(state)
}
