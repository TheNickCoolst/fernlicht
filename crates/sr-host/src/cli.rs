//! Hand-rolled CLI parser (no dependency).

use std::path::PathBuf;

use crate::config::{self, Config};

/// Text printed by `--help`.
pub const HELP: &str = "\
srhost — SuperRemote host daemon

USAGE:
    srhost [OPTIONS]

OPTIONS:
    --config <path>          config file (default: platform config dir, srhost.conf)
    --listen <addr:port>     bind address for the transport/control socket (default 0.0.0.0:47989)
    --codec <h264|hevc|av1>  preferred codec (default h264)
    --fps <1..=240>          maximum capture/encode fps (default 60)
    --bitrate <kbps>         starting bitrate (default 12000)
    --level <name>           how much data the video may take: quality, balanced,
                             saving, ultra or extreme (the least). auto (default)
                             keeps finding out what the network carries. A choice
                             in the client or an explicit bitrate takes precedence
    --display <index>        display to capture (default 0)
    --size <WxH|native>      fit the stream into this box, keeping the display's
                             aspect ratio (default: display size). native sends
                             the display's own pixels unscaled (lowest load)
    --test-pattern           use the built-in synthetic pattern capturer + test encoder
    --key <secret>           clients need this key (min 8 chars); env SR_KEY. Without
                             one, a key is generated unless listening on loopback
    --view-only              ignore the client's mouse and keyboard
    --ffmpeg <path>          ffmpeg used for video on Windows
    --ffmpeg-args <args>     replace ffmpeg's capture + encoder arguments
    --stats                  print per-stage stats every 2 s to the log
    --log-level <error|warn|info|debug>  (default info; RUST_LOG overrides)
    --version                print version and exit
    --help                   print this help and exit

Config file keys: listen, codec, fps, bitrate_kbps, level, display, size, key, view_only,
ffmpeg, ffmpeg_args, test_pattern, stats,
log_level, audio, audio_bitrate_kbps, fec, wifi_first, max_mtu, idle_timeout_s, keepalive_ms,
pattern_fps, pattern_width, pattern_height, pattern_static,
adaptive_resolution, min_resolution_height, host_name, discovery.
";

/// Result of argument parsing.
// There is only one per start, so its size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Run with this configuration. `warnings` are non-fatal config-file notes.
    Run {
        /// Validated configuration.
        config: Config,
        /// Warnings (unknown keys) to log after the logger is initialized.
        warnings: Vec<String>,
    },
    /// Print help and exit 0.
    Help,
    /// Print version and exit 0.
    Version,
}

/// CLI option that takes a value -> config key.
fn value_flag_key(name: &str) -> Option<&'static str> {
    match name {
        "--listen" => Some("listen"),
        "--codec" => Some("codec"),
        "--fps" => Some("fps"),
        "--bitrate" => Some("bitrate_kbps"),
        "--level" | "--av1-profile" => Some("level"),
        "--display" => Some("display"),
        "--size" => Some("size"),
        "--key" => Some("key"),
        "--ffmpeg" => Some("ffmpeg"),
        "--ffmpeg-args" => Some("ffmpeg_args"),
        "--log-level" => Some("log_level"),
        _ => None,
    }
}

/// CLI switch (optional `=true/false`) -> config key.
fn bool_flag_key(name: &str) -> Option<&'static str> {
    match name {
        "--test-pattern" => Some("test_pattern"),
        "--stats" => Some("stats"),
        "--view-only" => Some("view_only"),
        _ => None,
    }
}

fn parse_flag_with_value(
    args: &[String],
    i: &mut usize,
    name: &str,
    inline: Option<&str>,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| format!("option {name} needs a value"))
}

/// Parse arguments (without the program name) into an [`Outcome`].
pub fn parse_args<I, S>(args: I) -> Result<Outcome, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();

    // Help/version win over everything else.
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(Outcome::Help);
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        return Ok(Outcome::Version);
    }

    let mut config_path: Option<String> = None;
    let mut flags: Vec<(&'static str, String)> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (arg.as_str(), None),
        };
        if name == "--config" {
            config_path = Some(parse_flag_with_value(&args, &mut i, name, inline)?);
        } else if let Some(key) = value_flag_key(name) {
            let v = parse_flag_with_value(&args, &mut i, name, inline)?;
            flags.push((key, v));
        } else if let Some(key) = bool_flag_key(name) {
            flags.push((key, inline.unwrap_or("true").to_string()));
        } else {
            return Err(format!("unknown option '{name}'"));
        }
        i += 1;
    }

    let mut cfg = Config::default();
    let mut warnings = Vec::new();

    // Load the config file first; explicit CLI flags override it.
    if let Some(path) = &config_path {
        let path = PathBuf::from(path);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read config file {}: {e}", path.display()))?;
        config::parse_into(&text, &mut cfg, &mut warnings)
            .map_err(|e| format!("config file {}: {e}", path.display()))?;
    } else if let Some(path) = config::default_config_path() {
        if let Ok(text) = std::fs::read_to_string(&path) {
            config::parse_into(&text, &mut cfg, &mut warnings)
                .map_err(|e| format!("config file {}: {e}", path.display()))?;
        }
    }

    for (key, value) in flags {
        cfg.apply_kv(key, &value)
            .map_err(|e| format!("--{}: {e}", key.replace('_', "-")))?;
    }

    cfg.validate()?;
    Ok(Outcome::Run {
        config: cfg,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::LevelFilter;
    use sr_core::Codec;

    #[test]
    fn size_accepts_box_and_native() {
        let run = |value: &str| match parse_args(vec!["--size".to_string(), value.to_string()]) {
            Ok(Outcome::Run { config, .. }) => Ok((config.size, config.native)),
            other => Err(format!("{other:?}")),
        };
        assert_eq!(run("1921x1080"), Ok((Some((1920, 1080)), false)));
        assert_eq!(run("native"), Ok((None, true)));
        assert!(run("big").is_err());
    }

    #[test]
    fn defaults() {
        let out = parse_args(Vec::<String>::new()).unwrap();
        match out {
            Outcome::Run { config, warnings } => {
                assert_eq!(config, Config::default());
                assert!(warnings.is_empty());
            }
            _ => panic!("expected Run"),
        }
    }

    #[test]
    fn flags_parse_both_forms() {
        let out = parse_args([
            "--codec=hevc",
            "--fps",
            "30",
            "--bitrate",
            "8000",
            "--display=1",
            "--test-pattern",
            "--stats",
            "--log-level",
            "debug",
            "--listen",
            "127.0.0.1:5000",
        ])
        .unwrap();
        let Outcome::Run { config, .. } = out else {
            panic!()
        };
        assert_eq!(config.codec, Codec::Hevc);
        assert_eq!(config.fps, 30);
        assert_eq!(config.bitrate_kbps, 8000);
        assert_eq!(config.display, 1);
        assert!(config.test_pattern);
        assert!(config.stats);
        assert_eq!(config.log_level, LevelFilter::Debug);
        assert_eq!(config.listen, "127.0.0.1:5000");
    }

    #[test]
    fn a_level_does_not_request_a_fixed_rate() {
        use sr_core::Level;
        assert_eq!(Config::default().level, None);
        let levels = Level::ALL.map(|l| (l.as_str(), Some(l)));
        for (name, level) in [("auto", None)].into_iter().chain(levels) {
            // The second one is its name from when there were only three.
            for flag in ["--level", "--av1-profile"] {
                let out = parse_args([flag, name]).unwrap();
                let Outcome::Run { config, .. } = out else {
                    panic!()
                };
                assert_eq!(config.level, level);
                assert!(!config.bitrate_chosen);
            }
        }
        assert!(parse_args(["--level=unknown"]).is_err());
    }

    #[test]
    fn config_file_yields_to_cli() {
        let dir = std::env::temp_dir().join(format!("srhost-cli-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("srhost.conf");
        let text =
            "fps = 25\nbitrate_kbps = 4000\ncodec = av1\nav1_profile = saving\nmystery = 1\n";
        std::fs::write(&path, text).unwrap();
        let out = parse_args([
            "--config".to_string(),
            path.display().to_string(),
            "--fps".into(),
            "50".into(),
        ])
        .unwrap();
        let Outcome::Run { config, warnings } = out else {
            panic!()
        };
        assert_eq!(config.fps, 50);
        assert_eq!(config.bitrate_kbps, 4000);
        assert_eq!(config.codec, Codec::Av1);
        assert_eq!(config.level, Some(sr_core::Level::Saving));
        assert_eq!(warnings.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_values_are_errors() {
        assert!(parse_args(["--fps", "0"]).is_err());
        assert!(parse_args(["--fps"]).is_err());
        assert!(parse_args(["--unknown"]).is_err());
        assert!(parse_args(["--bitrate", "5"]).is_err());
        assert!(parse_args(["--config", "/nonexistent/srhost.conf"]).is_err());
        assert!(parse_args(["--listen", "not-an-address"]).is_err());
    }

    #[test]
    fn help_and_version() {
        assert_eq!(parse_args(["--help"]).unwrap(), Outcome::Help);
        assert_eq!(parse_args(["--version"]).unwrap(), Outcome::Version);
        assert_eq!(parse_args(["--help", "--fps", "0"]).unwrap(), Outcome::Help);
    }
}
