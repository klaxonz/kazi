use std::process::ExitCode;

use clap::Parser as _;

#[tokio::main]
async fn main() -> ExitCode {
    init_tracing();
    let cli = kazi::cli::Cli::parse();
    match kazi::cli::execute(cli).await {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            // `{e:#}` already prints the whole cause chain — the extra loop
            // printed every cause a second time
            eprintln!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Structured logging is opt-in via `KAZI_LOG` (e.g. `KAZI_LOG=debug cargo run`).
fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("off"));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .try_init();
}
