//! CLI + tokio main + async-lsp `MainLoop` bootstrap.

use std::path::PathBuf;

use async_lsp::concurrency::ConcurrencyLayer;
use async_lsp::panic::CatchUnwindLayer;
use async_lsp::server::LifecycleLayer;
use async_lsp::stdio;
use async_lsp::tracing::TracingLayer;
use async_lsp::MainLoop;
use clap::Parser;
use mcld::server::Backend;
use mcld::stdlib::StdlibIndex;
use tower::ServiceBuilder;

#[derive(Parser, Debug)]
#[command(name = "mcld", about = "Monocurl Language Server")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Parser, Debug)]
enum Command {
    /// Parse-check a single file and print diagnostics.
    Check {
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Check { file }) => {
            let stdlib = StdlibIndex::build();
            if let Err(msg) = mcld::check::run_check(&file, &stdlib) {
                eprintln!("{msg}");
                std::process::exit(1);
            }
        }
        None => run_server().await?,
    }
    Ok(())
}

/// Initialize the `tracing` subscriber: `RUST_LOG` controls the
/// filter, `MCLD_LOG_FILE` (optional) mirrors logs to a file. Without this
/// every `tracing` event — including async-lsp's own and panic trails —
/// is silently dropped.
fn init_logging() {
    use tracing_subscriber::{fmt, EnvFilter};

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    match std::env::var("MCLD_LOG_FILE") {
        Ok(path) if !path.is_empty() => {
            // Append to the file; ignore setup failures (stderr stays on).
            match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                Ok(file) => {
                    let _ = fmt()
                        .with_env_filter(filter)
                        .with_writer(std::sync::Mutex::new(file))
                        .with_ansi(false)
                        .try_init();
                }
                Err(_) => {
                    let _ = fmt().with_env_filter(filter).try_init();
                }
            }
        }
        _ => {
            let _ = fmt().with_env_filter(filter).try_init();
        }
    }
}

async fn run_server() -> Result<(), Box<dyn std::error::Error>> {
    init_logging();
    let stdlib = StdlibIndex::build();
    let (mainloop, _client) = MainLoop::new_server(move |client| {
        let backend = Backend::new(stdlib, client);
        let router = async_lsp::router::Router::from_language_server(backend);
        ServiceBuilder::new()
            .layer(TracingLayer::default())
            .layer(LifecycleLayer::default())
            .layer(CatchUnwindLayer::default())
            .layer(ConcurrencyLayer::default())
            .service(router)
    });
    let (stdin, stdout) = (
        stdio::PipeStdin::lock_tokio().unwrap(),
        stdio::PipeStdout::lock_tokio().unwrap(),
    );
    mainloop.run_buffered(stdin, stdout).await?;
    Ok(())
}
