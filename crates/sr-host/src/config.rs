//! Host configuration: defaults, INI-style config file and validation.

use std::net::SocketAddr;

use log::LevelFilter;
use sr_core::{Codec, Level};

use crate::ffmpeg::Setup;
use crate::logger;

/// Effective host configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Address the transport/control socket binds to.
    pub listen: String,
    /// Preferred video codec.
    pub codec: Codec,
    /// Maximum capture/encode frame rate.
    pub fps: u32,
    /// Starting video bitrate in kbit/s.
    pub bitrate_kbps: u32,
    /// Whether `bitrate_kbps` was chosen. Otherwise a client that leaves the
    /// choice to the host gets what suits the size and rate it asked for.
    pub bitrate_chosen: bool,
    /// How much data the video may take while nobody chose a bitrate. Without it
    /// the host finds out by itself what the network carries.
    pub level: Option<Level>,
    /// Display index to capture.
    pub display: u32,
    /// Stream size override; `None` streams at the display size.
    pub size: Option<(u32, u32)>,
    /// Stream the display's own pixels without scaling (`size = native`).
    pub native: bool,
    /// Shared key clients must know; encrypts the session. See `--key`.
    pub key: Option<String>,
    /// ffmpeg program for the ffmpeg video path (default: beside us or PATH).
    pub ffmpeg: Option<String>,
    /// ffmpeg input and encoder arguments, replacing the automatic ones.
    pub ffmpeg_args: Option<String>,
    /// What was found out about this machine's ffmpeg, so that a session does
    /// not have to try it again. Not a setting.
    pub ffmpeg_setup: Option<Setup>,
    /// Stream only: ignore the client's mouse and keyboard.
    pub view_only: bool,
    /// The client draws the mouse pointer itself, so leave it out of the picture.
    /// Not a setting, but what a client asked for.
    pub pointer_apart: bool,
    /// Make up a pointer that a client can draw (`pointer = test`).
    pub pointer_test: bool,
    /// Use the synthetic pattern capturer + test encoder.
    pub test_pattern: bool,
    /// Print per-stage stats every 2 s.
    pub stats: bool,
    /// Log level.
    pub log_level: LevelFilter,
    /// Capture system audio.
    pub audio: bool,
    /// Send a test tone instead (`audio = tone`).
    pub audio_tone: bool,
    /// Audio bitrate in kbit/s.
    pub audio_bitrate_kbps: u32,
    /// Enable forward error correction.
    pub fec: bool,
    /// Mark the stream as video, so that it goes before other traffic on the Wi-Fi.
    pub wifi_first: bool,
    /// Maximum transport unit in bytes.
    pub max_mtu: u32,
    /// Session idle timeout in seconds (0 = no timeout).
    pub idle_timeout_s: u32,
    /// Control keepalive interval in milliseconds.
    pub keepalive_ms: u32,
    /// Test-pattern frame rate.
    pub pattern_fps: u32,
    /// Test-pattern width (even).
    pub pattern_width: u32,
    /// Test-pattern height (even).
    pub pattern_height: u32,
    /// Test-pattern sends no frames after the first (static screen).
    pub pattern_static: bool,
    /// Let the host lower the stream resolution when the bitrate cannot
    /// support the capture size at the target fps (adaptive resolution).
    pub adaptive_resolution: bool,
    /// Smallest height adaptive resolution may scale down to (even).
    pub min_resolution_height: u32,
    /// Display name advertised over mDNS discovery.
    pub host_name: String,
    /// Answer mDNS discovery queries while idle.
    pub discovery: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            listen: "0.0.0.0:47989".to_string(),
            codec: Codec::H264,
            fps: 60,
            bitrate_kbps: 12_000,
            bitrate_chosen: false,
            level: None,
            display: 0,
            size: None,
            native: false,
            key: None,
            view_only: false,
            pointer_apart: false,
            pointer_test: false,
            ffmpeg: None,
            ffmpeg_args: None,
            ffmpeg_setup: None,
            test_pattern: false,
            stats: false,
            log_level: LevelFilter::Info,
            audio: true,
            audio_tone: false,
            audio_bitrate_kbps: 128,
            fec: true,
            wifi_first: true,
            max_mtu: 1200,
            idle_timeout_s: 300,
            keepalive_ms: 250,
            pattern_fps: 30,
            pattern_width: 1280,
            pattern_height: 720,
            pattern_static: false,
            adaptive_resolution: true,
            min_resolution_height: 360,
            host_name: default_host_name(),
            discovery: true,
        }
    }
}

fn default_host_name() -> String {
    let name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Fernlicht Host".to_string());
    let name = name.trim();
    if name.is_empty() {
        "Fernlicht Host".to_string()
    } else {
        name.chars().take(64).collect()
    }
}

fn parse_bool(value: &str, _key: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(format!("expected true/false, got '{value}'")),
    }
}

fn parse_u32(value: &str, _key: &str) -> Result<u32, String> {
    value
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("expected a non-negative integer, got '{value}'"))
}

/// Validate a `listen` address (`ip:port`). Host names are not resolved here.
pub fn validate_listen(value: &str) -> Result<(), String> {
    value
        .trim()
        .parse::<SocketAddr>()
        .map(|_| ())
        .map_err(|_| format!("expected ip:port (for example 0.0.0.0:47989), got '{value}'"))
}

impl Config {
    /// Apply one `key = value` pair. Unknown keys return an error starting
    /// with `unknown key` so callers can downgrade them to warnings.
    pub fn apply_kv(&mut self, key: &str, value: &str) -> Result<(), String> {
        match key {
            "listen" => {
                validate_listen(value)?;
                self.listen = value.trim().to_string();
            }
            "codec" => {
                self.codec = Codec::parse(value)
                    .ok_or_else(|| format!("invalid codec '{value}' (expected h264|hevc|av1)"))?;
            }
            "fps" => self.fps = parse_u32(value, key)?,
            "bitrate_kbps" => {
                self.bitrate_kbps = parse_u32(value, key)?;
                self.bitrate_chosen = true;
            }
            // The second name is from when there were only three of them.
            "level" | "av1_profile" => {
                self.level = match value.trim() {
                    "auto" => None,
                    name => Some(Level::parse(name).ok_or_else(|| {
                        let names = Level::ALL.map(Level::as_str).join("|");
                        format!("invalid level '{value}' (expected auto|{names})")
                    })?),
                };
            }
            "display" => self.display = parse_u32(value, key)?,
            "size" => {
                if value.trim() == "native" {
                    self.native = true;
                    self.size = None;
                } else {
                    let parsed = value
                        .trim()
                        .split_once('x')
                        .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)));
                    let (w, h) = parsed
                        .filter(|(w, h)| (16..=7680).contains(w) && (16..=4320).contains(h))
                        .ok_or_else(|| {
                            format!("invalid size '{value}' (use WIDTHxHEIGHT or native)")
                        })?;
                    self.native = false;
                    self.size = Some((w & !1, h & !1));
                }
                // An explicit size is a request to keep it.
                self.adaptive_resolution = false;
            }
            "key" => {
                sr_crypto::check_key(value).map_err(|e| e.to_string())?;
                self.key = Some(value.to_string());
            }
            "view_only" => self.view_only = parse_bool(value, key)?,
            "pointer" => match value.trim() {
                "test" => self.pointer_test = true,
                _ => return Err(format!("{key}: only 'test' is possible")),
            },
            "ffmpeg" => self.ffmpeg = Some(value.to_string()),
            "ffmpeg_args" => self.ffmpeg_args = Some(value.to_string()),
            "test_pattern" => self.test_pattern = parse_bool(value, key)?,
            "stats" => self.stats = parse_bool(value, key)?,
            "log_level" => {
                self.log_level = logger::parse_level(value)
                    .ok_or_else(|| format!("invalid log level '{value}'"))?;
            }
            "audio" => {
                self.audio_tone = value.trim() == "tone";
                self.audio = self.audio_tone || parse_bool(value, key)?;
            }
            "audio_bitrate_kbps" => self.audio_bitrate_kbps = parse_u32(value, key)?,
            "fec" => self.fec = parse_bool(value, key)?,
            "wifi_first" => self.wifi_first = parse_bool(value, key)?,
            "max_mtu" => self.max_mtu = parse_u32(value, key)?,
            "idle_timeout_s" => self.idle_timeout_s = parse_u32(value, key)?,
            "keepalive_ms" => self.keepalive_ms = parse_u32(value, key)?,
            "pattern_fps" => self.pattern_fps = parse_u32(value, key)?,
            "pattern_width" => self.pattern_width = parse_u32(value, key)?,
            "pattern_height" => self.pattern_height = parse_u32(value, key)?,
            "pattern_static" => self.pattern_static = parse_bool(value, key)?,
            "adaptive_resolution" => self.adaptive_resolution = parse_bool(value, key)?,
            "min_resolution_height" => self.min_resolution_height = parse_u32(value, key)?,
            "host_name" => self.host_name = value.trim().to_string(),
            "discovery" => self.discovery = parse_bool(value, key)?,
            _ => return Err(format!("unknown key '{key}'")),
        }
        Ok(())
    }

    /// Check ranges and cross-field constraints.
    pub fn validate(&self) -> Result<(), String> {
        validate_listen(&self.listen)?;
        if !(1..=240).contains(&self.fps) {
            return Err(format!("fps {} out of range 1..=240", self.fps));
        }
        if !(100..=200_000).contains(&self.bitrate_kbps) {
            return Err(format!(
                "bitrate_kbps {} out of range 100..=200000",
                self.bitrate_kbps
            ));
        }
        if !(6..=510).contains(&self.audio_bitrate_kbps) {
            return Err(format!(
                "audio_bitrate_kbps {} out of range 6..=510",
                self.audio_bitrate_kbps
            ));
        }
        if !(576..=65_507).contains(&self.max_mtu) {
            return Err(format!("max_mtu {} out of range 576..=65507", self.max_mtu));
        }
        if self.idle_timeout_s > 86_400 {
            return Err(format!(
                "idle_timeout_s {} out of range 0..=86400",
                self.idle_timeout_s
            ));
        }
        if !(20..=5000).contains(&self.keepalive_ms) {
            return Err(format!(
                "keepalive_ms {} out of range 20..=5000",
                self.keepalive_ms
            ));
        }
        if !(1..=240).contains(&self.pattern_fps) {
            return Err(format!(
                "pattern_fps {} out of range 1..=240",
                self.pattern_fps
            ));
        }
        if !(16..=7680).contains(&self.pattern_width) || !self.pattern_width.is_multiple_of(2) {
            return Err(format!(
                "pattern_width {} must be even and in 16..=7680",
                self.pattern_width
            ));
        }
        if !(16..=7680).contains(&self.pattern_height) || !self.pattern_height.is_multiple_of(2) {
            return Err(format!(
                "pattern_height {} must be even and in 16..=7680",
                self.pattern_height
            ));
        }
        if !(16..=4320).contains(&self.min_resolution_height)
            || !self.min_resolution_height.is_multiple_of(2)
        {
            return Err(format!(
                "min_resolution_height {} must be even and in 16..=4320",
                self.min_resolution_height
            ));
        }
        if self.host_name.is_empty() || self.host_name.len() > 64 || self.host_name.contains('\n') {
            return Err(format!(
                "host_name must be 1..=64 printable characters, got '{}'",
                self.host_name
            ));
        }
        Ok(())
    }
}

/// Parse INI-style text into `cfg`. Unknown keys are appended to `warnings`.
pub fn parse_into(text: &str, cfg: &mut Config, warnings: &mut Vec<String>) -> Result<(), String> {
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(format!("line {}: expected 'key = value'", i + 1));
        };
        let key = k.trim().to_ascii_lowercase();
        let value = v.trim();
        match cfg.apply_kv(&key, value) {
            Ok(()) => {}
            Err(msg) if msg.starts_with("unknown key") => {
                warnings.push(format!("line {}: {msg}", i + 1))
            }
            Err(msg) => return Err(format!("line {}: {key}: {msg}", i + 1)),
        }
    }
    Ok(())
}

/// Default config file path for this platform.
pub fn default_config_path() -> Option<std::path::PathBuf> {
    let base = if cfg!(target_os = "windows") {
        std::env::var_os("APPDATA").map(std::path::PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| {
            std::path::PathBuf::from(h)
                .join("Library")
                .join("Application Support")
        })
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
            })
    }?;
    Some(base.join("superremote").join("srhost.conf"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_validate() {
        Config::default().validate().unwrap();
    }

    #[test]
    fn parse_comments_whitespace_and_unknown() {
        let mut cfg = Config::default();
        let mut warnings = Vec::new();
        let text = "
            # comment
            ; other comment

            fps = 30
            bitrate_kbps=8000
            codec = HEVC
            test_pattern = true
            some_future_key = whatever
            log_level = debug
        ";
        parse_into(text, &mut cfg, &mut warnings).unwrap();
        assert_eq!(cfg.fps, 30);
        assert_eq!(cfg.bitrate_kbps, 8000);
        assert_eq!(cfg.codec, Codec::Hevc);
        assert!(cfg.test_pattern);
        assert_eq!(cfg.log_level, LevelFilter::Debug);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("some_future_key"));
        cfg.validate().unwrap();
    }

    #[test]
    fn parse_rejects_bad_lines_and_values() {
        let mut cfg = Config::default();
        let mut warnings = Vec::new();
        assert!(parse_into("no equals sign", &mut cfg, &mut warnings).is_err());
        assert!(parse_into("fps = abc", &mut cfg, &mut warnings).is_err());
        assert!(parse_into("codec = vp9", &mut cfg, &mut warnings).is_err());
        assert!(parse_into("audio = maybe", &mut cfg, &mut warnings).is_err());
        parse_into("audio = tone", &mut cfg, &mut warnings).unwrap();
        assert!(cfg.audio && cfg.audio_tone);
        assert!(parse_into("listen = nonsense", &mut cfg, &mut warnings).is_err());
    }

    #[test]
    fn validation_ranges() {
        let bad = |f: fn(&mut Config)| {
            let mut c = Config::default();
            f(&mut c);
            assert!(c.validate().is_err());
        };
        bad(|c| c.fps = 0);
        bad(|c| c.fps = 241);
        bad(|c| c.pattern_width = 1001);
        bad(|c| c.keepalive_ms = 1);
        let ok = Config {
            listen: "127.0.0.1:0".into(),
            ..Config::default()
        };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn adaptive_resolution_keys_and_validation() {
        let mut cfg = Config::default();
        let mut warnings = Vec::new();
        parse_into(
            "adaptive_resolution = false\nmin_resolution_height = 480\n",
            &mut cfg,
            &mut warnings,
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert!(!cfg.adaptive_resolution);
        assert_eq!(cfg.min_resolution_height, 480);
        cfg.validate().unwrap();
        for h in [361, 2, 9999] {
            let bad = Config {
                min_resolution_height: h,
                ..Config::default()
            };
            assert!(bad.validate().is_err(), "height {h}");
        }
    }

    #[test]
    fn discovery_and_host_name_keys() {
        let mut cfg = Config::default();
        let mut warnings = Vec::new();
        parse_into(
            "host_name = Living Room PC\ndiscovery = false\n",
            &mut cfg,
            &mut warnings,
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(cfg.host_name, "Living Room PC");
        assert!(!cfg.discovery);
        cfg.validate().unwrap();
        let empty = Config {
            host_name: String::new(),
            ..Config::default()
        };
        assert!(empty.validate().is_err());
        let long = Config {
            host_name: "x".repeat(65),
            ..Config::default()
        };
        assert!(long.validate().is_err());
    }

    #[test]
    fn bool_forms() {
        for (s, v) in [
            ("true", true),
            ("ON", true),
            ("1", true),
            ("false", false),
            ("no", false),
            ("0", false),
        ] {
            assert_eq!(parse_bool(s, "k").unwrap(), v);
        }
        assert!(parse_bool("maybe", "k").is_err());
    }
}
