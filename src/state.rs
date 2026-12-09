use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::watch;

use crate::events::EventBus;
use crate::stats::Stats;
use crate::store::Store;
use crate::supervisor::Supervisor;
use crate::util::{now_secs, operation_id};

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub supervisor: Supervisor,
    pub stats: Stats,
    pub events: EventBus,
    /// What Ares measured when it loaded each model file.
    pub memory: Arc<crate::memory::Profiles>,
    /// Revisions, trash and earlier applies, for undo.
    pub history: Arc<crate::history::History>,
    pub builds: Arc<crate::builds::Builds>,
    /// The Ares checkout Easy-Ares builds from.
    pub source: Arc<crate::source::Source>,
    pub tuning: Arc<crate::tuning::Tuning>,
    pub tests: Arc<crate::testbench::TestBench>,
    pub profiles: Arc<crate::search::Profiles>,
    pub operations: Arc<RwLock<HashMap<String, Operation>>>,
    pub started_at: u64,
    pub active_requests: Arc<AtomicU64>,
    pub proxy_errors: Arc<AtomicU64>,
    shutdown_tx: watch::Sender<bool>,
}

impl AppState {
    pub fn active_requests(&self) -> u64 {
        self.active_requests.load(Ordering::Relaxed)
    }

    pub fn proxy_error(&self) {
        self.proxy_errors.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Operation {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub message: String,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub error: Option<String>,
    pub config_id: Option<String>,
}

impl AppState {
    pub fn new(store: Arc<Store>) -> Self {
        let events = EventBus::new(4096);
        let builds = Arc::new(crate::builds::Builds::open(store.paths.builds_dir.clone()));
        let supervisor = Supervisor::new(store.clone(), builds.clone(), events.clone());
        let stats = Stats::spawn(store.clone(), supervisor.clone(), events.clone());
        let memory = Arc::new(crate::memory::Profiles::open(
            store.paths.state_dir.join("memory-profiles.json"),
        ));
        crate::memory::spawn_recorder(memory.clone(), supervisor.subscribe_logs());
        let history = Arc::new(crate::history::History::open(&store.paths.state_dir));
        spawn_build_watch(store.clone(), builds.clone(), events.clone());
        let source = Arc::new(crate::source::Source::open(
            store.paths.source_dir.clone(),
            &store.paths.state_dir,
            events.clone(),
        ));
        let tuning = Arc::new(crate::tuning::Tuning::open(&store.paths.state_dir));
        supervisor.respect_claims(tuning.claim_flag());
        let tests = Arc::new(crate::testbench::TestBench::open(&store.paths.state_dir));
        let profiles = Arc::new(crate::search::Profiles::open(&store.paths.state_dir));
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            store,
            supervisor,
            stats,
            events,
            memory,
            history,
            builds,
            source,
            tuning,
            tests,
            profiles,
            operations: Arc::new(RwLock::new(HashMap::new())),
            started_at: now_secs(),
            active_requests: Arc::new(AtomicU64::new(0)),
            proxy_errors: Arc::new(AtomicU64::new(0)),
            shutdown_tx,
        }
    }

    pub fn shutdown_receiver(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub fn start_operation(&self, kind: &str, config_id: Option<String>) -> String {
        let id = operation_id();
        let operation = Operation {
            id: id.clone(),
            kind: kind.into(),
            status: "running".into(),
            message: "started".into(),
            started_at: now_secs(),
            ended_at: None,
            error: None,
            config_id,
        };
        self.operations
            .write()
            .unwrap()
            .insert(id.clone(), operation.clone());
        self.events.send(
            "operation",
            serde_json::to_value(&operation).unwrap_or_default(),
        );
        id
    }

    pub fn update_operation(&self, id: &str, status: &str, message: &str, error: Option<String>) {
        let operation = {
            let mut operations = self.operations.write().unwrap();
            let Some(operation) = operations.get_mut(id) else {
                return;
            };
            operation.status = status.into();
            operation.message = message.into();
            operation.error = error;
            if status != "running" {
                operation.ended_at = Some(now_secs());
            }
            operation.clone()
        };
        self.events.send(
            "operation",
            serde_json::to_value(&operation).unwrap_or_default(),
        );
    }

    pub fn operation(&self, id: &str) -> Option<Operation> {
        self.operations.read().unwrap().get(id).cloned()
    }

    pub fn operations(&self) -> Vec<Operation> {
        let mut all: Vec<_> = self.operations.read().unwrap().values().cloned().collect();
        all.sort_by_key(|a| std::cmp::Reverse(a.started_at));
        all
    }

    pub fn emit(&self, kind: &str, data: Value) {
        self.events.send(kind, data);
    }
}

/// Every 30 s, looks at the configured Ares program. A build there that
/// differs from the one Ares runs is announced once as a `builds` event; it
/// is never switched to on its own. The probe is cached by size, time and
/// inode, so an unchanged file costs a `stat`.
fn spawn_build_watch(store: Arc<Store>, builds: Arc<crate::builds::Builds>, events: EventBus) {
    tokio::spawn(async move {
        let mut announced: Option<String> = None;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            let data = store.snapshot();
            let Some(active) = builds.active_id() else {
                continue;
            };
            let Ok(build) = crate::capabilities::probe(
                &data.ares.binary,
                &data.ares.working_dir,
                &store.paths.state_dir,
            )
            .await
            else {
                continue;
            };
            let id = build.identity.id.clone();
            if id != active && announced.as_deref() != Some(id.as_str()) {
                events.send(
                    "builds",
                    serde_json::json!({ "new_build": {
                        "id": id,
                        "name": build.identity.label(),
                        "path": data.ares.binary,
                    }}),
                );
                announced = Some(id);
            }
        }
    });
}
