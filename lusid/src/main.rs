use lusid::{Cli, DEFAULT_LOG, get_config, log, run};

fn main() {
    // Before the runtime starts a thread, and so before anything else
    // opens a handle: a worker that outlives `lusid` holds nothing
    // `lusid` was started with.
    #[cfg(windows)]
    let kept = lusid::handles::keep_to_this_process();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("lusid's runtime starts");
    runtime.block_on(async {
        let cli = Cli::read();
        let config = match get_config(&cli).await {
            Ok(c) => c,
            Err(error) => {
                // No config, so no log level from it: the flag's, or the
                // default.
                log::install(cli.log.as_deref().unwrap_or(DEFAULT_LOG));
                #[cfg(windows)]
                kept.said();
                tracing::error!("{error}");
                std::process::exit(1);
            }
        };

        log::install(&config.log);
        #[cfg(windows)]
        kept.said();

        if let Err(error) = run(cli, config).await {
            tracing::error!("{error}");
            std::process::exit(error.exit_code());
        }
    });
    // On Windows tokio reads what a child writes on a thread that blocks
    // (tokio 1.52.3, `src/process/windows.rs`), and a runtime that is
    // dropped waits for each such read. `lusid mcp` ends while a run it
    // started is in flight, and would stay until each read of that run's
    // two streams returned, which may be the run's end. So the runtime ends
    // here with no wait: `lusid` has said and written all it will.
    #[cfg(windows)]
    runtime.shutdown_background();
}
