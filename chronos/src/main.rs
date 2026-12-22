//! Chronos: a local platform for building and running AI agents, teams and workflows.
mod api;
mod config;
mod db;
mod engine;
mod error;
mod evals;
mod goals;
mod knowledge;
mod models;
mod scheduler;
mod seed;
mod tools;
mod trace;
mod util;

use clap::Parser;
use std::{net::IpAddr, path::PathBuf, sync::Arc};

#[derive(Parser)]
#[command(version, about = "Chronos: build and run AI agents on your computer")]
struct Args {
    /// Port for the dashboard and the API
    #[arg(long, env = "CHRONOS_PORT", default_value_t = 7777)]
    port: u16,
    /// Address to listen on. Anything but this computer needs CHRONOS_KEY.
    #[arg(long, env = "CHRONOS_HOST", default_value = "127.0.0.1")]
    host: IpAddr,
    /// Folder for the database and the agents' workspace
    #[arg(long, env = "CHRONOS_DATA", default_value = "chronos-data")]
    data: PathBuf,
    /// Do not open the dashboard in the browser
    #[arg(long, env = "CHRONOS_NO_OPEN")]
    no_open: bool,
    /// Start without the example agents (first launch only)
    #[arg(long)]
    empty: bool,
}

type AnyError = Box<dyn std::error::Error>;

fn main() {
    // Read before any thread starts, because changing the environment later is not safe.
    let _ = dotenvy::dotenv();
    let args = Args::parse();
    let filter = tracing_subscriber::EnvFilter::try_from_env("CHRONOS_LOG").unwrap_or_else(|_| "chronos=info,warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).init();
    let runtime = tokio::runtime::Runtime::new().expect("async runtime");
    if let Err(e) = runtime.block_on(serve(args)) {
        eprintln!("Chronos could not start: {e}");
        std::process::exit(1);
    }
    // A blocked worker, such as a shell command that ignores its end, must not hold up the exit.
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
}

async fn serve(args: Args) -> Result<(), AnyError> {
    let key = std::env::var("CHRONOS_KEY").ok().filter(|k| !k.trim().is_empty());
    let local_only = args.host.is_loopback();
    if !local_only && key.is_none() {
        return Err("listening beyond this computer needs a key. Set CHRONOS_KEY to a long random value.".into());
    }
    // Claimed first: a second copy must not touch the database of the one already running.
    let listener = tokio::net::TcpListener::bind((args.host, args.port))
        .await
        .map_err(|e| format!("port {} is not available ({e}). Choose another with --port.", args.port))?;

    let workspace = args.data.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let file = args.data.join("chronos.db");
    let first = !file.exists();
    let db = Arc::new(db::Db::open(&file)?);
    let lost = db.recover()?;
    if lost > 0 {
        tracing::warn!("{lost} run(s) were interrupted when Chronos last stopped");
    }
    goals::recover(&db).map_err(|e| e.text())?;
    if first && !args.empty {
        seed::examples(&db).map_err(|e| e.text())?;
    }
    let engine = Arc::new(engine::Engine::new(db, workspace.canonicalize()?));
    engine.wake_all().map_err(|e| e.text())?;
    tokio::spawn(scheduler::poll(engine.clone()));

    let model = models::default_model();
    let data = util::plain_path(&args.data.canonicalize()?);
    println!();
    let app = Arc::new(api::App { engine, started: util::now(), data: data.clone(), key, local_only });
    let port = listener.local_addr()?.port();
    let url = format!("http://{}:{port}", if local_only { "localhost".into() } else { args.host.to_string() });
    println!("  Chronos is running at {url}");
    println!("  Data: {}", data.display());
    println!("  Default model: {} ({})", model.id, model.provider);
    if model.provider == models::demo::PROVIDER {
        println!("  No provider key was found, so agents use the offline demo model. See .env.example.");
    }
    println!("  Press Ctrl+C to stop.\n");
    if !args.no_open {
        let url = url.clone();
        // Opening a browser can block, and may be impossible, for example over SSH.
        tokio::task::spawn_blocking(move || {
            if open::that_detached(&url).is_err() {
                println!("  Open {url} in your browser.");
            }
        });
    }
    let stop = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    // Event streams stay open as long as their runs, so waiting for all of them could take minutes.
    tokio::select! {
        r = async { axum::serve(listener, api::router(app)).await } => r?,
        _ = stop => println!("\n  Stopped."),
    }
    Ok(())
}
