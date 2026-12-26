//! UDP impairment proxy engine and CLI argument parser for `sr-netsim`.
//!
//! The proxy sits between a client and a host, forwarding datagrams in both
//! directions through two independent [`Netsim`] engines (one per direction).
//! It reuses the existing impairment engine, so all configured impairments
//! (delay, jitter, loss, Gilbert-Elliott, reorder, duplication, bandwidth cap)
//! apply transparently to real UDP traffic.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::netsim::{ImpairmentConfig, Netsim};

/// Parsed command-line arguments for `sr-netsim`.
#[derive(Debug, Clone)]
pub struct ProxyArgs {
    /// Address the proxy listens on (client connects here).
    pub listen: SocketAddr,
    /// Address of the upstream host.
    pub to: SocketAddr,
    /// Impairment applied to the client -> host direction.
    pub forward: ImpairmentConfig,
    /// Impairment applied to the host -> client direction.
    pub reverse: ImpairmentConfig,
    /// PRNG seed.
    pub seed: u64,
    /// Print one stats line per second.
    pub stats: bool,
    /// Maximum idle sleep interval in milliseconds (default 50).
    pub poll_ms: u64,
}

impl ProxyArgs {
    /// Validate the parsed arguments.
    pub fn validate(&self) -> std::result::Result<(), String> {
        self.forward.validate()?;
        self.reverse.validate()?;
        if self.poll_ms == 0 {
            return Err("poll-ms must be greater than zero".to_string());
        }
        Ok(())
    }
}

fn parse_addr(s: &str) -> std::result::Result<SocketAddr, String> {
    s.parse::<SocketAddr>()
        .map_err(|e| format!("invalid socket address '{s}': {e}"))
}

fn parse_f64(s: &str) -> std::result::Result<f64, String> {
    s.parse::<f64>()
        .map_err(|e| format!("invalid number '{s}': {e}"))
}

fn parse_usize(s: &str) -> std::result::Result<usize, String> {
    s.parse::<usize>()
        .map_err(|e| format!("invalid integer '{s}': {e}"))
}

fn parse_u64(s: &str) -> std::result::Result<u64, String> {
    s.parse::<u64>()
        .map_err(|e| format!("invalid integer '{s}': {e}"))
}

fn apply_impairment_flag(
    cfg: &mut ImpairmentConfig,
    flag: &str,
    value: &str,
) -> std::result::Result<(), String> {
    match flag {
        "delay-ms" => cfg.delay_ms = parse_f64(value)?,
        "jitter-ms" => cfg.jitter_ms = parse_f64(value)?,
        "loss" => cfg.loss = parse_f64(value)?,
        "ge-good-to-bad" => cfg.ge_p_good_to_bad = parse_f64(value)?,
        "ge-bad-to-good" => cfg.ge_p_bad_to_good = parse_f64(value)?,
        "ge-loss-bad" => cfg.ge_loss_bad = parse_f64(value)?,
        "reorder" => cfg.reorder = parse_f64(value)?,
        "reorder-delay-ms" => cfg.reorder_delay_ms = parse_f64(value)?,
        "duplicate" => cfg.duplicate = parse_f64(value)?,
        "bandwidth-kbps" => cfg.bandwidth_kbps = parse_f64(value)?,
        "bandwidth-steps" => {
            cfg.bandwidth_steps = value
                .split(',')
                .map(|step| {
                    let (ms, kbps) = step
                        .split_once(':')
                        .ok_or("bandwidth-steps wants <ms>:<kbps>,...")?;
                    Ok((parse_u64(ms)?, parse_f64(kbps)?))
                })
                .collect::<std::result::Result<_, String>>()?;
        }
        "queue-bytes" => cfg.queue_bytes = parse_usize(value)?,
        "keep-order" => cfg.keep_order = value == "true",
        "pause-ms" => cfg.pause_ms = parse_f64(value)?,
        "pause-every-ms" => cfg.pause_every_ms = parse_f64(value)?,
        "pause-steady" => cfg.pause_steady = value == "true",
        "pause-holds" => cfg.pause_holds = parse_usize(value)?,
        _ => return Err(format!("unknown impairment flag '{flag}'")),
    }
    Ok(())
}

const IMPAIRMENT_FLAGS: &[&str] = &[
    "delay-ms",
    "jitter-ms",
    "loss",
    "ge-good-to-bad",
    "ge-bad-to-good",
    "ge-loss-bad",
    "reorder",
    "reorder-delay-ms",
    "duplicate",
    "bandwidth-kbps",
    "bandwidth-steps",
    "queue-bytes",
    "keep-order",
    "pause-ms",
    "pause-every-ms",
    "pause-steady",
    "pause-holds",
];

/// Parse `sr-netsim` command-line arguments (without the program name).
pub fn parse_args(args: &[String]) -> std::result::Result<ProxyArgs, String> {
    let mut listen: Option<SocketAddr> = None;
    let mut to: Option<SocketAddr> = None;
    let mut forward = ImpairmentConfig::default();
    let mut reverse = ImpairmentConfig::default();
    let mut reverse_set = false;
    let mut seed: u64 = 1;
    let mut stats = false;
    let mut poll_ms: u64 = 50;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (arg.clone(), None),
        };
        let value = |i: &mut usize| -> std::result::Result<String, String> {
            if let Some(v) = inline.clone() {
                Ok(v)
            } else {
                *i += 1;
                if *i >= args.len() {
                    return Err(format!("missing value for {key}"));
                }
                Ok(args[*i].clone())
            }
        };

        match key.as_str() {
            "--listen" => {
                let v = value(&mut i)?;
                listen = Some(parse_addr(&v)?);
            }
            "--to" => {
                let v = value(&mut i)?;
                to = Some(parse_addr(&v)?);
            }
            "--seed" => {
                let v = value(&mut i)?;
                seed = parse_u64(&v)?;
            }
            "--stats" => {
                stats = true;
            }
            "--poll-ms" => {
                let v = value(&mut i)?;
                poll_ms = parse_u64(&v)?;
            }
            _ => {
                // impairment flags, possibly reversed
                let reversed = key.starts_with("--reverse-");
                let flag_name = if reversed {
                    key.trim_start_matches("--reverse-")
                } else {
                    key.trim_start_matches("--")
                };
                if IMPAIRMENT_FLAGS.contains(&flag_name) {
                    let v = value(&mut i)?;
                    if reversed {
                        apply_impairment_flag(&mut reverse, flag_name, &v)?;
                        reverse_set = true;
                    } else {
                        apply_impairment_flag(&mut forward, flag_name, &v)?;
                    }
                } else {
                    return Err(format!("unknown argument '{key}'"));
                }
            }
        }
        i += 1;
    }

    let listen = listen.ok_or_else(|| "missing --listen".to_string())?;
    let to = to.ok_or_else(|| "missing --to".to_string())?;

    if !reverse_set {
        reverse = forward.clone();
    }

    let args = ProxyArgs {
        listen,
        to,
        forward,
        reverse,
        seed,
        stats,
        poll_ms,
    };
    args.validate()?;
    Ok(args)
}

/// Usage text for the binary.
pub fn usage() -> &'static str {
    "sr-netsim --listen <addr> --to <addr> [impairment flags] [--seed N] [--stats] [--poll-ms N]\n\
     impairment flags: --delay-ms --jitter-ms --loss --ge-good-to-bad --ge-bad-to-good \\\n\
       --ge-loss-bad --reorder --reorder-delay-ms --duplicate --bandwidth-kbps --queue-bytes \\\n\
       --bandwidth-steps <ms>:<kbps>,... --keep-order true --pause-ms --pause-every-ms \\\n\
       --pause-steady true --pause-holds <datagrams>\n\
     reverse overrides: --reverse-<flag>"
}

/// Blocking UDP impairment proxy.
pub struct NetsimProxy {
    args: ProxyArgs,
}

impl NetsimProxy {
    /// Create a proxy from parsed arguments.
    pub fn new(args: ProxyArgs) -> Self {
        NetsimProxy { args }
    }

    /// Run the proxy until the process is killed. Returns only on I/O error.
    pub fn run(&self) -> io::Result<()> {
        let stop = Arc::new(AtomicBool::new(false));
        self.run_until(stop)
    }

    /// Run the proxy until `stop` becomes true. Returns `Ok(())` on stop.
    pub fn run_until(&self, stop: Arc<AtomicBool>) -> io::Result<()> {
        let cfg = &self.args;
        let sock_client = UdpSocket::bind(cfg.listen)?;
        sock_client.set_nonblocking(true)?;
        let sock_host = UdpSocket::bind("0.0.0.0:0")?;
        sock_host.set_nonblocking(true)?;

        let mut sim_fwd = Netsim::new(cfg.forward.clone(), cfg.seed);
        let mut sim_rev = Netsim::new(cfg.reverse.clone(), cfg.seed ^ 0x9E37_79B9_7F4A_7C15);

        let mut last_client: Option<SocketAddr> = None;
        let mut q_fwd: std::collections::VecDeque<(u64, Vec<u8>)> =
            std::collections::VecDeque::new();
        let mut q_rev: std::collections::VecDeque<(u64, Vec<u8>, SocketAddr)> =
            std::collections::VecDeque::new();

        let base = Instant::now();
        let mut last_stats = Instant::now();
        let mut buf = vec![0u8; 65536];
        let poll_ms = cfg.poll_ms.max(1);

        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let now_us = base.elapsed().as_micros() as u64;

            // client -> host (drain all available)
            loop {
                match sock_client.recv_from(&mut buf) {
                    Ok((n, src)) => {
                        last_client = Some(src);
                        let deliveries = sim_fwd.schedule(now_us, &buf[..n]);
                        for d in deliveries {
                            q_fwd.push_back((d.at_us, d.bytes));
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(ref e) if e.kind() == io::ErrorKind::TimedOut => break,
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }

            // host -> client (drain all available)
            loop {
                match sock_host.recv_from(&mut buf) {
                    Ok((n, _src)) => {
                        let deliveries = sim_rev.schedule(now_us, &buf[..n]);
                        if let Some(client) = last_client {
                            for d in deliveries {
                                q_rev.push_back((d.at_us, d.bytes, client));
                            }
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(ref e) if e.kind() == io::ErrorKind::TimedOut => break,
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }

            let mut now_us = base.elapsed().as_micros() as u64;

            // flush client -> host (reuse queue, no per-loop allocation)
            let n = q_fwd.len();
            for _ in 0..n {
                if let Some((at_us, bytes)) = q_fwd.pop_front() {
                    if at_us <= now_us {
                        let _ = sock_host.send_to(&bytes, cfg.to);
                    } else {
                        q_fwd.push_back((at_us, bytes));
                    }
                }
            }

            // flush host -> client
            let n = q_rev.len();
            for _ in 0..n {
                if let Some((at_us, bytes, dst)) = q_rev.pop_front() {
                    if at_us <= now_us {
                        let _ = sock_client.send_to(&bytes, dst);
                    } else {
                        q_rev.push_back((at_us, bytes, dst));
                    }
                }
            }

            if cfg.stats && last_stats.elapsed() >= Duration::from_secs(1) {
                let sf = sim_fwd.stats();
                let sr = sim_rev.stats();
                println!(
                    "fwd sent={} drop_loss={} drop_ovf={} delayed={} | rev sent={} drop_loss={} drop_ovf={} delayed={} qfwd={} qrev={}",
                    sf.sent, sf.dropped_loss, sf.dropped_overflow, sf.delayed,
                    sr.sent, sr.dropped_loss, sr.dropped_overflow, sr.delayed,
                    q_fwd.len(), q_rev.len()
                );
                last_stats = Instant::now();
            }

            // Sleep until next due packet or poll cap. No fixed extra sleep.
            now_us = base.elapsed().as_micros() as u64;
            let mut next_due = now_us.saturating_add(poll_ms.saturating_mul(1000));
            if let Some((at, _)) = q_fwd.front() {
                if *at < next_due {
                    next_due = *at;
                }
            }
            if let Some((at, _, _)) = q_rev.front() {
                if *at < next_due {
                    next_due = *at;
                }
            }
            let wait_us = next_due.saturating_sub(now_us);
            if wait_us > 0 {
                thread::sleep(Duration::from_micros(
                    wait_us.min(poll_ms.saturating_mul(1000)),
                ));
            }
        }
    }
}

/// Convenience: run a proxy from parsed args, printing usage on parse error.
pub fn run_from_args(args: &[String]) -> io::Result<()> {
    match parse_args(args) {
        Ok(pa) => {
            if let Err(e) = pa.validate() {
                eprintln!("invalid arguments: {e}");
                eprintln!("{}", usage());
                return Err(io::Error::new(io::ErrorKind::InvalidInput, e));
            }
            NetsimProxy::new(pa).run()
        }
        Err(e) => {
            eprintln!("{e}");
            eprintln!("{}", usage());
            Err(io::Error::new(io::ErrorKind::InvalidInput, e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_minimal() {
        let args = vec![
            "--listen".to_string(),
            "127.0.0.1:7100".to_string(),
            "--to".to_string(),
            "127.0.0.1:7000".to_string(),
        ];
        let pa = parse_args(&args).unwrap();
        assert_eq!(pa.listen.to_string(), "127.0.0.1:7100");
        assert_eq!(pa.to.to_string(), "127.0.0.1:7000");
        assert!(pa.forward.is_perfect());
        assert_eq!(pa.reverse, pa.forward);
    }

    #[test]
    fn parse_impairment_inline() {
        let args = vec![
            "--listen=127.0.0.1:7100".to_string(),
            "--to=127.0.0.1:7000".to_string(),
            "--delay-ms=5".to_string(),
            "--loss".to_string(),
            "0.1".to_string(),
            "--stats".to_string(),
        ];
        let pa = parse_args(&args).unwrap();
        assert_eq!(pa.forward.delay_ms, 5.0);
        assert_eq!(pa.forward.loss, 0.1);
        assert!(pa.stats);
        assert_eq!(pa.reverse, pa.forward);
    }

    #[test]
    fn parse_reverse_override() {
        let args = vec![
            "--listen".to_string(),
            "127.0.0.1:7100".to_string(),
            "--to".to_string(),
            "127.0.0.1:7000".to_string(),
            "--delay-ms".to_string(),
            "10".to_string(),
            "--reverse-delay-ms".to_string(),
            "2".to_string(),
        ];
        let pa = parse_args(&args).unwrap();
        assert_eq!(pa.forward.delay_ms, 10.0);
        assert_eq!(pa.reverse.delay_ms, 2.0);
    }

    #[test]
    fn parse_missing_listen_errors() {
        let args = vec!["--to".to_string(), "127.0.0.1:7000".to_string()];
        assert!(parse_args(&args).is_err());
    }

    #[test]
    #[ignore]
    fn bench_proxy_roundtrip() {
        use std::net::UdpSocket;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::thread;
        use std::time::{Duration, Instant};

        let host_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        host_sock
            .set_read_timeout(Some(Duration::from_millis(1)))
            .unwrap();
        let host_addr = host_sock.local_addr().unwrap();

        // Reserve a listen port for the proxy.
        let tmp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let listen_addr = tmp.local_addr().unwrap();
        drop(tmp);

        let args = ProxyArgs {
            listen: listen_addr,
            to: host_addr,
            forward: ImpairmentConfig::default(),
            reverse: ImpairmentConfig::default(),
            seed: 1,
            stats: false,
            poll_ms: 1,
        };
        let proxy = NetsimProxy::new(args);
        let stop = Arc::new(AtomicBool::new(false));
        let proxy_stop = stop.clone();
        let proxy_handle = thread::spawn(move || proxy.run_until(proxy_stop));

        let host_stop = stop.clone();
        let host_handle = thread::spawn(move || {
            let mut buf = [0u8; 64];
            while !host_stop.load(Ordering::Relaxed) {
                if let Ok((n, src)) = host_sock.recv_from(&mut buf) {
                    let _ = host_sock.send_to(&buf[..n], src);
                }
            }
        });

        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(1)))
            .unwrap();

        let count = 500usize;
        let start = Instant::now();
        for i in 0..count {
            let payload = [(i & 0xff) as u8; 8];
            let _ = client.send_to(&payload, listen_addr);
        }

        let deadline = start + Duration::from_secs(2);
        let mut received = 0usize;
        let mut buf = [0u8; 64];
        while Instant::now() < deadline && received < count {
            if client.recv_from(&mut buf).is_ok() {
                received += 1;
            }
        }

        stop.store(true, Ordering::SeqCst);
        let _ = proxy_handle.join();
        let _ = host_handle.join();

        println!(
            "proxy roundtrip: {received}/{count} replies in {:?}",
            start.elapsed()
        );
        assert!(received >= count * 9 / 10);
    }

    #[test]
    fn parse_missing_to_errors() {
        let args = vec!["--listen".to_string(), "127.0.0.1:7100".to_string()];
        assert!(parse_args(&args).is_err());
    }

    #[test]
    fn parse_poll_ms_zero_rejected() {
        let args = vec![
            "--listen".to_string(),
            "127.0.0.1:7100".to_string(),
            "--to".to_string(),
            "127.0.0.1:7000".to_string(),
            "--poll-ms".to_string(),
            "0".to_string(),
        ];
        assert!(parse_args(&args).is_err());
    }

    #[test]
    fn parse_seed_and_stats() {
        let args = vec![
            "--listen".to_string(),
            "127.0.0.1:7100".to_string(),
            "--to".to_string(),
            "127.0.0.1:7000".to_string(),
            "--seed".to_string(),
            "42".to_string(),
            "--stats".to_string(),
        ];
        let pa = parse_args(&args).unwrap();
        assert_eq!(pa.seed, 42);
        assert!(pa.stats);
    }

    #[test]
    fn proxy_forwards_without_fixed_sleep() {
        use std::net::UdpSocket;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::thread;
        use std::time::{Duration, Instant};

        let host_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        host_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let host_addr = host_sock.local_addr().unwrap();

        let tmp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let listen_addr = tmp.local_addr().unwrap();
        drop(tmp);

        let args = ProxyArgs {
            listen: listen_addr,
            to: host_addr,
            forward: ImpairmentConfig::default(),
            reverse: ImpairmentConfig::default(),
            seed: 1,
            stats: false,
            poll_ms: 1,
        };
        let proxy = NetsimProxy::new(args);
        let stop = Arc::new(AtomicBool::new(false));
        let proxy_stop = stop.clone();
        let proxy_handle = thread::spawn(move || proxy.run_until(proxy_stop));

        let host_stop = stop.clone();
        let host_handle = thread::spawn(move || {
            let mut buf = [0u8; 64];
            while !host_stop.load(Ordering::Relaxed) {
                match host_sock.recv_from(&mut buf) {
                    Ok((n, src)) => {
                        let _ = host_sock.send_to(&buf[..n], src);
                    }
                    Err(ref e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            || e.kind() == io::ErrorKind::TimedOut => {}
                    Err(_) => break,
                }
            }
        });

        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();

        // Warm up.
        client.send_to(b"ping", listen_addr).unwrap();
        let mut buf = [0u8; 64];
        let _ = client.recv_from(&mut buf);

        let start = Instant::now();
        client.send_to(b"pong", listen_addr).unwrap();
        let (n, _) = client.recv_from(&mut buf).unwrap();
        let elapsed = start.elapsed();
        assert_eq!(&buf[..n], b"pong");
        // Perfect link proxy should round-trip well under 100 ms locally.
        // This proves no fixed multi-second/polling delay in the loop.
        assert!(
            elapsed < Duration::from_millis(100),
            "roundtrip too slow: {:?}",
            elapsed
        );

        stop.store(true, Ordering::SeqCst);
        let _ = proxy_handle.join();
        let _ = host_handle.join();
    }

    #[test]
    fn parse_unknown_arg_errors() {
        let args = vec![
            "--listen".to_string(),
            "127.0.0.1:7100".to_string(),
            "--to".to_string(),
            "127.0.0.1:7000".to_string(),
            "--bogus".to_string(),
        ];
        assert!(parse_args(&args).is_err());
    }
}
