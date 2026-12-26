use sr_discovery::config::HostSettings;
use sr_discovery::dns::{self, rclass, rtype, Message, RData, Record};
use sr_discovery::json;
use sr_discovery::mdns::{AdvertiseInfo, MdnsConfig};
use std::time::Instant;

fn main() {
    let iters = 100_000u64;

    // DNS encode
    let mut msg = Message::default();
    msg.flags.qr = true;
    msg.flags.aa = true;
    msg.answers.push(Record {
        name: "_superremote._udp.local".into(),
        rtype: rtype::PTR,
        rclass: rclass::IN,
        ttl: 4500,
        data: RData::Ptr("My Host._superremote._udp.local".into()),
    });
    let t = Instant::now();
    for _ in 0..iters {
        let _ = dns::encode(&msg);
    }
    let enc = t.elapsed();

    // DNS decode
    let bytes = dns::encode(&msg).unwrap();
    let t = Instant::now();
    for _ in 0..iters {
        let _ = dns::decode(&bytes);
    }
    let dec = t.elapsed();

    // Config to_kv/from_kv
    let s = HostSettings::default();
    let t = Instant::now();
    for _ in 0..iters {
        let text = s.to_kv();
        let _ = HostSettings::from_kv(&text);
    }
    let cfg = t.elapsed();

    // JSON parse
    let j = r#"{"name":"Host","fps":60,"bitrate_cap_kbps":20000,"codec":"h264","pairing_required":true}"#;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = json::parse(j);
    }
    let jp = t.elapsed();

    println!("iters={}", iters);
    println!(
        "dns encode: {:?} ({:.0} ns/op)",
        enc,
        enc.as_nanos() as f64 / iters as f64
    );
    println!(
        "dns decode: {:?} ({:.0} ns/op)",
        dec,
        dec.as_nanos() as f64 / iters as f64
    );
    println!(
        "config kv roundtrip: {:?} ({:.0} ns/op)",
        cfg,
        cfg.as_nanos() as f64 / iters as f64
    );
    println!(
        "json parse: {:?} ({:.0} ns/op)",
        jp,
        jp.as_nanos() as f64 / iters as f64
    );
    let _ = (
        AdvertiseInfo {
            instance: "x".into(),
            host_name: "h.local".into(),
            port: 1,
            fingerprint: "f".into(),
            codecs: vec![],
            pairing_required: true,
            version: "1".into(),
            addresses: vec![],
        },
        MdnsConfig::default(),
    );
}
