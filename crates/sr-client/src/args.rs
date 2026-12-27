//! Hand-rolled CLI parser for `sr-client`.

use std::net::SocketAddr;

use sr_core::Level;

#[derive(Debug, Default)]
pub struct Args {
    pub connect: Option<SocketAddr>,
    /// Other addresses of the same host.
    pub also: Vec<SocketAddr>,
    /// Even if another device is connected to it.
    pub take: bool,
    pub codec: String,
    pub windowed: bool,
    pub fullscreen: bool,
    pub stats: bool,
    pub log_level: String,
    pub seconds: Option<u64>,
    pub key: Option<String>,
    pub headless: bool,
    /// What the host is asked for, 0 where it may choose.
    pub fps: u8,
    pub bitrate_kbps: u32,
    /// How much data to take, found out all the time without it.
    pub level: Option<Level>,
    pub height: u16,
}

impl Args {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let mut a = Args::default();
        let mut i = 1;
        while i < args.len() {
            let arg = &args[i];
            match arg.as_str() {
                "--connect" => {
                    i += 1;
                    let val = args.get(i).ok_or("--connect requires a value")?;
                    a.connect = Some(
                        val.parse()
                            .map_err(|e| format!("invalid connect address: {e}"))?,
                    );
                }
                "--also" => {
                    i += 1;
                    let val = args.get(i).ok_or("--also requires a value")?;
                    a.also
                        .push(val.parse().map_err(|e| format!("invalid address: {e}"))?);
                }
                "--codec" => {
                    i += 1;
                    let val = args.get(i).ok_or("--codec requires a value")?;
                    a.codec = val.clone();
                }
                "--seconds" => {
                    i += 1;
                    let val = args.get(i).ok_or("--seconds requires a value")?;
                    a.seconds = Some(val.parse().map_err(|e| format!("invalid seconds: {e}"))?);
                }
                "--key" => {
                    i += 1;
                    let val = args.get(i).ok_or("--key requires a value")?;
                    a.key = Some(val.clone());
                }
                "--fps" => {
                    i += 1;
                    let val = args.get(i).ok_or("--fps requires a value")?;
                    a.fps = val.parse().map_err(|e| format!("invalid fps: {e}"))?;
                }
                "--bitrate" => {
                    i += 1;
                    let val = args.get(i).ok_or("--bitrate requires a value")?;
                    a.bitrate_kbps = val.parse().map_err(|e| format!("invalid bitrate: {e}"))?;
                }
                "--height" => {
                    i += 1;
                    let val = args.get(i).ok_or("--height requires a value")?;
                    a.height = val.parse().map_err(|e| format!("invalid height: {e}"))?;
                }
                "--level" => {
                    i += 1;
                    let val = args.get(i).ok_or("--level requires a value")?;
                    let level = Level::parse(val).ok_or(format!("unknown level: {val}"))?;
                    a.level = Some(level);
                }
                "--take" => a.take = true,
                // From when there was only one that takes little.
                "--sparing" => a.level = Some(Level::Saving),
                "--headless" => {
                    a.headless = true;
                }
                "--windowed" => {
                    a.windowed = true;
                }
                "--fullscreen" => {
                    a.fullscreen = true;
                }
                "--stats" => {
                    a.stats = true;
                }
                "--log-level" => {
                    i += 1;
                    let val = args.get(i).ok_or("--log-level requires a value")?;
                    a.log_level = val.clone();
                }
                other => return Err(format!("unknown argument: {other}")),
            }
            i += 1;
        }
        Ok(a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    #[test]
    fn empty_is_default() {
        let args = Args::parse(&[]).unwrap();
        assert!(args.connect.is_none());
        assert!(args.codec.is_empty());
        assert!(!args.windowed);
        assert!(!args.fullscreen);
        assert!(!args.stats);
        assert!(args.log_level.is_empty());
    }

    #[test]
    fn parse_connect_and_codec() {
        let args = vec![
            "srclient".into(),
            "--connect".into(),
            "127.0.0.1:1234".into(),
            "--codec".into(),
            "vp8".into(),
        ];
        let parsed = Args::parse(&args).unwrap();
        assert_eq!(
            parsed.connect,
            Some(SocketAddr::new([127, 0, 0, 1].into(), 1234))
        );
        assert_eq!(parsed.codec, "vp8");
    }

    #[test]
    fn flags_only() {
        let args =
            Args::parse(&["srclient".into(), "--windowed".into(), "--stats".into()]).unwrap();
        assert!(args.windowed);
        assert!(args.stats);
        assert!(!args.fullscreen);
    }

    #[test]
    fn quality_defaults_to_the_hosts_choice() {
        let words = ["srclient", "--fps", "120", "--bitrate", "40000"].map(String::from);
        let args = Args::parse(&words).unwrap();
        assert_eq!((args.fps, args.bitrate_kbps, args.height), (120, 40_000, 0));
        assert_eq!(args.level, None);
        assert!(Args::parse(&["srclient".into(), "--fps".into(), "300".into()]).is_err());
    }

    #[test]
    fn every_level_can_be_asked_for() {
        let level = |words: &[&str]| {
            let words: Vec<_> = words.iter().map(|w| w.to_string()).collect();
            Args::parse(&words).map(|args| args.level)
        };
        for wanted in Level::ALL {
            let args = ["srclient", "--level", wanted.as_str()];
            assert_eq!(level(&args), Ok(Some(wanted)));
        }
        assert_eq!(level(&["srclient", "--sparing"]), Ok(Some(Level::Saving)));
        assert!(level(&["srclient", "--level", "little"]).is_err());
        assert!(level(&["srclient", "--level"]).is_err());
    }

    #[test]
    fn unknown_arg_errors() {
        let err = Args::parse(&["srclient".into(), "--bogus".into()]).unwrap_err();
        assert!(err.contains("unknown argument"));
    }

    #[test]
    fn connect_errors_on_bad_address() {
        let err = Args::parse(&["srclient".into(), "--connect".into(), "not-an-addr".into()])
            .unwrap_err();
        assert!(err.contains("invalid connect address"));
    }
}
