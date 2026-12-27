//! The line of numbers a client can show on top of the picture.

use crate::session::Health;

/// For example `60 Bilder/s · 14,2 Mbit/s AV1 · Netz 3 ms · Decoder 7 ms · 0 verloren`.
pub fn summary(health: &Health, decoding_us: u64) -> String {
    let comma = |n: f64| format!("{n:.1}").replace('.', ",");
    let rate = comma(f64::from(health.kbps) / 1000.0);
    let mut parts = vec![
        format!("{} Bilder/s", health.fps),
        match health.codec {
            Some(codec) => format!("{rate} Mbit/s {}", codec.to_string().to_uppercase()),
            None => format!("{rate} Mbit/s"),
        },
        format!("Netz {} ms", comma(health.rtt_us as f64 / 1000.0)),
        format!("Decoder {} ms", comma(decoding_us as f64 / 1000.0)),
        format!("{} verloren", health.lost),
    ];
    if health.fine {
        parts.push("Schnellverbindung".to_string());
    }
    if let Some((level, automatic)) = health.level {
        let how = if automatic { " (automatisch)" } else { "" };
        parts.push(format!("{}{how}", level.title()));
    }
    if let Some(kbps) = health.limit_kbps {
        let most = comma(f64::from(kbps) / 1000.0);
        parts.push(format!("Netz schwach, höchstens {most} Mbit/s"));
    }
    if health.hops {
        parts.push(
            "WLAN-Pausen durch AirDrop: Kontrollzentrum > AirDrop > Empfangen aus".to_string(),
        );
    }
    if let Some(sent) = health.sent {
        parts.insert(
            0,
            format!("{}×{} bis {} Hz", sent.width, sent.height, sent.fps),
        );
    }
    parts.join("  ·  ")
}

/// How loud the host's sound is, from the loudest sample of the last second.
pub fn loudness(peak: u16) -> String {
    match peak {
        0 => "kein Ton vom PC".to_string(),
        _ => format!("Ton {:.0} dB", 20.0 * (f64::from(peak) / 32768.0).log10()).replace('-', "−"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_and_quiet_sound_are_told_apart() {
        assert_eq!(loudness(0), "kein Ton vom PC");
        assert_eq!(loudness(1843), "Ton −25 dB");
        assert_eq!(loudness(32768), "Ton 0 dB");
    }

    use crate::session::Quality;
    use sr_core::Level;

    #[test]
    fn numbers_are_written_the_german_way() {
        let health = Health {
            fps: 119,
            kbps: 24_260,
            rtt_us: 3_240,
            lost: 2,
            sent: Some(Quality {
                width: 2560,
                height: 1440,
                fps: 120,
                bitrate_kbps: 41_000,
                ..Quality::default()
            }),
            codec: Some(sr_core::Codec::Av1),
            ..Health::default()
        };
        assert_eq!(
            summary(&health, 6_900),
            "2560×1440 bis 120 Hz  ·  119 Bilder/s  ·  24,3 Mbit/s AV1  ·  Netz 3,2 ms  ·  \
             Decoder 6,9 ms  ·  2 verloren"
        );
        let limited = Health {
            limit_kbps: Some(2_640),
            ..Health::default()
        };
        assert!(summary(&limited, 0).ends_with("0 verloren  ·  Netz schwach, höchstens 2,6 Mbit/s"));
        let fine = Health {
            fine: true,
            ..Health::default()
        };
        assert!(summary(&fine, 0).ends_with("0 verloren  ·  Schnellverbindung"));
        for (level, shown) in [
            ((Level::Ultra, true), "Ultrasparsam (automatisch)"),
            ((Level::Extreme, false), "Extrem sparsam"),
        ] {
            let level = Some(level);
            let health = Health {
                level,
                ..Health::default()
            };
            let shown = format!("0 verloren  ·  {shown}");
            assert!(summary(&health, 0).ends_with(&shown), "{shown}");
        }
        let hops = Health {
            hops: true,
            ..Health::default()
        };
        assert!(summary(&hops, 0).ends_with("AirDrop > Empfangen aus"));
    }
}
