//! Host settings persisted in `<config_dir>/settings.conf` as `key=value` lines.

use crate::error::{DiscoveryError, Result};
use sr_core::Codec;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// File name of the settings file inside the config directory.
pub const SETTINGS_FILE: &str = "settings.conf";

/// Minimum bitrate cap in kbps.
pub const MIN_BITRATE_KBPS: u32 = 500;
/// Maximum bitrate cap in kbps.
pub const MAX_BITRATE_KBPS: u32 = 200_000;
/// Default bitrate cap in kbps.
pub const DEFAULT_BITRATE_KBPS: u32 = 20_000;
/// Minimum fps.
pub const MIN_FPS: u16 = 15;
/// Maximum fps.
pub const MAX_FPS: u16 = 120;
/// Default fps.
pub const DEFAULT_FPS: u16 = 60;
/// Default stream UDP port.
pub const DEFAULT_STREAM_PORT: u16 = 47800;
/// Minimum allowed stream port.
pub const MIN_STREAM_PORT: u16 = 1024;

/// Host settings editable from the config UI and the settings file.
///
/// # Examples
///
/// ```rust
/// use sr_discovery::config::HostSettings;
/// let s = HostSettings::default();
/// s.validate().unwrap();
/// let text = s.to_kv();
/// let back = HostSettings::from_kv(&text);
/// assert_eq!(back, s);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSettings {
    /// Display name.
    pub name: String,
    /// Bitrate cap in kbps (500..=200000).
    pub bitrate_cap_kbps: u32,
    /// Target fps (15..=120).
    pub fps: u16,
    /// Preferred codec.
    pub codec: Codec,
    /// Display selector; empty means primary display.
    pub display: String,
    /// Require PIN pairing before a client can stream.
    pub pairing_required: bool,
    /// UDP stream port (>= 1024).
    pub stream_port: u16,
}

impl Default for HostSettings {
    fn default() -> Self {
        HostSettings {
            name: default_host_name(),
            bitrate_cap_kbps: DEFAULT_BITRATE_KBPS,
            fps: DEFAULT_FPS,
            codec: Codec::H264,
            display: String::new(),
            pairing_required: true,
            stream_port: DEFAULT_STREAM_PORT,
        }
    }
}

fn default_host_name() -> String {
    let env = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .or_else(|_| std::env::var("NAME"))
        .unwrap_or_else(|_| "SuperRemote Host".to_string());
    let name = sanitize_text(env.trim(), 64);
    if name.is_empty() {
        "SuperRemote Host".to_string()
    } else {
        name
    }
}

fn sanitize_text(s: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_len));
    let mut prev_space = true;
    let mut count = 0usize;
    for c in s.chars() {
        if count >= max_len {
            break;
        }
        let c = if c.is_control() { ' ' } else { c };
        if c.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
                count += 1;
            }
        } else {
            out.push(c);
            prev_space = false;
            count += 1;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

impl HostSettings {
    /// Clamp invalid values to valid defaults/ranges. Never fails.
    pub fn sanitize(&self) -> HostSettings {
        let mut s = self.clone();
        let name = sanitize_text(&s.name, 64);
        if name.is_empty() {
            s.name = default_host_name();
        } else {
            s.name = name;
        }
        if s.bitrate_cap_kbps == 0 {
            s.bitrate_cap_kbps = DEFAULT_BITRATE_KBPS;
        }
        s.bitrate_cap_kbps = s.bitrate_cap_kbps.clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS);
        if s.fps == 0 {
            s.fps = DEFAULT_FPS;
        }
        s.fps = s.fps.clamp(MIN_FPS, MAX_FPS);
        s.display = sanitize_text(&s.display, 64);
        if s.stream_port < MIN_STREAM_PORT {
            s.stream_port = DEFAULT_STREAM_PORT;
        }
        s
    }

    /// Validate settings strictly. Returns an error describing the first
    /// invalid field.
    pub fn validate(&self) -> Result<()> {
        let name = self.name.trim();
        if name.is_empty() || name.len() > 64 {
            return Err(DiscoveryError::InvalidArgument(
                "name must be 1..=64 characters".into(),
            ));
        }
        if self.name.chars().any(|c| c.is_control()) {
            return Err(DiscoveryError::InvalidArgument(
                "name must not contain control characters".into(),
            ));
        }
        if !(MIN_BITRATE_KBPS..=MAX_BITRATE_KBPS).contains(&self.bitrate_cap_kbps) {
            return Err(DiscoveryError::InvalidArgument(format!(
                "bitrate_cap_kbps must be {MIN_BITRATE_KBPS}..={MAX_BITRATE_KBPS}"
            )));
        }
        if !(MIN_FPS..=MAX_FPS).contains(&self.fps) {
            return Err(DiscoveryError::InvalidArgument(format!(
                "fps must be {MIN_FPS}..={MAX_FPS}"
            )));
        }
        if self.stream_port < MIN_STREAM_PORT {
            return Err(DiscoveryError::InvalidArgument(format!(
                "stream_port must be >= {MIN_STREAM_PORT}"
            )));
        }
        if self.display.len() > 64 || self.display.chars().any(|c| c.is_control()) {
            return Err(DiscoveryError::InvalidArgument(
                "display must be <= 64 characters without control characters".into(),
            ));
        }
        Ok(())
    }

    /// Serialize to `key=value` lines.
    pub fn to_kv(&self) -> String {
        use std::fmt::Write;
        let mut out = String::with_capacity(128);
        out.push_str("name=");
        escape_value_into(&mut out, &self.name);
        out.push('\n');
        let _ = writeln!(out, "bitrate_cap_kbps={}", self.bitrate_cap_kbps);
        let _ = writeln!(out, "fps={}", self.fps);
        let _ = writeln!(out, "codec={}", self.codec.as_str());
        out.push_str("display=");
        escape_value_into(&mut out, &self.display);
        out.push('\n');
        let _ = writeln!(out, "pairing_required={}", self.pairing_required);
        let _ = writeln!(out, "stream_port={}", self.stream_port);
        out
    }

    /// Parse `key=value` lines on top of defaults. Invalid values are ignored
    /// with a warning; unknown keys are skipped.
    pub fn from_kv(text: &str) -> HostSettings {
        let mut s = HostSettings::default();
        for (lineno, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                let _ = lineno;
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let value = unescape_value(v.trim());
            match key.as_str() {
                "name" => {
                    let n = sanitize_text(&value, 64);
                    if n.is_empty() {
                        let _ = lineno;
                    } else {
                        s.name = n;
                    }
                }
                "bitrate_cap_kbps" | "bitrate_cap" => match value.parse::<u32>() {
                    Ok(n) if (MIN_BITRATE_KBPS..=MAX_BITRATE_KBPS).contains(&n) => {
                        s.bitrate_cap_kbps = n
                    }
                    _ => {
                        let _ = (lineno, &value);
                    }
                },
                "fps" => match value.parse::<u16>() {
                    Ok(n) if (MIN_FPS..=MAX_FPS).contains(&n) => s.fps = n,
                    _ => {
                        let _ = (lineno, &value);
                    }
                },
                "codec" => match Codec::parse(&value) {
                    Some(c) => s.codec = c,
                    None => {
                        let _ = (lineno, &value);
                    }
                },
                "display" => s.display = sanitize_text(&value, 64),
                "pairing_required" | "pairing" => match value.to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" | "on" | "required" => s.pairing_required = true,
                    "false" | "0" | "no" | "off" | "optional" => s.pairing_required = false,
                    _ => {
                        let _ = (lineno, &value);
                    }
                },
                "stream_port" | "port" => match value.parse::<u16>() {
                    Ok(p) if p >= MIN_STREAM_PORT => s.stream_port = p,
                    _ => {
                        let _ = (lineno, &value);
                    }
                },
                _ => {
                    let _ = (lineno, &key);
                }
            }
        }
        s
    }

    /// Load settings from `<dir>/settings.conf`; missing file or I/O error
    /// yields defaults.
    pub fn load(dir: &Path) -> HostSettings {
        let path = dir.join(SETTINGS_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => HostSettings::from_kv(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HostSettings::default(),
            Err(e) => {
                let _ = (path, e);
                HostSettings::default()
            }
        }
    }

    /// Save settings atomically to `<dir>/settings.conf` (temp file + rename,
    /// mode 0600 on unix). Creates the directory if needed.
    pub fn save(&self, dir: &Path) -> Result<()> {
        self.validate()?;
        create_private_dir(dir)?;
        let path = dir.join(SETTINGS_FILE);
        let tmp = dir.join(format!("{SETTINGS_FILE}.tmp.{}", std::process::id()));
        let text = self.to_kv();
        write_private_file(&tmp, text.as_bytes())?;
        if let Err(e) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(DiscoveryError::Io(format!("rename settings: {e}")));
        }
        Ok(())
    }
}

fn escape_value_into(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
}

fn unescape_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Create `dir` (and parents). On unix the created leaf directory gets mode
/// 0700.
pub(crate) fn create_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).map_err(|e| DiscoveryError::Io(format!("create dir: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Write a file with mode 0600 on unix.
pub(crate) fn write_private_file(path: &Path, data: &[u8]) -> Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .map_err(|e| DiscoveryError::Io(format!("open {}: {e}", path.display())))?;
    f.write_all(data)
        .map_err(|e| DiscoveryError::Io(format!("write {}: {e}", path.display())))?;
    f.sync_all()
        .map_err(|e| DiscoveryError::Io(format!("sync {}: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Default config directory for the given application: `~/.config/<app>` on
/// unix (respecting `XDG_CONFIG_HOME`), `%APPDATA%\<app>` on Windows.
pub fn default_config_dir(app: &str) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.is_empty() {
                return PathBuf::from(appdata).join(app);
            }
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join(app);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".config").join(app);
        }
    }
    PathBuf::from(".config").join(app)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sr-discovery-cfg-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn from_kv_empty_yields_defaults() {
        let s = HostSettings::from_kv("");
        assert_eq!(s, HostSettings::default());
    }

    #[test]
    fn codec_parse_all_variants() {
        for (txt, c) in [
            ("h264", sr_core::Codec::H264),
            ("h265", sr_core::Codec::Hevc),
            ("av1", sr_core::Codec::Av1),
            ("AVC", sr_core::Codec::H264),
        ] {
            assert_eq!(HostSettings::from_kv(&format!("codec={}", txt)).codec, c);
        }
    }

    #[test]
    fn defaults_are_valid() {
        let s = HostSettings::default();
        s.validate().unwrap();
        assert_eq!(s.codec, Codec::H264);
        assert!(s.pairing_required);
        assert_eq!(s.stream_port, DEFAULT_STREAM_PORT);
        assert_eq!(s.sanitize(), s);
    }

    #[test]
    fn sanitize_clamps() {
        let bad = HostSettings {
            name: "  ".into(),
            bitrate_cap_kbps: 1,
            fps: 0,
            codec: Codec::Av1,
            display: " a\tb ".into(),
            pairing_required: false,
            stream_port: 80,
        };
        let s = bad.sanitize();
        assert!(!s.name.is_empty());
        assert_eq!(s.bitrate_cap_kbps, MIN_BITRATE_KBPS);
        assert_eq!(s.fps, DEFAULT_FPS);
        assert_eq!(s.stream_port, DEFAULT_STREAM_PORT);
        assert_eq!(s.display, "a b");
        assert_eq!(s.codec, Codec::Av1);
        assert!(!s.pairing_required);
        assert_eq!(bad.sanitize().sanitize(), s);

        let high = HostSettings {
            bitrate_cap_kbps: 9_000_000,
            fps: 1000,
            ..HostSettings::default()
        };
        let s = high.sanitize();
        assert_eq!(s.bitrate_cap_kbps, MAX_BITRATE_KBPS);
        assert_eq!(s.fps, MAX_FPS);
    }

    #[test]
    fn validate_rejects_bad_values() {
        let good = HostSettings::default();
        let mut s = good.clone();
        s.name.clear();
        assert!(s.validate().is_err());
        let mut s = good.clone();
        s.name = "x".repeat(65);
        assert!(s.validate().is_err());
        let mut s = good.clone();
        s.name = "a\nb".into();
        assert!(s.validate().is_err());
        let mut s = good.clone();
        s.bitrate_cap_kbps = 100;
        assert!(s.validate().is_err());
        let mut s = good.clone();
        s.fps = 500;
        assert!(s.validate().is_err());
        let mut s = good.clone();
        s.stream_port = 53;
        assert!(s.validate().is_err());
        let mut s = good.clone();
        s.display = "x".repeat(65);
        assert!(s.validate().is_err());
        assert!(good.validate().is_ok());
    }

    #[test]
    fn kv_roundtrip_with_escapes() {
        let s = HostSettings {
            name: "Somebody's \\ Mac".into(),
            bitrate_cap_kbps: 12000,
            fps: 90,
            codec: Codec::Hevc,
            display: "Display 1".into(),
            pairing_required: false,
            stream_port: 49000,
        };
        let text = s.to_kv();
        assert_eq!(HostSettings::from_kv(&text), s);
    }

    #[test]
    fn corrupt_lines_ignored() {
        let text = "\n# comment\nnot a pair\nbitrate_cap_kbps=abc\nfps=9999\ncodec=vp9\nstream_port=80\nunknown=1\nfps=30\ncodec=h265\npairing=optional\n";
        let s = HostSettings::from_kv(text);
        assert_eq!(s.fps, 30);
        assert_eq!(s.codec, Codec::Hevc);
        assert!(!s.pairing_required);
        assert_eq!(s.bitrate_cap_kbps, DEFAULT_BITRATE_KBPS);
    }

    #[test]
    fn save_load_roundtrip_and_permissions() {
        let dir = tmpdir("save").join("nested");
        let s = HostSettings {
            name: "Living Room".into(),
            bitrate_cap_kbps: 15000,
            fps: 45,
            codec: Codec::Av1,
            display: "HDMI-1".into(),
            pairing_required: true,
            stream_port: 47900,
        };
        s.save(&dir).unwrap();
        assert_eq!(HostSettings::load(&dir), s);
        assert_eq!(
            HostSettings::load(&dir.join("missing")),
            HostSettings::default()
        );
        // No temp file left behind.
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![SETTINGS_FILE.to_string()]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join(SETTINGS_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        // Invalid settings refused on save.
        let mut bad = s.clone();
        bad.fps = 5;
        assert!(bad.save(&dir).is_err());
        // Original file untouched.
        assert_eq!(HostSettings::load(&dir), s);
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn sanitize_text_and_display() {
        let s = HostSettings {
            name: "  Hello\nWorld\t!  ".into(),
            bitrate_cap_kbps: DEFAULT_BITRATE_KBPS,
            fps: DEFAULT_FPS,
            codec: Codec::H264,
            display: "  DP\x001  ".into(),
            pairing_required: true,
            stream_port: DEFAULT_STREAM_PORT,
        };
        let x = s.sanitize();
        assert_eq!(x.name, "Hello World !");
        assert_eq!(x.display, "DP 1");
    }

    #[test]
    fn parse_port_and_pairing_synonyms() {
        let s = HostSettings::from_kv("port=5555\npairing=yes\n");
        assert_eq!(s.stream_port, 5555);
        assert!(s.pairing_required);
        let s2 = HostSettings::from_kv("stream_port=4444\npairing_required=0\n");
        assert_eq!(s2.stream_port, 4444);
        assert!(!s2.pairing_required);
    }

    #[test]
    fn default_config_dir_not_empty() {
        let p = default_config_dir("sr-test");
        assert!(p.to_string_lossy().contains("sr-test"));
    }
}
