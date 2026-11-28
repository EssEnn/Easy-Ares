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

    state.supervisor.stop().await.expect("stop fake Ares");
    server.abort();
}
