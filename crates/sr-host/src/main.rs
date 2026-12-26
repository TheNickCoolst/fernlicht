//! `srhost` — SuperRemote host daemon.

use sr_host::cli::{self, Outcome};
use sr_host::logger;
use sr_host::session;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let outcome = match cli::parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("srhost: {e}");
            eprintln!("Try 'srhost --help'.");
            std::process::exit(2);
        }
    };

    match outcome {
        Outcome::Help => {
            print!("{}", cli::HELP);
        }
        Outcome::Version => {
            println!("srhost {}", env!("CARGO_PKG_VERSION"));
        }
        Outcome::Run {
            mut config,
            warnings,
        } => {
            if config.key.is_none() {
                config.key = std::env::var("SR_KEY").ok().filter(|k| !k.is_empty());
            }
            let level = logger::resolve_level(config.log_level);
            logger::init(level);
            for w in &warnings {
                log::warn!("config: {w}");
            }
            session::install_stop_handlers();
            let stop = session::stop_flag();
            let result = if config.test_pattern {
                log::info!(
                    "starting test-pattern session: codec={} bitrate={}kbps fps={} size={}x{}",
                    config.codec,
                    config.bitrate_kbps,
                    config.fps,
                    config.pattern_width,
                    config.pattern_height
                );
                session::run_loopback(&config, stop)
            } else {
                session::run_daemon(&config, stop)
            };
            if let Err(e) = result {
                log::error!("fatal: {e}");
                std::process::exit(1);
            }
        }
    }
}
