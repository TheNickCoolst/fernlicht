//! A real host that prints the client's input instead of acting on it, to try
//! a client without it clicking around on this machine:
//! `cargo run --release -p sr-host --example input_log -- --key <secret>`.

use std::sync::atomic::AtomicBool;

use sr_core::{Error, InputEvent, InputInjector, Result};
use sr_host::cli::{self, Outcome};
use sr_host::{logger, session};

struct Print;

impl InputInjector for Print {
    fn inject(&mut self, event: &InputEvent) -> Result<()> {
        println!("{event:?}");
        Ok(())
    }
}

fn main() -> Result<()> {
    let config = match cli::parse_args(std::env::args().skip(1)) {
        Ok(Outcome::Run { config, .. }) => config,
        Ok(_) => return Ok(()),
        Err(e) => return Err(Error::InvalidArgument(e)),
    };
    logger::init(config.log_level);
    session::run_daemon_with(&config, &AtomicBool::new(false), || Ok(Box::new(Print)))
}
