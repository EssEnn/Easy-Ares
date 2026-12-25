use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use easy_ares::store::{Paths, Store};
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
    /// Open the desktop app: the dashboard in a window, Ares behind a tray
    /// icon (the default in a desktop session).
    #[cfg(feature = "desktop")]
    Desktop,
    /// Run the web dashboard and OpenAI-compatible gateway without a window
    /// (the default without a desktop session, or in a build without one).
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
        /// balanced, context or speed.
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
        /// By default 5 for a result with no VRAM to spare (the longest
        /// context, or the longest that keeps the drafter), else 0.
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

fn main() -> Result<()> {
    #[cfg(feature = "desktop")]
    easy_ares::desktop::prepare_environment();
    easy_ares::util::install_tls_provider();
    let mut cli = Cli::parse();
    let command = cli.command.take().unwrap_or_else(default_command);
    let paths = Paths::discover_from(cli.home.clone())?;
    // stdout carries the MCP protocol, so MCP logs go to stderr and stay quiet.
    let mcp = matches!(command, Command::Mcp { .. });
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(if mcp { "warn" } else { "info" }));
    let logs = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false);
    #[cfg(feature = "desktop")]
    if matches!(command, Command::Desktop) {
        // Started from a menu, nobody sees stderr: the log goes to a file too.
        // The first start makes the folder; a log that cannot be written is no
        // reason not to open the window.
        use tracing_subscriber::fmt::writer::MakeWriterExt;
        let log = easy_ares::desktop::log_file(&paths);
        // One earlier log is kept once it passes 10 MB, so it does not grow
        // without end.
        if std::fs::metadata(&log).is_ok_and(|m| m.len() > 10 << 20) {
            let _ = std::fs::rename(&log, log.with_extension("log.1"));
        }
        let file = log
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log)
            });
        let logs = logs.with_ansi(false);
        match file {
            Ok(file) => logs
                .with_writer(std::io::stderr.and(std::sync::Mutex::new(file)))
                .init(),
            Err(error) => {
                logs.with_writer(std::io::stderr).init();
                tracing::warn!("no log file {}: {error}", log.display());
            }
        }
        return easy_ares::desktop::run(paths);
    }
    if mcp {
        logs.with_writer(std::io::stderr).init();
    } else {
        logs.init();
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?
        .block_on(run(cli, command, paths))
}

/// The desktop app in a desktop session (when built with it), else `serve`.
fn default_command() -> Command {
    #[cfg(feature = "desktop")]
    if easy_ares::desktop::available() {
        return Command::Desktop;
    }
    Command::Serve
}

async fn run(cli: Cli, command: Command, paths: Paths) -> Result<()> {
    match command {
        #[cfg(feature = "desktop")]
        Command::Desktop => unreachable!("the desktop app runs before the runtime"),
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
            let env_path = |key: &str| {
                std::env::var_os(key)
                    .map(std::path::PathBuf::from)
                    .and_then(|path| path.canonicalize().ok())
            };
            let exe =
                easy_ares::service::unit_program(exe, env_path("APPDIR"), env_path("APPIMAGE"));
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
    easy_ares::server::run(store, easy_ares::server::shutdown_signal(), |_| {}).await
}

async fn doctor(paths: Paths) -> Result<()> {
    // A running Easy-Ares (the desktop app, a service) holds the store, so
    // its settings are read without it.
    let running = Store::locked_by_other(&paths);
    let data = if running {
        Store::read_unlocked(&paths)?
    } else {
        Store::open(paths.clone())?.snapshot()
    };
    println!("Easy-Ares {}", env!("CARGO_PKG_VERSION"));
    println!("data directory: {}", paths.home.display());
    println!("config file:    {}", paths.config_file.display());
    println!("running:        {}", if running { "yes" } else { "no" });
    println!("listen:         {}", data.server.listen);
    println!("Ares internal:  {}", data.ares.internal_listen);
    // Ares runs only from a build Easy-Ares made and stored.
    let builds = easy_ares::builds::Builds::open(paths.builds_dir.clone());
    match (builds.active(), builds.current_binary()) {
        (Some(build), Some(program)) => {
            println!("Ares build:     {} ({program})", build.name());
            match easy_ares::ares::validate_binary(&program, &data.ares.working_dir).await {
                Ok(info) => println!("ares --version: {}", info.raw),
                Err(error) => println!("ares --version: {error}"),
            }
        }
        _ => println!("Ares build:     {}", easy_ares::builds::NO_BUILD),
    }
    println!(
        "Ares releases:  {}{}",
        data.ares.releases.repository,
        if data.ares.releases.prereleases {
            " (with pre-releases)"
        } else {
            ""
        }
    );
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
