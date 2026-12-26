use sr_discovery::dns::{self, rtype};
use sr_discovery::mdns::{AdvertiseInfo, Advertiser, BrowseConfig, Browser, MdnsConfig};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn main() {
    // DNS round-trip throughput
    let q = dns::build_query("_superremote._udp.local", rtype::PTR);
    let iters = 100_000u64;
    let t = Instant::now();
    for _ in 0..iters {
        let b = dns::encode(&q).unwrap();
        let _ = dns::decode(&b).unwrap();
    }
    let dns_ns = t.elapsed().as_nanos() as f64 / iters as f64;

    // Advertiser + browser loopback discovery
    let info = AdvertiseInfo {
        instance: "Demo".into(),
        host_name: "demo.local".into(),
        port: 7000,
        fingerprint: "demo".into(),
        codecs: vec![sr_core::Codec::H264],
        pairing_required: true,
        version: "1".into(),
        addresses: vec![],
    };
    let cfg = MdnsConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        multicast_group: std::net::Ipv4Addr::from(sr_discovery::MDNS_GROUP_V4),
        interface: Some(std::net::Ipv4Addr::LOCALHOST),
        enable_v6: false,
        announce: true,
    };
    let mut adv = Advertiser::start(info, cfg).unwrap();
    let addr = adv.local_addr();

    let (tx, rx) = mpsc::channel();
    let bcfg = BrowseConfig {
        query_targets: vec![addr],
        poll_timeout: Duration::from_millis(100),
        interface: Some(std::net::Ipv4Addr::LOCALHOST),
        include_v6: false,
        active: true,
        refresh_interval: Duration::from_secs(1),
    };
    let mut browser = Browser::start(bcfg, tx).unwrap();

    let t0 = Instant::now();
    let mut found_latency = None;
    for _ in 0..50 {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(200)) {
            if matches!(ev, sr_discovery::mdns::DiscoveryEvent::Found(_)) {
                found_latency = Some(t0.elapsed());
                break;
            }
        }
    }
    // Config + JSON throughput
    let s = sr_discovery::config::HostSettings::default();
    let t = Instant::now();
    for _ in 0..iters {
        let text = s.to_kv();
        let _ = sr_discovery::config::HostSettings::from_kv(&text);
    }
    let cfg_ns = t.elapsed().as_nanos() as f64 / iters as f64;
    let j = r#"{"name":"Host","fps":60}"#;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = sr_discovery::json::parse(j);
    }
    let json_ns = t.elapsed().as_nanos() as f64 / iters as f64;

    println!("dns roundtrip: {:.0} ns", dns_ns);
    println!("config kv roundtrip: {:.0} ns", cfg_ns);
    println!("json parse: {:.0} ns", json_ns);
    println!("discovery found latency: {:?}", found_latency);
    println!("browser cache size: {}", browser.cache().len());

    browser.stop();
    adv.stop();
}
