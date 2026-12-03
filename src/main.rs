use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use easy_ares::state::AppState;
use easy_ares::store::{Paths, Store, parse_listen};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "easy-ares",
    version,
    about = "Supervisor, configuration manager and dashboard for the Ares inference server"
)]
struct Cli {
    /// Data directory (defaults to the XDG config directory).
    #[arg(long, global = true, env = "EASY_ARES_HOME")]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the web dashboard and OpenAI-compatible gateway (default).
    Serve,
    /// Print configuration and environment checks.
    Doctor,
    /// Print the admin token.
    Token,
    /// Run an MCP server on stdin/stdout that controls a running Easy-Ares.
    Mcp {
        /// Easy-Ares base URL (defaults to the listen address in the settings).
        #[arg(long, env = "EASY_ARES_URL")]
        url: Option<String>,
    },
    /// Print a systemd user unit that runs this Easy-Ares in the background.
    SystemdUnit,
    /// Find the best settings for a configuration on the real Ares, through
    /// the running Easy-Ares (stops Ares while it runs).
    Tune {
        /// The configuration id.
        config: String,
        /// balanced, context, speed or throughput (several users at once).
        #[arg(long, default_value = "balanced")]
        goal: String,
        /// Most settings to load (2 to 16; 12 by default).
        #[arg(long)]
        loads: Option<u64>,
        /// Timed replies per setting (3 by default).
        #[arg(long)]
        repeats: Option<u64>,
        /// Make the best result a new configuration (not applied).
        #[arg(long)]
        create: bool,
        /// With --create: per cent of the context to leave free (0 to 50).
        #[arg(long)]
        margin: Option<f64>,
        /// Start without asking, though it stops Ares.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Easy-Ares base URL (defaults to the listen address in the settings).
        #[arg(long, env = "EASY_ARES_URL")]
        url: Option<String>,
    },
    /// Print a GGUF file's metadata and tensor sizes (for checking estimates).
    ModelInfo {
        /// The GGUF file (any part of a split model).
        path: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    // stdout carries the MCP protocol, so MCP logs go to stderr and stay quiet.
    let mcp = matches!(cli.command, Some(Command::Mcp { .. }));
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(if mcp { "warn" } else { "info" }));
    let logs = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false);
    if mcp {
        logs.with_writer(std::io::stderr).init();
    } else {
        logs.init();
    }

    let paths = Paths::discover_from(cli.home.clone())?;
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => serve(paths).await,
        Command::Doctor => doctor(paths).await,
        Command::Token => {
            // A running server holds the store lock, so read the file directly
            // when it exists; only a first run needs the store to create it.
            let token = if paths.config_file.exists() {
                Store::read_unlocked(&paths)?.server.admin_token
            } else {
                Store::open(paths)?.snapshot().server.admin_token
            };
            println!("{token}");
            Ok(())
        }
        Command::Mcp { url } => {
            let target = easy_ares::mcp::resolve_target(&paths, url)?;
            easy_ares::mcp::serve_stdio(easy_ares::mcp::McpServer::new(target)).await
        }
        Command::ModelInfo { path } => model_info(&path),
        Command::Tune {
            config,
            goal,
            loads,
            repeats,
            create,
            margin,
            yes,
            url,
        } => {
            let target = easy_ares::mcp::resolve_target(&paths, url)?;
            easy_ares::tune_cli::run(
                target,
                easy_ares::tune_cli::TuneArgs {
                    config,
                    goal,
                    loads,
                    repeats,
                    create,
                    margin,
                    yes,
                },
            )
            .await
        }
        Command::SystemdUnit => {
            let exe = std::env::current_exe()
                .and_then(|p| p.canonicalize())
                .context("finding this program's path")?;
            let stop = if paths.config_file.exists() {
                Store::read_unlocked(&paths)?.ares.graceful_stop_seconds
            } else {
                60
            };
            print!(
                "{}",
                easy_ares::service::systemd_unit(&exe, cli.home.as_deref(), stop + 30)
            );
            Ok(())
        }
    }
}

async fn serve(paths: Paths) -> Result<()> {
    let store = Arc::new(Store::open(paths)?);
    let data = store.snapshot();
    let listen = parse_listen(&data.server.listen)?;
    let state = AppState::new(store.clone());
    if data.ares.start_on_launch && data.applied.is_some() {
        let supervisor = state.supervisor.clone();
        tokio::spawn(async move {
            if let Err(error) = supervisor.start().await {
                tracing::error!("starting Ares: {error}");
            }
        });
    }

    let app = easy_ares::app(state.clone());
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding http://{listen}"))?;
    let local = listener.local_addr().unwrap_or(listen);
    tracing::info!("Easy-Ares listening on http://{local}");
    if data.server.admin_auth == "localhost" {
        tracing::info!(
            "admin access is tokenless on loopback; remote access needs the admin token"
        );
    }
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
    tokio::select! {
        result = &mut server => {
            result.context("serving HTTP")?;
        }
        _ = shutdown_signal() => {
            state.shutdown();
            if tokio::time::timeout(std::time::Duration::from_secs(10), &mut server)
                .await
                .is_err()
            {
                tracing::warn!("HTTP server did not drain within 10 seconds");
            }
        }
    }
    state.supervisor.shutdown().await;
    Ok(())
}

async fn shutdown_signal() {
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

async fn doctor(paths: Paths) -> Result<()> {
    let store = Store::open(paths)?;
    let data = store.snapshot();
    println!("Easy-Ares {}", env!("CARGO_PKG_VERSION"));
    println!("data directory: {}", store.paths.home.display());
    println!("config file:    {}", store.paths.config_file.display());
    println!("listen:         {}", data.server.listen);
    println!("Ares internal:  {}", data.ares.internal_listen);
    println!("Ares binary:    {}", data.ares.binary);
    match easy_ares::util::which(&data.ares.binary) {
        Some(path) => println!("resolved:       {}", path.display()),
        None => println!("resolved:       NOT FOUND"),
    }
    match easy_ares::ares::validate_binary(&data.ares.binary, &data.ares.working_dir).await {
        Ok(info) => println!("ares --version: {}", info.raw),
        Err(error) => println!("ares --version: {error}"),
    }
    let output = tokio::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,name,memory.total",
            "--format=csv,noheader",
        ])
        .output()
        .await;
    match output {
        Ok(output) if output.status.success() => {
            println!("GPUs:\n{}", String::from_utf8_lossy(&output.stdout).trim());
        }
        _ => println!("GPUs: nvidia-smi unavailable"),
    }
    for dir in &data.models.directories {
        let path = easy_ares::util::expand_path(dir, None);
        println!(
            "models:         {} ({})",
            path.display(),
            if path.is_dir() { "present" } else { "missing" }
        );
    }
    println!("configs:        {}", data.configs.len());
    println!(
        "favorites:      {}",
        data.configs.iter().filter(|c| c.favorite).count()
    );
    println!("applied:        {}", data.applied.is_some());
    Ok(())
}

fn model_info(path: &std::path::Path) -> Result<()> {
    let layout = easy_ares::gguf::read_layout(path)
        .with_context(|| format!("reading {}", path.display()))?;
    for (key, value) in &layout.metadata {
        println!("{key} = {value}");
    }
    // Tensors grouped by name with the block number taken out, so a model's
    // repeating layers read as one line each.
    let mut groups: std::collections::BTreeMap<String, (u64, u64, String)> = Default::default();
    for tensor in &layout.tensors {
        let name = tensor
            .name
            .split('.')
            .map(|part| {
                if part.parse::<u64>().is_ok() {
                    "N"
                } else {
                    part
                }
            })
            .collect::<Vec<_>>()
            .join(".");
        let entry = groups.entry(name).or_insert((0, 0, String::new()));
        entry.0 += 1;
        entry.1 += tensor.bytes;
        entry.2 = format!("{:?} type {}", tensor.dims, tensor.kind);
    }
    println!();
    for (name, (count, bytes, example)) in &groups {
        println!(
            "{name:<48} x{count:<4} {:>10.1} MiB  {example}",
            *bytes as f64 / 1048576.0
        );
    }
    println!(
        "\n{} tensors, {:.2} GiB of tensor data",
        layout.tensors.len(),
        layout.tensor_bytes() as f64 / 1073741824.0
    );
    Ok(())
}
