#![cfg(feature = "test-fixture")]

use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use easy_ares::preset;
use easy_ares::state::AppState;
use easy_ares::store::{Applied, Config, Paths, Store};
use easy_ares::util::{now_secs, random_token};

/// A port for a listener started later (the fake Ares, Easy-Ares' public
/// port). Taken from a counter below the kernel's ephemeral range (32768
/// and up on Linux), not from a bind to port 0: between the probe and the
/// real bind, a test running in parallel could be handed the same port by
/// its own bind to port 0.
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    const FIRST: u16 = 20_000;
    const LAST: u16 = 32_000;
    static NEXT: AtomicU16 = AtomicU16::new(0);
    // Start at a place of this process' own, so two test binaries at once
    // rarely walk the same ports.
    let start = (std::process::id() % 600) as u16 * 20;
    for _ in FIRST..LAST {
        let offset = NEXT.fetch_add(1, Ordering::SeqCst).wrapping_add(start);
        let port = FIRST + offset % (LAST - FIRST);
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port between {FIRST} and {LAST}");
}

/// An HTTP/1.1 request with its target sent exactly as written, and the
/// reply's text.
async fn raw_request(port: u16, method: &str, target: &str, body: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let request = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).await.unwrap();
    String::from_utf8_lossy(&reply).into_owned()
}

/// A test HTTP client. reqwest has no TLS provider of its own here.
fn http_client() -> reqwest::Client {
    easy_ares::util::install_tls_provider();
    reqwest::Client::new()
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
        builds_dir: home.join("builds"),
        releases_dir: home.join("releases"),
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

    let mut data = store.snapshot();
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
    store_build(&store, env!("CARGO_BIN_EXE_fake-ares"));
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
    let client = http_client();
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

    // The totals Ares reports reach the live snapshot.
    let mut stats = serde_json::Value::Null;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        stats = client
            .get(format!("{base}/_easy/api/v1/stats"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if stats["models"][0]["requests_refused_total"].is_u64() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(stats["models"][0]["requests_refused_total"], 3, "{stats}");
    assert_eq!(stats["models"][0]["requests_cancelled_total"], 2, "{stats}");

    // Ares' control routes are not reachable through the public port.
    for (method, path) in [
        (reqwest::Method::POST, "/models/unload"),
        (reqwest::Method::POST, "/models/load"),
        (reqwest::Method::GET, "/metrics"),
        (reqwest::Method::POST, "/tools"),
    ] {
        let refused = client
            .request(method.clone(), format!("{base}{path}"))
            .json(&serde_json::json!({ "model": "test-model" }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            refused.status(),
            reqwest::StatusCode::NOT_FOUND,
            "{method} {path}"
        );
    }
    // Nor through dot segments the URL parser resolves on the way to Ares;
    // sent as written, since reqwest would resolve them before sending.
    for path in [
        "/v1/%2e%2e/models/unload",
        "/v1/.%2E/models/unload",
        "/v1\\..\\models/unload",
    ] {
        let reply = raw_request(public_port, "POST", path, r#"{"model":"test-model"}"#).await;
        assert!(
            reply.starts_with("HTTP/1.1 404") || reply.starts_with("HTTP/1.1 400"),
            "{path}: {reply}"
        );
    }
    let behind: serde_json::Value = client
        .get(format!("http://127.0.0.1:{fake_port}/v1/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        behind["data"][0]["status"]["value"], "loaded",
        "an unload reached Ares: {behind}"
    );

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

    // The memory Ares logged while loading is recorded per model file.
    let model_path = model.to_string_lossy().into_owned();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let measured = loop {
        if let Some(load) = state.memory.get(&model_path) {
            break load;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no load was recorded from the fake Ares log"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(measured.context, Some(32768));
    assert_eq!(measured.parallel, Some(1));
    assert!(measured.weights.unwrap() > 10_000_000_000);
    assert!(
        state
            .store
            .paths
            .state_dir
            .join("memory-profiles.json")
            .exists()
    );

    // The estimate answers for a draft; the fixture is no real GGUF file, so
    // it says it cannot read it rather than failing.
    let estimate: serde_json::Value = client
        .post(format!("{base}/_easy/api/v1/configs/estimate"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "model": model_path, "options": { "context": 8192 } }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(estimate["source"], "unavailable", "{estimate}");
    assert!(
        estimate["headline"]
            .as_str()
            .unwrap()
            .contains("Cannot read the model file"),
        "{estimate}"
    );

    // Unloading frees memory but keeps the active configuration; with none
    // active, loading one makes it active.
    let active = state.store.snapshot().active.clone().expect("active");
    let post = |path: String| {
        client
            .post(format!("{base}/_easy/api/v1/{path}"))
            .header("X-Easy-Ares-Request", "1")
            .send()
    };
    let unloaded = post(format!("configs/{active}/unload")).await.unwrap();
    assert!(unloaded.status().is_success());
    assert_eq!(
        state.store.snapshot().active.as_deref(),
        Some(active.as_str())
    );
    state
        .store
        .update(|data| {
            data.active = None;
            Ok(())
        })
        .unwrap();
    let loaded = post(format!("configs/{active}/load")).await.unwrap();
    assert!(loaded.status().is_success());
    assert_eq!(
        state.store.snapshot().active.as_deref(),
        Some(active.as_str())
    );

    state.supervisor.stop().await.expect("stop fake Ares");
    server.abort();
}

/// A store wired to the fake Ares with one valid configuration: the fake is
/// the stored build Ares runs. When `write_initial` is true a good preset is
/// already installed, as after a previous successful apply.
fn fake_store(write_initial: bool) -> (Arc<Store>, std::path::PathBuf) {
    let (store, home) = fake_store_without_build(write_initial);
    store_build(&store, env!("CARGO_BIN_EXE_fake-ares"));
    (store, home)
}

/// Stores `program` in the build store as Easy-Ares stores a build it made,
/// and makes it the build Ares runs; returns its id. Before `AppState::new`,
/// which reads the build store.
fn store_build(store: &Store, program: &str) -> String {
    let builds_dir = store.paths.builds_dir.clone();
    let state_dir = store.paths.state_dir.clone();
    let program = program.to_owned();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let builds = easy_ares::builds::Builds::open(builds_dir);
            let record = builds.import(&program, "", &state_dir).await.unwrap();
            builds.set_active(&record.id).unwrap();
            record.id
        })
    })
    .join()
    .unwrap()
}

/// A new build made while Easy-Ares runs: stored, not switched to.
async fn new_build(state: &AppState, program: &str) -> String {
    state
        .builds
        .import(program, "", &state.store.paths.state_dir)
        .await
        .unwrap()
        .id
}

/// `fake_store` with no Ares build stored.
fn fake_store_without_build(write_initial: bool) -> (Arc<Store>, std::path::PathBuf) {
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
async fn a_stop_waits_until_ares_has_written_its_prompt_cache() {
    let (store, home) = fake_store(true);
    let folder = home.join("prompts");
    std::fs::create_dir(&folder).unwrap();
    store
        .update(|data| {
            let options = &mut data.configs[0].options;
            options.insert("cache".into(), folder.to_string_lossy().into());
            options.insert("parallel".into(), 32.into());
            preset::write_preset(&store.paths.preset, data)
        })
        .unwrap();
    let state = AppState::new(store.clone());
    state.supervisor.start().await.unwrap();
    // Longer than the stop time (2 s) and the 10 s after the second signal.
    state.supervisor.stop().await.unwrap();
    assert!(state.supervisor.state().pid.is_none());
    assert!(folder.join("written").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_supervisor_starts_no_ares_while_a_job_has_it() {
    let (store, home) = fake_store(true);
    let good = read(&store.paths.preset);
    let state = AppState::new(store.clone());
    // A test run has Ares: an apply, start or restart that passed the route's check a moment before must not start a second one.
    let claim = state.maintenance.claim_flag();
    claim.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(state.supervisor.start().await.is_err());
    assert!(state.supervisor.restart().await.is_err());
    let applied = state.supervisor.apply(&good, None).await;
    assert!(applied.unwrap_err().to_string().contains("test run"));
    assert!(state.supervisor.state().pid.is_none());
    // The preset was not touched.
    assert_eq!(read(&store.paths.preset), good);

    claim.store(false, std::sync::atomic::Ordering::SeqCst);
    state
        .supervisor
        .start()
        .await
        .expect("start once the job is done");
    state.supervisor.stop().await.unwrap();
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_ares_refuses_fails_the_start_and_leaves_a_running_ares_alone() {
    let (store, home) = fake_store(true);
    let good = read(&store.paths.preset);
    let state = AppState::new(store.clone());
    let set_key = |key: &str| {
        store
            .update(|data| {
                data.server.api_key = key.to_owned();
                Ok(())
            })
            .unwrap();
    };
    // A key with a space, saved before Easy-Ares checked keys: the start
    // fails, and says so, instead of staying at "starting".
    set_key("my secret key");
    let error = state.supervisor.start().await.unwrap_err();
    let shown = state.supervisor.state();
    assert_eq!(shown.status, "failed", "{error:#}");
    assert!(!shown.desired);
    assert!(shown.pid.is_none());
    let reason = shown.last_error.unwrap_or_default();
    assert!(reason.contains("Settings"), "{reason}");
    assert!(
        state
            .supervisor
            .logs(50)
            .iter()
            .any(|line| line.line == reason)
    );

    // An apply that could not start Ares again leaves the running one be.
    set_key("first");
    state.supervisor.start().await.unwrap();
    let pid = state.supervisor.state().pid;
    assert!(pid.is_some());
    set_key("my secret key");
    assert!(state.supervisor.apply(&good, None).await.is_err());
    assert_eq!(state.supervisor.state().pid, pid);
    assert_eq!(state.supervisor.state().status, "running");
    assert_eq!(read(&store.paths.preset), good);

    // Other settings still save with the key field left blank, and a new
    // key with a space is refused.
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let settings: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/settings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    for (given, status) in [
        (serde_json::Value::Null, reqwest::StatusCode::OK),
        ("still a space".into(), reqwest::StatusCode::BAD_REQUEST),
    ] {
        let mut payload = settings.clone();
        payload["server"]["api_key"] = given.clone();
        let put = client
            .put(format!("{base}/_easy/api/v1/settings"))
            .header("X-Easy-Ares-Request", "1")
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), status, "{given}");
        assert_eq!(store.snapshot().server.api_key, "my secret key");
    }

    server.abort();
    state.supervisor.stop().await.unwrap();
    let _ = std::fs::remove_dir_all(home);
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
        .apply(bad, None)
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
        .apply(&hanging, None)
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
        .apply(bad, None)
        .await
        .expect_err("apply with a missing model must fail");
    assert!(
        format!("{error:#}").contains("no earlier preset to go back to"),
        "unexpected error: {error:#}"
    );
    assert!(
        !store.paths.preset.exists(),
        "rejected preset was left installed"
    );
    assert!(!state.supervisor.is_running());

    let _ = std::fs::remove_dir_all(home);
}

/// A build with `--check-preset` (the fake's variant `checks`) is asked
/// about the new preset before Ares is stopped: a preset it refuses leaves
/// the running Ares and its preset alone, and the error names the
/// configuration. The plain fake has no `--check-preset`, so the other apply
/// tests take the start-and-roll-back path of an older build.
#[tokio::test(flavor = "multi_thread")]
async fn a_preset_the_build_refuses_is_refused_before_ares_is_stopped() {
    let (store, home) = fake_store(true);
    let checks = store_build(&store, &fake_variant(&home, "checks"));
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();

    // The build's options come from --help-json, and it checks presets.
    let build = easy_ares::capabilities::probe(
        &state.builds.current_binary().unwrap(),
        "",
        &store.paths.state_dir,
    )
    .await
    .unwrap();
    assert_eq!(build.identity.id, checks);
    assert_eq!(build.capabilities.source, "help-json");
    assert!(build.capabilities.checks_presets());
    let records = store.paths.state_dir.join("capabilities");
    assert!(records.join(format!("{checks}.help.json")).is_file());

    // A good apply through the admin API is checked, then run.
    let applied = apply_all(&client, &base).await;
    assert_eq!(applied["status"], "done", "{applied}");
    let logged = |text: &str| {
        state
            .supervisor
            .logs(500)
            .iter()
            .any(|line| line.line.contains(text))
    };
    assert!(logged("ok, 1 model"), "the check did not run");
    let running = state.supervisor.state();
    assert_eq!(running.status, "running");
    let installed = read(&store.paths.preset);

    // A missing model file and what a model's own file is wrong in: refused,
    // each problem named by its configuration, and Ares keeps running.
    let model = home.join("model.gguf");
    let bad = format!(
        "[other]\nmodel = /nonexistent/easy-ares/missing.gguf\n\n\
         [test-model]\nmodel = {}\nfake-check-refuses = architecture 'toy' is not known\n",
        model.display()
    );
    let error = state
        .supervisor
        .apply(&bad, None)
        .await
        .expect_err("a preset the build refuses must be refused");
    let message = format!("{error:#}");
    assert!(
        message.contains("would not start on the new preset")
            && message.contains(
                "configuration 'other': the model file '/nonexistent/easy-ares/missing.gguf' \
                 does not exist"
            )
            && message.contains("configuration 'test-model': architecture 'toy' is not known"),
        "unexpected error: {message}"
    );
    let after = state.supervisor.state();
    assert_eq!(after.pid, running.pid, "Ares was stopped");
    assert_eq!(after.status, "running");
    assert_eq!(
        read(&store.paths.preset),
        installed,
        "the preset was replaced"
    );
    assert!(
        !store.paths.preset.with_extension("check.ini").exists(),
        "the checked copy was left behind"
    );
    assert!(logged("apply refused"));

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_installs_a_missing_preset_even_when_nothing_changed() {
    let (store, home) = fake_store(false);
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let mcp = easy_ares::mcp::McpServer::new(easy_ares::mcp::Target { base, token: None });

    let (error, first) = mcp_tool(&mcp, "apply", serde_json::json!({})).await;
    assert!(!error, "{first}");
    assert_eq!(first["status"], "done", "{first}");
    state.supervisor.stop().await.unwrap();

    // The same configurations, but Ares' preset file is gone, as when the
    // settings file is copied to a new data directory.
    std::fs::remove_file(&store.paths.preset).unwrap();
    let (error, second) = mcp_tool(&mcp, "apply", serde_json::json!({})).await;
    assert!(!error, "{second}");
    assert_eq!(second["status"], "done", "{second}");
    assert!(
        store.paths.preset.exists(),
        "the preset was not written again"
    );
    assert_eq!(state.supervisor.state().status, "running");

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

async fn wait_for(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(secs);
    while !done() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_restarts_stop_at_the_limit_and_a_manual_start_counts_again() {
    let (store, home) = fake_store(false);
    store
        .update(|data| {
            data.ares.auto_restart = true;
            data.ares.max_restarts = 1;
            Ok(())
        })
        .unwrap();
    // Every run of the fake crashes shortly after it reports healthy.
    let model = home.join("model.gguf");
    std::fs::write(
        &store.paths.preset,
        format!(
            "[test-model]\nmodel = {}\nfake-crash-after = 1200\n",
            model.display()
        ),
    )
    .unwrap();
    let state = AppState::new(store.clone());
    let sup = state.supervisor.clone();

    sup.start().await.expect("start fake Ares");
    let first = sup.state().pid;
    // One crash is within the limit and is restarted; the second is not.
    wait_for("the crash restart", 20, || {
        let s = sup.state();
        s.restarts == 1 && s.pid.is_some() && s.pid != first
    })
    .await;
    wait_for("the limit", 20, || {
        let s = sup.state();
        s.restarts == 2 && s.pid.is_none()
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert!(sup.state().pid.is_none(), "restarted past the limit");
    assert_eq!(sup.state().status, "failed");

    // Starting it by hand begins a new count, so its crash restarts again.
    sup.start().await.expect("manual start");
    assert_eq!(sup.state().restarts, 0);
    let manual = sup.state().pid;
    wait_for("a restart after the manual start", 20, || {
        let s = sup.state();
        s.restarts == 1 && s.pid.is_some() && s.pid != manual
    })
    .await;

    sup.stop().await.unwrap();
    let _ = std::fs::remove_dir_all(home);
}

/// A copy of the fake Ares that is another build: `FAKE-ARES-VARIANT:<name>`
/// appended changes its hash and makes it answer --help without some options.
fn fake_variant(home: &std::path::Path, name: &str) -> String {
    let path = home.join(format!("ares-{name}"));
    let mut bytes = std::fs::read(env!("CARGO_BIN_EXE_fake-ares")).unwrap();
    bytes.extend_from_slice(format!("\nFAKE-ARES-VARIANT:{name}\n").as_bytes());
    std::fs::write(&path, bytes).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_string_lossy().into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_without_an_option_refuses_it_before_ares_is_stopped() {
    let (store, home) = fake_store(true);
    let binary = fake_variant(&home, "no-vram,kv");
    store_build(&store, &binary);
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let model = home.join("model.gguf").to_string_lossy().into_owned();

    // The dashboard's catalog marks --kv as not in this build.
    let options: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/options"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let kv = options["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["key"] == "kv")
        .unwrap();
    assert_eq!(kv["available"], false, "{kv}");
    assert!(
        options["build"]["id"]
            .as_str()
            .is_some_and(|id| id.len() == 12)
    );

    // Saving an option the build lacks is refused, naming it and the build.
    let refused = client
        .post(format!("{base}/_easy/api/v1/configs"))
        .header("X-Easy-Ares-Request", "1")
        .json(
            &serde_json::json!({ "id": "q4", "name": "q4", "model": model,
                                    "options": { "kv": "q4" } }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 400);
    let message = refused.text().await.unwrap();
    assert!(
        message.contains("'kv'") && message.contains("not accepted by Ares"),
        "{message}"
    );

    // Ares runs; an apply with a config that uses --kv fails before stopping it.
    state.supervisor.start().await.expect("start fake Ares");
    let pid = state.supervisor.state().pid;
    store
        .update(|data| {
            data.configs[0]
                .options
                .insert("kv".into(), serde_json::json!("q4"));
            Ok(())
        })
        .unwrap();
    let mcp = easy_ares::mcp::McpServer::new(easy_ares::mcp::Target {
        base: base.clone(),
        token: None,
    });
    let (error, applied) = mcp_tool(&mcp, "apply", serde_json::json!({})).await;
    assert!(error, "{applied}");
    assert!(
        applied.to_string().contains("not accepted by Ares"),
        "{applied}"
    );
    assert_eq!(state.supervisor.state().pid, pid, "Ares was stopped");

    // A server flag the build lacks is refused before Ares is started.
    state.supervisor.stop().await.unwrap();
    store
        .update(|data| {
            data.configs[0].options.remove("kv");
            data.ares.server.vram = "10G".into();
            Ok(())
        })
        .unwrap();
    let error = state
        .supervisor
        .start()
        .await
        .expect_err("--vram must be refused");
    assert!(format!("{error:#}").contains("--vram"), "{error:#}");
    assert!(state.supervisor.state().pid.is_none());

    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test(flavor = "multi_thread")]
async fn recommendations_read_only_and_are_kept_as_metadata() {
    let (store, home) = fake_store(true);
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let model = home.join("model.gguf").to_string_lossy().into_owned();
    let mcp = easy_ares::mcp::McpServer::new(easy_ares::mcp::Target {
        base: base.clone(),
        token: None,
    });

    // The hardware reading names the installed (fake) Ares build.
    let (error, hardware) = mcp_tool(&mcp, "hardware", serde_json::json!({})).await;
    assert!(!error, "{hardware}");
    assert_eq!(hardware["fingerprint"].as_str().map(str::len), Some(12));
    assert_eq!(
        hardware["ares"]["build"]["id"].as_str().map(str::len),
        Some(12)
    );

    // A model file that cannot be read gives no options, and says why.
    let (error, rec) = mcp_tool(
        &mcp,
        "recommend_config",
        serde_json::json!({ "model": model }),
    )
    .await;
    assert!(!error, "{rec}");
    assert!(
        rec["warnings"]
            .to_string()
            .contains("Cannot read the model file"),
        "{rec}"
    );
    let (error, _) = mcp_tool(&mcp, "recommend_config", serde_json::json!({})).await;
    assert!(error, "a model is required");
    assert_eq!(
        store.snapshot().configs.len(),
        1,
        "recommending saved nothing"
    );

    // A configuration keeps what was recommended, as metadata only.
    let created = client
        .post(format!("{base}/_easy/api/v1/configs"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({
            "id": "rec", "name": "rec", "model": model,
            "options": { "context": 8192 },
            "recommended": { "objective": "balanced", "confidence": "estimated",
                             "options": { "context": 8192 },
                             "reasons": { "context": "fits with room to spare" } }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201, "{}", created.text().await.unwrap());
    let saved: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/configs/rec"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["recommended"]["options"]["context"], 8192);
    assert_eq!(
        saved["recommended"]["reasons"]["context"],
        "fits with room to spare"
    );
    let preview = easy_ares::preset::render_preset_for_ares(&store.snapshot()).unwrap();
    assert!(!preview.contains("recommended") && !preview.contains("room to spare"));

    // Sampling templates: the 27B's two, matched by its name; none for a
    // model Easy-Ares knows nothing about.
    let qwen = home.join("Qwen3.8-27B-UD-IQ3_XXS.gguf");
    std::fs::write(&qwen, b"GGUF").unwrap();
    let (error, templates) = mcp_tool(
        &mcp,
        "sampling_templates",
        serde_json::json!({ "model": qwen.to_string_lossy() }),
    )
    .await;
    assert!(!error, "{templates}");
    let names: Vec<&str> = templates["templates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["thinking", "instruct"], "{templates}");
    let (_, none) = mcp_tool(
        &mcp,
        "sampling_templates",
        serde_json::json!({ "model": model }),
    )
    .await;
    assert_eq!(none["templates"], serde_json::json!([]));

    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test(flavor = "multi_thread")]
async fn saves_deletes_and_applies_can_be_undone() {
    let (store, home) = fake_store(true);
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let api = |path: &str| format!("{base}/_easy/api/v1{path}");
    let model = home.join("model.gguf").to_string_lossy().into_owned();
    let send = |request: reqwest::RequestBuilder| request.header("X-Easy-Ares-Request", "1");
    let put_context = |context: u64| {
        send(client.put(api("/configs/test-model"))).json(&serde_json::json!({
            "id": "test-model", "name": "Test model", "model": model, "favorite": true,
            "options": { "context": context }
        }))
    };

    // Edit twice; undo brings back the save before the latest.
    assert!(
        put_context(8192)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(
        put_context(16384)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let undone: serde_json::Value = send(client.post(api("/configs/test-model/undo")))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(undone["options"]["context"], 8192, "{undone}");
    let history: serde_json::Value = client
        .get(api("/configs/test-model/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let actions: Vec<&str> = history["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, ["undo", "edit", "edit", "saved"], "{history}");

    // Delete goes to the trash; restore brings it back, favorite and all.
    let deleted = send(client.delete(api("/configs/test-model")))
        .send()
        .await
        .unwrap();
    assert!(deleted.status().is_success());
    assert!(store.snapshot().config("test-model").is_none());
    let trash: serde_json::Value = client
        .get(api("/trash"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trash["trash"][0]["config"]["id"], "test-model");
    let restored = send(client.post(api("/trash/test-model/restore")))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert!(restored.status().is_success());
    let config = store.snapshot().config("test-model").cloned().unwrap();
    assert!(config.favorite);
    assert_eq!(config.options["context"], 8192);

    // The same through MCP.
    let mcp_history = easy_ares::mcp::McpServer::new(easy_ares::mcp::Target {
        base: base.clone(),
        token: None,
    });
    let (error, listed) = mcp_tool(
        &mcp_history,
        "config_history",
        serde_json::json!({ "id": "test-model" }),
    )
    .await;
    // Restoring an unchanged configuration adds no revision.
    assert!(
        !error && listed["revisions"].as_array().unwrap().len() == 4,
        "{listed}"
    );
    let (error, trash) = mcp_tool(&mcp_history, "list_trash", serde_json::json!({})).await;
    assert!(
        !error && trash["trash"].as_array().unwrap().is_empty(),
        "{trash}"
    );

    // Apply twice; undoing the last apply runs the earlier preset again.
    let mcp = easy_ares::mcp::McpServer::new(easy_ares::mcp::Target {
        base: base.clone(),
        token: None,
    });
    state.supervisor.start().await.expect("start fake Ares");
    let first = read(&store.paths.preset);
    assert!(
        put_context(4096)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let (error, applied) = mcp_tool(&mcp, "apply", serde_json::json!({})).await;
    assert!(!error, "{applied}");
    assert_ne!(read(&store.paths.preset), first);
    assert!(!store.snapshot().pending(), "all applied");

    // An edit is pending; undoing it back to what is applied is not.
    assert!(
        put_context(2048)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(store.snapshot().pending(), "the edit is not applied");
    let undone: serde_json::Value = send(client.post(api("/configs/test-model/undo")))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(undone["options"]["context"], 4096, "{undone}");
    assert_eq!(undone["pending"], false, "{undone}");
    assert!(!store.snapshot().pending(), "back to what is applied");

    // A rename needs no apply: Ares never sees the name.
    let renamed: serde_json::Value = send(client.put(api("/configs/test-model")))
        .json(&serde_json::json!({
            "id": "test-model", "name": "Renamed", "model": model, "favorite": true,
            "options": { "context": 4096 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(renamed["name"], "Renamed", "{renamed}");
    assert_eq!(renamed["pending"], false, "{renamed}");
    assert!(!store.snapshot().pending(), "a rename is not pending");

    let applies: serde_json::Value = client
        .get(api("/applied/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = applies["applied"][0]["id"]
        .as_u64()
        .expect("an earlier apply is kept");
    let pid = state.supervisor.state().pid;
    let op: serde_json::Value = send(client.post(api(&format!("/applied/{id}/restore"))))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let operation = op["operation_id"].as_str().unwrap().to_owned();
    let mut status = String::new();
    for _ in 0..100 {
        let op: serde_json::Value = client
            .get(api(&format!("/operations/{operation}")))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        status = op["status"].as_str().unwrap_or_default().to_owned();
        if status == "done" || status == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(status, "done");
    assert_eq!(
        read(&store.paths.preset),
        first,
        "the earlier preset runs again"
    );
    assert_ne!(state.supervisor.state().pid, pid, "Ares was restarted");

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// Calls one MCP tool and returns `(is_error, parsed text)`.
async fn mcp_tool(
    server: &easy_ares::mcp::McpServer,
    name: &str,
    arguments: serde_json::Value,
) -> (bool, serde_json::Value) {
    let reply = server
        .handle(serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }))
        .await
        .expect("tools/call reply");
    let result = &reply["result"];
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    let value = serde_json::from_str(text).unwrap_or(serde_json::Value::String(text.into()));
    (result["isError"] == true, value)
}

/// Starts Easy-Ares on a free port against the fake Ares and returns its base URL.
async fn serve_easy_ares(state: AppState) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = easy_ares::app(state);
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (base, server)
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_tools_drive_the_admin_api() {
    let (store, home) = fake_store(true);
    let state = AppState::new(store.clone());
    state.supervisor.start().await.expect("start fake Ares");
    let (base, server) = serve_easy_ares(state.clone()).await;
    let mcp = easy_ares::mcp::McpServer::new(easy_ares::mcp::Target {
        base: base.clone(),
        token: None,
    });
    let model = home.join("model.gguf").to_string_lossy().into_owned();

    let (error, status) = mcp_tool(&mcp, "status", serde_json::json!({})).await;
    assert!(!error, "{status}");
    assert_eq!(status["process"]["status"], "running");

    let (error, created) = mcp_tool(
        &mcp,
        "create_config",
        serde_json::json!({ "id": "other", "name": "Other", "model": model,
                            "options": { "context": 8192 } }),
    )
    .await;
    assert!(!error, "{created}");

    // Options merge key by key; null removes one.
    let (error, updated) = mcp_tool(
        &mcp,
        "update_config",
        serde_json::json!({ "id": "other", "favorite": true,
                            "options": { "context": null, "temperature": 0.5 } }),
    )
    .await;
    assert!(!error, "{updated}");
    assert_eq!(
        updated["options"],
        serde_json::json!({ "temperature": 0.5 })
    );
    assert_eq!(updated["favorite"], true);
    assert_eq!(updated["name"], "Other");

    // Bad input comes back from the server as a tool error.
    let (error, message) = mcp_tool(
        &mcp,
        "update_config",
        serde_json::json!({ "id": "other", "options": { "parallel": "lots" } }),
    )
    .await;
    assert!(error, "invalid option accepted: {message}");

    // Access and executable settings are refused; ordinary ones change.
    let (error, message) =
        mcp_tool(&mcp, "update_settings", serde_json::json!({ "server": {} })).await;
    assert!(error, "{message}");
    let (error, message) = mcp_tool(
        &mcp,
        "update_settings",
        serde_json::json!({ "ares": { "releases": { "repository": "someone/else" } } }),
    )
    .await;
    assert!(
        error && message.to_string().contains("/ares/releases"),
        "{message}"
    );
    let (error, changed) = mcp_tool(
        &mcp,
        "update_settings",
        serde_json::json!({ "ui": { "density": "compact" } }),
    )
    .await;
    assert!(!error, "{changed}");
    assert_eq!(store.snapshot().ui.density, "compact");
    assert_eq!(
        store.snapshot().ares.releases.repository,
        easy_ares::store::ARES_REPOSITORY,
        "a refused change leaked through"
    );

    let (error, options) = mcp_tool(
        &mcp,
        "list_options",
        serde_json::json!({ "include_advanced": false }),
    )
    .await;
    assert!(!error, "{options}");
    let options = options["options"].as_array().unwrap();
    assert!(options.iter().any(|o| o["key"] == "context"));
    assert!(
        options
            .iter()
            .all(|o| o["advanced"] == false && o["scope"] != "server" && o.get("help").is_none())
    );

    // Apply waits for the operation and installs the new configuration.
    let (error, applied) =
        mcp_tool(&mcp, "apply", serde_json::json!({ "config_id": "other" })).await;
    assert!(!error, "{applied}");
    assert_eq!(applied["status"], "done", "{applied}");
    let (_, listed) = mcp_tool(&mcp, "list_configs", serde_json::json!({})).await;
    let other = listed["configs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "other")
        .cloned()
        .unwrap();
    assert_eq!(other["applied"], true, "{listed}");
    assert_eq!(listed["active"], "other");
    assert!(read(&store.paths.preset).contains("[other]"));

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_stdio_binary_answers_a_client_session() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let (store, home) = fake_store(false);
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state).await;

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_easy-ares"))
        .args(["--home", &home.to_string_lossy(), "mcp", "--url", &base])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn easy-ares mcp");
    let mut stdin = child.stdin.take().unwrap();
    let session = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"e2e","version":"0"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_configs","arguments":{}}}"#,
        "not json",
    ];
    for line in session {
        stdin.write_all(line.as_bytes()).await.unwrap();
        stdin.write_all(b"\n").await.unwrap();
    }
    drop(stdin);

    let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut replies = std::collections::BTreeMap::new();
    let read_all = async {
        while let Some(line) = lines.next_line().await.unwrap() {
            let reply: serde_json::Value =
                serde_json::from_str(&line).expect("stdout is JSON-RPC only");
            replies.insert(reply["id"].to_string(), reply);
        }
    };
    tokio::time::timeout(Duration::from_secs(15), read_all)
        .await
        .expect("mcp exits when stdin closes");
    assert!(child.wait().await.unwrap().success());

    assert_eq!(replies.len(), 4, "{replies:?}");
    assert_eq!(replies["1"]["result"]["serverInfo"]["name"], "easy-ares");
    let tools = replies["2"]["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "apply"));
    assert_eq!(replies["3"]["result"]["isError"], false);
    assert!(
        replies["3"]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("test-model")
    );
    assert_eq!(replies["null"]["error"]["code"], -32700);

    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// Starts switching to build `id` and waits for the operation.
async fn switch_build(client: &reqwest::Client, base: &str, id: &str) -> serde_json::Value {
    let started: serde_json::Value = client
        .post(format!("{base}/_easy/api/v1/ares/builds/{id}/activate"))
        .header("X-Easy-Ares-Request", "1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let op = started["operation_id"].as_str().unwrap().to_owned();
    for _ in 0..200 {
        let operation: serde_json::Value = client
            .get(format!("{base}/_easy/api/v1/operations/{op}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if operation["status"] != "running" {
            return operation;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("switching to {id} did not finish");
}

#[tokio::test(flavor = "multi_thread")]
async fn ares_runs_a_stored_build_and_switches_without_rollback() {
    let (store, home) = fake_store(true);
    let program = fake_variant(&home, "first");
    store_build(&store, &program);
    store
        .update(|data| {
            data.applied = Some(Applied {
                at: now_secs(),
                preset_hash: String::new(),
                configs: data.configs.clone(),
            });
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let builds = || async {
        client
            .get(format!("{base}/_easy/api/v1/ares/builds"))
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };
    let exe = |state: &AppState| {
        let pid = state.supervisor.state().pid.expect("Ares runs");
        std::fs::read_link(format!("/proc/{pid}/exe")).unwrap()
    };

    // Ares runs the copy in the build store.
    state.supervisor.start().await.expect("start fake Ares");
    let first = state.builds.active_id().expect("a build is stored");
    assert_eq!(exe(&state), state.builds.binary_path(&first));

    // A load followed by a requested stop proves the build.
    let loaded = client
        .post(format!("{base}/_easy/api/v1/configs/test-model/load"))
        .header("X-Easy-Ares-Request", "1")
        .send()
        .await
        .unwrap();
    assert!(loaded.status().is_success());
    wait_for("the stats loop to see the load", 10, || {
        state.builds.run_loaded() == vec!["test-model".to_string()]
    })
    .await;
    state.supervisor.stop().await.unwrap();
    assert!(state.builds.get(&first).unwrap().proven_at.is_some());
    assert_eq!(state.builds.last_good("test-model"), Some(first.clone()));

    // A new build changes nothing that runs: it is stored, not switched to.
    let second = new_build(&state, &fake_variant(&home, "second")).await;
    assert_ne!(second, first);
    let list = builds().await;
    assert!(list.get("source").is_none(), "{list}");
    assert_eq!(list["active"], first.as_str(), "{list}");
    state.supervisor.start().await.unwrap();
    assert_eq!(exe(&state), state.builds.binary_path(&first));

    // Switching restarts Ares on it.
    let done = switch_build(&client, &base, &second).await;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(state.builds.active_id(), Some(second.clone()));
    assert_eq!(exe(&state), state.builds.binary_path(&second));
    assert_eq!(state.builds.previous_id(), Some(first.clone()));

    // A build that fails to start stays selected: nothing is rolled back.
    let broken = new_build(&state, &fake_variant(&home, "broken")).await;
    let failed = switch_build(&client, &base, &broken).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let error = failed["error"].as_str().unwrap();
    assert!(
        error.contains("stays selected") && error.contains(&second),
        "{error}"
    );
    assert_eq!(state.builds.active_id(), Some(broken.clone()));
    assert!(broken != first && broken != second);
    assert!(state.supervisor.state().pid.is_none());

    // Switching back is one step.
    let back = switch_build(&client, &base, &second).await;
    assert_eq!(back["status"], "done", "{back}");
    assert_eq!(exe(&state), state.builds.binary_path(&second));

    // A disabled build is not offered; the running one cannot be disabled
    // or deleted; one a configuration last worked on needs force.
    let edit = |id: String, enabled: bool| {
        client
            .put(format!("{base}/_easy/api/v1/ares/builds/{id}"))
            .header("X-Easy-Ares-Request", "1")
            .json(&serde_json::json!({ "enabled": enabled }))
            .send()
    };
    assert_eq!(edit(second.clone(), false).await.unwrap().status(), 409);
    assert!(
        edit(broken.clone(), false)
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let refused = switch_build(&client, &base, &broken).await;
    assert!(
        refused["error"].as_str().unwrap().contains("disabled"),
        "{refused}"
    );
    let delete = |id: &str, force: bool| {
        client
            .delete(format!(
                "{base}/_easy/api/v1/ares/builds/{id}{}",
                if force { "?force=true" } else { "" }
            ))
            .header("X-Easy-Ares-Request", "1")
            .send()
    };
    assert_eq!(delete(&second, true).await.unwrap().status(), 409);
    // The model loads at startup, so it last worked on the second build;
    // the first is no longer needed.
    assert_eq!(state.builds.last_good("test-model"), Some(second.clone()));
    let list = builds().await;
    let row = |id: &str| {
        list["builds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(row(&second)["needed_by"], serde_json::json!(["test-model"]));
    assert_eq!(row(&broken)["crashes"], 1);
    assert!(delete(&first, false).await.unwrap().status().is_success());
    assert!(!state.builds.binary_path(&first).exists());

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// Starts an apply and waits for it.
async fn apply_all(client: &reqwest::Client, base: &str) -> serde_json::Value {
    let started: serde_json::Value = client
        .post(format!("{base}/_easy/api/v1/apply"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    wait_operation(client, base, started["operation_id"].as_str().unwrap()).await
}

async fn wait_operation(client: &reqwest::Client, base: &str, id: &str) -> serde_json::Value {
    for _ in 0..600 {
        let operation: serde_json::Value = client
            .get(format!("{base}/_easy/api/v1/operations/{id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if operation["status"] != "running" {
            return operation;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("operation {id} did not finish");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_configuration_runs_on_its_own_build() {
    let (store, home) = fake_store(true);
    store_build(&store, &fake_variant(&home, "first"));
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let exe = |state: &AppState| {
        let pid = state.supervisor.state().pid.expect("Ares runs");
        std::fs::read_link(format!("/proc/{pid}/exe")).unwrap()
    };
    let model = home.join("model.gguf").to_string_lossy().into_owned();
    let post = |path: String, body: serde_json::Value| {
        client
            .post(format!("{base}/_easy/api/v1{path}"))
            .header("X-Easy-Ares-Request", "1")
            .json(&body)
            .send()
    };
    let preset = || std::fs::read_to_string(&store.paths.preset).unwrap();

    state.supervisor.start().await.expect("start fake Ares");
    let first = state.builds.active_id().expect("a build is stored");

    // A new configuration stays on the build it was made on, unless it is
    // told to follow Settings.
    let made: serde_json::Value = post(
        "/configs".into(),
        serde_json::json!({ "id": "on-first", "name": "On first", "model": model }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(made["ares_build"], first.as_str(), "{made}");
    let follows = post(
        "/configs".into(),
        serde_json::json!({ "id": "follows", "name": "Follows", "model": model, "ares_build": "" }),
    )
    .await
    .unwrap();
    assert!(follows.status().is_success());
    // Only a kept build can be chosen.
    let unknown = post(
        "/configs".into(),
        serde_json::json!({ "id": "nowhere", "name": "Nowhere", "model": model, "ares_build": "000000000000" }),
    )
    .await
    .unwrap();
    assert_eq!(unknown.status(), 400);
    let applied = apply_all(&client, &base).await;
    assert_eq!(applied["status"], "done", "{applied}");

    // A new build in Settings: what follows moves to it, the pinned
    // configuration leaves the preset.
    let second = new_build(&state, &fake_variant(&home, "second")).await;
    let done = switch_build(&client, &base, &second).await;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(state.builds.active_id(), Some(second.clone()));
    assert_ne!(second, first);
    assert_eq!(exe(&state), state.builds.binary_path(&second));
    assert!(preset().contains("[follows]") && !preset().contains("[on-first]"));

    // It cannot be loaded on the other build; activating it restarts Ares
    // on its own build, with only what runs there.
    let load = post("/configs/on-first/load".into(), serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(load.status(), 409);
    assert!(load.text().await.unwrap().contains("activate it"));
    let activated: serde_json::Value =
        post("/configs/on-first/activate".into(), serde_json::json!({}))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    assert_eq!(activated["restarted"], true, "{activated}");
    assert_eq!(exe(&state), state.builds.binary_path(&first));
    assert!(preset().contains("[on-first]") && !preset().contains("[follows]"));
    // A second apply changes nothing while it stays active.
    let again = apply_all(&client, &base).await;
    assert!(
        again["message"].as_str().unwrap().contains("unchanged"),
        "{again}"
    );
    assert_eq!(exe(&state), state.builds.binary_path(&first));

    // Back to one that follows Settings: Ares goes back to that build.
    let back: serde_json::Value = post("/configs/follows/activate".into(), serde_json::json!({}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(back["restarted"], true, "{back}");
    assert_eq!(exe(&state), state.builds.binary_path(&second));

    // A build a configuration runs on is kept and cannot be deleted.
    let delete = client
        .delete(format!(
            "{base}/_easy/api/v1/ares/builds/{first}?force=true"
        ))
        .header("X-Easy-Ares-Request", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(delete.status(), 409);
    assert!(delete.text().await.unwrap().contains("on-first"));

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

fn applied_store() -> (Arc<Store>, std::path::PathBuf) {
    let (store, home) = fake_store(true);
    store
        .update(|data| {
            data.applied = Some(Applied {
                at: now_secs(),
                preset_hash: String::new(),
                configs: data.configs.clone(),
            });
            Ok(())
        })
        .unwrap();
    (store, home)
}

#[tokio::test(flavor = "multi_thread")]
async fn undoing_an_apply_goes_back_to_the_build_that_ran_it() {
    let (store, home) = applied_store();
    store_build(&store, &fake_variant(&home, "one"));
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let mcp = easy_ares::mcp::McpServer::new(easy_ares::mcp::Target {
        base: base.clone(),
        token: None,
    });
    state.supervisor.start().await.expect("start fake Ares");
    let first = state.builds.active_id().unwrap();

    // An apply on the first build, then a switch to a second one.
    store
        .update(|data| {
            data.configs[0]
                .options
                .insert("context".into(), serde_json::json!(16384));
            Ok(())
        })
        .unwrap();
    let (error, applied) = mcp_tool(&mcp, "apply", serde_json::json!({})).await;
    assert!(!error, "{applied}");
    let second = new_build(&state, &fake_variant(&home, "two")).await;
    let done = switch_build(&client, &base, &second).await;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(state.builds.active_id(), Some(second.clone()));
    assert_ne!(first, second);

    // Undoing the apply restarts Ares on the first build again.
    let (error, undone) = mcp_tool(&mcp, "undo_apply", serde_json::json!({})).await;
    assert!(!error, "{undone}");
    assert_eq!(state.builds.active_id(), Some(first.clone()), "{undone}");
    assert!(
        undone["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&first),
        "{undone}"
    );
    let pid = state.supervisor.state().pid.unwrap();
    assert_eq!(
        std::fs::read_link(format!("/proc/{pid}/exe")).unwrap(),
        state.builds.binary_path(&first)
    );

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// Applies `test-model` as the setup does: the operation ends once the model
/// is loaded.
async fn set_up(client: &reqwest::Client, base: &str) -> serde_json::Value {
    let started: serde_json::Value = client
        .post(format!("{base}/_easy/api/v1/apply"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "config_id": "test-model", "fit": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    wait_operation(client, base, started["operation_id"].as_str().unwrap()).await
}

/// One click: the setup is done only once the model is loaded, and a context
/// Ares has no room for is shortened to what it says it holds, as a revision
/// that can be undone.
#[tokio::test(flavor = "multi_thread")]
async fn a_setup_shortens_a_context_ares_has_no_room_for() {
    let (store, home) = fake_store(true);
    let set = |context: u64| {
        store
            .update(|data| {
                let options = &mut data.configs[0].options;
                options.insert("context".into(), context.into());
                options.insert("max-tokens".into(), 600_000.into());
                Ok(())
            })
            .unwrap();
    };
    set(2_000_000);
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();

    let done = set_up(&client, &base).await;
    assert_eq!(done["status"], "done", "{done}");
    // The fake holds 1,048,576 tokens: a twentieth less.
    let message = done["message"].as_str().unwrap();
    assert!(
        message.contains("995,328 tokens instead of 2,000,000"),
        "{message}"
    );
    let data = store.snapshot();
    let config = data.config("test-model").unwrap();
    assert_eq!(config.options["context"], 995_328);
    assert_eq!(config.options["max-tokens"], 248_832, "a quarter of it");
    assert!(!data.pending(), "Ares runs what is saved");
    let models: serde_json::Value = client
        .get(format!("{base}/v1/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["status"]["value"], "loaded", "{models}");

    // Undo has the context asked for again.
    let undone = client
        .post(format!("{base}/_easy/api/v1/configs/test-model/undo"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert!(undone.status().is_success());
    assert_eq!(
        store.snapshot().config("test-model").unwrap().options["context"],
        2_000_000
    );

    // One that fits is left alone.
    set(65_536);
    let done = set_up(&client, &base).await;
    assert_eq!(done["message"], "The model is loaded.", "{done}");

    // A model too large in any context fails at once, saying what to do,
    // with its settings as they were.
    store
        .update(|data| {
            data.configs[0].options.insert("parallel".into(), 32.into());
            Ok(())
        })
        .unwrap();
    let failed = set_up(&client, &base).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let error = failed["error"].as_str().unwrap();
    assert!(error.contains("smaller quantization"), "{error}");
    assert!(error.contains("a plan may take 3.40 GiB"), "{error}");
    assert_eq!(
        store.snapshot().config("test-model").unwrap().options["context"],
        65_536
    );

    // Ares going down with the model twice ends it, and Ares stays stopped.
    store
        .update(|data| {
            data.configs[0].options.insert("parallel".into(), 31.into());
            Ok(())
        })
        .unwrap();
    let failed = set_up(&client, &base).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let error = failed["error"].as_str().unwrap();
    assert!(error.contains("stopped by itself 2 times"), "{error}");
    assert!(!state.supervisor.state().desired);
    assert!(state.supervisor.state().pid.is_none());

    // `fit` needs the configuration it is for.
    let refused = client
        .post(format!("{base}/_easy/api/v1/apply"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "fit": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 400);

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// A setup that fails leaves the context as it was, and says why: with every
/// shorter one refused, and when Ares goes down and is not to be restarted.
#[tokio::test(flavor = "multi_thread")]
async fn a_setup_that_fails_puts_the_context_back() {
    let (store, home) = fake_store(true);
    let set = |parallel: u64, auto_restart: bool| {
        store
            .update(|data| {
                data.ares.auto_restart = auto_restart;
                let options = &mut data.configs[0].options;
                options.insert("context".into(), 65_536.into());
                options.insert("max-tokens".into(), 40_000.into());
                options.insert("parallel".into(), parallel.into());
                Ok(())
            })
            .unwrap();
    };
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();

    set(28, true);
    let failed = set_up(&client, &base).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let error = failed["error"].as_str().unwrap();
    assert!(
        error.contains("the context it had before the setup"),
        "{error}"
    );
    let config = store.snapshot().config("test-model").unwrap().clone();
    assert_eq!(config.options["context"], 65_536);
    assert_eq!(config.options["max-tokens"], 40_000);
    let actions: Vec<String> = state
        .history
        .revisions("test-model")
        .into_iter()
        .map(|revision| revision.action)
        .collect();
    assert!(
        actions.iter().any(|a| a == "shortened to fit"),
        "{actions:?}"
    );

    // One crash is the last when Ares is not started again.
    set(31, false);
    let started = std::time::Instant::now();
    let failed = set_up(&client, &base).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let error = failed["error"].as_str().unwrap();
    assert!(error.contains("not started again after a crash"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(!state.supervisor.state().desired);

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// One setup at a time, and unloading its model ends it instead of being
/// undone by it.
#[tokio::test(flavor = "multi_thread")]
async fn unloading_the_model_ends_its_setup() {
    let (store, home) = fake_store(true);
    store
        .update(|data| {
            data.configs[0].options.insert("parallel".into(), 29.into());
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}/_easy/api/v1{path}"))
            .header("X-Easy-Ares-Request", "1")
            .json(&body)
            .send()
    };
    let fit = serde_json::json!({ "config_id": "test-model", "fit": true });

    let started: serde_json::Value = post("/apply", fit.clone())
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let operation = started["operation_id"].as_str().unwrap();
    for _ in 0..300 {
        let now: serde_json::Value = client
            .get(format!("{base}/_easy/api/v1/operations/{operation}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(now["status"], "running", "{now}");
        if now["message"] == "Loading the model" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let second = post("/apply", fit).await.unwrap();
    assert_eq!(second.status(), 409);

    let unloaded = post("/configs/test-model/unload", serde_json::json!({}))
        .await
        .unwrap();
    assert!(unloaded.status().is_success());
    let ended = wait_operation(&client, &base, operation).await;
    assert_eq!(ended["status"], "failed", "{ended}");
    assert!(
        ended["error"]
            .as_str()
            .unwrap()
            .contains("the model was unloaded"),
        "{ended}"
    );

    // Asked for while Ares still starts, it cannot be told yet: the setup
    // unloads the model as it ends.
    store
        .update(|data| {
            data.configs[0].options.remove("parallel");
            Ok(())
        })
        .unwrap();
    state.supervisor.stop().await.unwrap();
    let started: serde_json::Value = post(
        "/apply",
        serde_json::json!({ "config_id": "test-model", "fit": true }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    let unloaded = post("/configs/test-model/unload", serde_json::json!({}))
        .await
        .unwrap();
    assert!(unloaded.status().is_success());
    let operation = started["operation_id"].as_str().unwrap();
    let ended = wait_operation(&client, &base, operation).await;
    assert_eq!(ended["status"], "failed", "{ended}");
    let ares = easy_ares::ares::AresClient::from_settings(&store.snapshot());
    assert!(ares.health().await, "Ares runs");
    let status = ares.model_status("test-model").await.unwrap().0;
    assert_eq!(status, "unloaded");

    // The next setup may start.
    store
        .update(|data| {
            data.configs[0].options.remove("parallel");
            Ok(())
        })
        .unwrap();
    let done = set_up(&client, &base).await;
    assert_eq!(done["status"], "done", "{done}");

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// Undoing an apply and switching the Ares build each end a setup under way,
/// which then neither undoes them nor keeps the next setup waiting.
#[tokio::test(flavor = "multi_thread")]
async fn undoing_an_apply_or_switching_the_build_ends_a_setup() {
    let (store, home) = fake_store(true);
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let post = |path: String, body: serde_json::Value| {
        let request = client
            .post(format!("{base}/_easy/api/v1{path}"))
            .header("X-Easy-Ares-Request", "1")
            .json(&body);
        async move {
            let answer: serde_json::Value = request.send().await.unwrap().json().await.unwrap();
            answer["operation_id"]
                .as_str()
                .unwrap_or_else(|| panic!("no operation: {answer}"))
                .to_owned()
        }
    };
    let set = |key: &str, value: u64| {
        store
            .update(|data| {
                data.configs[0].options.insert(key.into(), value.into());
                Ok(())
            })
            .unwrap();
    };
    // A setup of a model that is never done loading, once it waits for it.
    let begin = || async {
        let operation = post(
            "/apply".into(),
            serde_json::json!({ "config_id": "test-model", "fit": true }),
        )
        .await;
        for _ in 0..300 {
            let now = state.operation(&operation).unwrap();
            assert_eq!(now.status, "running", "{:?}", now.error);
            if now.message == "Loading the model" {
                return operation;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the setup did not come to the loading");
    };
    let second = new_build(&state, &fake_variant(&home, "second")).await;

    // Two applies, so there is an earlier one to go back to.
    for context in [16384, 20480] {
        set("context", context);
        let applied = apply_all(&client, &base).await;
        assert_eq!(applied["status"], "done", "{applied}");
    }
    set("parallel", 29);

    let setup = begin().await;
    let history: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/applied/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = history["applied"][0]["id"].as_u64().unwrap();
    let undo = post(format!("/applied/{id}/restore"), serde_json::json!({})).await;
    let ended = wait_operation(&client, &base, &setup).await;
    assert_eq!(ended["status"], "failed", "{ended}");
    let why = ended["error"].as_str().unwrap();
    assert!(why.contains("an earlier apply was restored"), "{ended}");
    let undone = wait_operation(&client, &base, &undo).await;
    assert_eq!(undone["status"], "done", "{undone}");
    let preset = std::fs::read_to_string(&store.paths.preset).unwrap();
    assert!(!preset.contains("parallel"), "the undo stays: {preset}");

    let setup = begin().await;
    let switch = post(
        format!("/ares/builds/{second}/activate"),
        serde_json::json!({}),
    )
    .await;
    let ended = wait_operation(&client, &base, &setup).await;
    assert_eq!(ended["status"], "failed", "{ended}");
    let why = ended["error"].as_str().unwrap();
    assert!(why.contains("switched to another build"), "{ended}");
    let switched = wait_operation(&client, &base, &switch).await;
    assert_eq!(switched["status"], "done", "{switched}");
    assert_eq!(state.builds.active_id(), Some(second));

    // The next setup may start.
    store
        .update(|data| {
            data.configs[0].options.remove("parallel");
            Ok(())
        })
        .unwrap();
    let done = set_up(&client, &base).await;
    assert_eq!(done["status"], "done", "{done}");

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// Ares leaves the drafter out, without an error, when the context takes its
/// room (the fake: above 50,000 tokens), and then writes much slower. A
/// context Easy-Ares picked gives way; the user's own does not, and they are
/// told.
#[tokio::test(flavor = "multi_thread")]
async fn a_setup_keeps_the_drafter_beside_its_own_context() {
    let (store, home) = fake_store(true);
    gguf_with_mtp_block(&home.join("model.gguf"));
    let set = |recommended: u64| {
        store
            .update(|data| {
                let config = &mut data.configs[0];
                config.options.insert("context".into(), 65_536.into());
                config
                    .options
                    .insert("drafters".into(), serde_json::json!(["mtp"]));
                config.recommended = Some(easy_ares::recommend::Recommended {
                    options: [("context".to_owned(), recommended.into())].into(),
                    ..Default::default()
                });
                Ok(())
            })
            .unwrap();
    };
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let context = || store.snapshot().config("test-model").unwrap().options["context"].clone();

    set(65_536);
    let done = set_up(&client, &base).await;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(context(), 43_008, "{done}");
    assert!(
        done["message"]
            .as_str()
            .unwrap()
            .contains("leaves the drafter out"),
        "{done}"
    );

    // Far too long: no context tried brings the drafter back, so none is
    // given up for it.
    store
        .update(|data| {
            let config = &mut data.configs[0];
            config.options.insert("context".into(), 200_000.into());
            let recommended = config.recommended.as_mut().unwrap();
            recommended.options.insert("context".into(), 200_000.into());
            Ok(())
        })
        .unwrap();
    // What the user changes meanwhile stays.
    let rename = async {
        for _ in 0..600 {
            if context() != 200_000 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_ne!(context(), 200_000, "a shorter context was tried");
        store
            .update(|data| {
                data.configs[0].name = "Renamed".into();
                Ok(())
            })
            .unwrap();
    };
    let (done, ()) = tokio::join!(set_up(&client, &base), rename);
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(context(), 200_000, "{done}");
    assert_eq!(store.snapshot().configs[0].name, "Renamed");
    let message = done["message"].as_str().unwrap();
    assert!(message.contains("no room for the drafter"), "{done}");
    assert!(!message.contains("instead of"), "{done}");

    set(32_768);
    let done = set_up(&client, &base).await;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(context(), 65_536, "the user's own context stays");
    assert!(
        done["message"]
            .as_str()
            .unwrap()
            .contains("A shorter context brings it back"),
        "{done}"
    );

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moved_model_is_found_again_and_the_apply_names_the_configuration() {
    let (store, home) = applied_store();
    // The model moves into a folder of its own inside the model folders.
    let folder = home.join("models/Test");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::rename(home.join("model.gguf"), folder.join("model.gguf")).unwrap();
    store
        .update(|data| {
            data.models.directories = vec![home.join("models").to_string_lossy().into_owned()];
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let api = |path: &str| format!("{base}/_easy/api/v1{path}");

    let failed = apply_all(&client, &base).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let error = failed["error"].as_str().unwrap();
    assert!(error.contains("configuration 'test-model'"), "{error}");
    assert!(error.contains("Update paths"), "{error}");

    let moved: serde_json::Value = client
        .get(api("/configs/moved"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_path = folder.join("model.gguf").to_string_lossy().into_owned();
    assert_eq!(moved["moved"][0]["config"], "test-model", "{moved}");
    assert_eq!(moved["moved"][0]["to"], new_path.as_str(), "{moved}");

    let updated: serde_json::Value = client
        .post(api("/configs/moved"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        updated["updated"],
        serde_json::json!(["test-model"]),
        "{updated}"
    );
    assert_eq!(updated["moved"], serde_json::json!([]), "{updated}");
    assert_eq!(store.snapshot().configs[0].model, new_path);
    // Ares still has the old path: the change waits for an apply.
    assert!(store.snapshot().pending());
    let history: serde_json::Value = client
        .get(api("/configs/test-model/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        history["revisions"][0]["action"], "files moved",
        "{history}"
    );

    let applied = apply_all(&client, &base).await;
    assert_eq!(applied["status"], "done", "{applied}");
    state.supervisor.shutdown().await;
    server.abort();
}

async fn switch_build_keeping(
    client: &reqwest::Client,
    base: &str,
    id: &str,
    keep: &[&str],
) -> serde_json::Value {
    let started: serde_json::Value = client
        .post(format!("{base}/_easy/api/v1/ares/builds/{id}/activate"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "keep": keep }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let op = started["operation_id"].as_str().unwrap().to_owned();
    for _ in 0..200 {
        let operation: serde_json::Value = client
            .get(format!("{base}/_easy/api/v1/operations/{op}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if operation["status"] != "running" {
            return operation;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("switching to {id} did not finish");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_lacking_an_option_is_flagged_and_offers_a_migration_or_keep() {
    let (store, home) = fake_store(true);
    store_build(&store, &fake_variant(&home, "first"));
    store
        .update(|data| {
            data.configs[0]
                .options
                .insert("window".into(), serde_json::json!(4));
            data.applied = Some(Applied {
                at: now_secs(),
                preset_hash: String::new(),
                configs: data.configs.clone(),
            });
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let api = |path: &str| format!("{base}/_easy/api/v1{path}");
    let get = |path: String| {
        let client = client.clone();
        async move {
            client
                .get(path)
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        }
    };
    let exe = |state: &AppState| {
        let pid = state.supervisor.state().pid.expect("Ares runs");
        std::fs::read_link(format!("/proc/{pid}/exe")).unwrap()
    };

    // It loads on the build it was made on: verified there.
    state.supervisor.start().await.expect("start fake Ares");
    let first = state.builds.active_id().unwrap();
    let loaded = client
        .post(api("/configs/test-model/load"))
        .header("X-Easy-Ares-Request", "1")
        .send()
        .await
        .unwrap();
    assert!(loaded.status().is_success());
    wait_for("the stats loop to see the load", 10, || {
        state.builds.run_loaded() == vec!["test-model".to_string()]
    })
    .await;
    let compat = get(api("/configs/test-model/compat")).await;
    assert_eq!(compat["status"], "verified", "{compat}");

    // A new build without --window is flagged before any switch: the
    // configuration needs a migration.
    let new_build = new_build(&state, &fake_variant(&home, "no-window")).await;
    let report = get(api(&format!("/ares/builds/{new_build}/compat"))).await;
    assert_eq!(report["blocked"], 1, "{report}");
    assert_eq!(
        report["configs"][0]["status"], "needs-migration",
        "{report}"
    );
    assert_eq!(report["configs"][0]["moves"], true, "{report}");
    assert_eq!(report["build"], new_build.as_str(), "{report}");

    // Switching to it is refused before Ares stops.
    let refused = switch_build(&client, &base, &new_build).await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("'window'"),
        "{refused}"
    );
    assert_eq!(state.builds.active_id(), Some(first.clone()));
    assert_eq!(exe(&state), state.builds.binary_path(&first));

    // The migration, accepted, drops the option as a revision; undo puts
    // it back.
    let compat = get(api(&format!(
        "/configs/test-model/compat?build={new_build}"
    )))
    .await;
    assert_eq!(compat["migrations"][0]["key"], "window", "{compat}");
    assert_eq!(compat["migrations"][0]["kind"], "removed", "{compat}");
    let migrated: serde_json::Value = client
        .post(api("/configs/test-model/migrate"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "build": new_build, "accept": ["window"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        migrated["migrated"],
        serde_json::json!(["window"]),
        "{migrated}"
    );
    assert_eq!(migrated["compat"]["status"], "compatible", "{migrated}");
    assert!(!store.snapshot().configs[0].options.contains_key("window"));
    let history = get(api("/configs/test-model/history")).await;
    assert_eq!(history["revisions"][0]["action"], "migrated", "{history}");
    let undone = client
        .post(api("/configs/test-model/undo"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert!(undone.status().is_success());
    assert!(store.snapshot().configs[0].options.contains_key("window"));

    // Or the switch keeps it on the build it runs on, as its own build: the
    // new build is selected and Ares stays where the configuration works.
    let kept = switch_build_keeping(&client, &base, &new_build, &["test-model"]).await;
    assert_eq!(kept["status"], "done", "{kept}");
    assert_eq!(store.snapshot().configs[0].ares_build, first);
    assert_eq!(state.builds.active_id(), Some(new_build));
    assert_eq!(exe(&state), state.builds.binary_path(&first));
    let history = get(api("/configs/test-model/history")).await;
    assert_eq!(
        history["revisions"][0]["action"], "kept on build",
        "{history}"
    );

    state.supervisor.shutdown().await;
    server.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_refused_for_want_of_room_is_tried_again() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // A stand-in Ares: the first request is refused as Ares 192928b did
    // while VRAM had not come back, the next is answered.
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let ares = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move || {
            let seen = seen.clone();
            async move {
                if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                    (
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        r#"{"error":{"message":"the model 'test-model' could not be loaded: --context 8192: the devices hold about 0 tokens of context","code":"model_load_failed"}}"#,
                    )
                } else {
                    (axum::http::StatusCode::OK, r#"{"choices":[]}"#)
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ares_addr = listener.local_addr().unwrap();
    let ares_server = tokio::spawn(async move {
        axum::serve(listener, ares).await.unwrap();
    });
    let (store, _home) = fake_store(true);
    store
        .update(|data| {
            data.ares.internal_listen = ares_addr.to_string();
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let started = std::time::Instant::now();
    let response = http_client()
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({ "model": "test-model", "messages": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(started.elapsed() >= Duration::from_secs(10));
    let logs = state.supervisor.logs(20);
    assert!(
        logs.iter().any(|l| l.line.contains("for want of room")),
        "{logs:?}"
    );
    server.abort();
    ares_server.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_without_an_idle_time_keeps_the_saved_one() {
    let (store, home) = fake_store(true);
    store
        .update(|data| {
            data.configs[0].idle_unload = "never".into();
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let model = home.join("model.gguf").to_string_lossy().into_owned();
    let saved = client
        .put(format!("{base}/_easy/api/v1/configs/test-model"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({
            "id": "test-model", "name": "Test model", "model": model, "favorite": true,
            "options": { "context": 4096 }
        }))
        .send()
        .await
        .unwrap();
    assert!(saved.status().is_success());
    assert_eq!(store.snapshot().configs[0].idle_unload, "never");
    // A new configuration without one gets ten minutes.
    let created = client
        .post(format!("{base}/_easy/api/v1/configs"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "id": "fresh", "name": "Fresh", "model": model }))
        .send()
        .await
        .unwrap();
    assert!(
        created.status().is_success(),
        "{}",
        created.text().await.unwrap()
    );
    assert_eq!(store.snapshot().config("fresh").unwrap().idle_unload, "10m");
    server.abort();
}

/// Ares asked to stop finishes its answer first, which can take many minutes:
/// Easy-Ares closing in a test run must not leave it behind, nor start the
/// supervised Ares again.
#[tokio::test(flavor = "multi_thread")]
async fn closing_easy_ares_ends_a_test_run_and_its_ares() {
    let (store, home) = applied_store();
    store
        .update(|data| {
            data.configs[0].options.insert("parallel".into(), 30.into());
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    state.supervisor.start().await.expect("start fake Ares");
    let started: serde_json::Value = http_client()
        .post(format!("{base}/_easy/api/v1/tests"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({
            "config_ids": ["test-model"], "allow_downtime": true, "kind": "custom",
            "questions": ["Say hi."],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = started["run_id"].as_str().expect("run id").to_owned();
    let mut pid = None;
    for _ in 0..1200 {
        pid = state.stats.side_pid();
        let run = state.tests.run(&id).unwrap();
        if pid.is_some() && run.results[0].status == "testing" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pid = pid.unwrap_or_else(|| panic!("no test Ares: {:?}", state.tests.run(&id)));

    let closing = std::time::Instant::now();
    state.shutdown();
    tokio::join!(state.tests.shutdown(&state), state.supervisor.shutdown());
    assert!(closing.elapsed() < Duration::from_secs(15));
    let run = state.tests.run(&id).unwrap();
    assert_eq!(run.status, "cancelled", "{:?}", run.error);
    assert!(run.restore.unwrap().contains("was closed"));
    assert!(state.supervisor.state().pid.is_none(), "Ares stays stopped");
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "the test Ares is gone"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// Waits for a test run to finish and returns it.
async fn test_run(client: &reqwest::Client, base: &str, id: &str) -> serde_json::Value {
    for _ in 0..600 {
        let run: serde_json::Value = client
            .get(format!("{base}/_easy/api/v1/tests/{id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if run["status"] != "running" {
            return run;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("test run {id} did not finish");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_run_measures_configurations_keeps_them_and_compares() {
    let (store, home) = applied_store();
    let model = home.join("model.gguf").to_string_lossy().into_owned();
    store
        .update(|data| {
            let mut serving = data.configs[0].clone();
            serving
                .options
                .insert("context".into(), serde_json::json!(16384));
            serving
                .options
                .insert("parallel".into(), serde_json::json!(2));
            data.configs[0] = serving;
            let mut too_big = Config {
                id: "too-big".into(),
                name: "Too big".into(),
                model: model.clone(),
                created_at: now_secs(),
                updated_at: now_secs(),
                ..Config::default()
            };
            too_big
                .options
                .insert("context".into(), serde_json::json!(2_000_000));
            data.configs.push(too_big);
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    state.supervisor.start().await.expect("start fake Ares");
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}/_easy/api/v1/{path}"))
            .header("X-Easy-Ares-Request", "1")
            .json(&body)
            .send()
    };

    // Downtime must be confirmed, and every configuration must exist.
    let refused = post("tests", serde_json::json!({ "config_ids": ["test-model"] }))
        .await
        .unwrap();
    assert_eq!(refused.status(), 400);
    let refused = post(
        "tests",
        serde_json::json!({ "config_ids": ["nope"], "allow_downtime": true }),
    )
    .await
    .unwrap();
    assert_eq!(refused.status(), 400);
    assert!(refused.text().await.unwrap().contains("'nope'"));

    // With an API key, which the test Ares gets in a key file of its own.
    store
        .update(|data| {
            data.server.api_key = "run-key".into();
            Ok(())
        })
        .unwrap();

    // A custom run of all four tests: one configuration that loads and one
    // that does not fit.
    let started: serde_json::Value = post(
        "tests",
        serde_json::json!({
            "config_ids": ["test-model", "too-big"],
            "allow_downtime": true,
            "name": "first",
            "kind": "custom",
            "prompt_sizes": [2048, 4096, 1048576],
            "repeats": 2,
            "recall_sizes": [2048, 1048576],
            "recall_depths": [0, 50, 100],
            "questions": ["Say hi."],
            "sampling": { "mode": "config" },
        }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    let id = started["run_id"].as_str().expect("run id").to_owned();

    // While it runs, clients get 503 and no other run starts and Ares cannot
    // be restarted.
    let busy = client
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth("run-key")
        .json(&serde_json::json!({ "model": "test-model", "messages": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(busy.status(), 503);
    let second = post(
        "tests",
        serde_json::json!({ "config_ids": ["test-model"], "allow_downtime": true }),
    )
    .await
    .unwrap();
    assert_eq!(second.status(), 409);
    let restart = post("ares/restart", serde_json::json!({})).await.unwrap();
    assert_eq!(restart.status(), 409);

    let run = test_run(&client, &base, &id).await;
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["plan"]["kind"], "custom");
    // No keys stay behind: not from this run, nor from a run that Easy-Ares
    // stopped in the middle of (its folder stays), once Easy-Ares opens.
    let run_dir = store.paths.state_dir.join("tests").join(&id);
    let keys = easy_ares::preset::api_key_file(&run_dir.join("preset.ini"));
    assert!(!keys.exists(), "{} was left behind", keys.display());
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::write(&keys, "old-key\n").unwrap();
    let _ = easy_ares::testbench::TestBench::open(&store.paths.state_dir);
    assert!(!keys.exists());
    std::fs::remove_dir_all(&run_dir).unwrap();
    assert!(run["hardware_fingerprint"].is_string());
    let good = &run["results"][0];
    assert_eq!(good["status"], "done", "{good}");
    assert!(good["load_seconds"].as_f64().is_some());
    assert!(
        good["preset"].as_str().unwrap().contains("[test-model]"),
        "{good}"
    );
    assert!(good["build"]["sha256"].is_string(), "{good}");
    assert_eq!(good["config"]["options"]["parallel"], 2);
    // Two sizes measured, the third left out with the reason.
    let speed = good["speed"].as_array().unwrap();
    assert_eq!(speed.len(), 2, "{good}");
    assert_eq!(speed[0]["target"], 2048);
    // The prompt read once: the cold reply, the warm turn and one more.
    let kinds: Vec<&str> = speed[0]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["cold", "warm", "again"], "{good}");
    assert_eq!(speed[0]["median"][0]["decode_tps"], 40.0);
    let prompt = speed[1]["median"][0]["prompt_tokens"].as_u64().unwrap();
    assert!((3970..=4220).contains(&prompt), "{prompt}");
    // The 4K prompt read on top of the 2K one: only the new part is read,
    // and the time to read it whole is the two steps (the fake reads a
    // token a millisecond).
    assert!(speed[1]["grown_from"].as_u64().is_some(), "{good}");
    let cold = &speed[1]["runs"][0];
    assert!(cold["cached_tokens"].as_u64().unwrap() > 1500, "{cold}");
    let read = speed[1]["median"][0]["prompt_seconds"].as_f64().unwrap();
    let whole = prompt as f64 / 1000.0;
    assert!(
        (read - whole).abs() < whole * 0.1,
        "{read} for {prompt} tokens"
    );
    let notes = good["notes"].to_string();
    assert!(notes.contains("1048576 tokens left out"), "{notes}");
    // Two requests at once.
    assert_eq!(good["concurrent"]["requests"], 2, "{good}");
    assert_eq!(good["concurrent"]["completed"], 2, "{good}");
    // Every fact found (the fake reads back the vault asked for), at 2K and
    // at the longest prompt the 16K context holds, in place of 1M; the
    // prompt read once per size, the other questions from the cache.
    let recall = good["recall"].as_array().unwrap();
    assert_eq!(recall.len(), 6, "{good}");
    assert!(recall.iter().all(|r| r["found"] == true), "{good}");
    assert_eq!(recall[1]["depth"], 50);
    assert_ne!(recall[0]["expected"], recall[1]["expected"]);
    assert!(
        recall[1]["cached_tokens"].as_u64().unwrap() > 1500,
        "{good}"
    );
    assert_eq!(recall[3]["target"], 1048576);
    assert_eq!(recall[3]["longest"], true);
    assert!(
        (13000..=14100).contains(&recall[3]["prompt_tokens"].as_u64().unwrap()),
        "{good}"
    );
    assert!(
        notes.contains("recall at 1048576 tokens tested at"),
        "{notes}"
    );
    // The answers kept.
    assert_eq!(good["answers"][0]["question"], "Say hi.");
    assert_eq!(good["answers"][0]["reply"], "hello from fake ares");
    let bad = &run["results"][1];
    assert_eq!(bad["status"], "failed", "{bad}");
    assert!(
        bad["error"].as_str().unwrap().contains("hold about"),
        "{bad}"
    );
    assert!(!bad["log_tail"].as_array().unwrap().is_empty());

    // Ares is back, and nothing temporary was left.
    assert!(state.supervisor.state().pid.is_some());
    assert!(!state.maintenance.busy());
    assert!(!home.join("state/tests").join(&id).exists());

    // The run is kept on disk and read again by a new Easy-Ares.
    let reopened = easy_ares::testbench::TestBench::open(&home.join("state"));
    let kept = reopened.run(&id).expect("run kept");
    assert_eq!(kept.results[0].speed.len(), 2);

    // A standard run with only the answer test.
    let started: serde_json::Value = post(
        "tests",
        serde_json::json!({
            "config_ids": ["test-model"], "allow_downtime": true,
            "tests": { "answers": true },
        }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    let second = started["run_id"].as_str().unwrap().to_owned();
    let run = test_run(&client, &base, &second).await;
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["plan"]["version"], "standard-v2");
    let only = &run["results"][0];
    assert!(only["speed"].as_array().unwrap().is_empty(), "{only}");
    assert!(only["recall"].as_array().unwrap().is_empty(), "{only}");
    assert_eq!(only["answers"].as_array().unwrap().len(), 4, "{only}");

    // The coding challenge alone, twice: the HTML file kept whole, the room
    // limited to what the 16K context holds, and the user's verdict kept.
    // The configuration's own thinking budget is smaller than the test's.
    store
        .update(|data| {
            data.configs[0]
                .options
                .insert("reasoning-budget-tokens".into(), serde_json::json!(4096));
            Ok(())
        })
        .unwrap();
    let started: serde_json::Value = post(
        "tests",
        serde_json::json!({
            "config_ids": ["test-model"], "allow_downtime": true, "kind": "custom",
            "tests": { "challenge": true }, "challenge_attempts": 2,
        }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    let coding = started["run_id"].as_str().unwrap().to_owned();
    let run = test_run(&client, &base, &coding).await;
    let attempts = run["results"][0]["challenge"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{run}");
    assert!(
        attempts[0]["html"]
            .as_str()
            .unwrap()
            .starts_with("<!DOCTYPE html>")
    );
    assert_eq!(attempts[0]["complete"], true);
    assert_eq!(attempts[0]["version"], "rube-goldberg-v2");
    assert_eq!(attempts[1]["room"], 15360);
    // The room less 8,192 tokens for the file would allow 7,168 tokens of
    // thinking; the configuration's own 4,096 holds.
    assert_eq!(attempts[0]["thinking_budget"], 4096);
    assert!(
        run["results"][0]["notes"]
            .to_string()
            .contains("limited to 15360")
    );
    let judge = |attempt: u32, body: serde_json::Value| {
        client
            .put(format!(
                "{base}/_easy/api/v1/tests/{coding}/challenge/test-model/{attempt}"
            ))
            .header("X-Easy-Ares-Request", "1")
            .json(&body)
            .send()
    };
    assert_eq!(
        judge(1, serde_json::json!({ "score": 7 }))
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        judge(9, serde_json::json!({ "score": 3 }))
            .await
            .unwrap()
            .status(),
        404
    );
    let judged = judge(
        1,
        serde_json::json!({ "score": 4, "works": { "seesaw": true, "trapdoor": false }, "note": "no finale" }),
    )
    .await
    .unwrap();
    assert!(judged.status().is_success());
    assert!(
        judge(2, serde_json::json!({ "score": 2 }))
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let compared: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/tests/compare?runs={coding}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(compared["rows"][0]["challenge_score"], 3.0, "{compared}");
    assert_eq!(compared["rows"][0]["challenge_attempts"], 2);
    let kept = easy_ares::testbench::TestBench::open(&home.join("state"));
    let verdict = kept.run(&coding).unwrap().results[0].challenge[0]
        .verdict
        .clone()
        .unwrap();
    assert_eq!(verdict.note, "no finale");

    // Compare both: rows, what differs, and that the plans were unlike.
    let compared: serde_json::Value = client
        .get(format!(
            "{base}/_easy/api/v1/tests/compare?runs={id},{second}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rows = compared["rows"].as_array().unwrap();
    // first: 2 sizes of test-model + too-big's load; second: its load.
    assert_eq!(rows.len(), 4, "{compared}");
    assert_eq!(rows[0]["writing_tps"], 40.0);
    assert_eq!(rows[0]["recall_found"], 6);
    let warnings = compared["warnings"].to_string();
    assert!(warnings.contains("different plans"), "{warnings}");
    assert!(warnings.contains("sampled differently"), "{warnings}");
    let differs = compared["differences"]["rows"].to_string();
    assert!(differs.contains("\"context\""), "{differs}");
    let csv = client
        .get(format!(
            "{base}/_easy/api/v1/tests/compare?runs={id}&format=csv"
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(csv.starts_with("run_id,run_name"), "{csv}");
    assert_eq!(csv.lines().count(), 4, "{csv}");

    // Rename, then delete.
    let renamed = client
        .patch(format!("{base}/_easy/api/v1/tests/{id}"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "name": "renamed", "notes": "with MTP" }))
        .send()
        .await
        .unwrap();
    assert!(renamed.status().is_success());
    let list: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/tests"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list["runs"].to_string().contains("renamed"), "{list}");
    assert_eq!(list["standard"]["version"], "standard-v2");
    let deleted = client
        .delete(format!("{base}/_easy/api/v1/tests/{id}"))
        .header("X-Easy-Ares-Request", "1")
        .send()
        .await
        .unwrap();
    assert!(deleted.status().is_success());
    let gone = client
        .get(format!("{base}/_easy/api/v1/tests/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 404);
    assert!(!home.join("state/tests").join(format!("{id}.json")).exists());

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// A stand-in for GitHub's release API: a release list, the files it names,
/// and a file that never finishes downloading.
#[derive(Clone, Default)]
struct FakeGithub {
    releases: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    files: Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>>,
}

impl FakeGithub {
    async fn serve(&self) -> (String, tokio::task::JoinHandle<()>) {
        use axum::extract::{Path as UrlPath, State as Shared};
        use axum::response::IntoResponse;
        async fn list(Shared(hub): Shared<FakeGithub>) -> axum::Json<serde_json::Value> {
            axum::Json(serde_json::Value::Array(
                hub.releases.lock().unwrap().clone(),
            ))
        }
        async fn file(
            Shared(hub): Shared<FakeGithub>,
            UrlPath(name): UrlPath<String>,
        ) -> axum::response::Response {
            match hub.files.lock().unwrap().get(&name) {
                Some(bytes) => bytes.clone().into_response(),
                None => axum::http::StatusCode::NOT_FOUND.into_response(),
            }
        }
        // The draft vocabularies in the source at a tag: the files named
        // `<tag>-vocab-<name>`.
        async fn contents(
            Shared(hub): Shared<FakeGithub>,
            headers: axum::http::HeaderMap,
            axum::extract::Query(query): axum::extract::Query<
                std::collections::HashMap<String, String>,
            >,
        ) -> axum::response::Response {
            let host = headers["host"].to_str().unwrap();
            let prefix = format!("{}-vocab-", query["ref"]);
            let files = hub.files.lock().unwrap();
            let found: Vec<serde_json::Value> = files
                .iter()
                .filter_map(|(key, bytes)| Some((key, key.strip_prefix(&prefix)?, bytes)))
                .map(|(key, name, bytes)| {
                    serde_json::json!({
                        "name": name,
                        "type": "file",
                        "size": bytes.len(),
                        "download_url": format!("http://{host}/files/{key}"),
                    })
                })
                .collect();
            if found.is_empty() {
                return axum::http::StatusCode::NOT_FOUND.into_response();
            }
            axum::Json(found).into_response()
        }
        // Headers, one chunk, and then nothing: a download under way.
        async fn slow() -> axum::response::Response {
            let stream = futures_util::stream::unfold(0u8, |n| async move {
                if n > 0 {
                    std::future::pending::<()>().await;
                }
                Some((
                    Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"partial")),
                    n + 1,
                ))
            });
            axum::body::Body::from_stream(stream).into_response()
        }
        let app = axum::Router::new()
            .route("/repos/prometheion/ares/releases", axum::routing::get(list))
            .route(
                "/repos/prometheion/ares/contents/docs/user/draft-vocab",
                axum::routing::get(contents),
            )
            .route("/files/slow", axum::routing::get(slow))
            .route("/files/{name}", axum::routing::get(file))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base, server)
    }

    /// A release whose one asset is `bytes`, listed with `digest` (its own
    /// SHA-256 when None).
    fn release(
        &self,
        base: &str,
        tag: &str,
        published: &str,
        asset: &str,
        bytes: Vec<u8>,
        digest: Option<String>,
    ) {
        use sha2::Digest;
        let sum: String = sha2::Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let key = format!("{tag}-{asset}");
        self.files
            .lock()
            .unwrap()
            .insert(key.clone(), bytes.clone());
        self.releases.lock().unwrap().push(serde_json::json!({
            "tag_name": tag,
            "name": format!("Ares {tag}"),
            "published_at": published,
            "prerelease": false,
            "draft": false,
            "assets": [{
                "name": asset,
                "browser_download_url": format!("{base}/files/{key}"),
                "size": bytes.len(),
                "digest": format!("sha256:{}", digest.unwrap_or(sum)),
            }],
        }));
    }
}

/// A release archive as Ares' release workflow packs it: the folder
/// `ares-linux-<arch>/` with `ares` and its licences. `ares` is a script that
/// hands its arguments to the fake Ares (the tag makes each a build of its
/// own).
fn release_archive(tag: &str) -> Vec<u8> {
    let script = format!(
        "#!/bin/sh\n# Ares {tag}\nexec {:?} \"$@\"\n",
        env!("CARGO_BIN_EXE_fake-ares")
    );
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut archive = tar::Builder::new(gz);
    for (name, body, mode) in [
        ("LICENSE", "licence\n", 0o644),
        ("THIRD-PARTY-NOTICES", "notices\n", 0o644),
        ("ares", script.as_str(), 0o755),
    ] {
        let path = format!("ares-linux-{}/{name}", std::env::consts::ARCH);
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(mode);
        header.set_cksum();
        archive
            .append_data(&mut header, path, body.as_bytes())
            .unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}

async fn release_job(
    client: &reqwest::Client,
    base: &str,
    kind: &str,
    body: serde_json::Value,
) -> serde_json::Value {
    let started = client
        .post(format!("{base}/_easy/api/v1/ares/releases/{kind}"))
        .header("X-Easy-Ares-Request", "1")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert!(
        started.status().is_success(),
        "{kind}: {}",
        started.text().await.unwrap()
    );
    for _ in 0..600 {
        let releases: serde_json::Value = client
            .get(format!("{base}/_easy/api/v1/ares/releases"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if releases["job"]["status"] != "running" {
            return releases;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the Ares release {kind} did not finish");
}

#[tokio::test(flavor = "multi_thread")]
async fn ares_is_downloaded_checked_and_stored_from_its_releases() {
    // No build yet: the release downloaded here is the only Ares.
    let (store, home) = fake_store_without_build(false);
    let hub = FakeGithub::default();
    let (hub_base, hub_server) = hub.serve().await;
    store
        .update(|data| {
            data.ares.releases.api_url = hub_base.clone();
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let asset = format!("ares-linux-{}.tar.gz", std::env::consts::ARCH);
    let asset = asset.as_str();

    // Bad settings are refused; the API address cannot be set from here.
    let refused = client
        .put(format!("{base}/_easy/api/v1/ares/releases/settings"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "repository": "--upload-pack=x" }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 400);
    let saved = client
        .put(format!("{base}/_easy/api/v1/ares/releases/settings"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "repository": "prometheion/ares", "api_url": "https://evil.invalid" }))
        .send()
        .await
        .unwrap();
    assert!(saved.status().is_success());
    assert_eq!(store.snapshot().ares.releases.api_url, hub_base);

    // No stored build: Ares cannot start, and the apply says where to get it.
    let applied = apply_all(&client, &base).await;
    assert_eq!(applied["status"], "failed", "{applied:#}");
    let error = applied["error"].as_str().unwrap();
    assert!(error.contains("Settings → Ares"), "{error}");
    assert!(state.supervisor.state().pid.is_none());

    // The first release: listed, downloaded, checked, stored and run. Its
    // draft vocabulary is in the source at its tag, not in the archive.
    hub.files.lock().unwrap().insert(
        "v1.0.0-vocab-qwen35-general.txt".into(),
        b"# list\n1\n2\n".to_vec(),
    );
    hub.release(
        &hub_base,
        "v1.0.0",
        "2026-12-20T10:00:00Z",
        asset,
        release_archive("v1.0.0"),
        None,
    );
    let releases = release_job(&client, &base, "check", serde_json::json!({})).await;
    assert_eq!(releases["job"]["status"], "done", "{releases:#}");
    assert_eq!(releases["newer"], serde_json::json!(["v1.0.0"]));
    assert_eq!(releases["update_available"], false);
    let releases = release_job(&client, &base, "download", serde_json::json!({})).await;
    assert_eq!(releases["job"]["status"], "done", "{releases:#}");
    assert_eq!(releases["job"]["activated"], true);
    assert_eq!(releases["job"]["progress"]["phase"], "store");
    assert_eq!(releases["running"]["tag"], "v1.0.0");
    let first = releases["job"]["build_id"].as_str().unwrap().to_owned();
    assert_eq!(state.builds.active_id().as_deref(), Some(first.as_str()));
    assert_eq!(state.builds.get(&first).unwrap().label, "release v1.0.0");
    // The release stays unpacked for the files beside the program; the
    // program itself is only in the build store.
    let release = home.join("releases/v1.0.0");
    let unpacked = release.join(format!("ares-linux-{}", std::env::consts::ARCH));
    assert!(unpacked.join("LICENSE").is_file());
    assert!(!unpacked.join("ares").exists());
    let vocab = release.join("docs/user/draft-vocab");
    assert_eq!(
        std::fs::read(vocab.join("qwen35-general.txt")).unwrap(),
        b"# list\n1\n2\n"
    );
    // Recommendations look for it above the path the build came from.
    let source = std::path::PathBuf::from(state.builds.get(&first).unwrap().source_path);
    assert!(
        source
            .ancestors()
            .take(5)
            .any(|dir| dir.join("docs/user/draft-vocab") == vocab),
        "{}",
        source.display()
    );
    let bootstrap: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/bootstrap"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bootstrap["build_stored"], true);
    let applied = apply_all(&client, &base).await;
    assert_eq!(applied["status"], "done", "{applied:#}");
    assert_eq!(state.builds.running_id().as_deref(), Some(first.as_str()));
    state.supervisor.stop().await.unwrap();

    // A newer release: found, stored, not switched to.
    hub.release(
        &hub_base,
        "v1.1.0",
        "2026-12-21T10:00:00Z",
        asset,
        release_archive("v1.1.0"),
        None,
    );
    let releases = release_job(&client, &base, "check", serde_json::json!({})).await;
    assert_eq!(releases["newer"], serde_json::json!(["v1.1.0"]));
    assert_eq!(releases["update_available"], true);
    let releases = release_job(&client, &base, "download", serde_json::json!({})).await;
    assert_eq!(releases["job"]["status"], "done", "{releases:#}");
    assert_eq!(releases["job"]["activated"], false);
    // Its source has no draft vocabulary: said, and installed all the same.
    assert!(
        releases["job"]["log"]
            .to_string()
            .contains("installed without draft vocabularies"),
        "{releases:#}"
    );
    assert_eq!(releases["update_available"], false);
    let second = releases["job"]["build_id"].as_str().unwrap().to_owned();
    assert_ne!(second, first);
    assert_eq!(state.builds.active_id().as_deref(), Some(first.as_str()));
    // Its build deleted: the release is not installed any more, and is
    // offered again.
    let deleted = client
        .delete(format!("{base}/_easy/api/v1/ares/builds/{second}"))
        .header("X-Easy-Ares-Request", "1")
        .send()
        .await
        .unwrap();
    assert!(
        deleted.status().is_success(),
        "{}",
        deleted.text().await.unwrap()
    );
    let releases: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/ares/releases"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tags: Vec<&str> = releases["installed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["tag"].as_str().unwrap())
        .collect();
    assert_eq!(tags, ["v1.0.0"], "{releases:#}");
    assert_eq!(releases["newer"], serde_json::json!(["v1.1.0"]));
    assert_eq!(releases["update_available"], true);

    // A pre-release, offered while pre-releases are on; once they are
    // turned off it is offered no more, without a new check.
    hub.releases.lock().unwrap().push(serde_json::json!({
        "tag_name": "v1.2.0-rc1",
        "published_at": "2026-12-22T10:00:00Z",
        "prerelease": true,
        "assets": [],
    }));
    let repository = store.snapshot().ares.releases.repository;
    let set_prereleases = |on: bool| {
        client
            .put(format!("{base}/_easy/api/v1/ares/releases/settings"))
            .header("X-Easy-Ares-Request", "1")
            .json(&serde_json::json!({ "repository": repository, "prereleases": on }))
            .send()
    };
    assert!(set_prereleases(true).await.unwrap().status().is_success());
    let releases = release_job(&client, &base, "check", serde_json::json!({})).await;
    assert_eq!(
        releases["newer"],
        serde_json::json!(["v1.2.0-rc1", "v1.1.0"]),
        "{releases:#}"
    );
    assert!(set_prereleases(false).await.unwrap().status().is_success());
    let releases: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/ares/releases"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        releases["newer"],
        serde_json::json!(["v1.1.0"]),
        "{releases:#}"
    );
    assert!(
        !releases["releases"].to_string().contains("rc1"),
        "{releases:#}"
    );

    // A file that is not the one the release lists, and a release with
    // nothing for this machine: refused, nothing stored.
    let stored = state.builds.list().len();
    hub.release(
        &hub_base,
        "v-bad",
        "2026-12-01T00:00:00Z",
        asset,
        release_archive("v-bad"),
        Some("0".repeat(64)),
    );
    hub.release(
        &hub_base,
        "v-mac",
        "2026-12-02T00:00:00Z",
        "ares-macos-arm64.tar.gz",
        release_archive("v-mac"),
        None,
    );
    let releases = release_job(
        &client,
        &base,
        "download",
        serde_json::json!({ "tag": "v-bad" }),
    )
    .await;
    assert_eq!(releases["job"]["status"], "failed", "{releases:#}");
    assert!(
        releases["job"]["error"]
            .as_str()
            .unwrap()
            .contains("SHA-256"),
        "{releases:#}"
    );
    let releases = release_job(
        &client,
        &base,
        "download",
        serde_json::json!({ "tag": "v-mac" }),
    )
    .await;
    assert_eq!(releases["job"]["status"], "failed", "{releases:#}");
    assert!(
        releases["job"]["error"]
            .as_str()
            .unwrap()
            .contains("has no file for"),
        "{releases:#}"
    );
    assert_eq!(state.builds.list().len(), stored);
    let bad_tag = client
        .post(format!("{base}/_easy/api/v1/ares/releases/download"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "tag": "../x" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_tag.status(), 400);

    // A download under way stops with Easy-Ares.
    hub.releases.lock().unwrap().push(serde_json::json!({
        "tag_name": "v-slow",
        "published_at": "2026-11-01T00:00:00Z",
        "assets": [{
            "name": format!("ares-linux-{}.tar.gz", std::env::consts::ARCH),
            "browser_download_url": format!("{hub_base}/files/slow"),
            "size": 1_000_000,
            "digest": format!("sha256:{}", "a".repeat(64)),
        }],
    }));
    state
        .releases
        .start_download(state.clone(), Some("v-slow".into()))
        .unwrap();
    // Waits for the first chunk, so the partial file is on disk.
    for _ in 0..200 {
        if state
            .releases
            .job()
            .and_then(|j| j.progress)
            .is_some_and(|p| p.phase == "download" && p.done > 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(state.releases.running(), "{:#?}", state.releases.job());
    let partial = home.join("releases/download");
    assert_eq!(std::fs::read_dir(&partial).unwrap().count(), 1);
    state.releases.shutdown().await;
    assert_eq!(state.releases.job().unwrap().status, "cancelled");
    // The partial file went with it.
    assert_eq!(std::fs::read_dir(&partial).unwrap().count(), 0);

    // Saving Settings keeps the release settings.
    let settings: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/settings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut payload = settings.clone();
    payload["ares"]["releases"] = serde_json::json!({ "api_url": "https://evil.invalid" });
    let put = client
        .put(format!("{base}/_easy/api/v1/settings"))
        .header("X-Easy-Ares-Request", "1")
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert!(put.status().is_success(), "{}", put.text().await.unwrap());
    assert_eq!(store.snapshot().ares.releases.api_url, hub_base);

    // The dashboard mode is saved on its own and refuses other values.
    for (mode, status) in [("basic", 200), ("expert", 400)] {
        let put = client
            .put(format!("{base}/_easy/api/v1/settings/mode"))
            .header("X-Easy-Ares-Request", "1")
            .json(&serde_json::json!({ "mode": mode }))
            .send()
            .await
            .unwrap();
        assert_eq!(put.status().as_u16(), status, "{mode}");
    }
    assert_eq!(store.snapshot().ui.mode, "basic");
    // Saving Settings without a mode keeps it; a bad one is refused.
    let mut without_mode = settings.clone();
    without_mode["ui"].as_object_mut().unwrap().remove("mode");
    let mut bad_mode = settings.clone();
    bad_mode["ui"]["mode"] = "expert".into();
    for (payload, status) in [(without_mode, 200), (bad_mode, 400)] {
        let put = client
            .put(format!("{base}/_easy/api/v1/settings"))
            .header("X-Easy-Ares-Request", "1")
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(put.status().as_u16(), status, "{payload}");
        assert_eq!(store.snapshot().ui.mode, "basic");
    }

    // A blank admin token keeps the one there is; a short one is refused.
    let token = store.snapshot().server.admin_token;
    for (given, status) in [
        ("   ", reqwest::StatusCode::OK),
        ("short", reqwest::StatusCode::BAD_REQUEST),
        ("has a space in it here", reqwest::StatusCode::BAD_REQUEST),
    ] {
        let mut payload = settings.clone();
        payload["server"]["admin_token"] = given.into();
        let put = client
            .put(format!("{base}/_easy/api/v1/settings"))
            .header("X-Easy-Ares-Request", "1")
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), status, "{given:?}");
        assert_eq!(store.snapshot().server.admin_token, token, "{given:?}");
    }

    server.abort();
    hub_server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// A GGUF header of a two-block 27B-like model whose last block is its MTP
/// block.
fn gguf_with_mtp_block(path: &std::path::Path) {
    fn string(out: &mut Vec<u8>, value: &str) {
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
    }
    let keys = [
        ("block_count", 2u32),
        ("nextn_predict_layers", 1),
        ("context_length", 262_144),
    ];
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"GGUF");
    bytes.extend_from_slice(&3u32.to_le_bytes());
    bytes.extend_from_slice(&2u64.to_le_bytes());
    bytes.extend_from_slice(&(1 + keys.len() as u64).to_le_bytes());
    string(&mut bytes, "general.architecture");
    bytes.extend_from_slice(&8u32.to_le_bytes());
    string(&mut bytes, "qwen35");
    for (key, value) in keys {
        string(&mut bytes, &format!("qwen35.{key}"));
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    for block in 0..2u64 {
        string(&mut bytes, &format!("blk.{block}.attn_k.weight"));
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&32u64.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&(block * 128).to_le_bytes());
    }
    // The tensors' data, from the next multiple of 32 bytes.
    bytes.resize(bytes.len().next_multiple_of(32) + 2 * 128, 0);
    std::fs::write(path, bytes).unwrap();
}

/// A GGUF file with only a metadata header: enough for the model scan.
fn tiny_gguf(path: &std::path::Path, architecture: &str, name: &str) {
    fn string(out: &mut Vec<u8>, value: &str) {
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
    }
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"GGUF");
    bytes.extend_from_slice(&3u32.to_le_bytes());
    bytes.extend_from_slice(&0u64.to_le_bytes());
    bytes.extend_from_slice(&3u64.to_le_bytes());
    string(&mut bytes, "general.architecture");
    bytes.extend_from_slice(&8u32.to_le_bytes());
    string(&mut bytes, architecture);
    string(&mut bytes, "general.name");
    bytes.extend_from_slice(&8u32.to_le_bytes());
    string(&mut bytes, name);
    string(&mut bytes, &format!("{architecture}.context_length"));
    bytes.extend_from_slice(&4u32.to_le_bytes());
    bytes.extend_from_slice(&262_144u32.to_le_bytes());
    std::fs::write(path, bytes).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_setup_saves_the_model_folders_and_finds_the_models_ares_runs() {
    let (store, home) = fake_store_without_build(false);
    let models = home.join("my-models");
    std::fs::create_dir_all(models.join("qwen")).unwrap();
    tiny_gguf(
        &models.join("qwen/Qwen-Test-Q4_K_M.gguf"),
        "qwen35",
        "Qwen Test",
    );
    tiny_gguf(&models.join("other.gguf"), "llama", "Some Llama");
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let put = |body: serde_json::Value| {
        client
            .put(format!("{base}/_easy/api/v1/models/directories"))
            .header("X-Easy-Ares-Request", "1")
            .json(&body)
            .send()
    };

    // Nothing to look in is refused, and nothing is saved.
    let before = store.snapshot().models.directories;
    let refused = put(serde_json::json!({ "directories": ["  ", ""] }))
        .await
        .unwrap();
    assert_eq!(refused.status(), 400);
    assert_eq!(store.snapshot().models.directories, before);

    // A mutating request needs the dashboard's header.
    let cross_site = client
        .put(format!("{base}/_easy/api/v1/models/directories"))
        .json(&serde_json::json!({ "directories": [models] }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), 403);

    // Saved trimmed and once each; a missing folder is kept and reported.
    let missing = home.join("not-mounted");
    let found: serde_json::Value = put(serde_json::json!({
        "directories": [format!(" {} ", models.display()), models, missing]
    }))
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(
        store.snapshot().models.directories,
        vec![
            models.to_string_lossy().into_owned(),
            missing.to_string_lossy().into_owned()
        ]
    );
    let folders = found["folders"].as_array().unwrap();
    assert_eq!(folders.len(), 2, "{found:#}");
    assert_eq!(folders[0]["exists"], true);
    assert_eq!(folders[0]["models"], 1, "{found:#}");
    assert_eq!(folders[1]["exists"], false);
    // Both models are listed; only the one Ares runs is marked so.
    let scanned = found["models"].as_array().unwrap();
    let runs = |name: &str| {
        scanned
            .iter()
            .find(|m| m["name"] == name)
            .unwrap_or_else(|| panic!("{name} not found: {found:#}"))["ares_runs"]
            .clone()
    };
    assert_eq!(runs("Qwen Test"), true);
    assert_eq!(runs("Some Llama"), false);
    // The scan the configuration editor uses now looks there too.
    let scan: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/models/scan"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(scan["models"].as_array().unwrap().len(), scanned.len());
    server.abort();
}

/// Adds a second configuration, `other`, with the same model file.
fn add_other(store: &Store, change: impl FnOnce(&mut Config)) {
    store
        .update(|data| {
            let mut other = data.configs[0].clone();
            other.id = "other".into();
            other.name = "Other".into();
            other.aliases.clear();
            change(&mut other);
            data.configs.push(other);
            Ok(())
        })
        .unwrap();
}

/// The command line of the Ares that runs.
fn ares_arguments(state: &AppState) -> Vec<String> {
    let pid = state.supervisor.state().pid.expect("Ares runs");
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .unwrap()
        .split(|b| *b == 0)
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect()
}

fn vram_argument(state: &AppState) -> Option<String> {
    let args = ares_arguments(state);
    let at = args.iter().position(|a| a == "--vram")?;
    args.get(at + 1).cloned()
}

async fn apply_active(client: &reqwest::Client, base: &str, id: &str) -> serde_json::Value {
    let started: serde_json::Value = client
        .post(format!("{base}/_easy/api/v1/apply"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "config_id": id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    wait_operation(client, base, started["operation_id"].as_str().unwrap()).await
}

async fn post_json(
    client: &reqwest::Client,
    url: String,
    body: serde_json::Value,
) -> (reqwest::StatusCode, serde_json::Value) {
    let reply = client
        .post(url)
        .header("X-Easy-Ares-Request", "1")
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = reply.status();
    (status, reply.json().await.unwrap_or_default())
}

/// The exclusive VRAM limit is an argument of Ares, not a line of its preset:
/// an apply or an activation that changes only that restarts Ares all the
/// same, and one that changes nothing does not.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_exclusive_vram_limit_restarts_ares() {
    let (store, home) = applied_store();
    add_other(&store, |_| {});
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let applied = apply_active(&client, &base, "test-model").await;
    assert_eq!(applied["status"], "done", "{applied}");
    assert_ne!(vram_argument(&state).as_deref(), Some("8G"));

    store
        .update(|data| {
            data.configs[0].exclusive_vram = "8G".into();
            Ok(())
        })
        .unwrap();
    let applied = apply_active(&client, &base, "test-model").await;
    assert_eq!(applied["status"], "done", "{applied}");
    assert_eq!(vram_argument(&state).as_deref(), Some("8G"), "{applied}");

    // Nothing changed since: Ares keeps running.
    let pid = state.supervisor.state().pid;
    let applied = apply_active(&client, &base, "test-model").await;
    assert_eq!(applied["status"], "done", "{applied}");
    assert_eq!(state.supervisor.state().pid, pid, "{applied}");

    // Another configuration does not inherit the limit, applied or activated.
    let applied = apply_active(&client, &base, "other").await;
    assert_eq!(applied["status"], "done", "{applied}");
    assert_ne!(vram_argument(&state).as_deref(), Some("8G"), "{applied}");
    for (id, limited) in [("test-model", true), ("other", false)] {
        let (status, activated) = post_json(
            &client,
            format!("{base}/_easy/api/v1/configs/{id}/activate"),
            serde_json::json!({}),
        )
        .await;
        assert!(status.is_success(), "{activated}");
        assert_eq!(
            vram_argument(&state).as_deref() == Some("8G"),
            limited,
            "{id}: {activated}"
        );
    }

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// An apply that is refused before Ares is touched leaves the active
/// configuration as it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_apply_leaves_the_active_configuration() {
    let (store, home) = applied_store();
    store
        .update(|data| {
            data.active = Some("test-model".into());
            Ok(())
        })
        .unwrap();
    // On a build that is not stored any more.
    add_other(&store, |other| other.ares_build = "0123456789ab".into());
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let refused = apply_active(&client, &base, "other").await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(store.snapshot().active.as_deref(), Some("test-model"));

    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// Easy-Ares talks to the Ares that runs, with the address and key that one
/// was started with, until it is restarted with the new ones.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_key_or_address_does_not_cut_off_the_running_ares() {
    let (store, home) = applied_store();
    store
        .update(|data| {
            data.server.api_key = "first-key".into();
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    state.supervisor.start().await.expect("start fake Ares");
    let ask = |key: &'static str| {
        client
            .post(format!("{base}/v1/chat/completions"))
            .bearer_auth(key)
            .json(&serde_json::json!({
                "model": "test-model",
                "messages": [{ "role": "user", "content": "hi" }]
            }))
            .send()
    };
    assert_eq!(ask("first-key").await.unwrap().status(), 200);

    store
        .update(|data| {
            data.server.api_key = "second-key".into();
            data.ares.internal_listen = format!("127.0.0.1:{}", free_port());
            Ok(())
        })
        .unwrap();
    // Clients use the new key at once.
    assert_eq!(ask("first-key").await.unwrap().status(), 401);
    let answer = ask("second-key").await.unwrap();
    assert_eq!(answer.status(), 200, "{}", answer.text().await.unwrap());

    state.supervisor.restart().await.expect("restart fake Ares");
    let answer = ask("second-key").await.unwrap();
    assert_eq!(answer.status(), 200, "{}", answer.text().await.unwrap());

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// A configuration with aliases can be duplicated; the copy has none, since
/// an alias names one configuration only.
#[tokio::test(flavor = "multi_thread")]
async fn a_configuration_with_aliases_can_be_duplicated() {
    let (store, home) = fake_store(false);
    store
        .update(|data| {
            data.configs[0].aliases = vec!["default".into()];
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let (status, copy) = post_json(
        &client,
        format!("{base}/_easy/api/v1/configs/test-model/duplicate"),
        serde_json::json!({ "id": "copy", "name": "Copy" }),
    )
    .await;
    assert_eq!(status, 201, "{copy}");
    assert_eq!(copy["aliases"], serde_json::json!([]), "{copy}");
    assert_eq!(store.snapshot().configs.len(), 2);

    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// Undoing an apply of a configuration with a build of its own runs that
/// build, and leaves the build chosen in Settings.
#[tokio::test(flavor = "multi_thread")]
async fn undoing_an_apply_keeps_the_settings_build_of_a_pinned_configuration() {
    let (store, home) = applied_store();
    let pinned = store_build(&store, &fake_variant(&home, "pinned"));
    let chosen = store_build(&store, &fake_variant(&home, "chosen"));
    store
        .update(|data| {
            data.configs[0].ares_build = pinned.clone();
            data.active = Some("test-model".into());
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    for context in [16384, 8192] {
        store
            .update(|data| {
                data.configs[0]
                    .options
                    .insert("context".into(), serde_json::json!(context));
                Ok(())
            })
            .unwrap();
        let applied = apply_all(&client, &base).await;
        assert_eq!(applied["status"], "done", "{applied}");
    }
    let undo = |id: u64| {
        let (client, base) = (client.clone(), base.clone());
        async move {
            let (_, started) = post_json(
                &client,
                format!("{base}/_easy/api/v1/applied/{id}/restore"),
                serde_json::json!({}),
            )
            .await;
            wait_operation(&client, &base, started["operation_id"].as_str().unwrap()).await
        }
    };
    let last = state.history.applies()[0].id;
    let undone = undo(last).await;
    assert_eq!(undone["status"], "done", "{undone}");
    assert_eq!(state.builds.running_id(), Some(pinned.clone()));
    assert_eq!(state.builds.active_id(), Some(chosen.clone()), "{undone}");
    // The undone apply is kept with the build that ran it.
    assert_eq!(state.history.applies()[0].build, Some(pinned));

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// A start that fails after a crash is one more unexpected exit: Easy-Ares
/// tries again, up to the limit, instead of giving up at the first.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_restart_after_a_crash_is_tried_again() {
    let (store, home) = fake_store(false);
    store
        .update(|data| {
            data.ares.auto_restart = true;
            data.ares.max_restarts = 3;
            Ok(())
        })
        .unwrap();
    let fail = home.join("fail-once");
    std::fs::write(
        &store.paths.preset,
        format!(
            "[test-model]\nmodel = {}\nfake-fail-once = {}\n",
            home.join("model.gguf").display(),
            fail.display()
        ),
    )
    .unwrap();
    let state = AppState::new(store.clone());
    let sup = state.supervisor.clone();
    sup.start().await.expect("start fake Ares");
    let first = sup.state().pid.unwrap();
    std::fs::write(&fail, b"").unwrap();
    let killed = std::process::Command::new("kill")
        .args(["-9", &first.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    wait_for("Ares to run again", 20, || {
        let s = sup.state();
        s.status == "running" && s.pid != Some(first)
    })
    .await;
    assert!(!fail.exists(), "the first restart was to fail");
    assert_eq!(sup.state().restarts, 2);

    // A first start by hand that fails is not repeated.
    sup.stop().await.unwrap();
    std::fs::write(&fail, b"").unwrap();
    assert!(sup.start().await.is_err());
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(sup.state().pid.is_none());

    let _ = std::fs::remove_dir_all(home);
}

/// A switch to a build that does not start is not rolled back, also when it
/// changes which configurations are in the preset.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_switch_that_changes_the_preset_is_not_rolled_back() {
    let (store, home) = applied_store();
    let state = AppState::new(store.clone());
    let first = state.builds.active_id().unwrap();
    // `test-model` follows Settings, `other` stays on the first build.
    let pinned = first.clone();
    add_other(&store, |other| other.ares_build = pinned);
    store
        .update(|data| {
            data.active = Some("test-model".into());
            Ok(())
        })
        .unwrap();
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let applied = apply_all(&client, &base).await;
    assert_eq!(applied["status"], "done", "{applied}");

    let broken = new_build(&state, &fake_variant(&home, "broken")).await;
    let failed = switch_build(&client, &base, &broken).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let error = failed["error"].as_str().unwrap();
    assert!(error.contains("nothing was rolled back"), "{error}");
    assert_eq!(state.builds.active_id(), Some(broken));
    assert!(state.supervisor.state().pid.is_none(), "{failed}");
    assert!(!read(&store.paths.preset).contains("[other]"));

    // Switching back starts Ares with both again.
    let back = switch_build(&client, &base, &first).await;
    assert_eq!(back["status"], "done", "{back}");
    assert!(state.supervisor.state().pid.is_some());
    assert!(read(&store.paths.preset).contains("[other]"));

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// A failed apply and an undone one bring back the VRAM limit Ares had, not
/// only its preset.
#[tokio::test(flavor = "multi_thread")]
async fn going_back_to_an_earlier_preset_brings_its_vram_limit() {
    let (store, home) = applied_store();
    store
        .update(|data| {
            data.configs[0].exclusive_vram = "8G".into();
            data.active = Some("test-model".into());
            Ok(())
        })
        .unwrap();
    add_other(&store, |other| other.exclusive_vram = "6G".into());
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let applied = apply_active(&client, &base, "test-model").await;
    assert_eq!(applied["status"], "done", "{applied}");
    assert_eq!(vram_argument(&state).as_deref(), Some("8G"));

    // `other` cannot start: Ares goes back to what it ran, as it ran.
    let set_unhealthy = |on: bool| {
        store
            .update(|data| {
                let other = data.configs.iter_mut().find(|c| c.id == "other").unwrap();
                other.options.clear();
                if on {
                    other
                        .options
                        .insert("fake-unhealthy".into(), serde_json::json!("true"));
                }
                Ok(())
            })
            .unwrap();
    };
    set_unhealthy(true);
    let failed = apply_active(&client, &base, "other").await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(vram_argument(&state).as_deref(), Some("8G"), "{failed}");
    assert_eq!(store.snapshot().active.as_deref(), Some("test-model"));

    set_unhealthy(false);
    let applied = apply_active(&client, &base, "other").await;
    assert_eq!(applied["status"], "done", "{applied}");
    assert_eq!(vram_argument(&state).as_deref(), Some("6G"));
    let mcp = easy_ares::mcp::McpServer::new(easy_ares::mcp::Target {
        base: base.clone(),
        token: None,
    });
    // An id that is no number is refused, not read as "the last one".
    let (error, refused) = mcp_tool(&mcp, "undo_apply", serde_json::json!({ "id": "1" })).await;
    assert!(error, "{refused}");
    assert_eq!(vram_argument(&state).as_deref(), Some("6G"));
    let (error, undone) = mcp_tool(&mcp, "undo_apply", serde_json::json!({})).await;
    assert!(!error, "{undone}");
    assert_eq!(vram_argument(&state).as_deref(), Some("8G"), "{undone}");

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// `/v1/models` says what a request gets now: edits wait for an apply. Saving
/// settings Ares reads at its start says that it must restart, and an edit
/// through MCP keeps the record of what was recommended.
#[tokio::test(flavor = "multi_thread")]
async fn models_show_what_is_applied_and_settings_say_when_ares_restarts() {
    let (store, home) = fake_store(false);
    store
        .update(|data| {
            let config = &mut data.configs[0];
            config.aliases = vec!["default".into()];
            config.options.insert("context".into(), 16384.into());
            config.recommended = Some(easy_ares::recommend::Recommended {
                confidence: "estimated".into(),
                ..Default::default()
            });
            Ok(())
        })
        .unwrap();
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let applied = apply_all(&client, &base).await;
    assert_eq!(applied["status"], "done", "{applied}");

    let mcp = easy_ares::mcp::McpServer::new(easy_ares::mcp::Target {
        base: base.clone(),
        token: None,
    });
    let edit = serde_json::json!({ "id": "test-model", "options": { "context": 8192 } });
    let (error, edited) = mcp_tool(&mcp, "update_config", edit).await;
    assert!(!error, "{edited}");
    assert_eq!(edited["recommended"]["confidence"], "estimated", "{edited}");

    for name in ["test-model", "default"] {
        let model: serde_json::Value = client
            .get(format!("{base}/v1/models/{name}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(model["id"], "test-model", "{model}");
        assert_eq!(model["context_length"], 16384, "{model}");
    }

    let settings: serde_json::Value = client
        .get(format!("{base}/_easy/api/v1/settings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    for (pointer, value) in [
        ("/ares/log/level", "debug"),
        ("/ares/server/allowed_hosts", "box.lan"),
        ("/ares/server/cors_origins", "https://a.example"),
    ] {
        let mut payload = settings.clone();
        payload["server"]["admin_token"] = serde_json::Value::Null;
        payload["server"]["api_key"] = serde_json::Value::Null;
        *payload.pointer_mut(pointer).unwrap() = value.into();
        let saved: serde_json::Value = client
            .put(format!("{base}/_easy/api/v1/settings"))
            .header("X-Easy-Ares-Request", "1")
            .json(&payload)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["ares_restart_required"], true, "{pointer}: {saved}");
    }

    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// A stand-in GitHub for Easy-Ares' own releases, with one release whose
/// AppImage is `program`.
async fn easy_ares_release(
    store: &Store,
    tag: &str,
    program: &str,
    digest: Option<String>,
) -> tokio::task::JoinHandle<()> {
    use sha2::Digest;
    let sum: String = sha2::Sha256::digest(program.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let list = serde_json::json!([{
        "tag_name": tag,
        "published_at": "2026-12-26T10:00:00Z",
        "html_url": "https://example.invalid/release",
        "assets": [{
            "name": format!("Easy-Ares-{}.AppImage", std::env::consts::ARCH),
            "browser_download_url": format!("{base}/file"),
            "size": program.len(),
            "digest": format!("sha256:{}", digest.unwrap_or(sum)),
        }],
    }]);
    let program = program.to_owned();
    let app = axum::Router::new()
        .route(
            "/repos/EssEnn/Easy-Ares/releases",
            axum::routing::get(move || async move { axum::Json(list) }),
        )
        .route(
            "/file",
            axum::routing::get(move || async move { program.clone() }),
        );
    store
        .update(|data| {
            data.update.api_url = base.clone();
            Ok(())
        })
        .unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() })
}

/// The update state once its job has ended.
async fn update_job(client: &reqwest::Client, base: &str, path: &str) -> serde_json::Value {
    let started = client
        .post(format!("{base}/_easy/api/v1/update/{path}"))
        .header("X-Easy-Ares-Request", "1")
        .send()
        .await
        .unwrap();
    assert!(
        started.status().is_success(),
        "{path}: {}",
        started.text().await.unwrap()
    );
    for _ in 0..400 {
        let view = get_json(client, &format!("{base}/_easy/api/v1/update")).await;
        if view["job"]["status"] != "running" {
            return view;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the Easy-Ares update {path} did not finish");
}

async fn get_json(client: &reqwest::Client, url: &str) -> serde_json::Value {
    client.get(url).send().await.unwrap().json().await.unwrap()
}

/// A program that says it is `version`.
fn says_version(version: &str) -> String {
    format!("#!/bin/sh\necho 'easy-ares {version}'\n")
}

/// Easy-Ares served here as if installed as the AppImage `file`.
async fn serve_installed(
    store: &Arc<Store>,
    file: &std::path::Path,
) -> (AppState, String, tokio::task::JoinHandle<()>) {
    use easy_ares::update::{Installation, Kind, Updater};
    std::fs::write(file, "the old program").unwrap();
    let mut state = AppState::new(store.clone());
    state.updates = Arc::new(Updater::open(
        store.paths.home.join("update"),
        &store.paths.state_dir,
        state.events.clone(),
        Installation {
            kind: Kind::AppImage,
            path: file.to_owned(),
        },
    ));
    let (base, server) = serve_easy_ares(state.clone()).await;
    (state, base, server)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_that_is_not_what_it_says_changes_nothing() {
    let client = http_client();
    for (program, digest, error) in [
        (
            says_version("99.0.0"),
            Some("0".repeat(64)),
            "is not the file the release lists",
        ),
        (says_version("98.0.0"), None, "not Easy-Ares 99.0.0"),
        (
            "#!/bin/sh\necho 'no such glibc' >&2\nexit 1\n".into(),
            None,
            "does not run on this machine",
        ),
    ] {
        let (store, home) = fake_store(false);
        let hub = easy_ares_release(&store, "v99.0.0", &program, digest).await;
        let file = home.join("Easy-Ares.AppImage");
        let (state, base, server) = serve_installed(&store, &file).await;

        let view = update_job(&client, &base, "check").await;
        assert_eq!(view["update_available"], true, "{view:#}");
        assert_eq!(view["latest"]["version"], "99.0.0");
        let view = update_job(&client, &base, "install").await;
        assert_eq!(view["job"]["status"], "failed", "{view:#}");
        assert!(
            view["job"]["error"].as_str().unwrap().contains(error),
            "{view:#}"
        );
        assert_eq!(view["ready"], serde_json::Value::Null);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "the old program");
        assert!(!home.join(".Easy-Ares.AppImage.new").exists());
        assert!(!state.updates.restart_wanted());
        server.abort();
        hub.abort();
        let _ = std::fs::remove_dir_all(home);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_build_is_told_of_a_release_and_not_replaced() {
    let (store, home) = fake_store(false);
    let hub = easy_ares_release(&store, "v99.0.0", &says_version("99.0.0"), None).await;
    let state = AppState::new(store.clone());
    let (base, server) = serve_easy_ares(state).await;
    let client = http_client();
    let view = update_job(&client, &base, "check").await;
    assert_eq!(view["kind"], "source");
    assert_eq!(view["update_available"], true);
    let install = client
        .post(format!("{base}/_easy/api/v1/update/install"))
        .header("X-Easy-Ares-Request", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(install.status(), 409);
    assert!(install.text().await.unwrap().contains("built from source"));
    let auto = client
        .put(format!("{base}/_easy/api/v1/update/settings"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "auto": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(auto.status(), 409);
    server.abort();
    hub.abort();
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test(flavor = "multi_thread")]
async fn automatic_updates_wait_until_they_are_on_and_easy_ares_is_idle() {
    use std::sync::atomic::Ordering;
    let (store, home) = fake_store(false);
    let hub = easy_ares_release(&store, "v99.0.0", &says_version("99.0.0"), None).await;
    let file = home.join("Easy-Ares.AppImage");
    let (state, base, server) = serve_installed(&store, &file).await;
    let client = http_client();
    let updates = tokio::spawn(state.updates.clone().run_automatic(
        state.clone(),
        easy_ares::update::Timing {
            first: Duration::ZERO,
            check: Duration::from_secs(3600),
            retry: Duration::from_secs(3600),
            tick: Duration::from_millis(20),
            idle: Duration::from_millis(400),
        },
    ));

    // Off: nothing is even looked for.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let view = get_json(&client, &format!("{base}/_easy/api/v1/update")).await;
    assert_eq!(view["checked_at"], serde_json::Value::Null);
    assert_eq!(view["job"], serde_json::Value::Null);

    // On, with a request running: installed at once, no restart.
    state.active_requests.fetch_add(1, Ordering::SeqCst);
    let on = client
        .put(format!("{base}/_easy/api/v1/update/settings"))
        .header("X-Easy-Ares-Request", "1")
        .json(&serde_json::json!({ "auto": true, "api_url": "https://evil.invalid" }))
        .send()
        .await
        .unwrap();
    assert!(on.status().is_success());
    assert!(store.snapshot().update.api_url.starts_with("http://127."));
    wait_for("the update in place", 20, || {
        state.updates.ready().is_some()
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        says_version("99.0.0")
    );
    assert_eq!(
        std::fs::read_to_string(home.join("update/previous")).unwrap(),
        "the old program"
    );
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(!state.updates.restart_wanted());

    // The Settings form does not turn it off.
    let settings = get_json(&client, &format!("{base}/_easy/api/v1/settings")).await;
    let saved = client
        .put(format!("{base}/_easy/api/v1/settings"))
        .header("X-Easy-Ares-Request", "1")
        .json(&settings)
        .send()
        .await
        .unwrap();
    assert!(
        saved.status().is_success(),
        "{}",
        saved.text().await.unwrap()
    );
    assert!(store.snapshot().update.auto);

    // The request ends: the restart follows once it was quiet a while.
    state.active_requests.fetch_sub(1, Ordering::SeqCst);
    wait_for("the restart", 20, || state.updates.restart_wanted()).await;
    updates.await.unwrap();
    server.abort();
    hub.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// The real program served as if from the AppImage `home/Easy-Ares.AppImage`,
/// with a release out whose program notes that it started (`home/restarted`)
/// and then runs the same Easy-Ares.
async fn easy_ares_with_an_update(
    store: Arc<Store>,
    home: &std::path::Path,
) -> (
    tokio::process::Child,
    String,
    String,
    tokio::task::JoinHandle<()>,
) {
    let program = std::path::Path::new(env!("CARGO_BIN_EXE_easy-ares"));
    let port = free_port();
    let started = home.join("restarted");
    let new = format!(
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'easy-ares 99.0.0'; exit; fi\n\
         echo \"$$ $APPIMAGE $*\" > {started:?}\nexec {program:?} \"$@\"\n"
    );
    let hub = easy_ares_release(&store, "v99.0.0", &new, None).await;
    store
        .update(|data| {
            data.server.listen = format!("127.0.0.1:{port}");
            // Ares is started by hand: the update starts it again.
            data.ares.start_on_launch = false;
            Ok(())
        })
        .unwrap();
    drop(store);
    let file = home.join("Easy-Ares.AppImage");
    std::fs::write(&file, "the old program").unwrap();
    let child = tokio::process::Command::new(program)
        .args(["--home", &home.to_string_lossy(), "serve"])
        .env("APPDIR", program.parent().unwrap())
        .env("APPIMAGE", &file)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    (child, format!("http://127.0.0.1:{port}"), new, hub)
}

/// A stop that comes while Easy-Ares stops for an update (systemd, a
/// shutdown) wins: it does not start again.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_an_updates_restart_ends_easy_ares() {
    use tokio::io::AsyncWriteExt;
    let (store, home) = fake_store(false);
    let (mut child, base, new, hub) = easy_ares_with_an_update(store, &home).await;
    let client = http_client();
    for _ in 0..200 {
        if client.get(&base).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // A request whose body never comes keeps the server from closing.
    let address = base.trim_start_matches("http://").to_owned();
    let mut held = tokio::net::TcpStream::connect(&address).await.unwrap();
    held.write_all(
        format!(
            "POST /_easy/api/v1/apply HTTP/1.1\r\nHost: {address}\r\nX-Easy-Ares-Request: 1\r\n\
             Content-Type: application/json\r\nContent-Length: 100\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let (status, reply) = post_json(
        &client,
        format!("{base}/_easy/api/v1/update/install"),
        serde_json::json!({}),
    )
    .await;
    assert!(status.is_success(), "{reply}");
    let file = home.join("Easy-Ares.AppImage");
    wait_for("the update in place", 20, || {
        std::fs::read_to_string(&file).unwrap() == new
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGTERM) };
    let status = tokio::time::timeout(Duration::from_secs(40), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status}");
    assert!(!home.join("restarted").exists(), "it started again");
    drop(held);
    hub.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// The whole way with the real program: it is started as if from an
/// AppImage, updates that file, stops Ares and becomes the new program, in
/// the same process and with the same arguments; Ares runs again after it.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_restarts_easy_ares_in_place_on_the_new_program() {
    let (store, home) = applied_store();
    let (mut child, base, new, hub) = easy_ares_with_an_update(store, &home).await;
    let started = home.join("restarted");
    let file = home.join("Easy-Ares.AppImage");
    let home_text = home.to_string_lossy().into_owned();
    let pid = child.id().unwrap();
    let client = http_client();
    let ares_runs = async |what: &str| {
        for _ in 0..400 {
            if let Ok(reply) = client
                .get(format!("{base}/_easy/api/v1/status"))
                .send()
                .await
                && let Ok(status) = reply.json::<serde_json::Value>().await
                && status["process"]["status"] == what
            {
                return status["process"]["pid"].clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("Ares is not {what}");
    };
    ares_runs("stopped").await;
    post_json(
        &client,
        format!("{base}/_easy/api/v1/ares/start"),
        serde_json::json!({}),
    )
    .await;
    let ares_before = ares_runs("running").await;

    let install = client
        .post(format!("{base}/_easy/api/v1/update/install"))
        .header("X-Easy-Ares-Request", "1")
        .send()
        .await
        .unwrap();
    assert!(
        install.status().is_success(),
        "{}",
        install.text().await.unwrap()
    );
    wait_for("the new program", 60, || started.exists()).await;
    let ares_after = ares_runs("running").await;
    assert_ne!(ares_after, ares_before);
    assert_eq!(
        std::fs::read_to_string(&started).unwrap().trim(),
        format!("{pid}  --home {home_text} serve"),
        "the same process and arguments, without the AppImage's variables"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), new);

    unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    let status = tokio::time::timeout(Duration::from_secs(60), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status}");
    hub.abort();
    let _ = std::fs::remove_dir_all(home);
}

/// Runs `program` as Ares, sends it requests one after another, and returns
/// the warnings about its log: once there are `wanted`, or after `secs`.
async fn log_warnings(
    program: impl FnOnce(&std::path::Path) -> String,
    wanted: usize,
    secs: u64,
) -> Vec<String> {
    let (store, home) = fake_store_without_build(true);
    store_build(&store, &program(&home));
    let state = AppState::new(store.clone());
    state.supervisor.start().await.expect("start fake Ares");
    let (base, server) = serve_easy_ares(state.clone()).await;
    let client = http_client();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(secs);
    let warnings = loop {
        let answer = client
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "test-model",
                "messages": [{ "role": "user", "content": "hi" }]
            }))
            .send()
            .await
            .unwrap();
        assert!(answer.status().is_success());
        let warnings: Vec<String> = state
            .stats
            .latest()
            .map(|s| s.warnings)
            .unwrap_or_default()
            .into_iter()
            .filter(|w| w.contains("Ares' log"))
            .collect();
        if warnings.len() >= wanted || tokio::time::Instant::now() > deadline {
            break warnings;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    };
    state.supervisor.stop().await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(home);
    warnings
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_that_rewords_its_log_is_warned_of() {
    let warnings = log_warnings(|home| fake_variant(home, "reworded"), 2, 45).await;
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("Recent requests is incomplete"));
    assert!(warnings[1].contains("Ares loaded a model"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_with_the_known_log_lines_is_not_warned_of() {
    // Past the grace for a load's figures.
    let warnings = log_warnings(|_| env!("CARGO_BIN_EXE_fake-ares").to_owned(), 1, 35).await;
    assert!(warnings.is_empty(), "{warnings:?}");
}
