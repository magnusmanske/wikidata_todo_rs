use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use std::sync::Arc;
use wikidata_todo_rs::jobs::{self, Command};
use wikidata_todo_rs::secrets::Secrets;
use wikidata_todo_rs::{config::Config, sandbox, state::AppState, web};
use wikimisc::sandbox::SandboxStatus;
use wikimisc::telemetry::Telemetry;

#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

/// The wikidata-todo web service; or, with a command, one of its jobs.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Path to the JSON configuration file.
    #[arg(long, default_value = "config.json")]
    config: PathBuf,
    /// Port to listen on. Toolforge sets `PORT`.
    #[arg(long, env = "PORT", default_value_t = 8000)]
    port: u16,
    #[command(subcommand)]
    command: Option<Command>,
}

fn main() -> Result<()> {
    wikimisc::logging::init();
    let cli = Cli::parse();
    let config = Config::load(&cli.config)?;
    let secrets = Secrets::load(&config, cli.command.as_ref())?;
    std::fs::create_dir_all(&config.state_dir)
        .with_context(|| format!("cannot create {}", config.state_dir.display()))?;
    let env_override = std::env::var("WIKIDATA_TODO_SANDBOX").ok();
    let mode = wikimisc::sandbox::mode_from(config.sandbox.as_deref(), env_override.as_deref());
    let policy = sandbox::policy(&config, cli.command.as_ref(), cli.port);
    let status = wikimisc::sandbox::enforce(mode, &policy)?;
    let abi = wikimisc::sandbox::support().abi();
    // Restrict the process while it is still single-threaded, then build the
    // Tokio runtime whose worker threads inherit the sandbox.
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    runtime.block_on(run(cli, config, secrets, status, abi))
}

/// Runs the web service or the selected job inside the runtime.
async fn run(cli: Cli, config: Config, secrets: Secrets, sandbox_status: SandboxStatus, sandbox_abi: u8) -> Result<()> {
    if let Some(command) = cli.command {
        sandbox::report_telemetry(sandbox_status, sandbox_abi);
        let state = AppState::new(config, secrets)?;
        return jobs::run(command, &state).await;
    }
    // `server::serve` drains requests on SIGTERM, then sends the final push.
    Telemetry::builder("web")
        .config(&config.telemetry)
        .version(env!("CARGO_PKG_VERSION"))
        .handle_signals(false)
        .install_or_log();
    sandbox::report_telemetry(sandbox_status, sandbox_abi);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", cli.port)).await?;
    tracing::info!("listening on http://{}", listener.local_addr()?);
    let state = AppState::new(config, secrets)?;
    wikimisc::server::serve(listener, web::router(Arc::new(state))).await?;
    Ok(())
}
