//! UDP impairment proxy between two ports.
//!
//! Example:
//!   sr-netsim --listen 127.0.0.1:7100 --to 127.0.0.1:7000 --delay-ms 20 --loss 0.01 --stats

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{}", sr_testkit::proxy::usage());
        return;
    }
    if let Err(e) = sr_testkit::proxy::run_from_args(&args) {
        eprintln!("sr-netsim: {e}");
        std::process::exit(1);
    }
}
