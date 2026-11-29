#![cfg(feature = "test-fixture")]

use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use easy_ares::preset;
use easy_ares::state::AppState;
use easy_ares::store::{Applied, Config, Paths, Store};
use easy_ares::util::{now_secs, random_token};

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind a probe port")
        .local_addr()
        .expect("probe address")
        .port()
}

fn paths(home: &std::path::Path) -> Paths {
    Paths {
        home: home.to_path_buf(),
        config_file: home.join("easy-ares.toml"),
        state_dir: home.join("state"),
        preset: home.join("state/preset.ini"),
        preset_previous: home.join("state/preset.previous.ini"),
        logs_dir: home.join("logs"),
        lock_file: home.join("easy-ares.lock"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn gateway_and_supervisor_work_against_the_fake_ares() {
    let home = std::env::temp_dir().join(format!("easy-ares-e2e-{}", random_token()));
    std::fs::create_dir_all(home.join("state")).unwrap();
    let model = home.join("model.gguf");
    std::fs::write(&model, b"GGUF").unwrap();

    let fake_port = free_port();
    let public_port = free_port();
    let store = Arc::new(Store::open(paths(&home)).unwrap());

    let config = Config {
        id: "test-model".into(),
        name: "Test model".into(),
        model: model.to_string_lossy().into_owned(),
        favorite: true,
        aliases: vec!["default".into()],
        options: [
            ("context".to_string(), serde_json::json!(32768)),
            ("parallel".to_string(), serde_json::json!(2)),
        ]
        .into_iter()
        .collect(),
        created_at: now_secs(),
        updated_at: now_secs(),
        ..Config::default()
    };

    let binary = env!("CARGO_BIN_EXE_fake-ares");
    let mut data = store.snapshot();
    data.ares.binary = binary.to_owned();
    data.ares.internal_listen = format!("127.0.0.1:{fake_port}");
    data.ares.startup_timeout_seconds = 10;
    data.ares.graceful_stop_seconds = 2;
    data.ares.start_on_launch = false;
    data.ares.preload_active = true;
    data.ares.log.format = "text".into();
    data.server.listen = format!("127.0.0.1:{public_port}");
    data.configs = vec![config.clone()];
    data.active = Some(config.id.clone());
    data.applied = Some(Applied {
        at: now_secs(),
        preset_hash: String::new(),
        configs: vec![config.clone()],
    });
    let preset_text = preset::write_preset(&store.paths.preset, &data).unwrap();
    store
        .update(|stored| {
            *stored = data.clone();
            Ok(())
        })
        .unwrap();
    assert!(preset_text.contains("[test-model]"));

    let state = AppState::new(store.clone());
    state.supervisor.start().await.expect("start fake Ares");

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", public_port))
        .await
        .unwrap();
    let app = easy_ares::app(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let base = format!("http://127.0.0.1:{public_port}");
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut healthy = false;
    while tokio::time::Instant::now() < deadline {
        if client
            .get(format!("{base}/health"))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
        {
            healthy = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(healthy, "Easy-Ares did not become healthy");

    let models: serde_json::Value = client
        .get(format!("{base}/v1/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["id"], "test-model");
    assert_eq!(models["data"][0]["easy_ares"]["favorite"], true);

    let chat: serde_json::Value = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "test-model",
            "messages": [{ "role": "user", "content": "hi" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        chat["choices"][0]["message"]["content"],
        "hello from fake ares"
    );

    let stream = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "test-model",
            "stream": true,
            "messages": [{ "role": "user", "content": "hi" }]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(stream.contains("data: [DONE]"));
    assert!(stream.contains("hello "));

    // Mutating admin calls need the cross-site protection header on loopback.
    let denied = client
        .post(format!("{base}/_easy/api/v1/configs"))
        .json(&serde_json::json!({
            "id": "other", "name": "Other", "model": model.to_string_lossy()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);

    let created = client
        .post(format!("{base}/_easy/api/v1/configs"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({
            "id": "other", "name": "Other", "model": model.to_string_lossy()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), reqwest::StatusCode::CREATED);

    // The option check runs `ares --help`; it must answer, not hang on a
    // binary that would otherwise start serving.
    let check: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/options/check"))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .expect("options check answered")
        .json()
        .await
        .unwrap();
    assert!(
        check.get("error").is_none(),
        "options check failed: {check}"
    );
    assert!(check["flags_seen"].as_u64().unwrap_or(0) > 0, "{check}");

    state.supervisor.stop().await.expect("stop fake Ares");
    server.abort();
}

/// A store wired to the fake Ares with one valid configuration. When
/// `write_initial` is true a good preset is already installed, as after a
/// previous successful apply.
fn fake_store(write_initial: bool) -> (Arc<Store>, std::path::PathBuf) {
    let home = std::env::temp_dir().join(format!("easy-ares-e2e-{}", random_token()));
    std::fs::create_dir_all(home.join("state")).unwrap();
    let model = home.join("model.gguf");
    std::fs::write(&model, b"GGUF").unwrap();
    let store = Arc::new(Store::open(paths(&home)).unwrap());
    let config = Config {
        id: "test-model".into(),
        name: "Test model".into(),
        model: model.to_string_lossy().into_owned(),
        favorite: true,
        created_at: now_secs(),
        updated_at: now_secs(),
        ..Config::default()
    };
    let mut data = store.snapshot();
    data.ares.binary = env!("CARGO_BIN_EXE_fake-ares").to_owned();
    data.ares.internal_listen = format!("127.0.0.1:{}", free_port());
    data.ares.startup_timeout_seconds = 5;
    data.ares.graceful_stop_seconds = 2;
    data.ares.start_on_launch = false;
    data.ares.preload_active = false;
    data.configs = vec![config];
    if write_initial {
        preset::write_preset(&store.paths.preset, &data).unwrap();
    }
    store
        .update(|stored| {
            *stored = data.clone();
            Ok(())
        })
        .unwrap();
    (store, home)
}

fn read(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_rolls_back_when_ares_rejects_the_new_preset() {
    let (store, home) = fake_store(true);
    let good = read(&store.paths.preset);
    let state = AppState::new(store.clone());
    state.supervisor.start().await.expect("start fake Ares");
    let first_pid = state.supervisor.state().pid;

    // Ares exits at preset parse time when a model file is missing.
    let bad = "[test-model]\nmodel = /nonexistent/easy-ares/missing.gguf\n";
    let error = state
        .supervisor
        .apply(bad)
        .await
        .expect_err("apply with a missing model must fail");
    let message = format!("{error:#}");
    assert!(
        message.contains("previous preset was restored and Ares restarted"),
        "unexpected error: {message}"
    );

    assert_eq!(read(&store.paths.preset), good, "preset was not restored");
    assert_eq!(read(&store.paths.preset_previous), good);
    let after = state.supervisor.state();
    assert_eq!(after.status, "running");
    assert!(
        after.pid.is_some() && after.pid != first_pid,
        "Ares was not restarted"
    );

    state.supervisor.stop().await.unwrap();
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_rolls_back_after_a_startup_timeout() {
    let (store, home) = fake_store(true);
    let good = read(&store.paths.preset);
    let state = AppState::new(store.clone());
    state.supervisor.start().await.expect("start fake Ares");

    // The fake starts but never reports healthy, so the startup timeout fires.
    // The rollback must wait for that child to exit and really start the old
    // preset, not mistake the dying child for a running Ares.
    let model = home.join("model.gguf");
    let hanging = format!(
        "[test-model]\nmodel = {}\nfake-unhealthy = true\n",
        model.display()
    );
    let error = state
        .supervisor
        .apply(&hanging)
        .await
        .expect_err("apply with an unhealthy Ares must fail");
    let message = format!("{error:#}");
    assert!(
        message.contains("startup timeout"),
        "unexpected error: {message}"
    );
    assert!(
        message.contains("previous preset was restored and Ares restarted"),
        "unexpected error: {message}"
    );
    assert_eq!(read(&store.paths.preset), good);
    assert_eq!(state.supervisor.state().status, "running");

    let health = reqwest::get(format!(
        "http://{}/health",
        store.snapshot().ares.internal_listen
    ))
    .await
    .unwrap();
    assert!(health.status().is_success(), "restored Ares is not healthy");

    state.supervisor.stop().await.unwrap();
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_first_apply_leaves_no_preset_behind() {
    let (store, home) = fake_store(false);
    let state = AppState::new(store.clone());

    let bad = "[test-model]\nmodel = /nonexistent/easy-ares/missing.gguf\n";
    let error = state
        .supervisor
        .apply(bad)
        .await
        .expect_err("apply with a missing model must fail");
    assert!(
        format!("{error:#}").contains("no previous preset to restore"),
        "unexpected error: {error:#}"
    );
    assert!(
        !store.paths.preset.exists(),
        "rejected preset was left installed"
    );
    assert!(!state.supervisor.is_running());

    let _ = std::fs::remove_dir_all(home);
}
