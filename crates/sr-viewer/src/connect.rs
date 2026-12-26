//! From a line in the host list to a session.

use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sr_core::{Codec, Error, Result};

use crate::discover::{self, DEFAULT_PORT};
use crate::hosts::{self, Host, Row};
use crate::reach;
use crate::session::{Knock, Session, CONNECT_TIMEOUT};

/// How long one search waits for answers.
const SCAN: Duration = Duration::from_millis(700);

/// `ip`, `name`, `ip:port` or `name:port`.
pub fn resolve(address: &str) -> Result<SocketAddr> {
    let found = address
        .to_socket_addrs()
        .or_else(|_| (address, DEFAULT_PORT).to_socket_addrs())
        .ok()
        .and_then(|mut a| a.find(SocketAddr::is_ipv4));
    found.ok_or_else(|| Error::invalid_argument(format!("Adresse nicht gefunden: {address}")))
}

/// Search the network once: the saved hosts and whether they answer, then
/// the ones nobody has saved yet. Takes about a second.
pub fn refresh(saved: &[Host]) -> Vec<Row> {
    let resolved: Vec<_> = saved.iter().map(|h| resolve(&h.address).ok()).collect();
    let mut targets = discover::broadcast_targets();
    targets.extend(resolved.iter().flatten());
    let found = discover::scan(&targets, SCAN);
    hosts::rows(saved, &resolved, &found, reach::is_on)
}

fn knock(host: &Host, codec: Codec, knock: Knock) -> Result<Session> {
    let key = (!host.key.is_empty()).then_some(host.key.as_str());
    Session::connect(resolve(&host.address)?, codec, key, knock)
}

/// Connect with the host's own key, or unencrypted without one. While another client
/// is connected this is [`Error::Busy`], unless this one is to `take` over from it.
pub fn connect(host: &Host, codec: Codec, take: bool) -> Result<Session> {
    knock(
        host,
        codec,
        Knock {
            take,
            ..Knock::default()
        },
    )
}

/// How long one of several attempts takes, so that the user can give up at any time.
const ATTEMPT: Duration = Duration::from_secs(2);
/// How long to wait for a PC that is on and does not answer.
const PATIENCE: Duration = Duration::from_secs(300);

/// Like [`connect`], for as long as it is `wanted`. A PC that is switched on and does
/// not answer is probably busy with another client, and its host too old to say so.
/// Then this goes on for some minutes until it is free; `waiting` is called first.
pub fn connect_when_free(
    host: &Host,
    codec: Codec,
    take: bool,
    wanted: impl Fn() -> bool,
    waiting: impl Fn(),
) -> Result<Session> {
    let is_on = || resolve(&host.address).ok().and_then(reach::is_on) == Some(true);
    let attempt = || {
        knock(
            host,
            codec,
            Knock {
                timeout: ATTEMPT,
                take,
            },
        )
    };
    persist(attempt, is_on, wanted, waiting, (CONNECT_TIMEOUT, PATIENCE))
}

/// The attempts of [`connect_when_free`]. `patience` is for a PC that is not on, as far
/// as anybody knows, and for one that is.
fn persist<T>(
    attempt: impl Fn() -> Result<T>,
    is_on: impl Fn() -> bool,
    wanted: impl Fn() -> bool,
    waiting: impl Fn(),
    patience: (Duration, Duration),
) -> Result<T> {
    let start = Instant::now();
    let mut told = false;
    loop {
        let tried = attempt();
        if !matches!(tried, Err(Error::Timeout)) || !wanted() {
            return tried;
        }
        let on = is_on();
        if start.elapsed() >= if on { patience.1 } else { patience.0 } {
            return tried;
        }
        if on && !told {
            told = true;
            waiting();
        }
    }
}

/// How long to look for a host that was there a moment ago.
const RECONNECT: Duration = Duration::from_secs(60);
/// The host itself takes a few seconds to give up a session that got lost. If it is
/// busy after this, it is with somebody else.
const OWN_SESSION: Duration = Duration::from_secs(12);

/// Whether a session that ended like this may go on in a moment: the Wi-Fi
/// dropped out, or the PC was asleep.
pub fn may_return(e: &Error) -> bool {
    e.is_timeout() || matches!(e, Error::Closed(_) | Error::Io(_))
}

/// Connect to a host again that just got lost. An error when it stays away, no longer
/// takes the key, is busy with another client, or `stop` is set.
pub fn reconnect(host: &Host, codec: Codec, stop: &AtomicBool) -> Result<Session> {
    let start = Instant::now();
    while start.elapsed() < RECONNECT && !stop.load(Ordering::Acquire) {
        match knock(
            host,
            codec,
            Knock {
                timeout: ATTEMPT,
                take: false,
            },
        ) {
            Ok(session) => return Ok(session),
            Err(e) if e.is_permission_denied() => return Err(e),
            Err(e) if e.is_busy() && start.elapsed() >= OWN_SESSION => return Err(e),
            Err(_) => {}
        }
        // Without a network the next try fails at once.
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(Error::Timeout)
}

/// What went wrong with this host, in the user's words.
pub fn explain(e: &Error, host: &Host) -> String {
    let name = &host.name;
    if e.is_timeout() {
        match resolve(&host.address).ok().and_then(reach::is_on) {
            Some(true) => format!(
                "{name} ist an, aber Fernlicht antwortet dort nicht. Ist noch ein anderes Gerät \
                 verbunden? Es geht immer nur eines. Sonst läuft dort der Fernlicht-Host nicht."
            ),
            Some(false) => format!("{name} ist aus oder nicht im selben Netzwerk."),
            None => {
                let local = if cfg!(target_os = "macos") {
                    "stimmt die Adresse, und ist „Lokales Netzwerk“ für Fernlicht erlaubt?"
                } else {
                    "stimmt die Adresse, und sind beide im selben Netzwerk?"
                };
                format!(
                    "{name} antwortet nicht. Läuft dort der Fernlicht-Host, {local} Es geht immer \
                     nur ein Gerät gleichzeitig."
                )
            }
        }
    } else if e.is_busy() {
        format!("Mit {name} ist gerade ein anderes Gerät verbunden.")
    } else if e.is_permission_denied() {
        "Falscher Schlüssel. Mit „Bearbeiten“ ändern.".to_string()
    } else if matches!(e, Error::Closed(_)) {
        format!("Verbindung zu {name} verloren.")
    } else {
        e.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_port_is_optional() {
        assert_eq!(resolve("10.0.0.5").unwrap().to_string(), "10.0.0.5:47989");
        assert_eq!(
            resolve("10.0.0.5:5000").unwrap().to_string(),
            "10.0.0.5:5000"
        );
        assert!(resolve("").is_err());
    }

    #[test]
    fn a_silent_pc_is_waited_for_only_while_it_is_on() {
        use std::cell::Cell;
        let ms = Duration::from_millis;
        // Returns how it went, how often it was tried, and how often somebody was told.
        let run = |is_on: fn() -> bool, free_after: u32, given_up_after: u32| {
            let (tries, told) = (Cell::new(0), Cell::new(0));
            let attempt = || {
                tries.set(tries.get() + 1);
                std::thread::sleep(ms(2));
                if tries.get() > free_after {
                    Ok(())
                } else {
                    Err(Error::Timeout)
                }
            };
            let wanted = || tries.get() < given_up_after;
            let result = persist(
                attempt,
                is_on,
                wanted,
                || told.set(told.get() + 1),
                // Long enough for all attempts, even on a machine that wakes up late.
                (ms(250), ms(10_000)),
            );
            (result.is_ok(), tries.get(), told.get())
        };
        // Busy with another client, which leaves after a while.
        assert_eq!(run(|| true, 30, 1000), (true, 31, 1));
        // Off: that is known after the usual time.
        let (done, tries, told) = run(|| false, 1000, 1000);
        assert!(
            !done && (2..=126).contains(&tries) && told == 0,
            "{tries} {told}"
        );
        // The user does not want to wait any longer.
        assert_eq!(run(|| true, 1000, 7), (false, 7, 1));
        // There at once: nobody has to be told anything.
        assert_eq!(run(|| true, 0, 1000), (true, 1, 0));
        // Any other answer is final.
        let tries = Cell::new(0);
        let attempt = || -> Result<()> {
            tries.set(tries.get() + 1);
            Err(Error::Busy)
        };
        let result = persist(attempt, || true, || true, || {}, (ms(10), ms(400)));
        assert!(result.is_err_and(|e| e.is_busy()) && tries.get() == 1);
    }
}
