//! Shared-key session authentication and packet encryption.
//!
//! SPAKE2 turns the shared key into a fresh session key for every connection,
//! so a sniffed handshake can neither be brute-forced offline nor replayed.
//!
//! Handshake (plain UDP datagrams, before the transport starts):
//! 1. client -> host: `SRH1 01 | spake_a`
//! 2. host -> client: `SRH1 02 | spake_b | host_confirm`
//! 3. the client's first encrypted transport packet proves it has the key.
//!
//! While another client is connected, the host says so instead (`SRH1 05 | name`).
//! A client that wants to take over begins with `SRH1 06 | spake_a`, and the rest is
//! as above.
//!
//! Packet layout: `header (clear, authenticated) | ciphertext | tag | counter`.

use std::time::{Duration, Instant};

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use hkdf::Hkdf;
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use sr_core::{Error, Result};
use sr_transport::{DatagramSocket, PacketCipher, Stages, HEADER_LEN};

/// A host is busy if it still says so after this time. One whose client has just left
/// takes a moment to notice.
const STILL_BUSY: Duration = Duration::from_millis(400);

/// Shortest user-chosen key that is accepted.
pub const MIN_KEY_LEN: usize = 8;

const MAGIC: &[u8; 4] = b"SRH1";
const HELLO: u8 = 1;
const REPLY: u8 = 2;
const PROBE: u8 = 3;
const HERE: u8 = 4;
const BUSY: u8 = 5;
const TAKE: u8 = 6;
const MAX_NAME: usize = 64;
const SPAKE_LEN: usize = 33;
const CONFIRM_LEN: usize = 32;
const HELLO_LEN: usize = 5 + SPAKE_LEN;
const REPLY_LEN: usize = 5 + SPAKE_LEN + CONFIRM_LEN;
const TAG_LEN: usize = 16;
const COUNTER_LEN: usize = 8;

/// One direction of an encrypted session.
pub struct SessionCipher {
    aead: ChaCha20Poly1305,
    counter: u64,
    opened: Option<u64>,
}

impl SessionCipher {
    fn new(key: &[u8; 32]) -> Self {
        SessionCipher {
            aead: ChaCha20Poly1305::new(Key::from_slice(key)),
            counter: 0,
            opened: None,
        }
    }

    fn nonce(counter: u64) -> Nonce {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&counter.to_le_bytes());
        n.into()
    }
}

impl PacketCipher for SessionCipher {
    fn seal(&mut self, buf: &mut [u8], len: usize) -> Result<usize> {
        let end = len + TAG_LEN + COUNTER_LEN;
        if len < HEADER_LEN || buf.len() < end {
            return Err(Error::invalid_argument("no room to seal packet"));
        }
        let counter = self.counter;
        self.counter += 1;
        let (header, body) = buf[..len].split_at_mut(HEADER_LEN);
        let tag = self
            .aead
            .encrypt_in_place_detached(&Self::nonce(counter), header, body)
            .map_err(|_| Error::platform("encrypt failed"))?;
        buf[len..len + TAG_LEN].copy_from_slice(&tag);
        buf[len + TAG_LEN..end].copy_from_slice(&counter.to_le_bytes());
        Ok(end)
    }

    fn open(&mut self, buf: &mut [u8], len: usize) -> Result<usize> {
        if len > buf.len() || len < HEADER_LEN + TAG_LEN + COUNTER_LEN {
            return Err(Error::invalid_argument("sealed packet too short"));
        }
        let plain = len - TAG_LEN - COUNTER_LEN;
        let mut counter = [0u8; COUNTER_LEN];
        counter.copy_from_slice(&buf[plain + TAG_LEN..len]);
        let counter = u64::from_le_bytes(counter);
        let mut tag = [0u8; TAG_LEN];
        tag.copy_from_slice(&buf[plain..plain + TAG_LEN]);
        let (header, body) = buf[..plain].split_at_mut(HEADER_LEN);
        self.aead
            .decrypt_in_place_detached(&Self::nonce(counter), header, body, Tag::from_slice(&tag))
            .map_err(|_| Error::permission_denied("packet failed authentication"))?;
        self.opened = Some(counter);
        Ok(plain)
    }

    fn tag_overhead(&self) -> usize {
        TAG_LEN + COUNTER_LEN
    }

    fn opened(&self) -> Option<u64> {
        self.opened
    }
}

/// Both directions of one session, from this side's point of view.
pub struct SessionKeys {
    send: [u8; 32],
    recv: [u8; 32],
}

impl SessionKeys {
    /// Encrypt everything `stages` sends and reject everything it cannot open.
    pub fn install(&self, stages: &mut Stages) {
        stages.send_cipher = Box::new(SessionCipher::new(&self.send));
        stages.recv_cipher = Box::new(SessionCipher::new(&self.recv));
    }

    /// Whether `datagram` is a packet the peer sealed with this session.
    pub fn authenticates(&self, datagram: &[u8]) -> bool {
        let mut copy = datagram.to_vec();
        SessionCipher::new(&self.recv)
            .open(&mut copy, datagram.len())
            .is_ok()
    }
}

struct Derived {
    client_to_host: [u8; 32],
    host_to_client: [u8; 32],
    host_confirm: [u8; CONFIRM_LEN],
}

fn derive(shared: &[u8], spake_a: &[u8], spake_b: &[u8]) -> Derived {
    let salt = [spake_a, spake_b].concat();
    let hk = Hkdf::<Sha256>::new(Some(&salt), shared);
    let expand = |label: &[u8]| {
        let mut out = [0u8; 32];
        // 32 bytes is far below the HKDF-SHA256 output limit.
        hk.expand(label, &mut out).expect("hkdf output length");
        out
    };
    Derived {
        client_to_host: expand(b"sr client-to-host"),
        host_to_client: expand(b"sr host-to-client"),
        host_confirm: expand(b"sr host-confirm"),
    }
}

fn identities() -> (Identity, Identity) {
    (Identity::new(b"sr-client"), Identity::new(b"sr-host"))
}

/// Reject keys that are too short to protect a session.
pub fn check_key(key: &str) -> Result<()> {
    if key.len() < MIN_KEY_LEN {
        return Err(Error::invalid_argument(format!(
            "key must be at least {MIN_KEY_LEN} characters"
        )));
    }
    Ok(())
}

/// Random key in the form `xxxxx-xxxxx`, without look-alike characters.
pub fn generate_key() -> Result<String> {
    const ALPHABET: &[u8; 32] = b"abcdefghjkmnpqrstuvwxyz23456789-";
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).map_err(Error::platform)?;
    let mut key = String::new();
    for (i, b) in random.iter().enumerate() {
        if i == 5 {
            key.push('-');
        }
        // 31 usable symbols; the last entry of the table is never picked.
        key.push(ALPHABET[usize::from(*b) % 31] as char);
    }
    Ok(key)
}

/// "Is a host there?", sent by clients to one address or as a broadcast.
pub const PROBE_DATAGRAM: [u8; 5] = *b"SRH1\x03";

/// Whether `datagram` asks for hosts.
pub fn is_probe(datagram: &[u8]) -> bool {
    datagram.len() == 5 && datagram.starts_with(MAGIC) && datagram[4] == PROBE
}

/// What a host says when somebody asks for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Here {
    /// Without control characters.
    pub name: String,
    /// A client is connected. Another one has to say that it wants to take over.
    pub busy: bool,
}

/// A host's answer to a probe, and to a hello while it is `busy`. It carries the
/// name only, nothing secret. Clients that do not know the second one take it for
/// no answer at all.
pub fn probe_reply(name: &str, busy: bool) -> Vec<u8> {
    let mut end = name.len().min(MAX_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let kind = if busy { BUSY } else { HERE };
    [&MAGIC[..], &[kind], &name.as_bytes()[..end]].concat()
}

/// What is in a host's answer.
pub fn parse_probe_reply(datagram: &[u8]) -> Option<Here> {
    if datagram.len() > 5 + MAX_NAME || !datagram.starts_with(MAGIC) {
        return None;
    }
    let busy = match datagram.get(4) {
        Some(&HERE) => false,
        Some(&BUSY) => true,
        _ => return None,
    };
    let name = std::str::from_utf8(&datagram[5..]).ok()?;
    Some(Here {
        name: name.chars().filter(|c| !c.is_control()).collect(),
        busy,
    })
}

/// Whether `datagram` is a client hello.
pub fn is_hello(datagram: &[u8]) -> bool {
    let known = |kind| kind == HELLO || kind == TAKE;
    datagram.len() == HELLO_LEN && datagram.starts_with(MAGIC) && known(datagram[4])
}

/// Whether the client that sent this hello wants to have the host even if another
/// one is connected.
pub fn takes_over(hello: &[u8]) -> bool {
    is_hello(hello) && hello[4] == TAKE
}

/// Host side: answer a client hello. Returns the reply datagram and the keys
/// to use once the client proves it has them. `None` for a malformed hello.
pub fn answer_hello(hello: &[u8], key: &str) -> Option<(Vec<u8>, SessionKeys)> {
    if !is_hello(hello) {
        return None;
    }
    let spake_a = &hello[5..];
    let (id_a, id_b) = identities();
    let (state, spake_b) =
        Spake2::<Ed25519Group>::start_b(&Password::new(key.as_bytes()), &id_a, &id_b);
    let shared = state.finish(spake_a).ok()?;
    let d = derive(&shared, spake_a, &spake_b);
    let mut reply = Vec::with_capacity(REPLY_LEN);
    reply.extend_from_slice(MAGIC);
    reply.push(REPLY);
    reply.extend_from_slice(&spake_b);
    reply.extend_from_slice(&d.host_confirm);
    let keys = SessionKeys {
        send: d.host_to_client,
        recv: d.client_to_host,
    };
    Some((reply, keys))
}

/// Client side: run the handshake on the socket that will carry the session. While
/// another client is connected this is [`Error::Busy`], unless this one is to `take`
/// over. Older hosts do not know the latter and leave it without an answer.
pub fn client_handshake(
    sock: &dyn DatagramSocket,
    key: &str,
    take: bool,
    timeout: Duration,
) -> Result<SessionKeys> {
    let (id_a, id_b) = identities();
    let (state, spake_a) =
        Spake2::<Ed25519Group>::start_a(&Password::new(key.as_bytes()), &id_a, &id_b);
    let mut hello = Vec::with_capacity(HELLO_LEN);
    hello.extend_from_slice(MAGIC);
    hello.push(if take { TAKE } else { HELLO });
    hello.extend_from_slice(&spake_a);

    let start = Instant::now();
    let mut busy: Option<Instant> = None;
    let mut buf = [0u8; 2048];
    while start.elapsed() < timeout {
        // ECONNREFUSED just means the host is not up yet.
        let _ = sock.send(&hello);
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_millis(250) {
            let Ok(n) = sock.recv(&mut buf) else {
                // The socket may be non-blocking or have a short timeout.
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let msg = &buf[..n];
            if !take && parse_probe_reply(msg).is_some_and(|here| here.busy) {
                if busy.get_or_insert_with(Instant::now).elapsed() >= STILL_BUSY {
                    return Err(Error::Busy);
                }
                continue;
            }
            if n != REPLY_LEN || !msg.starts_with(MAGIC) || msg[4] != REPLY {
                continue;
            }
            let spake_b = &msg[5..5 + SPAKE_LEN];
            let shared = state
                .finish(spake_b)
                .map_err(|_| Error::permission_denied("bad handshake reply"))?;
            let d = derive(&shared, &spake_a, spake_b);
            if d.host_confirm[..] != msg[5 + SPAKE_LEN..] {
                return Err(Error::permission_denied("wrong key"));
            }
            return Ok(SessionKeys {
                send: d.client_to_host,
                recv: d.host_to_client,
            });
        }
    }
    Err(if busy.is_some() {
        Error::Busy
    } else {
        Error::Timeout
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::UdpSocket;

    fn pair(host_key: &str, client_key: &str) -> Result<(SessionKeys, SessionKeys)> {
        let host = UdpSocket::bind("127.0.0.1:0")?;
        let client = sr_transport::bind_udp(
            "127.0.0.1:0".parse().expect("address"),
            host.local_addr()?,
            &sr_transport::TransportConfig::default(),
        )?;
        let key = host_key.to_string();
        let server = std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            let (n, peer) = host.recv_from(&mut buf).expect("hello");
            let (reply, keys) = answer_hello(&buf[..n], &key).expect("valid hello");
            host.send_to(&reply, peer).expect("reply");
            keys
        });
        let c = client_handshake(&*client, client_key, false, Duration::from_secs(2));
        let h = server.join().expect("host thread");
        Ok((h, c?))
    }

    fn packet(cipher: &mut SessionCipher) -> Vec<u8> {
        let mut buf = vec![7u8; HEADER_LEN + 5 + 64];
        let n = cipher.seal(&mut buf, HEADER_LEN + 5).expect("seal");
        buf.truncate(n);
        buf
    }

    #[test]
    fn matching_keys_exchange_packets_and_reject_tampering() {
        let (host, client) = pair("correct-horse", "correct-horse").expect("handshake");
        let sealed = packet(&mut SessionCipher::new(&client.send));
        assert!(host.authenticates(&sealed));
        assert_ne!(
            &sealed[HEADER_LEN..HEADER_LEN + 5],
            &[7u8; 5],
            "body encrypted"
        );

        let mut opened = sealed.clone();
        let mut recv = SessionCipher::new(&host.recv);
        let n = recv.open(&mut opened, sealed.len()).expect("open");
        assert_eq!(&opened[..n], &[7u8; HEADER_LEN + 5]);

        for i in [0, HEADER_LEN, sealed.len() - 1] {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert!(!host.authenticates(&bad), "byte {i}");
        }
    }

    #[test]
    fn wrong_key_is_refused() {
        let err = pair("correct-horse", "battery-staple")
            .err()
            .expect("must fail");
        assert!(err.is_permission_denied(), "{err}");
    }

    #[test]
    fn packets_from_an_earlier_session_do_not_authenticate() {
        let (_, old_client) = pair("correct-horse", "correct-horse").expect("first");
        let replayed = packet(&mut SessionCipher::new(&old_client.send));
        let (new_host, _) = pair("correct-horse", "correct-horse").expect("second");
        assert!(!new_host.authenticates(&replayed));
    }

    #[test]
    fn probes_carry_a_clean_bounded_name() {
        assert!(is_probe(&PROBE_DATAGRAM));
        assert!(!is_hello(&PROBE_DATAGRAM));
        for busy in [false, true] {
            let here = parse_probe_reply(&probe_reply("GAMING\tPC", busy)).expect("an answer");
            assert_eq!(
                here,
                Here {
                    name: "GAMINGPC".to_string(),
                    busy
                }
            );
            let long = probe_reply(&"\u{e4}".repeat(100), busy);
            assert_eq!(
                parse_probe_reply(&long).map(|h| h.name.chars().count()),
                Some(32)
            );
        }
        assert_eq!(parse_probe_reply(&PROBE_DATAGRAM), None);
    }

    #[test]
    fn a_busy_host_says_so_and_can_be_taken_over() {
        let host = UdpSocket::bind("127.0.0.1:0").expect("host");
        let at = host.local_addr().expect("address");
        let door = std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            loop {
                let (n, peer) = host.recv_from(&mut buf).expect("hello");
                if takes_over(&buf[..n]) {
                    let (reply, keys) = answer_hello(&buf[..n], "correct-horse").expect("valid");
                    // What was on its way before counts no longer.
                    host.send_to(&probe_reply("PC", true), peer).expect("busy");
                    host.send_to(&reply, peer).expect("reply");
                    return keys;
                }
                assert!(is_hello(&buf[..n]));
                host.send_to(&probe_reply("PC", true), peer).expect("busy");
            }
        });
        let shake = |take| {
            let local = "127.0.0.1:0".parse().expect("address");
            let config = sr_transport::TransportConfig::default();
            let socket = sr_transport::bind_udp(local, at, &config).expect("socket");
            client_handshake(&*socket, "correct-horse", take, Duration::from_secs(2))
        };
        let start = Instant::now();
        assert!(shake(false).err().is_some_and(|e| e.is_busy()));
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "it did not have to wait long"
        );
        let client = shake(true).expect("taken over");
        let host = door.join().expect("host thread");
        assert!(host.authenticates(&packet(&mut SessionCipher::new(&client.send))));
    }

    #[test]
    fn keys_are_checked_and_generated() {
        assert!(check_key("short").is_err());
        let key = generate_key().expect("random");
        assert_eq!(key.len(), 11);
        assert!(check_key(&key).is_ok());
    }
}
