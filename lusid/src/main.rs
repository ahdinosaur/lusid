use clap::Parser;

use lusid::{Cli, DEFAULT_LOG, get_config, log, run};

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let config = match get_config(&cli).await {
        Ok(c) => c,
        Err(error) => {
            // No config, so no log level from it: the flag's, or the default.
            log::install(cli.log.as_deref().unwrap_or(DEFAULT_LOG));
            tracing::error!("{error}");
            std::process::exit(1);
        }
    };

    log::install(&config.log);

    if let Err(error) = run(cli, config).await {
        tracing::error!("{error}");
        std::process::exit(error.exit_code());
    }
}
