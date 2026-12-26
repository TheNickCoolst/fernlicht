//! The host list: add, edit, remove and connect to PCs.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sr_core::Codec;
use sr_viewer::connect::{connect_when_free, explain, refresh, resolve};
use sr_viewer::hosts::{self, Host, Row, State};
use sr_viewer::Session;

use crate::gui::{self, Choice, Waited};

fn directory() -> PathBuf {
    let home = std::env::var_os("HOME").map_or_else(std::env::temp_dir, PathBuf::from);
    home.join("Library/Application Support/Fernlicht")
}

/// The key the app has stored for the host at `address`.
pub fn saved_key(address: std::net::SocketAddr) -> Option<String> {
    let mut saved = hosts::load(&directory()).into_iter();
    let host = saved.find(|h| resolve(&h.address).is_ok_and(|a| a == address))?;
    Some(host.key)
}

/// Keeps the open list up to date; the latest rows are shared with the caller.
fn watch(saved: Vec<Host>, rows: Arc<Mutex<Vec<Row>>>, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            let fresh = refresh(&saved);
            if stop.load(Ordering::Acquire) {
                break;
            }
            gui::update_hosts(&hosts::table(&fresh, true));
            *rows.lock().unwrap_or_else(|e| e.into_inner()) = fresh;
            std::thread::sleep(Duration::from_millis(1500));
        }
    });
}

fn store(saved: &[Host]) {
    if let Err(e) = hosts::save(&directory(), saved) {
        log::warn!("host list not saved: {e}");
    }
}

/// Ask for a host's details; an empty name becomes the address.
fn form(message: &str, host: &Host) -> Option<Host> {
    let (name, address, key) = gui::host_form(message, &host.name, &host.address, &host.key)?;
    if address.is_empty() {
        return None;
    }
    let name = if name.is_empty() {
        address.clone()
    } else {
        name
    };
    Some(Host { name, address, key })
}

/// Show the list until a connection works; `None` when the user quits. `message` is what
/// went wrong before, if anything did.
pub fn choose(codec: Codec, message: &str) -> Option<(Host, Session)> {
    let chosen = pick(codec, message);
    gui::close_hosts();
    chosen
}

fn pick(codec: Codec, message: &str) -> Option<(Host, Session)> {
    let mut message = message.to_string();
    let mut last = Vec::new();
    loop {
        let mut saved = hosts::load(&directory());
        let first = hosts::still(hosts::rows(&saved, &[], &[], |_| None), &last);
        let table = hosts::table(&first, false);
        let rows = Arc::new(Mutex::new(first));
        let stop = Arc::new(AtomicBool::new(false));
        watch(saved.clone(), Arc::clone(&rows), Arc::clone(&stop));
        let choice = gui::pick_host(&message, &table);
        stop.store(true, Ordering::Release);
        let rows = rows.lock().unwrap_or_else(|e| e.into_inner()).clone();
        last.clone_from(&rows);
        message.clear();

        match choice {
            Choice::Quit => return None,
            Choice::Add => {
                if let Some(host) = form("PC hinzufügen", &Host::default()) {
                    saved.push(host);
                    store(&saved);
                }
            }
            Choice::Edit(selection) => {
                let Some(row) = hosts::selected(&rows, &selection) else {
                    continue;
                };
                if let Some(host) = form("PC bearbeiten", &row.host) {
                    match row.saved {
                        Some(i) => saved[i] = host,
                        None => saved.push(host),
                    }
                    store(&saved);
                }
            }
            Choice::Remove(selection) => {
                let row = hosts::selected(&rows, &selection);
                if let Some((i, name)) = row.and_then(|r| Some((r.saved?, &r.host.name))) {
                    if gui::confirm(
                        &format!("„{name}“ aus der Liste entfernen?"),
                        "Entfernen",
                        true,
                    ) {
                        saved.remove(i);
                        store(&saved);
                    }
                }
            }
            Choice::Connect(selection) => {
                let Some(row) = hosts::selected(&rows, &selection) else {
                    continue;
                };
                let mut host = row.host.clone();
                // A PC seen for the first time needs its key once.
                if host.key.is_empty() {
                    let hint = "Beim ersten Mal braucht dieser PC seinen Schlüssel";
                    let Some(entered) = form(hint, &host) else {
                        continue;
                    };
                    host = entered;
                }
                // Its button says so when it is busy with another device.
                let known = row.state == State::Busy;
                match go(&host, codec, known) {
                    Waited::Quit => return None,
                    Waited::GaveUp => {}
                    Waited::Done(Ok(session)) => {
                        match row.saved {
                            Some(i) => saved[i] = host.clone(),
                            None => saved.push(host.clone()),
                        }
                        store(&saved);
                        return Some((host, session));
                    }
                    Waited::Done(Err(e)) => {
                        log::warn!("no session: {e}");
                        message = explain(&e, &host);
                    }
                }
            }
        }
    }
}

/// Connect, with the list still open. If another device turns out to be connected, ask
/// whether to `take` over from it.
fn go(host: &Host, codec: Codec, take: bool) -> Waited<sr_core::Result<Session>> {
    let there = host.clone();
    let job = move |wait: &gui::Wait<_>| {
        let waiting = || {
            log::info!("the PC is on but silent: waiting for it");
            wait.say(&format!(
                "{} ist an, aber Fernlicht antwortet dort nicht. Trenne zuerst das andere Gerät, \
                 falls noch eines verbunden ist: Dann geht es hier von selbst weiter.",
                there.name
            ));
        };
        connect_when_free(&there, codec, take, || wait.wanted(), waiting)
    };
    // The PC would wait for a while before it lets somebody else in.
    let unwanted = |late: sr_core::Result<Session>| {
        if let Ok(session) = late {
            session.close();
        }
    };
    match gui::wait_for(job, unwanted) {
        Waited::Done(Err(e)) if e.is_busy() && !take => {
            let question = format!(
                "Mit {} ist gerade ein anderes Gerät verbunden. Hier weitermachen?",
                host.name
            );
            if gui::confirm(&question, "Übernehmen", false) {
                go(host, codec, true)
            } else {
                Waited::GaveUp
            }
        }
        other => other,
    }
}
