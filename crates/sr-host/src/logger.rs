//! Tiny logger: writes `HH:MM:SS.mmm LEVEL target: message` to stderr or, for
//! a program without a console, to a file.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once};
use std::time::{SystemTime, UNIX_EPOCH};

use log::{LevelFilter, Log, Metadata, Record};

struct StderrLogger;

static LOGGER: StderrLogger = StderrLogger;
static FILE: Mutex<Option<File>> = Mutex::new(None);
/// The day of the last line in the file, counted from 1970.
static DAY: AtomicU64 = AtomicU64::new(0);

/// A file larger than this makes room for a new one at the next start. The one before that
/// is kept.
const LARGE: u64 = 2_000_000;

fn file() -> std::sync::MutexGuard<'static, Option<File>> {
    FILE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Write to `path` instead of stderr, after what is there from earlier starts.
pub fn log_to(path: &Path) -> std::io::Result<()> {
    *file() = Some(open(path)?);
    Ok(())
}

fn open(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    if fs::metadata(path).is_ok_and(|m| m.len() > LARGE) {
        // If somebody is reading it just now, it goes on growing until the next time.
        let _ = fs::rename(path, path.with_extension("vorher.log"));
    }
    OpenOptions::new().create(true).append(true).open(path)
}

/// The date so many days after 1970 began.
fn date(days: u64) -> String {
    // Years that begin in March have their leap day at the end. There are 146097 days in
    // 400 of them, and 153 in five months from March or from August on.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let (month, next) = if month < 10 {
        (month + 3, 0)
    } else {
        (month - 9, 1)
    };
    format!("{:04}-{month:02}-{day:02}", era * 400 + year + next)
}

/// Whether the log goes to a file. Files get passed on, so keep secrets out.
pub fn is_file() -> bool {
    file().is_some()
}

impl Log for StderrLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let secs = now.as_secs() % 86_400;
        let ms = now.subsec_millis();
        let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
        let line = format!(
            "{:02}:{:02}:{:02}.{:03} {:<5} {}: {}\n",
            h,
            m,
            s,
            ms,
            record.level(),
            record.target(),
            record.args()
        );
        let _ = match file().as_mut() {
            Some(file) => {
                let day = now.as_secs() / 86_400;
                if DAY.swap(day, Ordering::Relaxed) != day {
                    let _ = writeln!(file, "---- {}, times are UTC", date(day));
                }
                file.write_all(line.as_bytes())
            }
            None => std::io::stderr().lock().write_all(line.as_bytes()),
        };
    }

    fn flush(&self) {
        let _ = std::io::stderr().flush();
    }
}

/// Parse a level name (`error`, `warn`, `info`, `debug`, `trace`, `off`).
pub fn parse_level(s: &str) -> Option<LevelFilter> {
    match s.trim().to_ascii_lowercase().as_str() {
        "error" => Some(LevelFilter::Error),
        "warn" | "warning" => Some(LevelFilter::Warn),
        "info" => Some(LevelFilter::Info),
        "debug" => Some(LevelFilter::Debug),
        "trace" => Some(LevelFilter::Trace),
        "off" => Some(LevelFilter::Off),
        _ => None,
    }
}

/// Resolve the effective level: `RUST_LOG` overrides the configured level.
/// Directives like `sr_host=debug` are accepted (last `=` part is used).
pub fn resolve_level(configured: LevelFilter) -> LevelFilter {
    if let Ok(raw) = std::env::var("RUST_LOG") {
        let candidate = raw.rsplit('=').next().unwrap_or("").trim();
        if let Some(l) = parse_level(candidate) {
            return l;
        }
    }
    configured
}

/// Install the stderr logger. Safe to call more than once.
pub fn init(level: LevelFilter) {
    static ONCE: Once = Once::new();
    log::set_max_level(level);
    ONCE.call_once(|| {
        let _ = log::set_logger(&LOGGER);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_parsing() {
        assert_eq!(parse_level("info"), Some(LevelFilter::Info));
        assert_eq!(parse_level(" DEBUG "), Some(LevelFilter::Debug));
        assert_eq!(parse_level("warning"), Some(LevelFilter::Warn));
        assert_eq!(parse_level("bogus"), None);
    }

    #[test]
    fn dates_are_right() {
        let expected = [
            (0, "1970-01-01"),
            (59, "1970-03-01"),
            (11_016, "2000-02-29"),
            (11_017, "2000-03-01"),
            (20_812, "2026-12-25"),
            (20_818, "2026-12-31"),
            (20_819, "2027-01-01"),
            (47_541, "2100-03-01"),
        ];
        for (days, day) in expected {
            assert_eq!(date(days), day);
        }
    }

    #[test]
    fn a_new_start_keeps_the_log_until_it_is_large() {
        let folder = std::env::temp_dir().join(format!("sr-host-log-{}", std::process::id()));
        let size = |name: &str| fs::metadata(folder.join(name)).map(|m| m.len()).ok();
        let path = folder.join("host.log");
        for _ in 0..2 {
            open(&path).unwrap().write_all(b"one\n").unwrap();
        }
        assert_eq!((size("host.log"), size("host.vorher.log")), (Some(8), None));
        open(&path).unwrap().set_len(LARGE + 1).unwrap();
        open(&path).unwrap().write_all(b"new\n").unwrap();
        assert_eq!(
            (size("host.log"), size("host.vorher.log")),
            (Some(4), Some(LARGE + 1))
        );
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn logger_accepts_records() {
        init(LevelFilter::Debug);
        log::debug!(target: "sr_host::test", "hello {}", 1);
    }
}
