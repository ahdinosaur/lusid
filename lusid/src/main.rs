use clap::Parser;
use tracing_subscriber::{EnvFilter, fmt};

use lusid::{Cli, DEFAULT_LOG, get_config, run};

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let config = match get_config(&cli).await {
        Ok(c) => c,
        Err(error) => {
            // No config, so no log level from it: the flag's, or the default.
            install_tracing(cli.log.as_deref().unwrap_or(DEFAULT_LOG));
            tracing::error!("{error}");
            std::process::exit(1);
        }
    };

    install_tracing(&config.log);

    if let Err(error) = run(cli, config).await {
        tracing::error!("{error}");
        std::process::exit(error.exit_code());
    }
}

/// Install the log, which writes to stderr: stdout is the terminal UI's,
/// or under `--json` the worker's stream and nothing else.
///
/// A line stderr does not take is dropped, with no word of it. The
/// builder's default reports a failed write through `eprintln!`, which
/// panics where stderr is gone, as after a terminal has closed: `lusid`
/// would then end with a panic's code, and never with its own
/// (tracing-subscriber 0.3.23, `SubscriberBuilder::default` in
/// `src/fmt/mod.rs` and `on_event` in `src/fmt/fmt_layer.rs`).
pub fn install_tracing(level: &str) {
    let filter = EnvFilter::try_new(level).unwrap_or_else(|_| EnvFilter::new("info"));
    fmt()
        .log_internal_errors(false)
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .with_target(true)
        .with_level(true)
        .with_ansi(true)
        .init();
}
