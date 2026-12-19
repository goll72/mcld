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
    /// Log every LSP notification/request and the document state it
    /// touched to a file (never stdout — that is the protocol channel).
    /// Use it to debug a real editor session: run mcld from the editor with
    /// `--debug`, reproduce, then read the log file.
    #[arg(long, short = 'd', global = true)]
    debug: bool,
    /// Where to write the debug log (default: `mcld-debug.log` next to the
    /// cwd, or `/tmp/mcld-debug.log` when the cwd is not writable).
    #[arg(long, global = true, value_name = "PATH")]
    log_file: Option<PathBuf>,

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
    init_logging(cli.debug, cli.log_file.as_deref());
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
/// filter, `MCLD_LOG_FILE` (optional) mirrors logs to a file. With
/// `--debug` the filter drops to `debug` and the file defaults to
/// `mcld-debug.log` in the cwd (`/tmp/mcld-debug.log` as a fallback), so a
/// real editor session can be diagnosed after the fact.
fn init_logging(debug: bool, log_file: Option<&std::path::Path>) {
    use tracing_subscriber::{fmt, EnvFilter};

    let filter = if debug {
        EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| EnvFilter::new("mcld=debug,async_lsp=debug"))
    } else {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))
    };
    // --debug picks the default file; MCLD_LOG_FILE always wins when set.
    let effective_file: Option<PathBuf> = match std::env::var("MCLD_LOG_FILE") {
        Ok(path) if !path.is_empty() => Some(PathBuf::from(path)),
        _ if debug => Some(
            log_file
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| default_debug_log_path()),
        ),
        _ => None,
    };
    match effective_file {
        Some(path) => {
            // Truncate on --debug runs so a stale session cannot confuse
            // the next one; appending keeps RUST_LOG-only runs intact.
            match std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(debug)
                .append(!debug)
                .open(&path)
            {
                Ok(file) => {
                    let _ = fmt()
                        .with_env_filter(filter)
                        .with_writer(std::sync::Mutex::new(file))
                        .with_ansi(false)
                        .try_init();
                    if debug {
                        eprintln!("mcld: debug log -> {}", path.display());
                    }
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
    let stdlib = StdlibIndex::build();
    tracing::info!(
        stdlib_modules = stdlib.modules.len(),
        stdlib_symbols = stdlib.all_symbols().count(),
        "mcld server starting"
    );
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

/// Where `--debug` writes when neither `--log-file` nor `MCLD_LOG_FILE`
/// says otherwise: `mcld-debug.log` in the cwd, falling back to the system
/// temp dir when the cwd is read-only.
fn default_debug_log_path() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let candidate = cwd.join("mcld-debug.log");
    if std::fs::File::create(&candidate).is_ok() {
        return candidate;
    }
    std::env::temp_dir().join("mcld-debug.log")
}
