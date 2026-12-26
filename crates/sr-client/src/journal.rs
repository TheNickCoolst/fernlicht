//! Keeps the log in a file: started from the Finder, nobody would ever see it.
//!
//! It only stays on this Mac, in `~/Library/Logs/Fernlicht`, and has no keys in
//! it. The app `Konsole` shows it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// A file larger than this makes room for a new one at the next start. The one
/// before that is kept.
const LARGE: u64 = 2_000_000;

/// Writes to the terminal, if there is one, and to a file.
struct Journal {
    file: Option<File>,
}

impl Write for Journal {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(file) = &mut self.file {
            let _ = file.write_all(bytes);
        }
        io::stderr().write_all(bytes)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stderr().flush()
    }
}

/// The file in `folder`, ready for more.
fn open(folder: &Path) -> io::Result<File> {
    fs::create_dir_all(folder)?;
    let path = folder.join("Fernlicht.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() > LARGE) {
        fs::rename(&path, folder.join("Fernlicht.vorher.log"))?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

fn folder() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join("Library/Logs/Fernlicht"))
}

/// Begin to log, also to a file if `keep`.
pub fn begin(keep: bool) {
    let mut log =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    log.format_timestamp_millis();
    if keep {
        let file = folder().and_then(|f| open(&f).ok());
        log.target(env_logger::Target::Pipe(Box::new(Journal { file })));
    }
    log.init();
    if keep {
        // Which of the copies on this Mac it was.
        log::info!(
            "---- started: {:?}",
            std::env::current_exe().unwrap_or_default()
        );
        let usual = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log::error!("crashed: {info}");
            usual(info);
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_file_makes_room_for_a_new_one() {
        let folder = std::env::temp_dir().join(format!("fernlicht-journal-{}", std::process::id()));
        let size = |name: &str| fs::metadata(folder.join(name)).map(|m| m.len()).ok();
        for _ in 0..2 {
            Journal {
                file: open(&folder).ok(),
            }
            .write_all(b"one\n")
            .unwrap();
        }
        assert_eq!(
            (size("Fernlicht.log"), size("Fernlicht.vorher.log")),
            (Some(8), None)
        );

        open(&folder).unwrap().set_len(LARGE + 1).unwrap();
        open(&folder).unwrap().write_all(b"new\n").unwrap();
        assert_eq!(size("Fernlicht.log"), Some(4));
        assert_eq!(size("Fernlicht.vorher.log"), Some(LARGE + 1));
        fs::remove_dir_all(&folder).unwrap();
    }
}
