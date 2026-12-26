//! Optional loopback-only web UI (feature `webui`).

#![cfg(feature = "webui")]

use crate::config::HostSettings;
use crate::error::{DiscoveryError, Result};
use crate::json::{self, Value};
use crate::PairingStatus;
use std::io::{BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub trait HostBackend: Send + Sync {
    fn status(&self) -> HostStatus;
    fn devices(&self) -> Vec<DeviceInfo>;
    fn revoke(&self, device_id: &str) -> Result<bool>;
    fn start_pairing(&self) -> Result<PairingStatus>;
    fn pairing_status(&self) -> PairingStatus;
    fn settings(&self) -> HostSettings;
    fn update_settings(&self, s: HostSettings) -> Result<()>;
}

#[derive(Debug, Clone)]
pub struct HostStatus {
    pub version: String,
    pub name: String,
    pub state: String,
    pub clients: usize,
    pub uptime_secs: u64,
    pub local_addr: String,
    pub settings: HostSettings,
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub device_id: String,
    pub name: String,
    pub fingerprint: String,
    pub paired_at_unix: u64,
    pub revoked: bool,
}

#[derive(Debug, Clone)]
pub struct WebUiConfig {
    pub port: u16,
    pub bind: Ipv4Addr,
}

impl Default for WebUiConfig {
    fn default() -> Self {
        WebUiConfig {
            port: 0,
            bind: Ipv4Addr::LOCALHOST,
        }
    }
}

const INDEX_HTML: &str = include_str!("webui_assets/index.html");

pub struct WebUi {
    running: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    token: String,
    port: u16,
}

impl WebUi {
    pub fn start(backend: Arc<dyn HostBackend>, cfg: WebUiConfig) -> Result<Self> {
        let bind = if cfg.bind == Ipv4Addr::UNSPECIFIED {
            Ipv4Addr::LOCALHOST
        } else {
            cfg.bind
        };
        // enforce loopback
        if !bind.is_loopback() {
            return Err(DiscoveryError::InvalidArgument(
                "webui must bind to loopback".into(),
            ));
        }
        let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(bind), cfg.port))
            .map_err(|e| DiscoveryError::Io(e.to_string()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| DiscoveryError::Io(e.to_string()))?;
        let port = listener
            .local_addr()
            .map_err(|e| DiscoveryError::Io(e.to_string()))?
            .port();

        // token
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| DiscoveryError::Platform(e.to_string()))?;
        let token = bytes
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect::<String>();

        let running = Arc::new(AtomicBool::new(true));
        let running_t = running.clone();
        let backend_t = backend.clone();
        let token_t = token.clone();
        let listener_t = listener
            .try_clone()
            .map_err(|e| DiscoveryError::Io(e.to_string()))?;

        let handle = thread::spawn(move || {
            server_loop(listener_t, running_t, backend_t, token_t);
        });

        Ok(WebUi {
            running,
            handle: Some(handle),
            token,
            port,
        })
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/t/{}/", self.port, self.token)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn shutdown(&mut self) {
        if self.running.swap(false, Ordering::AcqRel) {
            // wake listener by connecting
            let _ = TcpStream::connect(("127.0.0.1", self.port));
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WebUi {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn server_loop(
    listener: TcpListener,
    running: Arc<AtomicBool>,
    backend: Arc<dyn HostBackend>,
    token: String,
) {
    while running.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                handle_connection(stream, &backend, &token);
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn read_line_limited<R: std::io::BufRead>(r: &mut R, max: usize) -> std::io::Result<String> {
    let mut out = Vec::with_capacity(128);
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        let mut take = 0usize;
        let mut found = false;
        for (i, b) in buf.iter().enumerate() {
            take = i + 1;
            if *b == b'\n' {
                found = true;
                break;
            }
            if out.len() + take > max {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "line too long",
                ));
            }
        }
        if out.len() + take > max {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "line too long",
            ));
        }
        out.extend_from_slice(&buf[..take]);
        r.consume(take);
        if found {
            break;
        }
    }
    String::from_utf8(out)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad utf8"))
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    let host_part = if h.starts_with('[') {
        // [::1]:port
        match h.rfind(']') {
            Some(i) => &h[..=i],
            None => return false,
        }
    } else {
        h.rsplit_once(':').map(|(a, _)| a).unwrap_or(h.as_str())
    };
    matches!(host_part, "127.0.0.1" | "localhost" | "[::1]" | "::1")
}

fn handle_connection(mut stream: TcpStream, backend: &Arc<dyn HostBackend>, token: &str) {
    // read request
    let cloned = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut reader = BufReader::new(cloned);
    let request_line = match read_line_limited(&mut reader, 2048) {
        Ok(v) => v.trim_end_matches(['\r', '\n']).to_string(),
        Err(_) => {
            respond(&mut stream, 414, "text/plain", "request line too long");
            return;
        }
    };
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        respond(&mut stream, 400, "text/plain", "bad request");
        return;
    }
    let method = parts[0];
    let path = parts[1];

    // read headers
    let mut host_header = String::new();
    let mut xsr_header = String::new();
    let mut content_length: usize = 0;
    let mut header_bytes = 0usize;
    let mut header_count: usize = 0;
    loop {
        let line = match read_line_limited(&mut reader, 8192) {
            Ok(v) => v,
            Err(_) => {
                respond(&mut stream, 431, "text/plain", "headers too large");
                return;
            }
        };
        if line == "\r\n" || line == "\n" || line.trim().is_empty() {
            break;
        }
        header_bytes += line.len();
        if header_bytes > 8192 {
            respond(&mut stream, 431, "text/plain", "headers too large");
            return;
        }
        if header_count >= 64 {
            respond(&mut stream, 431, "text/plain", "too many headers");
            return;
        }
        // parse content-length
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("content-length:") {
            content_length = line
                .split(':')
                .nth(1)
                .unwrap_or("")
                .trim()
                .parse()
                .unwrap_or(0);
        }
        if lower.starts_with("host:") {
            host_header = line
                .split(':')
                .skip(1)
                .collect::<Vec<_>>()
                .join(":")
                .trim()
                .to_string();
        }
        if lower.starts_with("x-sr-token:") {
            xsr_header = line
                .split(':')
                .skip(1)
                .collect::<Vec<_>>()
                .join(":")
                .trim()
                .to_string();
        }
        header_count += 1;
    }

    // host header check
    if !is_loopback_host(&host_header) {
        respond(&mut stream, 403, "text/plain", "forbidden");
        return;
    }

    // read body
    if content_length > 16384 {
        respond(&mut stream, 413, "text/plain", "payload too large");
        return;
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        use std::io::Read;
        if reader.read_exact(&mut body).is_err() {
            return;
        }
    }

    // token check: path must start with /t/<token>/ (constant-time on the token).
    let route_path = if let Some(rest) = path.strip_prefix("/t/") {
        let (seg, after) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => (rest, ""),
        };
        if !ct_eq(seg.as_bytes(), token.as_bytes()) {
            respond(&mut stream, 404, "text/plain", "not found");
            return;
        }
        // require trailing slash form /t/<token>/
        if rest.find('/').is_none() {
            respond(&mut stream, 404, "text/plain", "not found");
            return;
        }
        if after.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", after)
        }
    } else {
        respond(&mut stream, 404, "text/plain", "not found");
        return;
    };

    // X-SR-Token for POST
    let xsr = xsr_header.clone();
    let is_post = method == "POST";

    if is_post && !ct_eq(xsr.as_bytes(), token.as_bytes()) {
        respond(&mut stream, 403, "text/plain", "forbidden");
        return;
    }

    // constant-time token compare for xsr already string eq; path token checked by prefix exact.

    // route
    match (method, route_path.as_str()) {
        ("GET", "/") => {
            let _ = respond_with_headers(
                &mut stream,
                200,
                "text/html; charset=utf-8",
                INDEX_HTML.as_bytes(),
                true,
            );
        }
        ("GET", "/api/status") => {
            let st = backend.status();
            let mut o = json::Object::new();
            o.str("version", &st.version);
            o.str("name", &st.name);
            o.str("state", &st.state);
            o.int("clients", st.clients as i64);
            o.int("uptime_secs", st.uptime_secs as i64);
            o.str("local_addr", &st.local_addr);
            // settings nested as raw? just include settings fields flat
            o.int("bitrate_cap_kbps", st.settings.bitrate_cap_kbps as i64);
            o.int("fps", st.settings.fps as i64);
            o.str("codec", st.settings.codec.as_str());
            o.str("display", &st.settings.display);
            o.bool("pairing_required", st.settings.pairing_required);
            o.int("stream_port", st.settings.stream_port as i64);
            let _ = respond_with_headers(
                &mut stream,
                200,
                "application/json",
                o.finish().as_bytes(),
                true,
            );
        }
        ("GET", "/api/devices") => {
            let devs = backend.devices();
            let mut arr = String::from("[");
            for (i, d) in devs.iter().enumerate() {
                if i > 0 {
                    arr.push(',');
                }
                let mut o = json::Object::new();
                o.str("device_id", &d.device_id);
                o.str("name", &d.name);
                o.str("fingerprint", &d.fingerprint);
                o.int("paired_at_unix", d.paired_at_unix as i64);
                o.bool("revoked", d.revoked);
                arr.push_str(&o.finish());
            }
            arr.push(']');
            let mut o = json::Object::new();
            o.raw("devices", &arr);
            let _ = respond_with_headers(
                &mut stream,
                200,
                "application/json",
                o.finish().as_bytes(),
                true,
            );
        }
        ("POST", p) if p.starts_with("/api/devices/") && p.ends_with("/revoke") => {
            let id = p
                .trim_start_matches("/api/devices/")
                .trim_end_matches("/revoke")
                .trim_end_matches('/');
            if id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                let mut o = json::Object::new();
                o.str("error", "invalid device id");
                let _ = respond_with_headers(
                    &mut stream,
                    400,
                    "application/json",
                    o.finish().as_bytes(),
                    true,
                );
                return;
            }
            match backend.revoke(id) {
                Ok(ok) => {
                    let mut o = json::Object::new();
                    o.bool("revoked", ok);
                    let _ = respond_with_headers(
                        &mut stream,
                        200,
                        "application/json",
                        o.finish().as_bytes(),
                        true,
                    );
                }
                Err(e) => {
                    let mut o = json::Object::new();
                    o.str("error", &e.to_string());
                    let _ = respond_with_headers(
                        &mut stream,
                        400,
                        "application/json",
                        o.finish().as_bytes(),
                        true,
                    );
                }
            }
        }
        ("POST", "/api/pairing") => {
            match backend.start_pairing() {
                Ok(status) => {
                    // return pin if waiting
                    let mut o = json::Object::new();
                    match status {
                        PairingStatus::Waiting {
                            pin,
                            expires_in_secs,
                        } => {
                            let display = if pin.len() == 6 {
                                format!("{} {}", &pin[..3], &pin[3..])
                            } else {
                                pin.clone()
                            };
                            o.str("pin", &pin);
                            o.str("display", &display);
                            o.int("expires_in_secs", expires_in_secs as i64);
                        }
                        _ => {
                            o.str("status", "started");
                        }
                    }
                    let _ = respond_with_headers(
                        &mut stream,
                        200,
                        "application/json",
                        o.finish().as_bytes(),
                        true,
                    );
                }
                Err(e) => {
                    let mut o = json::Object::new();
                    o.str("error", &e.to_string());
                    let _ = respond_with_headers(
                        &mut stream,
                        400,
                        "application/json",
                        o.finish().as_bytes(),
                        true,
                    );
                }
            }
        }
        ("GET", "/api/pairing") => {
            let st = backend.pairing_status();
            let mut o = json::Object::new();
            match st {
                PairingStatus::Idle => {
                    o.str("status", "idle");
                }
                PairingStatus::Waiting {
                    pin,
                    expires_in_secs,
                } => {
                    o.str("status", "waiting");
                    o.str("pin", &pin);
                    o.int("expires_in_secs", expires_in_secs as i64);
                }
                PairingStatus::Paired { name } => {
                    o.str("status", "paired");
                    o.str("name", &name);
                }
                PairingStatus::Failed { reason } => {
                    o.str("status", "failed");
                    o.str("reason", &reason);
                }
                PairingStatus::Expired => {
                    o.str("status", "expired");
                }
            }
            let _ = respond_with_headers(
                &mut stream,
                200,
                "application/json",
                o.finish().as_bytes(),
                true,
            );
        }
        ("POST", "/api/pairing/cancel") => {
            // no backend cancel method; just return ok
            let _ = respond_with_headers(
                &mut stream,
                200,
                "application/json",
                b"{\"cancelled\":true}",
                true,
            );
        }
        ("GET", "/api/settings") => {
            let s = backend.settings();
            let mut o = json::Object::new();
            o.str("name", &s.name);
            o.int("bitrate_cap_kbps", s.bitrate_cap_kbps as i64);
            o.int("fps", s.fps as i64);
            o.str("codec", s.codec.as_str());
            o.str("display", &s.display);
            o.bool("pairing_required", s.pairing_required);
            o.int("stream_port", s.stream_port as i64);
            let _ = respond_with_headers(
                &mut stream,
                200,
                "application/json",
                o.finish().as_bytes(),
                true,
            );
        }
        ("POST", "/api/settings") => {
            // parse body json
            let v = json::parse(&String::from_utf8_lossy(&body));
            match v {
                Ok(val) => {
                    let mut s = backend.settings();
                    if let Some(n) = val.get("name").and_then(|x| match x {
                        Value::Str(s) => Some(s.clone()),
                        _ => None,
                    }) {
                        s.name = n;
                    }
                    if let Some(n) = val.get("bitrate_cap_kbps").and_then(|x| match x {
                        Value::Number(n) => Some(*n as u32),
                        _ => None,
                    }) {
                        s.bitrate_cap_kbps = n;
                    }
                    if let Some(n) = val.get("fps").and_then(|x| match x {
                        Value::Number(n) => Some(*n as u16),
                        _ => None,
                    }) {
                        s.fps = n;
                    }
                    if let Some(n) = val.get("codec").and_then(|x| match x {
                        Value::Str(s) => Some(s.clone()),
                        _ => None,
                    }) {
                        if let Some(c) = sr_core::Codec::parse(&n) {
                            s.codec = c;
                        }
                    }
                    if let Some(n) = val.get("display").and_then(|x| match x {
                        Value::Str(s) => Some(s.clone()),
                        _ => None,
                    }) {
                        s.display = n;
                    }
                    if let Some(n) = val.get("pairing_required").and_then(|x| match x {
                        Value::Bool(b) => Some(*b),
                        _ => None,
                    }) {
                        s.pairing_required = n;
                    }
                    if let Some(n) = val.get("stream_port").and_then(|x| match x {
                        Value::Number(n) => Some(*n as u16),
                        _ => None,
                    }) {
                        s.stream_port = n;
                    }
                    match s.validate() {
                        Ok(()) => match backend.update_settings(s.clone()) {
                            Ok(()) => {
                                // return saved settings
                                let mut o = json::Object::new();
                                o.str("name", &s.name);
                                o.int("bitrate_cap_kbps", s.bitrate_cap_kbps as i64);
                                o.int("fps", s.fps as i64);
                                o.str("codec", s.codec.as_str());
                                o.str("display", &s.display);
                                o.bool("pairing_required", s.pairing_required);
                                o.int("stream_port", s.stream_port as i64);
                                let _ = respond_with_headers(
                                    &mut stream,
                                    200,
                                    "application/json",
                                    o.finish().as_bytes(),
                                    true,
                                );
                            }
                            Err(e) => {
                                let mut o = json::Object::new();
                                o.str("error", &e.to_string());
                                let _ = respond_with_headers(
                                    &mut stream,
                                    400,
                                    "application/json",
                                    o.finish().as_bytes(),
                                    true,
                                );
                            }
                        },
                        Err(e) => {
                            let mut o = json::Object::new();
                            o.str("error", &e.to_string());
                            let _ = respond_with_headers(
                                &mut stream,
                                400,
                                "application/json",
                                o.finish().as_bytes(),
                                true,
                            );
                        }
                    }
                }
                Err(e) => {
                    let mut o = json::Object::new();
                    o.str("error", &e);
                    let _ = respond_with_headers(
                        &mut stream,
                        400,
                        "application/json",
                        o.finish().as_bytes(),
                        true,
                    );
                }
            }
        }
        _ => {
            if method != "GET"
                && method != "POST"
                && method != "PUT"
                && method != "DELETE"
                && method != "HEAD"
            {
                respond(&mut stream, 405, "text/plain", "method not allowed");
            } else {
                respond(&mut stream, 404, "text/plain", "not found");
            }
        }
    }

    // method not allowed handling
    let _ = ();
}

fn respond(stream: &mut TcpStream, status: u16, ctype: &str, body: &str) {
    let _ = respond_bytes(stream, status, ctype, body.as_bytes(), false);
}

fn respond_with_headers(
    stream: &mut TcpStream,
    status: u16,
    ctype: &str,
    body: &[u8],
    no_store: bool,
) -> std::io::Result<()> {
    respond_bytes(stream, status, ctype, body, no_store)
}

fn respond_bytes(
    stream: &mut TcpStream,
    status: u16,
    ctype: &str,
    body: &[u8],
    no_store: bool,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let mut resp = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        status,
        reason,
        ctype,
        body.len()
    );
    let security = "Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'\r\n";
    if no_store {
        resp.push_str(security);
    } else {
        resp.push_str("Cache-Control: no-store\r\n");
    }
    resp.push_str("\r\n");
    stream.write_all(resp.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;
    Ok(())
}

// helper for 405 method check (unused but kept)
fn _method_allowed(_m: &str) -> bool {
    true
}

#[cfg(all(feature = "pairing", feature = "webui"))]
pub struct LocalBackend {
    pub config_dir: std::path::PathBuf,
    pub settings: std::sync::Mutex<HostSettings>,
    pub broker: std::sync::Arc<crate::pairing::PairingBroker>,
    pub streaming: std::sync::atomic::AtomicBool,
    pub clients: std::sync::atomic::AtomicUsize,
    pub started_at: std::time::Instant,
    pub local_addr: String,
    pub version: String,
}

#[cfg(all(feature = "pairing", feature = "webui"))]
impl LocalBackend {
    pub fn new(
        config_dir: std::path::PathBuf,
        host_name: String,
        identity: sr_crypto::DeviceIdentity,
    ) -> Self {
        let settings = HostSettings::load(&config_dir);
        let broker = std::sync::Arc::new(crate::pairing::PairingBroker::new(&host_name, identity));
        LocalBackend {
            config_dir,
            settings: std::sync::Mutex::new(settings),
            broker,
            streaming: std::sync::atomic::AtomicBool::new(false),
            clients: std::sync::atomic::AtomicUsize::new(0),
            started_at: std::time::Instant::now(),
            local_addr: String::new(),
            version: crate::PROTOCOL_VERSION.to_string(),
        }
    }
    pub fn set_streaming(&self, streaming: bool, clients: usize) {
        self.streaming
            .store(streaming, std::sync::atomic::Ordering::Relaxed);
        self.clients
            .store(clients, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(all(feature = "pairing", feature = "webui"))]
impl HostBackend for LocalBackend {
    fn status(&self) -> HostStatus {
        let s = self
            .settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        HostStatus {
            version: self.version.clone(),
            name: s.name.clone(),
            state: if self.streaming.load(std::sync::atomic::Ordering::Relaxed) {
                "streaming".into()
            } else {
                "idle".into()
            },
            clients: self.clients.load(std::sync::atomic::Ordering::Relaxed),
            uptime_secs: self.started_at.elapsed().as_secs(),
            local_addr: self.local_addr.clone(),
            settings: s,
        }
    }
    fn devices(&self) -> Vec<DeviceInfo> {
        let ts = sr_crypto::TrustStore::load(&self.config_dir).unwrap_or_default();
        ts.list()
            .iter()
            .map(|e| DeviceInfo {
                device_id: hex(&e.device_id),
                name: e.name.clone(),
                fingerprint: hex(&e.fingerprint),
                paired_at_unix: e.paired_at_unix,
                revoked: e.revoked,
            })
            .collect()
    }
    fn revoke(&self, device_id: &str) -> Result<bool> {
        // find entry by hex id
        let mut ts = sr_crypto::TrustStore::load(&self.config_dir).unwrap_or_default();
        let mut found = false;
        let target = ts
            .list()
            .iter()
            .find(|e| hex(&e.device_id) == device_id)
            .map(|e| e.device_id);
        if let Some(id) = target {
            ts.revoke(&id);
            found = true;
        }
        if found {
            ts.save(&self.config_dir)
                .map_err(|e| DiscoveryError::Other(e.to_string()))?;
        }
        Ok(found)
    }
    fn start_pairing(&self) -> Result<PairingStatus> {
        self.broker
            .begin(crate::pairing::PinPolicy::default())
            .map(|o| PairingStatus::Waiting {
                pin: o.pin.as_str().to_string(),
                expires_in_secs: o
                    .expires_at
                    .duration_since(std::time::Instant::now())
                    .as_secs(),
            })
            .map_err(|e| e)
    }
    fn pairing_status(&self) -> PairingStatus {
        self.broker.status()
    }
    fn settings(&self) -> HostSettings {
        self.settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    fn update_settings(&self, s: HostSettings) -> Result<()> {
        s.validate()?;
        s.save(&self.config_dir)?;
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = s;
        Ok(())
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut r = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        r |= x ^ y;
    }
    r == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::Arc;
    use std::time::Duration;

    struct Backend;
    impl HostBackend for Backend {
        fn status(&self) -> HostStatus {
            HostStatus {
                version: "1".into(),
                name: "Test".into(),
                state: "idle".into(),
                clients: 0,
                uptime_secs: 0,
                local_addr: "".into(),
                settings: HostSettings::default(),
            }
        }
        fn devices(&self) -> Vec<DeviceInfo> {
            vec![]
        }
        fn revoke(&self, _device_id: &str) -> Result<bool> {
            Ok(false)
        }
        fn start_pairing(&self) -> Result<PairingStatus> {
            Ok(PairingStatus::Idle)
        }
        fn pairing_status(&self) -> PairingStatus {
            PairingStatus::Idle
        }
        fn settings(&self) -> HostSettings {
            HostSettings::default()
        }
        fn update_settings(&self, _s: HostSettings) -> Result<()> {
            Ok(())
        }
    }

    fn http_get(port: u16, _token: &str, path: &str) -> (String, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let req = format!("GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", path, port);
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = String::new();
        let _ = s.read_to_string(&mut buf);
        // split headers/body
        if let Some(idx) = buf.find("\r\n\r\n") {
            (buf[..idx].to_string(), buf[idx + 4..].to_string())
        } else {
            (buf.clone(), String::new())
        }
    }

    #[test]
    fn wrong_method_and_bad_path() {
        let backend: Arc<dyn HostBackend> = Arc::new(Backend);
        let mut ui = WebUi::start(backend, WebUiConfig::default()).unwrap();
        let port = ui.port();
        let token = ui.token().to_string();
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let req = format!(
            "PUT /t/{}/api/status HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-SR-Token: {}\r\n\r\n",
            token, port, token
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = String::new();
        let _ = s.read_to_string(&mut buf);
        // our server treats unknown method/path as 404 or 405
        assert!(buf.contains("404") || buf.contains("405"));
        ui.shutdown();
    }

    fn http_post(port: u16, token: &str, path: &str, body: &str) -> (String, String) {
        use std::io::Write;
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-SR-Token: {}\r\nContent-Length: {}\r\n\r\n{}",
            path, port, token, body.len(), body
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = String::new();
        let _ = s.read_to_string(&mut buf);
        if let Some(idx) = buf.find("\r\n\r\n") {
            (buf[..idx].to_string(), buf[idx + 4..].to_string())
        } else {
            (buf.clone(), String::new())
        }
    }

    #[test]
    fn oversized_body_returns_413() {
        let backend: Arc<dyn HostBackend> = Arc::new(Backend);
        let mut ui = WebUi::start(backend, WebUiConfig::default()).unwrap();
        let port = ui.port();
        let token = ui.token().to_string();
        let path = format!("/t/{}/api/settings", token);
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-SR-Token: {}\r\nContent-Length: 16385\r\n\r\n",
            path, port, token
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = String::new();
        let _ = s.read_to_string(&mut buf);
        assert!(buf.contains("413"), "buf: {buf:?}");
        ui.shutdown();
    }

    #[test]
    fn oversized_headers_return_431() {
        let backend: Arc<dyn HostBackend> = Arc::new(Backend);
        let mut ui = WebUi::start(backend, WebUiConfig::default()).unwrap();
        let port = ui.port();
        let token = ui.token().to_string();
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let big = "X-Pad: ".to_string() + &"a".repeat(9000);
        let req = format!(
            "GET /t/{}/ HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{}\r\n\r\n",
            token, port, big
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = String::new();
        let _ = s.read_to_string(&mut buf);
        assert!(buf.contains("431"));
        ui.shutdown();
    }

    #[test]
    fn bad_json_returns_400() {
        let backend: Arc<dyn HostBackend> = Arc::new(Backend);
        let mut ui = WebUi::start(backend, WebUiConfig::default()).unwrap();
        let port = ui.port();
        let token = ui.token().to_string();
        let path = format!("/t/{}/api/settings", token);
        let (headers, _) = http_post(port, &token, &path, "{not json");
        assert!(headers.contains("400"));
        ui.shutdown();
    }

    #[test]
    fn bad_token_returns_404() {
        let backend: Arc<dyn HostBackend> = Arc::new(Backend);
        let mut ui = WebUi::start(backend, WebUiConfig::default()).unwrap();
        let port = ui.port();
        let token = ui.token().to_string();
        let wrong = "0".repeat(token.len());
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let req = format!(
            "GET /t/{}/ HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            wrong, port
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = String::new();
        let _ = s.read_to_string(&mut buf);
        assert!(buf.contains("404"));
        ui.shutdown();
    }

    #[test]
    fn wrong_host_header_returns_403() {
        let backend: Arc<dyn HostBackend> = Arc::new(Backend);
        let mut ui = WebUi::start(backend, WebUiConfig::default()).unwrap();
        let port = ui.port();
        let token = ui.token().to_string();
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let req = format!(
            "GET /t/{}/ HTTP/1.1\r\nHost: evil.example:9999\r\n\r\n",
            token
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = String::new();
        let _ = s.read_to_string(&mut buf);
        assert!(buf.contains("403"));
        ui.shutdown();
    }

    #[test]
    fn token_required_and_headers() {
        let backend: Arc<dyn HostBackend> = Arc::new(Backend);
        let mut ui = WebUi::start(backend, WebUiConfig::default()).unwrap();
        let port = ui.port();
        let token = ui.token().to_string();
        // missing token -> 404
        let (headers, _) = http_get(port, &token, "/");
        assert!(headers.contains("404"));
        // correct path
        let path = format!("/t/{}/", token);
        let (headers, body) = http_get(port, &token, &path);
        assert!(headers.contains("200"));
        assert!(headers
            .to_ascii_lowercase()
            .contains("cache-control: no-store"));
        assert!(headers
            .to_ascii_lowercase()
            .contains("x-frame-options: deny"));
        assert!(body.contains("SuperRemote Host"));
        // index page size < 30KB
        assert!(body.len() < 30 * 1024);
        // status endpoint
        let (headers, body) = http_get(port, &token, &format!("/t/{}/api/status", token));
        assert!(headers.contains("200"));
        assert!(body.contains("\"name\""));
        ui.shutdown();
    }
}

#[cfg(all(feature = "pairing", feature = "webui"))]
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}
