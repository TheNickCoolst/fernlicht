//! A connection that can change its way in the middle of a session.
//!
//! A cable gets pulled out, the Wi-Fi drops out, or somebody comes home and
//! plugs the cable in. The host goes by where the newest genuine packet came
//! from ([`MovingPeer`](crate::MovingPeer)), so it is up to this side to notice
//! that another way is better, and to take it.
//!
//! As soon as the peer falls silent it is asked on every way there is. If it
//! answers on another one and still not on this, that one takes over. From time
//! to time the same questions show whether another way is a lot quicker. A
//! question and its answer change nothing by themselves.

use std::collections::VecDeque;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use sr_core::Result;

use crate::config::TransportConfig;
use crate::socket::{open_udp, DatagramSocket};

/// The peer is asked after this much silence, or four times as much as usual if
/// it has hardly anything to send, but not later than that.
const QUIET_US: u64 = 50_000;
const LONGEST_QUIET_US: u64 = 500_000;
/// It is asked this often then, and less often after a second in vain.
const ASK_US: u64 = 20_000;
const IN_VAIN_US: u64 = 1_000_000;
const ASK_LATER_US: u64 = 200_000;
/// Once there is an answer on another way, this one has so long to come up with
/// one, or two round trips.
const GRACE_US: u64 = 40_000;
const LONGEST_GRACE_US: u64 = 250_000;
/// How often to look for ways that have come up: while the peer is silent, and
/// while it is not.
const LOOK_US: u64 = 250_000;
const LOOK_CALM_US: u64 = 1_000_000;
/// Between two questions while all is well: this, and up to six times
/// `CALM_STEP_US`. Always the same time could keep in step with a radio that
/// takes a break at regular intervals.
const CALM_US: u64 = 300_000;
const CALM_STEP_US: u64 = 40_000;
/// So many of those are compared.
const ROUNDS: usize = 10;
/// An answer that takes longer than this counts as none.
const LATE_US: u64 = 250_000;
/// So many more answers make another way the better one, or answers that come in
/// half the time and this much sooner.
const MORE_ANSWERS: usize = 3;
const SOONER_US: u32 = 1_000;
/// After such a change there is no other for so long, and longer each time.
const HOLD_US: u64 = 30_000_000;
const LONGEST_HOLD_US: u64 = 480_000_000;
/// What is still on its way on the old one gets this long.
const LINGER_US: u64 = 500_000;
/// A peer that has not answered one of so many questions does not know them.
const UNKNOWN: u32 = 20;
/// More ways than anybody has.
const MOST: usize = 6;

/// One way to the peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Way {
    /// For people to read.
    pub name: String,
    /// The network interface, or `None` for the one the system takes.
    pub interface: Option<NonZeroU32>,
    /// The peer's address there.
    pub peer: SocketAddr,
}

/// A change of the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    /// How many there have been, this one included.
    pub count: u32,
    /// When, by the clock of the transport.
    pub at_us: u64,
    /// The names of the old way and of the new one.
    pub from: String,
    /// See `from`.
    pub to: String,
    /// The round trip on the new way.
    pub rtt_us: u64,
    /// How long the peer had been silent on the old one.
    pub silent_us: u64,
}

/// Tells which ways there are at the moment.
pub type Finder = Box<dyn Fn() -> Vec<Way> + Send + Sync>;

/// Where a datagram came in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum From {
    Active,
    Old,
    Other(usize),
}

/// The answers on one way.
#[derive(Debug, Default)]
struct Answers {
    /// The first question that was sent here.
    since: u32,
    /// To questions while all was well: number, and how long it took in µs.
    calm: VecDeque<(u32, u32)>,
    /// The first one of late: when its question was sent, when it came.
    first: Option<(u64, u64)>,
}

impl Answers {
    fn from(since: u32) -> Answers {
        Answers {
            since,
            ..Answers::default()
        }
    }

    /// How long the answers to `rounds` took, the shortest first and `u32::MAX`
    /// for those that never came. `None` if not all of them were asked here.
    fn times(&self, rounds: &VecDeque<u32>) -> Option<Vec<u32>> {
        if rounds.len() < ROUNDS || *rounds.front()? < self.since {
            return None;
        }
        let time = |n: &u32| {
            self.calm
                .iter()
                .find(|a| a.0 == *n)
                .map_or(u32::MAX, |a| a.1)
        };
        let mut times: Vec<u32> = rounds.iter().map(time).collect();
        times.sort_unstable();
        Some(times)
    }
}

/// Whether a way is so much better that it is worth a change. Both have the
/// answers to the same questions, the quickest first. This way has the picture to
/// carry as well, so its best time has to be the longer one too.
fn much_better(new: &[u32], old: &[u32]) -> bool {
    let answers = |times: &[u32]| times.iter().filter(|&&t| t < u32::MAX).count();
    let middle = |times: &[u32]| times.get(times.len() / 2).copied().unwrap_or(u32::MAX);
    if answers(new) >= answers(old) + MORE_ANSWERS {
        return true;
    }
    let (sooner, later) = (middle(new), middle(old));
    answers(new) >= answers(old)
        && sooner <= later / 2
        && later - sooner >= SOONER_US
        && new.first() < old.first()
}

/// A way that could take over.
struct Other {
    way: Way,
    socket: UdpSocket,
    answers: Answers,
}

struct Watch {
    now_us: u64,
    way: Way,
    answers: Answers,
    others: Vec<Other>,
    /// The way before this one, and until when to listen there.
    old: Option<(Arc<UdpSocket>, u64)>,
    /// Where the last datagram came in.
    from: From,
    /// The latest questions and when they were sent, and those of them that are
    /// for a comparison.
    asked: VecDeque<(u32, u64)>,
    rounds: VecDeque<u32>,
    /// The last one of these that was looked at.
    compared: Option<u32>,
    /// The number of the next one, and when it is due.
    number: u32,
    ask_us: u64,
    look_us: u64,
    /// Whether the peer is silent, and when it was heard last on this way.
    quiet: bool,
    heard_us: u64,
    /// The usual time between two packets.
    gap_us: u64,
    /// Whether the peer has ever answered.
    knows: bool,
    /// No change for better times before this.
    held_us: u64,
    hold_us: u64,
    moves: u32,
}

/// Looks for ways on a thread of its own: now and then that takes longer than a
/// picture may wait.
struct Scout {
    cfg: TransportConfig,
    find: Finder,
    out: AtomicBool,
    found: Mutex<Option<Vec<(Way, UdpSocket)>>>,
}

impl Scout {
    /// Off it goes, unless it is still out there.
    fn send(self: &Arc<Scout>) {
        if self.out.swap(true, Ordering::AcqRel) {
            return;
        }
        let scout = Arc::clone(self);
        let look = move || {
            let ways = (scout.find)().into_iter();
            let open = |way| open(&way, &scout.cfg).ok().map(|socket| (way, socket));
            *lock(&scout.found) = Some(ways.filter_map(open).collect());
            scout.out.store(false, Ordering::Release);
        };
        if std::thread::Builder::new()
            .name("sr-ways".into())
            .spawn(look)
            .is_err()
        {
            self.out.store(false, Ordering::Release);
        }
    }
}

/// The socket of a client, and with it all the other ways to the host.
pub struct Ways {
    timeout: Duration,
    scout: Arc<Scout>,
    active: Mutex<Arc<UdpSocket>>,
    /// The last datagram could not even be sent.
    failed: AtomicBool,
    /// Only the thread that receives needs this.
    watch: Mutex<Watch>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether an error says that there is no way out, rather than that a datagram
/// got lost.
fn no_way_out(e: &io::Error) -> bool {
    #[cfg(unix)]
    if e.raw_os_error() == Some(libc::EHOSTDOWN) {
        return true;
    }
    matches!(
        e.kind(),
        io::ErrorKind::NetworkDown
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::AddrNotAvailable
            | io::ErrorKind::NotConnected
    )
}

/// The first of `sockets` that has something to read, or
/// [`TimedOut`](io::ErrorKind::TimedOut).
#[cfg(unix)]
fn first_ready(sockets: &[&UdpSocket], timeout: Duration) -> io::Result<usize> {
    use std::os::fd::AsRawFd;
    let entry = |s: &&UdpSocket| libc::pollfd {
        fd: s.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let mut entries: Vec<libc::pollfd> = sockets.iter().map(entry).collect();
    let timeout = timeout.as_millis() as libc::c_int;
    // SAFETY: the entries are valid, and the sockets stay open meanwhile.
    let n = unsafe { libc::poll(entries.as_mut_ptr(), entries.len() as libc::nfds_t, timeout) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    entries
        .iter()
        .position(|e| e.revents != 0)
        .ok_or_else(|| io::ErrorKind::TimedOut.into())
}

/// The same where there is no client yet: one after the other, each with its own
/// timeout.
#[cfg(not(unix))]
fn first_ready(sockets: &[&UdpSocket], _timeout: Duration) -> io::Result<usize> {
    let nothing = |s: &&UdpSocket| {
        let e = s.peek(&mut [0u8; 1]).err();
        e.is_some_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            )
        })
    };
    sockets
        .iter()
        .position(|s| !nothing(s))
        .ok_or_else(|| io::ErrorKind::TimedOut.into())
}

fn open(way: &Way, cfg: &TransportConfig) -> Result<UdpSocket> {
    let any = match way.peer {
        SocketAddr::V4(_) => SocketAddr::from(([0, 0, 0, 0], 0)),
        SocketAddr::V6(_) => SocketAddr::from(([0u16; 8], 0)),
    };
    open_udp(any, way.peer, cfg, way.interface)
}

impl Ways {
    /// Go by `way`, until one of those that `find` tells is better.
    pub fn open(way: Way, cfg: &TransportConfig, find: Finder) -> Result<Ways> {
        Ok(Ways {
            timeout: Duration::from_millis(cfg.recv_timeout_ms),
            active: Mutex::new(Arc::new(open(&way, cfg)?)),
            scout: Arc::new(Scout {
                cfg: cfg.clone(),
                find,
                out: AtomicBool::new(false),
                found: Mutex::default(),
            }),
            failed: AtomicBool::new(false),
            watch: Mutex::new(Watch {
                now_us: 0,
                way,
                answers: Answers::default(),
                others: Vec::new(),
                old: None,
                from: From::Active,
                asked: VecDeque::new(),
                rounds: VecDeque::new(),
                compared: None,
                number: 0,
                ask_us: 0,
                look_us: 0,
                quiet: false,
                heard_us: 0,
                gap_us: 0,
                knows: false,
                held_us: 0,
                hold_us: HOLD_US,
                moves: 0,
            }),
        })
    }

    fn active(&self) -> Arc<UdpSocket> {
        Arc::clone(&lock(&self.active))
    }

    /// The last datagram received was a genuine one, and not an answer.
    pub(crate) fn heard(&self, now: u64) {
        let w = &mut *lock(&self.watch);
        if w.from == From::Active {
            let gap = now.saturating_sub(w.heard_us).min(4 * LONGEST_QUIET_US);
            w.gap_us = (w.gap_us * 7 + gap) / 8;
            w.heard_us = now;
        }
    }

    /// The last datagram received was the answer to question `number`.
    pub(crate) fn answered(&self, now: u64, number: u32) {
        let w = &mut *lock(&self.watch);
        w.knows = true;
        let Some(&(_, sent_us)) = w.asked.iter().find(|q| q.0 == number) else {
            return;
        };
        let heard_us = w.heard_us;
        let answers = match w.from {
            From::Active => {
                if w.quiet {
                    // It is there and has nothing to send. That may go on.
                    w.gap_us = (w.gap_us * 2).clamp(QUIET_US / 2, LONGEST_QUIET_US / 4);
                }
                w.heard_us = now;
                &mut w.answers
            }
            From::Old => return,
            From::Other(i) => &mut w.others[i].answers,
        };
        let took = now.saturating_sub(sent_us);
        if w.rounds.contains(&number) && took < LATE_US {
            answers.calm.push_back((number, took as u32));
            if answers.calm.len() > ROUNDS {
                answers.calm.pop_front();
            }
        }
        // One from before the silence tells nothing about it.
        if answers.first.is_none_or(|(sent, _)| sent <= heard_us) {
            answers.first = Some((sent_us, now));
        }
    }

    /// To be called all the time, whether anything comes in or not. `rtt_us` is
    /// the usual round trip.
    pub(crate) fn look_after(&self, now: u64, rtt_us: u64) -> Task {
        let w = &mut *lock(&self.watch);
        w.now_us = now;
        if w.heard_us == 0 {
            (w.heard_us, w.look_us) = (now, now + LOOK_CALM_US / 2);
        }
        if w.old.as_ref().is_some_and(|(_, until)| now >= *until) {
            w.old = None;
        }
        // It would have answered one by now, if it knew what they are.
        if !w.knows && w.number >= UNKNOWN && now >= w.ask_us + LONGEST_GRACE_US {
            w.others.clear();
            return Task::Nothing;
        }
        let failed = self.failed.load(Ordering::Relaxed);
        let silent_us = now.saturating_sub(w.heard_us);
        let quiet = failed || silent_us >= (w.gap_us * 4).clamp(QUIET_US, LONGEST_QUIET_US);
        if quiet != w.quiet {
            w.quiet = quiet;
            // At once if it has fallen silent. Otherwise there is no hurry.
            let wait = if quiet { 0 } else { CALM_US };
            (w.ask_us, w.look_us) = (now + wait, now + wait);
        }
        let better = if quiet {
            let grace = if failed {
                0
            } else {
                (2 * rtt_us).clamp(GRACE_US, LONGEST_GRACE_US)
            };
            self.answers_instead(w, now, grace)
        } else {
            Self::a_lot_quicker(w, now)
        };
        if let Some((i, rtt_us)) = better {
            return Task::Moved(self.take(w, i, now, rtt_us));
        }
        if now >= w.look_us {
            w.look_us = now + if quiet { LOOK_US } else { LOOK_CALM_US };
            self.scout.send();
        }
        let found = lock(&self.scout.found).take();
        if let Some(found) = found {
            self.take_in(w, found);
        }
        if now < w.ask_us || w.others.is_empty() || (!w.knows && w.number >= UNKNOWN) {
            return Task::Nothing;
        }
        let number = w.number;
        w.number = w.number.wrapping_add(1);
        w.ask_us = now
            + match quiet {
                true if silent_us >= IN_VAIN_US => ASK_LATER_US,
                true => ASK_US,
                false => CALM_US + u64::from(number % 7) * CALM_STEP_US,
            };
        w.asked.push_back((number, now));
        if w.asked.len() > 64 {
            w.asked.pop_front();
        }
        if !quiet {
            w.rounds.push_back(number);
            if w.rounds.len() > ROUNDS {
                w.rounds.pop_front();
            }
        }
        Task::Ask(number)
    }

    /// Send a question on every way.
    pub(crate) fn ask(&self, question: &[u8]) {
        let _ = self.send(question);
        let w = &mut *lock(&self.watch);
        // One that is gone gets found again when it is back.
        w.others
            .retain(|o| !matches!(o.socket.send(question), Err(e) if no_way_out(&e)));
    }

    /// The quickest of the ways on which the peer has answered since it fell silent
    /// on this one, if that was `grace` ago, and its round trip.
    fn answers_instead(&self, w: &Watch, now: u64, grace: u64) -> Option<(usize, u64)> {
        let answered = |(i, o): (usize, &Other)| {
            let (sent, came) = o.answers.first?;
            (sent > w.heard_us && now >= came + grace).then_some((i, came - sent))
        };
        w.others
            .iter()
            .enumerate()
            .filter_map(answered)
            .min_by_key(|&(_, took)| took)
    }

    /// The same if one has been a lot better over the last questions.
    fn a_lot_quicker(w: &mut Watch, now: u64) -> Option<(usize, u64)> {
        // Not before the last one could be answered everywhere.
        let &(last, sent_us) = w.asked.back().filter(|q| Some(&q.0) == w.rounds.back())?;
        if now < sent_us + LATE_US || now < w.held_us || w.compared == Some(last) {
            return None;
        }
        w.compared = Some(last);
        let old = w.answers.times(&w.rounds)?;
        let better = |(i, o): (usize, &Other)| {
            let new = o.answers.times(&w.rounds)?;
            much_better(&new, &old).then(|| (new[ROUNDS / 2], i))
        };
        let (time, i) = w.others.iter().enumerate().filter_map(better).min()?;
        w.held_us = now + w.hold_us;
        w.hold_us = (w.hold_us * 2).min(LONGEST_HOLD_US);
        Some((i, u64::from(time)))
    }

    fn take(&self, w: &mut Watch, i: usize, now: u64, rtt_us: u64) -> Move {
        let new = w.others.remove(i);
        let old = std::mem::replace(&mut *lock(&self.active), Arc::new(new.socket));
        self.failed.store(false, Ordering::Relaxed);
        w.old = Some((old, now + LINGER_US));
        let from = std::mem::replace(&mut w.way, new.way);
        w.moves += 1;
        let silent_us = now.saturating_sub(w.heard_us);
        w.heard_us = now;
        // Everything has to be compared anew.
        w.rounds.clear();
        w.answers = Answers::from(w.number);
        for other in &mut w.others {
            other.answers = Answers::from(w.number);
        }
        Move {
            count: w.moves,
            at_us: now,
            from: from.name,
            to: w.way.name.clone(),
            rtt_us,
            silent_us,
        }
    }

    /// These are the ways there are now. Those that are the same as before go on.
    fn take_in(&self, w: &mut Watch, found: Vec<(Way, UdpSocket)>) {
        let from = |s: &UdpSocket| s.local_addr().ok().map(|a| a.ip());
        // An interface that has another address now is another way: nothing gets
        // back to the old one.
        let mut known = vec![(w.way.peer, from(&self.active()))];
        let mut before = std::mem::take(&mut w.others);
        for (way, socket) in found {
            let end = (way.peer, from(&socket));
            if known.contains(&end) || w.others.len() >= MOST {
                continue;
            }
            known.push(end);
            let same = before
                .iter()
                .position(|o| o.way == way && from(&o.socket) == end.1);
            w.others.push(match same {
                Some(i) => before.swap_remove(i),
                None => Other {
                    way,
                    socket,
                    answers: Answers::from(w.number),
                },
            });
        }
    }
}

/// What there is to do for the ways.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Task {
    Nothing,
    /// Seal a question with this number and hand it to [`Ways::ask`].
    Ask(u32),
    /// The way has changed.
    Moved(Move),
}

impl DatagramSocket for Ways {
    fn send(&self, buf: &[u8]) -> io::Result<usize> {
        let sent = self.active().send(buf);
        match &sent {
            Ok(_) => self.failed.store(false, Ordering::Relaxed),
            Err(e) if no_way_out(e) => self.failed.store(true, Ordering::Relaxed),
            Err(_) => {}
        }
        sent
    }

    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let w = &mut *lock(&self.watch);
        let active = self.active();
        loop {
            w.from = From::Active;
            // While nothing can come in anywhere else, which is nearly always.
            let waiting = w.asked.back().is_some_and(|q| w.now_us < q.1 + LATE_US);
            if w.old.is_none() && (w.others.is_empty() || !waiting) {
                return active.recv(buf);
            }
            // The others first: little comes in there, and it matters when.
            let mut sockets: Vec<&UdpSocket> = w.others.iter().map(|o| &o.socket).collect();
            sockets.extend(w.old.iter().map(|(socket, _)| &**socket));
            sockets.push(&active);
            let i = first_ready(&sockets, self.timeout)?;
            let received = sockets[i].recv(buf);
            if i + 1 == sockets.len() {
                return received;
            }
            let other = i < w.others.len();
            w.from = if other { From::Other(i) } else { From::Old };
            match received {
                Ok(n) => return Ok(n),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                // No reason to disturb the way that is in use.
                Err(_) if other => drop(w.others.remove(i)),
                Err(_) => w.old = None,
            }
        }
    }

    fn local_addr(&self) -> Option<SocketAddr> {
        self.active().local_addr().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000;

    /// What a host does on one of the ways at a time in ms.
    #[derive(Clone, Copy)]
    struct End {
        /// Whether anything gets through.
        open: fn(u64) -> bool,
        /// The round trip in µs.
        rtt_us: fn(u64) -> u64,
    }

    /// The client's ways and a host on each of them, with a time of its own. The
    /// packets are real ones.
    struct Rig {
        ways: Ways,
        ends: Vec<(UdpSocket, End, Option<SocketAddr>)>,
        now: u64,
        /// Whether the host sends pictures, and whether it answers questions.
        pictures: fn(u64) -> bool,
        answers: bool,
        /// Answers on their way: when they come, on which one, and the number.
        due: Vec<(u64, usize, u32)>,
        asked: u32,
        moves: Vec<(u64, String)>,
    }

    impl Rig {
        fn new(ends: &[End]) -> Rig {
            let bind = |end: &End| {
                let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                (socket, *end, None)
            };
            let ends: Vec<_> = ends.iter().map(bind).collect();
            let way = |(i, end): (usize, &(UdpSocket, End, _))| Way {
                name: i.to_string(),
                interface: None,
                peer: end.0.local_addr().unwrap(),
            };
            let all: Vec<Way> = ends.iter().enumerate().map(way).collect();
            let ways = Ways::open(all[0].clone(), &TransportConfig::default(), {
                let all = all.clone();
                Box::new(move || all.clone())
            });
            let mut rig = Rig {
                ways: ways.unwrap(),
                ends,
                now: 10 * MS,
                pictures: |_| true,
                answers: true,
                due: Vec::new(),
                asked: 0,
                moves: Vec::new(),
            };
            rig.ways.send(b"hello").unwrap();
            rig.ends[0].2 = Some(rig.ends[0].0.recv_from(&mut [0; 9]).unwrap().1);
            // The other ways are known from the start.
            rig.ways.scout.send();
            while lock(&rig.ways.scout.found).is_none() {
                std::thread::sleep(Duration::from_millis(1));
            }
            rig
        }

        fn active(&self) -> usize {
            lock(&self.ways.watch).way.name.parse().unwrap()
        }

        /// Let `ms` pass.
        fn run(&mut self, ms: u64) {
            for _ in 0..ms / 5 {
                self.now += 5 * MS;
                let at = self.now / MS;
                let i = self.active();
                let (socket, end, client) = &self.ends[i];
                if (self.pictures)(at) && (end.open)(at) {
                    if let Some(client) = client {
                        socket.send_to(b"picture", client).unwrap();
                        assert_eq!(self.ways.recv(&mut [0; 99]).unwrap(), 7);
                        self.ways.heard(self.now);
                    }
                }
                self.due.sort_unstable();
                while self.due.first().is_some_and(|d| d.0 <= self.now) {
                    let (when, i, number) = self.due.remove(0);
                    let (socket, _, client) = &self.ends[i];
                    socket
                        .send_to(&number.to_le_bytes(), client.unwrap())
                        .unwrap();
                    let mut buf = [0; 4];
                    // Nobody listens there any more if this is an error.
                    if self.ways.recv(&mut buf).is_ok_and(|n| n == 4) {
                        self.ways.answered(when, u32::from_le_bytes(buf));
                    }
                }
                match self.ways.look_after(self.now, 2 * MS) {
                    Task::Nothing => {}
                    Task::Moved(m) => {
                        self.moves.push((at, m.to));
                        self.ways.send(b"hello").unwrap();
                        let i = self.active();
                        self.ends[i].2 = Some(self.ends[i].0.recv_from(&mut [0; 9]).unwrap().1);
                    }
                    Task::Ask(number) => {
                        self.asked += 1;
                        self.ways.ask(&number.to_le_bytes());
                        let mut asked = vec![self.active()];
                        let others = &lock(&self.ways.watch).others;
                        asked.extend(others.iter().map(|o| o.way.name.parse::<usize>().unwrap()));
                        for i in asked {
                            let (socket, end, client) = &mut self.ends[i];
                            *client = Some(socket.recv_from(&mut [0; 9]).unwrap().1);
                            if self.answers && (end.open)(at) {
                                self.due.push((self.now + (end.rtt_us)(at), i, number));
                            }
                        }
                    }
                }
            }
        }
    }

    const CABLE: End = End {
        open: |_| true,
        rtt_us: |_| 500,
    };
    const WIFI: End = End {
        open: |_| true,
        rtt_us: |_| 4_000,
    };

    #[test]
    fn another_way_takes_over_as_soon_as_the_first_one_is_dead() {
        let pulled = End {
            open: |ms| ms < 3_000,
            ..CABLE
        };
        let mut rig = Rig::new(&[pulled, WIFI]);
        rig.run(2_900);
        assert_eq!(rig.moves, [], "all is well");
        rig.run(1_000);
        let (at, to) = &rig.moves[0];
        assert_eq!(to, "1");
        assert!((3_080..3_130).contains(at), "after {} ms", at - 3_000);
        rig.run(3_000);
        assert_eq!(rig.moves.len(), 1, "and stays: {:?}", rig.moves);
    }

    #[test]
    fn a_host_that_has_nothing_to_send_is_not_a_dead_way() {
        // Nor is one that does nothing at all for a moment.
        let busy: fn(u64) -> bool = |ms| !(4_000..4_400).contains(&ms);
        let mut rig = Rig::new(&[
            End { open: busy, ..WIFI },
            End {
                open: busy,
                rtt_us: |_| 3_500,
            },
        ]);
        rig.pictures = |ms| !(1_000..=5_000).contains(&ms);
        rig.run(6_000);
        assert_eq!(rig.moves, []);
        assert!((10..50).contains(&rig.asked), "asked {} times", rig.asked);
    }

    #[test]
    fn a_much_quicker_way_is_taken_and_kept() {
        // Like a Mac on Wi-Fi that gets a cable. Later that is no better any more.
        let cable = End {
            open: |ms| ms > 5_000,
            rtt_us: |ms| if ms < 20_000 { 500 } else { 9_000 },
        };
        let mut rig = Rig::new(&[WIFI, cable]);
        rig.run(5_000);
        assert_eq!(rig.moves, []);
        rig.run(15_000);
        assert_eq!(rig.moves.len(), 1, "{:?}", rig.moves);
        assert!((7_000..12_000).contains(&rig.moves[0].0), "{:?}", rig.moves);
        // Not back at once, or it could go on like that for ever.
        rig.run(15_000);
        assert_eq!(rig.moves.len(), 1, "{:?}", rig.moves);
        rig.run(15_000);
        assert_eq!(rig.moves.len(), 2, "{:?}", rig.moves);
    }

    #[test]
    fn a_host_that_does_not_know_the_question_is_left_alone() {
        let pulled = End {
            open: |ms| ms < 12_000,
            ..CABLE
        };
        let mut rig = Rig::new(&[pulled, WIFI]);
        rig.answers = false;
        rig.run(15_000);
        assert_eq!((rig.moves.len(), rig.asked), (0, UNKNOWN));
    }

    #[test]
    fn a_way_has_to_be_much_better_for_a_change() {
        const NONE: u32 = u32::MAX;
        let wifi = [
            2_100, 2_500, 3_000, 3_100, 3_900, 4_300, 5_000, 6_000, 9_000, 14_000,
        ];
        let cable = [400, 420, 450, 460, 480, 500, 520, 550, 600, 1_900];
        assert!(much_better(&cable, &wifi));
        assert!(!much_better(&wifi, &cable));
        assert!(!much_better(&cable, &cable));
        // Both are as good as it gets.
        assert!(!much_better(&[200; 10], &cable));
        // A cable that is full of pictures looks slower than it is.
        let full = [
            400, 900, 5_000, 6_000, 7_000, 8_000, 9_000, 9_000, 9_000, 9_500,
        ];
        assert!(!much_better(&wifi, &full));
        // One that loses a lot is worse than one that is only slow.
        let holes = [400, 420, 450, 460, 480, 500, 520, NONE, NONE, NONE];
        assert!(much_better(&wifi, &holes));
        assert!(!much_better(&holes, &wifi));
    }
}
