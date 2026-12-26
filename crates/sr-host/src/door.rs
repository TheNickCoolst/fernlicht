//! The door: who may come in, what the others are told, and who takes over from the
//! one who is connected.
//!
//! With a key, only a client that proves it has it gets through; all else is ignored.
//! That holds for taking over as well, so nobody else can end a session.

use std::collections::VecDeque;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sr_crypto::SessionKeys;
use sr_transport::OnStranger;

/// Every new hello is one guess at the key, so there may be only so many of them in
/// this time.
const GUESSES: usize = 10;
const GUESSES_IN: Duration = Duration::from_secs(10);
/// So many clients may be on their way in at once.
const PENDING: usize = 8;

struct Pending {
    peer: SocketAddr,
    hello: Vec<u8>,
    reply: Vec<u8>,
    keys: SessionKeys,
}

/// What to do about a datagram.
pub enum Knock {
    /// It is not for the door, or not worth an answer.
    Nothing,
    Answer(Vec<u8>),
    /// Let the sender in; without keys, the session is not encrypted.
    Enter(Option<SessionKeys>),
}

#[derive(Default)]
struct Desk {
    pending: Vec<Pending>,
    recent: VecDeque<Instant>,
    next: Option<(SocketAddr, SessionKeys)>,
}

/// See the [module](self).
pub struct Door {
    /// Without one, anybody may come in.
    key: Option<String>,
    name: String,
    desk: Mutex<Desk>,
    taken: AtomicBool,
}

impl Door {
    /// `key` is what clients have to know, `name` what this host is called.
    pub fn new(key: Option<String>, name: &str) -> Arc<Door> {
        let (desk, taken) = (Mutex::default(), AtomicBool::new(false));
        Arc::new(Door {
            key,
            name: name.to_string(),
            desk,
            taken,
        })
    }

    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `peer` has sent `datagram`. While the host is `busy` with a client, others are
    /// told so, except for those that want to take over.
    pub fn knock(&self, datagram: &[u8], peer: SocketAddr, busy: bool) -> Knock {
        // Someone is looking for hosts; that starts no session.
        if sr_crypto::is_probe(datagram) {
            return Knock::Answer(sr_crypto::probe_reply(&self.name, busy));
        }
        let Some(key) = &self.key else {
            return if busy {
                Knock::Nothing
            } else {
                Knock::Enter(None)
            };
        };
        let desk = &mut *self.desk();
        if !sr_crypto::is_hello(datagram) {
            let proof = |p: &Pending| p.peer == peer && p.keys.authenticates(datagram);
            let Some(i) = desk.pending.iter().position(proof) else {
                return Knock::Nothing;
            };
            let keys = desk.pending.swap_remove(i).keys;
            // The others have not asked to take over from this one.
            desk.pending.clear();
            return Knock::Enter(Some(keys));
        }
        if busy && !sr_crypto::takes_over(datagram) {
            return Knock::Answer(sr_crypto::probe_reply(&self.name, true));
        }
        if let Some(p) = desk
            .pending
            .iter()
            .find(|p| p.peer == peer && p.hello == datagram)
        {
            return Knock::Answer(p.reply.clone()); // it got lost
        }
        while desk
            .recent
            .front()
            .is_some_and(|t| t.elapsed() > GUESSES_IN)
        {
            desk.recent.pop_front();
        }
        if desk.recent.len() >= GUESSES {
            return Knock::Nothing;
        }
        desk.recent.push_back(Instant::now());
        let Some((reply, keys)) = sr_crypto::answer_hello(datagram, key) else {
            return Knock::Nothing;
        };
        desk.pending.retain(|p| p.peer != peer);
        if desk.pending.len() >= PENDING {
            desk.pending.remove(0);
        }
        desk.pending.push(Pending {
            peer,
            hello: datagram.to_vec(),
            reply: reply.clone(),
            keys,
        });
        Knock::Answer(reply)
    }

    /// For the socket of a session: talk to everybody else who comes to the door.
    pub fn while_busy(self: &Arc<Self>) -> OnStranger {
        let door = Arc::clone(self);
        Box::new(move |sock: &UdpSocket, datagram, peer| {
            match door.knock(datagram, peer, true) {
                Knock::Answer(reply) => {
                    let _ = sock.send_to(&reply, peer);
                }
                Knock::Enter(Some(keys)) => {
                    door.desk().next = Some((peer, keys));
                    door.taken.store(true, Ordering::Release);
                }
                Knock::Enter(None) | Knock::Nothing => return false,
            }
            true
        })
    }

    /// Whether somebody takes over from the one who is connected.
    pub fn taken(&self) -> bool {
        self.taken.load(Ordering::Acquire)
    }

    /// Who that is, once.
    pub fn next(&self) -> Option<(SocketAddr, SessionKeys)> {
        self.taken.store(false, Ordering::Release);
        self.desk().next.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "correct-horse";

    fn addr(port: u16) -> SocketAddr {
        SocketAddr::from(([10, 0, 0, 2], port))
    }

    /// The first packet of a client, and what the door says to it.
    fn hello(door: &Door, port: u16, take: bool, busy: bool) -> (Vec<u8>, Knock) {
        let mut hello = b"SRH1".to_vec();
        hello.push(if take { 6 } else { 1 });
        // Any point of the curve will do for one who does not go on.
        hello.extend([0x41; 33]);
        let answer = door.knock(&hello, addr(port), busy);
        (hello, answer)
    }

    fn says_busy(knock: &Knock) -> bool {
        matches!(knock, Knock::Answer(a) if sr_crypto::parse_probe_reply(a).is_some_and(|h| h.busy))
    }

    #[test]
    fn only_those_who_want_to_take_over_are_let_in_while_busy() {
        let door = Door::new(Some(KEY.to_string()), "PC");
        let probe = door.knock(&sr_crypto::PROBE_DATAGRAM, addr(1), true);
        assert!(says_busy(&probe));
        assert!(says_busy(&hello(&door, 1, false, true).1));
        assert!(!says_busy(&hello(&door, 1, true, true).1));
        // While nobody is connected there is no difference.
        for take in [false, true] {
            assert!(!says_busy(&hello(&door, 2, take, false).1));
        }
        assert!(!says_busy(&door.knock(
            &sr_crypto::PROBE_DATAGRAM,
            addr(1),
            false
        )));
        assert!(!door.taken() && door.next().is_none());
    }

    #[test]
    fn guesses_at_the_key_are_limited_also_while_busy() {
        let door = Door::new(Some(KEY.to_string()), "PC");
        let answered =
            (0..30).filter(|&i| matches!(hello(&door, 100 + i, true, true).1, Knock::Answer(_)));
        assert!(answered.count() <= GUESSES);
        // To say that it is busy costs nothing.
        assert!(says_busy(&hello(&door, 200, false, true).1));
    }

    #[test]
    fn without_a_key_there_is_nothing_to_prove() {
        let door = Door::new(None, "PC");
        assert!(matches!(
            door.knock(b"anything", addr(1), false),
            Knock::Enter(None)
        ));
        assert!(matches!(
            door.knock(b"anything", addr(1), true),
            Knock::Nothing
        ));
    }
}
