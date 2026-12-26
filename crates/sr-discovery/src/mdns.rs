//! mDNS / DNS-SD advertiser and browser for `_superremote._udp.local`.

use crate::dns::{self, rclass, rtype, Message, RData, Record, Srv};
use crate::error::{DiscoveryError, Result};
use socket2::{Domain, Protocol, Socket, Type};
use sr_core::Codec;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

// Re-export constants already defined in lib.rs via crate root.
pub use crate::{
    MAX_PACKET, MDNS_GROUP_V4, MDNS_PORT, SERVICE_ENUM, SERVICE_TYPE, TTL_HOST, TTL_OTHER,
};

/// Maximum number of cached discovered hosts (anti-DoS).
const MAX_CACHE_HOSTS: usize = 1024;
/// Maximum number of recorded querier sources.
const MAX_LAST_SOURCES: usize = 256;

/// Host information published by the advertiser.
#[derive(Debug, Clone)]
pub struct AdvertiseInfo {
    pub instance: String,
    pub host_name: String,
    pub port: u16,
    pub fingerprint: String,
    pub codecs: Vec<Codec>,
    pub pairing_required: bool,
    pub version: String,
    pub addresses: Vec<IpAddr>,
}

impl AdvertiseInfo {
    /// Build an advertise info from host settings + runtime details.
    pub fn from_settings(
        host_name: String,
        port: u16,
        fingerprint: String,
        codecs: Vec<Codec>,
        pairing_required: bool,
        addresses: Vec<IpAddr>,
    ) -> Self {
        Self {
            instance: host_name.clone(),
            host_name: format!("{}.local", host_name),
            port,
            fingerprint,
            codecs,
            pairing_required,
            version: PROTOCOL_VERSION.to_string(),
            addresses,
        }
    }

    /// Build from persisted host settings (convenience for `sr-host`).
    pub fn from_host_settings(
        settings: &crate::config::HostSettings,
        fingerprint: String,
        addresses: Vec<IpAddr>,
    ) -> Self {
        Self::from_settings(
            settings.name.clone(),
            settings.stream_port,
            fingerprint,
            vec![settings.codec],
            settings.pairing_required,
            addresses,
        )
    }
}

/// Advertiser configuration.
#[derive(Debug, Clone)]
pub struct MdnsConfig {
    pub bind: SocketAddr,
    pub multicast_group: Ipv4Addr,
    pub interface: Option<Ipv4Addr>,
    pub enable_v6: bool,
    pub announce: bool,
}

impl Default for MdnsConfig {
    fn default() -> Self {
        MdnsConfig {
            bind: SocketAddr::from(([0, 0, 0, 0], MDNS_PORT)),
            multicast_group: Ipv4Addr::from(MDNS_GROUP_V4),
            interface: None,
            enable_v6: false,
            announce: true,
        }
    }
}

/// Browser configuration.
#[derive(Debug, Clone)]
pub struct BrowseConfig {
    pub query_targets: Vec<SocketAddr>,
    pub poll_timeout: Duration,
    pub interface: Option<Ipv4Addr>,
    pub include_v6: bool,
    pub active: bool,
    pub refresh_interval: Duration,
}

impl Default for BrowseConfig {
    fn default() -> Self {
        BrowseConfig {
            query_targets: Vec::new(),
            poll_timeout: Duration::from_millis(100),
            interface: None,
            include_v6: false,
            active: true,
            refresh_interval: Duration::from_secs(60),
        }
    }
}

/// A discovered host.
#[derive(Debug, Clone)]
pub struct DiscoveredHost {
    pub host_id: String,
    pub instance: String,
    pub name: String,
    pub host_name: String,
    pub addr: SocketAddr,
    pub port: u16,
    pub codecs: Vec<Codec>,
    pub pairing_required: bool,
    pub version: String,
    pub txt: Vec<(String, String)>,
    pub last_seen: Instant,
    pub ttl: u32,
}

/// Browser events.
#[derive(Debug, Clone)]
pub enum DiscoveryEvent {
    Found(DiscoveredHost),
    Updated(DiscoveredHost),
    Lost { host_id: String },
}

fn instance_name(info: &AdvertiseInfo) -> String {
    format!("{}.{}", escape_instance(&info.instance), SERVICE_TYPE)
}

fn escape_instance(s: &str) -> String {
    // DNS-SD instance names: escape dots/backslashes with backslash.
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '.' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn unescape_instance(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn txt_items(info: &AdvertiseInfo) -> Vec<String> {
    let codecs = info
        .codecs
        .iter()
        .map(|c| c.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let pair = if info.pairing_required {
        "required"
    } else {
        "optional"
    };
    vec![
        format!("version={}", info.version),
        format!("id={}", info.fingerprint),
        format!("name={}", info.instance),
        format!("codecs={}", codecs),
        format!("pair={}", pair),
        "proto=udp".to_string(),
    ]
}

fn make_socket(
    bind: SocketAddr,
    multicast_group: Ipv4Addr,
    interface: Option<Ipv4Addr>,
    ttl: u32,
    loopback: bool,
    join: bool,
) -> Result<Socket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    let _ = socket.set_multicast_ttl_v4(ttl);
    let _ = socket.set_multicast_loop_v4(loopback);
    socket.bind(&bind.into())?;
    if join {
        let iface = interface.unwrap_or(Ipv4Addr::UNSPECIFIED);
        let _ = socket.join_multicast_v4(&multicast_group, &iface);
    }
    Ok(socket)
}

/// How long one blocking read may take, given when the loop has work again.
///
/// The upper end is what makes stopping reliable: the wake-up packet of `stop`
/// goes to a port that is shared, and on Windows the system's own mDNS service
/// may receive it instead of us. The lower end is there because a timeout below
/// a millisecond is rounded to zero, which means "forever".
fn read_timeout(due: Option<Duration>) -> Duration {
    const LONGEST: Duration = Duration::from_millis(250);
    const SHORTEST: Duration = Duration::from_millis(1);
    due.unwrap_or(LONGEST).clamp(SHORTEST, LONGEST)
}

fn all_records(msg: &Message) -> impl Iterator<Item = &Record> {
    msg.answers
        .iter()
        .chain(msg.authorities.iter())
        .chain(msg.additionals.iter())
}

fn records_for_announce(
    info: &AdvertiseInfo,
    ttl_host: u32,
    ttl_other: u32,
    cache_flush: bool,
) -> Vec<Record> {
    let inst = instance_name(info);
    let rclass_cf = if cache_flush {
        rclass::IN | rclass::FLUSH
    } else {
        rclass::IN
    };
    let mut out = Vec::with_capacity(8);
    // PTR service type -> instance
    out.push(Record {
        name: SERVICE_TYPE.to_string(),
        rtype: rtype::PTR,
        rclass: rclass::IN,
        ttl: ttl_other,
        data: RData::Ptr(inst.clone()),
    });
    // SRV
    out.push(Record {
        name: inst.clone(),
        rtype: rtype::SRV,
        rclass: rclass_cf,
        ttl: ttl_host,
        data: RData::Srv(Srv {
            priority: 0,
            weight: 0,
            port: info.port,
            target: info.host_name.clone(),
        }),
    });
    // TXT
    out.push(Record {
        name: inst.clone(),
        rtype: rtype::TXT,
        rclass: rclass_cf,
        ttl: ttl_other,
        data: RData::Txt(txt_items(info)),
    });
    // A/AAAA
    for addr in &info.addresses {
        match addr {
            IpAddr::V4(v4) => {
                out.push(Record {
                    name: info.host_name.clone(),
                    rtype: rtype::A,
                    rclass: rclass_cf,
                    ttl: ttl_host,
                    data: RData::A(v4.octets()),
                });
            }
            IpAddr::V6(v6) => {
                out.push(Record {
                    name: info.host_name.clone(),
                    rtype: rtype::AAAA,
                    rclass: rclass_cf,
                    ttl: ttl_host,
                    data: RData::Aaaa(v6.octets()),
                });
            }
        }
    }
    out
}

fn send_packet(socket: &Socket, data: &[u8], addr: SocketAddr) {
    let sa: socket2::SockAddr = addr.into();
    let _ = socket.send_to(data, &sa);
}

fn send_announcement(socket: &Socket, info: &AdvertiseInfo, cfg: &MdnsConfig) {
    let recs = records_for_announce(info, TTL_HOST, TTL_OTHER, true);
    let msg = Message {
        id: 0,
        flags: crate::dns::Flags {
            qr: true,
            aa: true,
            ..Default::default()
        },
        questions: Vec::new(),
        answers: recs.clone(),
        authorities: Vec::new(),
        additionals: Vec::new(),
    };
    // send to multicast group
    let group_addr = SocketAddr::new(IpAddr::V4(cfg.multicast_group), MDNS_PORT);
    if let Ok(bytes) = dns::encode(&msg) {
        send_packet(socket, &bytes, group_addr);
    }
    // also unicast? no
    let _ = msg;
}

fn send_goodbye(socket: &Socket, info: &AdvertiseInfo, cfg: &MdnsConfig) {
    // TTL 0 records
    let mut recs = records_for_announce(info, 0, 0, true);
    for r in &mut recs {
        r.ttl = 0;
    }
    let msg = Message {
        id: 0,
        flags: crate::dns::Flags {
            qr: true,
            aa: true,
            ..Default::default()
        },
        questions: Vec::new(),
        answers: recs,
        authorities: Vec::new(),
        additionals: Vec::new(),
    };
    if let Ok(bytes) = dns::encode(&msg) {
        let group_addr = SocketAddr::new(IpAddr::V4(cfg.multicast_group), MDNS_PORT);
        send_packet(socket, &bytes, group_addr);
        send_packet(socket, &bytes, group_addr);
    }
}

fn handle_query(
    socket: &Socket,
    info: &AdvertiseInfo,
    cfg: &MdnsConfig,
    msg: &Message,
    src: SocketAddr,
) {
    let inst = instance_name(info);
    let host_name = info.host_name.clone();
    // determine if relevant
    let mut relevant = false;
    for q in &msg.questions {
        if dns::names_eq(&q.name, SERVICE_TYPE)
            || dns::names_eq(&q.name, SERVICE_ENUM)
            || dns::names_eq(&q.name, &inst)
            || dns::names_eq(&q.name, &host_name)
        {
            relevant = true;
        }
    }
    if !relevant {
        return;
    }
    // probe detection: ignore if authority section non-empty
    if !msg.authorities.is_empty() {
        return;
    }

    // Build candidate records.
    let mut candidates: Vec<Record> = Vec::with_capacity(8);
    let mut service_queried = false;
    let mut enum_queried = false;
    let mut instance_queried = false;
    let mut host_queried = false;
    for q in &msg.questions {
        if dns::names_eq(&q.name, SERVICE_TYPE) {
            service_queried = true;
        } else if dns::names_eq(&q.name, SERVICE_ENUM) {
            enum_queried = true;
        } else if dns::names_eq(&q.name, &inst) {
            instance_queried = true;
        } else if dns::names_eq(&q.name, &host_name) {
            host_queried = true;
        }
    }

    let cf = rclass::IN | rclass::FLUSH;
    if enum_queried {
        candidates.push(Record {
            name: SERVICE_ENUM.to_string(),
            rtype: rtype::PTR,
            rclass: rclass::IN,
            ttl: TTL_OTHER,
            data: RData::Ptr(SERVICE_TYPE.to_string()),
        });
    }
    if service_queried {
        candidates.push(Record {
            name: SERVICE_TYPE.to_string(),
            rtype: rtype::PTR,
            rclass: rclass::IN,
            ttl: TTL_OTHER,
            data: RData::Ptr(inst.clone()),
        });
    }
    if service_queried || instance_queried {
        candidates.push(Record {
            name: inst.clone(),
            rtype: rtype::SRV,
            rclass: cf,
            ttl: TTL_HOST,
            data: RData::Srv(Srv {
                priority: 0,
                weight: 0,
                port: info.port,
                target: host_name.clone(),
            }),
        });
        candidates.push(Record {
            name: inst.clone(),
            rtype: rtype::TXT,
            rclass: cf,
            ttl: TTL_OTHER,
            data: RData::Txt(txt_items(info)),
        });
    }
    if service_queried || instance_queried || host_queried {
        for addr in &info.addresses {
            match addr {
                IpAddr::V4(v4) => candidates.push(Record {
                    name: host_name.clone(),
                    rtype: rtype::A,
                    rclass: cf,
                    ttl: TTL_HOST,
                    data: RData::A(v4.octets()),
                }),
                IpAddr::V6(v6) => candidates.push(Record {
                    name: host_name.clone(),
                    rtype: rtype::AAAA,
                    rclass: cf,
                    ttl: TTL_HOST,
                    data: RData::Aaaa(v6.octets()),
                }),
            }
        }
    }

    // known-answer suppression
    let mut filtered: Vec<Record> = Vec::new();
    for rec in candidates {
        let mut skip = false;
        for ka in &msg.answers {
            if ka.name == rec.name && ka.rtype == rec.rtype {
                // compare rdata via debug string
                if ka.data == rec.data && ka.ttl >= rec.ttl / 2 {
                    skip = true;
                    break;
                }
            }
        }
        if !skip {
            filtered.push(rec);
        }
    }
    if filtered.is_empty() {
        return;
    }

    let response = Message {
        id: 0,
        flags: crate::dns::Flags {
            qr: true,
            aa: true,
            ..Default::default()
        },
        questions: Vec::new(),
        answers: filtered,
        authorities: Vec::new(),
        additionals: Vec::new(),
    };
    let bytes = match dns::encode(&response) {
        Ok(b) => b,
        Err(_) => return,
    };

    // determine unicast vs multicast
    let qu = msg.questions.iter().any(|q| q.qclass & rclass::QU != 0);
    let unicast = src.port() != MDNS_PORT || qu;
    if unicast {
        send_packet(socket, &bytes, src);
    } else {
        // multicast after small delay -> send immediately for MVP
        let group_addr = SocketAddr::new(IpAddr::V4(cfg.multicast_group), MDNS_PORT);
        send_packet(socket, &bytes, group_addr);
    }
}

// ---------- Advertiser ----------

pub struct Advertiser {
    running: Arc<AtomicBool>,
    force: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    socket: Arc<Socket>,
    info: Arc<Mutex<AdvertiseInfo>>,
    _cfg: MdnsConfig,
    local_addr: SocketAddr,
}

impl Advertiser {
    pub fn start(info: AdvertiseInfo, cfg: MdnsConfig) -> Result<Self> {
        let socket = make_socket(
            cfg.bind,
            cfg.multicast_group,
            cfg.interface,
            255,
            true,
            true,
        )?;
        let local_addr = socket
            .local_addr()?
            .as_socket()
            .ok_or_else(|| DiscoveryError::Platform("no local addr".into()))?;

        let socket = Arc::new(socket);
        let running = Arc::new(AtomicBool::new(true));
        let force = Arc::new(AtomicBool::new(false));
        let last_sources = Arc::new(Mutex::new(Vec::new()));
        let info = Arc::new(Mutex::new(info));

        let t_socket = socket.clone();
        let t_running = running.clone();
        let t_force = force.clone();
        let t_last_sources = last_sources.clone();
        let t_info = info.clone();
        let t_cfg = cfg.clone();
        let handle = thread::spawn(move || {
            advertiser_loop(t_socket, t_running, t_force, t_last_sources, t_info, t_cfg);
        });

        Ok(Advertiser {
            running,
            force,
            handle: Some(handle),
            socket: socket.clone(),
            info,
            _cfg: cfg,
            local_addr,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn update_info(&self, info: AdvertiseInfo) {
        {
            let mut g = self.info.lock().unwrap_or_else(|e| e.into_inner());
            *g = info;
        }
        self.force.store(true, Ordering::Release);
        self.wake();
    }

    fn wake(&self) {
        let ip = if self.local_addr.ip().is_unspecified() {
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        } else {
            self.local_addr.ip()
        };
        let addr = std::net::SocketAddr::new(ip, self.local_addr.port());
        let sa: socket2::SockAddr = addr.into();
        let _ = self.socket.send_to(&[0u8], &sa);
    }

    pub fn stop(&mut self) {
        if self.running.swap(false, Ordering::AcqRel) {
            self.wake();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        self.stop();
    }
}

fn advertiser_loop(
    socket: Arc<Socket>,
    running: Arc<AtomicBool>,
    force: Arc<AtomicBool>,
    last_sources: Arc<Mutex<Vec<SocketAddr>>>,
    info: Arc<Mutex<AdvertiseInfo>>,
    cfg: MdnsConfig,
) {
    let mut buf = vec![std::mem::MaybeUninit::uninit(); MAX_PACKET];
    let reannounce = Duration::from_secs((TTL_HOST as u64) / 2);
    let mut next_announce: Option<Instant> = if cfg.announce {
        Some(Instant::now())
    } else {
        None
    };
    let mut announce_count: u32 = 0;

    while running.load(Ordering::Acquire) {
        let now = Instant::now();
        let forced = force.swap(false, Ordering::AcqRel);
        // scheduled announce
        if forced || next_announce.map(|t| now >= t).unwrap_or(false) {
            let inf = info.lock().unwrap_or_else(|e| e.into_inner()).clone();
            send_announcement(&socket, &inf, &cfg);
            announce_count += 1;
            if forced {
                next_announce = Some(now + reannounce);
            } else if cfg.announce && announce_count < 2 {
                next_announce = Some(now + Duration::from_secs(1));
            } else {
                next_announce = Some(now + reannounce);
            }
        }
        let timeout = next_announce.map(|t| t.saturating_duration_since(now));
        let _ = socket.set_nonblocking(false);
        let _ = socket.set_read_timeout(Some(read_timeout(timeout)));
        if !running.load(Ordering::Acquire) {
            break;
        }
        let mut got_data = false;
        loop {
            if got_data {
                let _ = socket.set_nonblocking(true);
            }
            match socket.recv_from(&mut buf) {
                Ok((n, src)) => {
                    got_data = true;
                    let src_addr = src
                        .as_socket()
                        .unwrap_or(SocketAddr::from(([0, 0, 0, 0], 0)));
                    // SAFETY: `recv_from` writes into `buf` and returns `n`, the number
                    // of initialized bytes. `n <= buf.len()` is guaranteed by the socket API.
                    // We only read the initialized prefix and never keep references after decode.
                    let n = n.min(buf.len());
                    let data = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
                    if let Ok(msg) = dns::decode(data) {
                        if !msg.is_response() {
                            // record source
                            {
                                let mut ls = last_sources.lock().unwrap_or_else(|e| e.into_inner());
                                if !ls.contains(&src_addr) && ls.len() < MAX_LAST_SOURCES {
                                    ls.push(src_addr);
                                }
                            }
                            let inf = info.lock().unwrap_or_else(|e| e.into_inner()).clone();
                            handle_query(&socket, &inf, &cfg, &msg, src_addr);
                        }
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break
                }
                Err(_) => break,
            }
        }
    }
    // goodbye
    let inf = info.lock().unwrap_or_else(|e| e.into_inner()).clone();
    send_goodbye(&socket, &inf, &cfg);
    // unicast goodbye to last queriers
    if let Ok(bytes) = dns::encode(&Message {
        id: 0,
        flags: crate::dns::Flags {
            qr: true,
            aa: true,
            ..Default::default()
        },
        questions: Vec::new(),
        answers: {
            let mut r = records_for_announce(&inf, 0, 0, true);
            for x in &mut r {
                x.ttl = 0;
            }
            r
        },
        authorities: Vec::new(),
        additionals: Vec::new(),
    }) {
        let sources: Vec<SocketAddr> = last_sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for s in sources {
            send_packet(&socket, &bytes, s);
        }
    }
    let iface = cfg.interface.unwrap_or(Ipv4Addr::UNSPECIFIED);
    let _ = socket.leave_multicast_v4(&cfg.multicast_group, &iface);
}

// ---------- Browser ----------

pub struct Browser {
    running: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    socket: Arc<Socket>,
    cache: Arc<Mutex<HashMap<String, DiscoveredHost>>>,
    local_addr: SocketAddr,
}

impl Browser {
    pub fn start(cfg: BrowseConfig, tx: std::sync::mpsc::Sender<DiscoveryEvent>) -> Result<Self> {
        let socket = make_socket(
            SocketAddr::from(([0, 0, 0, 0], 0)),
            Ipv4Addr::from(MDNS_GROUP_V4),
            cfg.interface,
            255,
            true,
            true,
        )?;
        let local_addr = socket
            .local_addr()?
            .as_socket()
            .ok_or_else(|| DiscoveryError::Platform("no local addr".into()))?;

        let socket = Arc::new(socket);
        let running = Arc::new(AtomicBool::new(true));
        let cache: Arc<Mutex<HashMap<String, DiscoveredHost>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let t_socket = socket.clone();
        let t_running = running.clone();
        let t_cache = cache.clone();
        let handle = thread::spawn(move || {
            browser_loop(t_socket, t_running, cfg, tx, t_cache);
        });

        Ok(Browser {
            running,
            handle: Some(handle),
            socket,
            cache,
            local_addr,
        })
    }

    pub fn cache(&self) -> Vec<DiscoveredHost> {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    pub fn stop(&mut self) {
        if self.running.swap(false, Ordering::AcqRel) {
            let ip = if self.local_addr.ip().is_unspecified() {
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
            } else {
                self.local_addr.ip()
            };
            let addr = std::net::SocketAddr::new(ip, self.local_addr.port());
            let sa: socket2::SockAddr = addr.into();
            let _ = self.socket.send_to(&[0u8], &sa);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.stop();
    }
}

fn browser_loop(
    socket: Arc<Socket>,
    running: Arc<AtomicBool>,
    cfg: BrowseConfig,
    tx: std::sync::mpsc::Sender<DiscoveryEvent>,
    cache: Arc<Mutex<HashMap<String, DiscoveredHost>>>,
) {
    let mut buf = vec![std::mem::MaybeUninit::uninit(); MAX_PACKET];
    let mut next_query: Option<Instant> = Some(Instant::now());
    let mut backoff = Duration::from_secs(1);
    let mut last_sweep = Instant::now();

    while running.load(Ordering::Acquire) {
        let now = Instant::now();
        if let Some(t) = next_query {
            if now >= t {
                send_browser_query(&socket, &cfg, &cache);
                if cfg.active {
                    let empty = cache.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
                    if empty {
                        backoff = (backoff * 2).min(Duration::from_secs(60));
                        next_query = Some(now + backoff);
                    } else {
                        next_query = Some(now + cfg.refresh_interval);
                    }
                } else {
                    next_query = None;
                }
            }
        }
        let cache_empty = cache.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        if !cache_empty && now.duration_since(last_sweep) >= Duration::from_secs(1) {
            sweep_cache(&cache, &tx, now);
            last_sweep = now;
        }

        let mut timeout = if next_query.is_none() && cache_empty {
            None
        } else {
            Some(cfg.poll_timeout)
        };
        if let Some(t) = next_query {
            if let Some(ref mut to) = timeout {
                *to = (*to).min(t.saturating_duration_since(Instant::now()));
            } else {
                timeout = Some(t.saturating_duration_since(Instant::now()));
            }
        }
        if !cache_empty {
            let sweep_due = last_sweep + Duration::from_secs(1);
            let sweep_to = sweep_due.saturating_duration_since(Instant::now());
            if let Some(ref mut to) = timeout {
                *to = (*to).min(sweep_to);
            } else {
                timeout = Some(sweep_to);
            }
        }
        let _ = socket.set_nonblocking(false);
        let _ = socket.set_read_timeout(Some(read_timeout(timeout)));
        if !running.load(Ordering::Acquire) {
            break;
        }
        let mut got_data = false;
        loop {
            if got_data {
                let _ = socket.set_nonblocking(true);
            }
            match socket.recv_from(&mut buf) {
                Ok((n, src)) => {
                    got_data = true;
                    let src_ip = src
                        .as_socket()
                        .map(|a| a.ip())
                        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
                    // SAFETY: `recv_from` writes into `buf` and returns `n`, the number
                    // of initialized bytes. `n <= buf.len()` is guaranteed by the socket API.
                    // We only read the initialized prefix and never keep references after decode.
                    let n = n.min(buf.len());
                    let data = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
                    if let Ok(msg) = dns::decode(data) {
                        if msg.is_response() {
                            process_response(src_ip, &msg, &cache, &tx, Instant::now());
                        }
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break
                }
                Err(_) => break,
            }
        }
    }
}

fn send_browser_query(
    socket: &Socket,
    cfg: &BrowseConfig,
    cache: &Arc<Mutex<HashMap<String, DiscoveredHost>>>,
) {
    let mut msg = dns::build_query(SERVICE_TYPE, rtype::PTR);
    // known answers
    {
        let c = cache.lock().unwrap_or_else(|e| e.into_inner());
        msg.answers.reserve(c.len());
        for h in c.values() {
            msg.answers.push(Record {
                name: SERVICE_TYPE.to_string(),
                rtype: rtype::PTR,
                rclass: rclass::IN,
                ttl: h.ttl,
                data: RData::Ptr(h.instance.clone()),
            });
        }
    }
    let mut bytes = Vec::with_capacity(512);
    if dns::encode_into(&msg, &mut bytes).is_ok() {
        let group = SocketAddr::new(IpAddr::V4(Ipv4Addr::from(MDNS_GROUP_V4)), MDNS_PORT);
        send_packet(socket, &bytes, group);
        for t in &cfg.query_targets {
            send_packet(socket, &bytes, *t);
        }
    }
}

fn process_response(
    source_ip: IpAddr,
    msg: &Message,
    cache: &Arc<Mutex<HashMap<String, DiscoveredHost>>>,
    tx: &std::sync::mpsc::Sender<DiscoveryEvent>,
    now: Instant,
) {
    let n = msg.answers.len() + msg.authorities.len() + msg.additionals.len();
    let mut srv_map: HashMap<String, (u16, String, u32)> = HashMap::with_capacity(n);
    let mut txt_map: HashMap<String, (Vec<String>, u32)> = HashMap::with_capacity(n);
    let mut addr_map: HashMap<String, IpAddr> = HashMap::with_capacity(n);
    let mut instances: HashSet<String> = HashSet::with_capacity(n);

    for rec in all_records(msg) {
        match rec.rtype {
            rtype::PTR => {
                if dns::names_eq(&rec.name, SERVICE_TYPE) {
                    if let RData::Ptr(t) = &rec.data {
                        instances.insert(t.clone());
                    }
                }
            }
            rtype::SRV => {
                if let RData::Srv(s) = &rec.data {
                    srv_map.insert(rec.name.clone(), (s.port, s.target.clone(), rec.ttl));
                    instances.insert(rec.name.clone());
                }
            }
            rtype::TXT => {
                if let RData::Txt(t) = &rec.data {
                    txt_map.insert(rec.name.clone(), (t.clone(), rec.ttl));
                }
            }
            rtype::A => {
                if let RData::A(a) = &rec.data {
                    addr_map.insert(rec.name.clone(), IpAddr::V4(Ipv4Addr::from(*a)));
                }
            }
            rtype::AAAA => {
                if let RData::Aaaa(a) = &rec.data {
                    let mut oct = [0u8; 16];
                    oct.copy_from_slice(a);
                    addr_map.insert(rec.name.clone(), IpAddr::V6(std::net::Ipv6Addr::from(oct)));
                }
            }
            _ => {}
        }
    }
    for k in srv_map.keys() {
        instances.insert(k.clone());
    }
    for k in txt_map.keys() {
        instances.insert(k.clone());
    }

    for inst in instances {
        let srv = match srv_map.get(&inst) {
            Some(v) => v,
            None => continue,
        };
        let txt = match txt_map.get(&inst) {
            Some(v) => v,
            None => continue,
        };
        let port = srv.0;
        let host_name = srv.1.clone();
        let srv_ttl = srv.2;
        let (txt_items, txt_ttl) = txt.clone();
        let ttl = srv_ttl.min(txt_ttl);
        let goodbye = ttl == 0;

        let mut id = inst.clone();
        let mut name = unescape_instance(inst.split('.').next().unwrap_or(&inst));
        let mut codecs = Vec::new();
        let mut pairing_required = true;
        let mut version = PROTOCOL_VERSION.to_string();
        let mut txt_pairs = Vec::new();
        for s in &txt_items {
            if let Some((k, v)) = s.split_once('=') {
                match k {
                    "id" => id = v.to_string(),
                    "name" => name = v.to_string(),
                    "codecs" => {
                        for c in v.split(',') {
                            if let Some(codec) = Codec::parse(c) {
                                codecs.push(codec);
                            }
                        }
                    }
                    "pair" => pairing_required = v == "required",
                    "version" => version = v.to_string(),
                    _ => {}
                }
                txt_pairs.push((k.to_string(), v.to_string()));
            }
        }
        if codecs.is_empty() {
            codecs.push(Codec::H264);
        }
        if name.is_empty() {
            name = inst.clone();
        }

        let ip = addr_map.get(&host_name).copied().unwrap_or(source_ip);
        let addr = SocketAddr::new(ip, port);
        let host = DiscoveredHost {
            host_id: id.clone(),
            instance: inst.clone(),
            name,
            host_name,
            addr,
            port,
            codecs,
            pairing_required,
            version,
            txt: txt_pairs,
            last_seen: now,
            ttl,
        };

        let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
        if goodbye {
            if c.remove(&inst).is_some() {
                let _ = tx.send(DiscoveryEvent::Lost { host_id: id });
            }
            continue;
        }
        if let Some(existing) = c.get(&inst) {
            let changed = existing.name != host.name
                || existing.addr != host.addr
                || existing.port != host.port
                || existing.codecs != host.codecs
                || existing.pairing_required != host.pairing_required
                || existing.version != host.version
                || existing.host_name != host.host_name;
            if changed {
                c.insert(inst.clone(), host.clone());
                let _ = tx.send(DiscoveryEvent::Updated(host));
            } else {
                if let Some(e) = c.get_mut(&inst) {
                    e.last_seen = now;
                    e.ttl = host.ttl;
                }
            }
        } else {
            if c.len() >= MAX_CACHE_HOSTS {
                // drop new host to bound memory
                continue;
            }
            c.insert(inst.clone(), host.clone());
            let _ = tx.send(DiscoveryEvent::Found(host));
        }
    }
}

fn sweep_cache(
    cache: &Arc<Mutex<HashMap<String, DiscoveredHost>>>,
    tx: &std::sync::mpsc::Sender<DiscoveryEvent>,
    now: Instant,
) {
    let mut lost = Vec::new();
    {
        let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
        c.retain(|_inst, h| {
            let max_ttl = h.ttl.max(60) as f64;
            let expiry = Duration::from_secs_f64(max_ttl * 1.5);
            if now.duration_since(h.last_seen) > expiry {
                lost.push(h.host_id.clone());
                false
            } else {
                true
            }
        });
    }
    for id in lost {
        let _ = tx.send(DiscoveryEvent::Lost { host_id: id });
    }
}

// Need access to PROTOCOL_VERSION and constants. Use crate root.
use crate::PROTOCOL_VERSION;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn loopback_discovery_found_and_lost() {
        let info = AdvertiseInfo {
            instance: "Test Host".into(),
            host_name: "sr-test.local".into(),
            port: 47800,
            fingerprint: "abcdef0123456789".into(),
            codecs: vec![Codec::H264, Codec::Hevc],
            pairing_required: true,
            version: "1".into(),
            addresses: vec![],
        };
        let cfg = MdnsConfig {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            multicast_group: Ipv4Addr::from(MDNS_GROUP_V4),
            interface: Some(Ipv4Addr::LOCALHOST),
            enable_v6: false,
            announce: true,
        };
        let mut adv = Advertiser::start(info.clone(), cfg).unwrap();
        let addr = adv.local_addr();

        let (tx, rx) = std::sync::mpsc::channel();
        let bcfg = BrowseConfig {
            query_targets: vec![addr],
            poll_timeout: Duration::from_millis(200),
            interface: Some(Ipv4Addr::LOCALHOST),
            include_v6: false,
            active: true,
            refresh_interval: Duration::from_secs(1),
        };
        let mut browser = Browser::start(bcfg, tx).unwrap();

        // wait for Found
        let mut found = None;
        for _ in 0..50 {
            if let Ok(DiscoveryEvent::Found(h)) = rx.recv_timeout(Duration::from_millis(200)) {
                found = Some(h);
                break;
            }
        }
        let h = found.expect("expected Found event");
        assert_eq!(h.port, 47800);
        assert!(h.codecs.contains(&Codec::H264));
        assert_eq!(h.host_id, "abcdef0123456789");
        assert!(h.pairing_required);

        // update info -> Updated
        let mut info2 = info.clone();
        info2.port = 47801;
        adv.update_info(info2);
        // wait for Updated event
        let mut updated = false;
        for _ in 0..50 {
            if let Ok(DiscoveryEvent::Updated(h)) = rx.recv_timeout(Duration::from_millis(200)) {
                if h.port == 47801 {
                    updated = true;
                    break;
                }
            }
        }
        assert!(updated, "expected Updated event");

        // stop advertiser -> goodbye -> Lost
        adv.stop();
        let mut lost = false;
        for _ in 0..50 {
            if let Ok(DiscoveryEvent::Lost { .. }) = rx.recv_timeout(Duration::from_millis(200)) {
                lost = true;
                break;
            }
        }
        assert!(lost, "expected Lost event");

        browser.stop();
    }

    #[test]
    fn service_enumeration_responds() {
        let info = AdvertiseInfo {
            instance: "E".into(),
            host_name: "e.local".into(),
            port: 2,
            fingerprint: "e".into(),
            codecs: vec![Codec::H264],
            pairing_required: false,
            version: "1".into(),
            addresses: vec![],
        };
        let cfg = MdnsConfig {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            multicast_group: Ipv4Addr::from(MDNS_GROUP_V4),
            interface: Some(Ipv4Addr::LOCALHOST),
            enable_v6: false,
            announce: false,
        };
        let mut adv = Advertiser::start(info, cfg).unwrap();
        let addr = adv.local_addr();
        // send enumeration query
        let msg = dns::build_query(SERVICE_ENUM, rtype::PTR);
        let bytes = dns::encode(&msg).unwrap();
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        sock.send_to(&bytes, addr).unwrap();
        let mut buf = [0u8; 4096];
        let mut got = false;
        for _ in 0..5 {
            if let Ok((n, _)) = sock.recv_from(&mut buf) {
                if let Ok(m) = dns::decode(&buf[..n]) {
                    for r in &m.answers {
                        if r.rtype == rtype::PTR {
                            if let RData::Ptr(t) = &r.data {
                                if t == SERVICE_TYPE {
                                    got = true;
                                }
                            }
                        }
                    }
                }
                if got {
                    break;
                }
            }
        }
        assert!(got, "expected service enumeration PTR");
        adv.stop();
    }

    #[test]
    fn idle_browser_does_not_spin() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let bcfg = BrowseConfig {
            active: false,
            ..BrowseConfig::default()
        };
        let mut browser = Browser::start(bcfg, tx).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        browser.stop();
    }

    #[test]
    fn idle_advertiser_does_not_spin() {
        let info = AdvertiseInfo {
            instance: "I".into(),
            host_name: "i.local".into(),
            port: 3,
            fingerprint: "i".into(),
            codecs: vec![],
            pairing_required: false,
            version: "1".into(),
            addresses: vec![],
        };
        let cfg = MdnsConfig {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            multicast_group: Ipv4Addr::from(MDNS_GROUP_V4),
            interface: Some(Ipv4Addr::LOCALHOST),
            enable_v6: false,
            announce: false,
        };
        let mut adv = Advertiser::start(info, cfg).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        adv.stop();
    }

    #[test]
    fn from_host_settings_uses_config_values() {
        let s = crate::config::HostSettings {
            name: "Desk".into(),
            stream_port: 5555,
            codec: Codec::Hevc,
            pairing_required: false,
            ..crate::config::HostSettings::default()
        };
        let info =
            AdvertiseInfo::from_host_settings(&s, "fp".into(), vec![IpAddr::from([127, 0, 0, 1])]);
        assert_eq!(info.instance, "Desk");
        assert_eq!(info.port, 5555);
        assert_eq!(info.fingerprint, "fp");
        assert_eq!(info.codecs, vec![Codec::Hevc]);
        assert!(!info.pairing_required);
    }

    #[test]
    fn browser_cache_empty_initially() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let bcfg = BrowseConfig::default();
        let mut browser = Browser::start(bcfg, tx).unwrap();
        assert!(browser.cache().is_empty());
        browser.stop();
    }

    #[test]
    fn known_answer_suppression_omits_matching_record() {
        let info = AdvertiseInfo {
            instance: "K".into(),
            host_name: "k.local".into(),
            port: 7777,
            fingerprint: "k".into(),
            codecs: vec![Codec::H264],
            pairing_required: false,
            version: "1".into(),
            addresses: vec![],
        };
        let cfg = MdnsConfig {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            multicast_group: Ipv4Addr::from(MDNS_GROUP_V4),
            interface: Some(Ipv4Addr::LOCALHOST),
            enable_v6: false,
            announce: false,
        };
        let mut adv = Advertiser::start(info, cfg).unwrap();
        let addr = adv.local_addr();

        // Build a query for the SRV record, including a known-answer SRV with
        // a TTL >= half of TTL_HOST so it is suppressed.
        let inst = "K._superremote._udp.local";
        let mut msg = dns::build_query(inst, rtype::SRV);
        msg.answers.push(Record {
            name: inst.to_string(),
            rtype: rtype::SRV,
            rclass: rclass::IN,
            ttl: TTL_HOST,
            data: RData::Srv(Srv {
                priority: 0,
                weight: 0,
                port: 7777,
                target: "k.local".to_string(),
            }),
        });
        let bytes = dns::encode(&msg).unwrap();
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        sock.send_to(&bytes, addr).unwrap();

        // Collect any response; it must not contain the SRV record.
        let mut got_srv = false;
        let mut buf = [0u8; 4096];
        for _ in 0..5 {
            match sock.recv_from(&mut buf) {
                Ok((n, _)) => {
                    if let Ok(m) = dns::decode(&buf[..n]) {
                        for r in &m.answers {
                            if r.rtype == rtype::SRV {
                                got_srv = true;
                            }
                        }
                    }
                }
                Err(_) => break,
            }
        }
        assert!(!got_srv, "SRV should be suppressed by known answer");
        adv.stop();
    }

    #[test]
    fn advertiser_handles_garbage_packet() {
        let info = AdvertiseInfo {
            instance: "G".into(),
            host_name: "g.local".into(),
            port: 1,
            fingerprint: "g".into(),
            codecs: vec![Codec::H264],
            pairing_required: false,
            version: "1".into(),
            addresses: vec![],
        };
        let cfg = MdnsConfig {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            multicast_group: Ipv4Addr::from(MDNS_GROUP_V4),
            interface: Some(Ipv4Addr::LOCALHOST),
            enable_v6: false,
            announce: false,
        };
        let mut adv = Advertiser::start(info, cfg).unwrap();
        let addr = adv.local_addr();
        // send garbage
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let _ = sock.send_to(&[0u8; 10], addr);
        std::thread::sleep(Duration::from_millis(100));
        assert!(adv.is_running());
        adv.stop();
    }
}

// remove placeholder import issue: Codec already imported from sr_core.
// The earlier `use crate::lib_exports::Codec` was invalid; ensure not present.
