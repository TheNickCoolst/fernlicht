//! The saved PCs and how they combine with what answers on the network.

use std::net::SocketAddr;
use std::path::Path;

use crate::discover::Found;

/// One saved PC.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Host {
    pub name: String,
    pub address: String,
    pub key: String,
}

/// What is known about a PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// It answers.
    Ready,
    /// It answers, and says that another client is connected.
    Busy,
    /// It is switched on, but does not answer. Older hosts are like that while another
    /// client is connected.
    Mute,
    /// There is no sign of it.
    Away,
}

/// One line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub host: Host,
    /// Index in the saved hosts; `None` for a PC found on the network.
    pub saved: Option<usize>,
    pub state: State,
}

impl Row {
    /// Whether it answers.
    pub fn online(&self) -> bool {
        matches!(self.state, State::Ready | State::Busy)
    }

    /// The windows go by these words, too.
    fn status(&self, scanned: bool) -> &'static str {
        match (self.saved, self.state) {
            (None, _) => "neu gefunden",
            (Some(_), State::Ready) => "online",
            (Some(_), State::Busy) => "besetzt",
            (Some(_), _) if !scanned => "suche …",
            (Some(_), State::Mute) => "antwortet nicht",
            (Some(_), State::Away) => "nicht erreichbar",
        }
    }
}

fn clean(field: &str) -> String {
    field.chars().filter(|c| !c.is_control()).collect()
}

pub fn parse(text: &str) -> Vec<Host> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let host = Host {
                name: parts.next()?.to_string(),
                address: parts.next()?.to_string(),
                key: parts.next().unwrap_or_default().to_string(),
            };
            (!host.address.is_empty()).then_some(host)
        })
        .collect()
}

pub fn format(hosts: &[Host]) -> String {
    hosts
        .iter()
        .map(|h| {
            format!(
                "{}\t{}\t{}\n",
                clean(&h.name),
                clean(&h.address),
                clean(&h.key)
            )
        })
        .collect()
}

/// Match saved PCs (with their resolved addresses) to the answers. A saved PC
/// that is silent but whose name answers elsewhere has a new address; the key
/// still decides whether it really is that PC. For all others `is_on` may know
/// whether they are switched on.
pub fn rows(
    saved: &[Host],
    resolved: &[Option<SocketAddr>],
    found: &[Found],
    is_on: impl Fn(SocketAddr) -> Option<bool>,
) -> Vec<Row> {
    let answered = |found: &Found| {
        if found.busy {
            State::Busy
        } else {
            State::Ready
        }
    };
    let mut taken = vec![false; found.len()];
    let mut rows: Vec<Row> = saved
        .iter()
        .enumerate()
        .map(|(i, host)| {
            let at = resolved.get(i).copied().flatten();
            let answer = found.iter().position(|f| Some(f.at) == at);
            if let Some(j) = answer {
                taken[j] = true;
            }
            let state = answer.map_or(State::Away, |j| answered(&found[j]));
            Row {
                host: host.clone(),
                saved: Some(i),
                state,
            }
        })
        .collect();
    for (row, at) in rows.iter_mut().zip(resolved).filter(|(r, _)| !r.online()) {
        let moved = found
            .iter()
            .zip(&mut taken)
            .find(|(f, taken)| !**taken && f.name == row.host.name);
        if let Some((found, taken)) = moved {
            *taken = true;
            row.host.address = found.at.to_string();
            row.state = answered(found);
        } else if at.and_then(&is_on) == Some(true) {
            row.state = State::Mute;
        }
    }
    for (found, _) in found.iter().zip(&taken).filter(|(_, taken)| !**taken) {
        let host = Host {
            name: found.name.clone(),
            address: found.at.to_string(),
            key: String::new(),
        };
        rows.push(Row {
            host,
            saved: None,
            state: answered(found),
        });
    }
    rows
}

/// `rows` before anybody has searched, with what answered a moment ago.
pub fn still(mut rows: Vec<Row>, before: &[Row]) -> Vec<Row> {
    for old in before.iter().filter(|old| old.online()) {
        match rows
            .iter_mut()
            .find(|row| row.host.address == old.host.address)
        {
            Some(row) => row.state = old.state,
            None if old.saved.is_none() => rows.push(old.clone()),
            None => {}
        }
    }
    rows
}

/// The list as the window wants it: `name<TAB>address<TAB>status` lines.
pub fn table(rows: &[Row], scanned: bool) -> String {
    rows.iter()
        .map(|r| {
            format!(
                "{}\t{}\t{}\n",
                clean(&r.host.name),
                clean(&r.host.address),
                r.status(scanned)
            )
        })
        .collect()
}

/// The row the window reported as `name<TAB>address`.
pub fn selected<'a>(rows: &'a [Row], selection: &str) -> Option<&'a Row> {
    let (name, address) = selection.split_once('\t')?;
    rows.iter()
        .find(|r| clean(&r.host.name) == name && clean(&r.host.address) == address)
}

/// The hosts saved in the app's directory.
pub fn load(dir: &Path) -> Vec<Host> {
    match std::fs::read_to_string(dir.join("hosts.txt")) {
        Ok(text) => parse(&text),
        // The first version kept a single PC: address and key on two lines.
        Err(_) => {
            let old = std::fs::read_to_string(dir.join("client.txt")).unwrap_or_default();
            let mut lines = old.lines();
            match (lines.next(), lines.next()) {
                (Some(address), Some(key)) if !address.is_empty() => vec![Host {
                    name: address.to_string(),
                    address: address.to_string(),
                    key: key.to_string(),
                }],
                _ => Vec::new(),
            }
        }
    }
}

/// The file holds keys, so only this user may read it.
#[cfg(unix)]
pub fn save(dir: &Path, hosts: &[Host]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(dir)?;
    // Written beside and then moved, so that the list is never half a file.
    let new = dir.join("hosts.new");
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&new)?
        .write_all(format(hosts).as_bytes())?;
    std::fs::rename(new, dir.join("hosts.txt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(name: &str, address: &str) -> Host {
        Host {
            name: name.into(),
            address: address.into(),
            key: "secret-key".into(),
        }
    }

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn hosts_survive_saving() {
        let hosts = [host("Büro", "10.0.0.2"), host("Spiele PC", "pc.local:5000")];
        assert_eq!(parse(&format(&hosts)), hosts);
        // Lines without an address are dropped, a missing key is not an error.
        let kept = parse("\nnur ein Name\nName\t\nPC\t10.0.0.2\n");
        assert_eq!(kept.len(), 1);
        assert_eq!(
            (kept[0].address.as_str(), kept[0].key.as_str()),
            ("10.0.0.2", "")
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_list_is_stored_for_this_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("sr-hosts-{}", std::process::id()));
        assert!(load(&dir).is_empty());
        for n in [2, 1] {
            let hosts = vec![host("PC", "10.0.0.2"); n];
            save(&dir, &hosts).unwrap();
            assert_eq!(load(&dir), hosts);
        }
        let mode = std::fs::metadata(dir.join("hosts.txt"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn answers_mark_saved_hosts_follow_moves_and_add_new_ones() {
        let saved = [
            host("A", "10.0.0.2"),
            host("B", "10.0.0.3"),
            host("C", "10.0.0.4"),
        ];
        let resolved: Vec<_> = saved
            .iter()
            .map(|h| Some(addr(&format!("{}:47989", h.address))))
            .collect();
        let found = |at, name: &str, busy| Found {
            at: addr(at),
            name: name.to_string(),
            busy,
        };
        let found = [
            found("10.0.0.2:47989", "A", false),
            found("10.0.0.9:47989", "B", true),
            found("10.0.0.7:47989", "D", false),
        ];
        let rows = rows(&saved, &resolved, &found, |_| None);
        assert_eq!(rows.len(), 4);
        assert!(rows[0].state == State::Ready && rows[0].host.address == "10.0.0.2");
        assert!(rows[1].state == State::Busy && rows[1].host.address == "10.0.0.9:47989");
        assert!(!rows[2].online());
        assert_eq!((rows[3].saved, rows[3].host.name.as_str()), (None, "D"));
        let text = table(&rows, true);
        assert!(text.contains("B\t10.0.0.9:47989\tbesetzt"), "{text}");
        assert!(text.contains("C\t10.0.0.4\tnicht erreichbar"), "{text}");
        assert_eq!(selected(&rows, "D\t10.0.0.7:47989"), Some(&rows[3]));
    }

    #[test]
    fn a_pc_that_is_on_but_silent_is_told_from_one_that_is_off() {
        let saved = [
            host("on", "10.0.0.2"),
            host("off", "10.0.0.3"),
            host("far", "10.9.9.9"),
        ];
        let resolved = [
            Some(addr("10.0.0.2:47989")),
            Some(addr("10.0.0.3:47989")),
            None,
        ];
        let is_on = |at: SocketAddr| Some(at.ip() == addr("10.0.0.2:47989").ip());
        let rows = rows(&saved, &resolved, &[], is_on);
        let states: Vec<_> = rows.iter().map(|r| r.state).collect();
        assert_eq!(states, [State::Mute, State::Away, State::Away]);
        assert!(table(&rows, true).starts_with("on\t10.0.0.2\tantwortet nicht\noff\t"));
        // Before anybody has searched there is nothing to say.
        assert!(table(&rows, false).starts_with("on\t10.0.0.2\tsuche …\n"));
    }

    #[test]
    fn who_was_there_a_moment_ago_still_is() {
        let row = |name, address, saved, state| Row {
            host: host(name, address),
            saved,
            state,
        };
        let before = [
            row("A", "10.0.0.2", Some(0), State::Busy),
            row("B", "10.0.0.3", Some(1), State::Away),
            row("D", "10.0.0.7:47989", None, State::Ready),
            row("E", "10.0.0.8:47989", None, State::Ready),
        ];
        // B has been removed since then, and E was saved.
        let saved = [
            host("A", "10.0.0.2"),
            host("My E", "10.0.0.8:47989"),
            host("C", "10.0.0.4"),
        ];
        let rows = still(super::rows(&saved, &[], &[], |_| None), &before);
        let text = table(&rows, false);
        assert_eq!(
            text,
            "A\t10.0.0.2\tbesetzt\nMy E\t10.0.0.8:47989\tonline\nC\t10.0.0.4\tsuche …\nD\t10.0.0.7:47989\tneu gefunden\n"
        );
    }
}
