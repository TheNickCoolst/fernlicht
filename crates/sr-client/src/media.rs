//! Decodes the stream with VideoToolbox and shows it in the window.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sr_audio::PcmQueue;
use sr_core::{Codec, DecoderConfig, PixelFormat, Resolution, Result, VideoDecoder};
use sr_viewer::{Media, Pointer, Sound};

use crate::gui::Screen;

/// The best codec this Mac decodes in hardware. The earlier ones it knows too.
pub fn best_codec() -> Codec {
    let known = sr_codec_apple::default_decoder_caps().codecs;
    known
        .into_iter()
        .max_by_key(|&codec| codec as u8)
        .unwrap_or_default()
}

/// Picture and sound of one session.
pub struct MacMedia {
    decoder: Box<dyn VideoDecoder>,
    /// Where the pictures go; without one they are only decoded.
    screen: Option<Arc<Screen>>,
    pub sound: Sound,
    /// Average time a picture takes to decode.
    pub decoding_us: Arc<AtomicU64>,
    /// Without a window: when each picture left the encoder, by the host's
    /// clock, and when it was here, both in microseconds.
    pub timing: Vec<(u64, u64)>,
    start: Instant,
}

impl MacMedia {
    pub fn new(screen: Option<Arc<Screen>>, muted: bool) -> MacMedia {
        MacMedia {
            decoder: sr_codec_apple::default_decoder(),
            screen,
            sound: Sound::new(muted),
            decoding_us: Arc::default(),
            timing: Vec::new(),
            start: Instant::now(),
        }
    }
}

impl Media for MacMedia {
    fn start(&mut self, codec: Codec) -> Result<()> {
        self.decoder.configure(&DecoderConfig {
            codec,
            // As the decoder makes it. Any other format takes it as long again,
            // and the window shows this one just as well.
            pixel_format: PixelFormat::Nv12,
            ..DecoderConfig::default()
        })
    }

    fn video(&mut self, data: &[u8], pts_us: u64, _keyframe: bool) -> Result<Option<Resolution>> {
        let start = Instant::now();
        let Some(frame) = self.decoder.decode(data, pts_us)? else {
            return Ok(None);
        };
        let took = start.elapsed().as_micros() as u64;
        let average = match self.decoding_us.load(Ordering::Relaxed) {
            0 => took,
            before => (before * 15 + took) / 16,
        };
        self.decoding_us.store(average.max(1), Ordering::Relaxed);
        let size = frame.size;
        match &self.screen {
            Some(screen) => screen.push(frame),
            None => {
                let here = self.start.elapsed().as_micros() as u64;
                self.timing.push((pts_us, here));
            }
        }
        Ok(Some(size))
    }

    fn sound(&mut self) -> Option<&mut Sound> {
        Some(&mut self.sound)
    }

    fn pointer(&mut self, pointer: Option<Pointer>) {
        if let Some(screen) = &self.screen {
            screen.point(pointer.as_ref());
        }
    }
}

/// Plays the sound to nobody for so long, at the pace of a real device. Says how
/// much was missing once it had started, in how many pieces, and how much was
/// usually waiting.
pub fn listen(queue: &PcmQueue, time: Duration) -> String {
    const STEP: Duration = Duration::from_millis(10);
    let mut out = [0i16; 960];
    let (mut missing, mut playing) = (0, None);
    let (mut breaks, mut waiting) = (Vec::new(), Vec::new());
    let start = Instant::now();
    let mut next = start;
    while start.elapsed() < time {
        next += STEP;
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        let had = queue.fill(&mut out);
        if had == out.len() {
            playing = Some(true);
            waiting.push(queue.len());
        } else if let Some(was) = playing {
            missing += out.len() - had;
            if was {
                breaks.push(start.elapsed().as_millis());
            }
            playing = Some(false);
        }
    }
    waiting.sort_unstable();
    let usual = waiting.get(waiting.len() / 2).copied().unwrap_or(0);
    log::debug!("sound broke off after so many ms: {breaks:?}");
    format!(
        "audio_missing_ms={} audio_breaks={} audio_waiting_ms={}",
        missing / 96,
        breaks.len(),
        usual / 96
    )
}

/// How old what is on screen is on average, in milliseconds: each picture gets older until
/// the next one is shown. The way of the quickest one, `quickest_us`, does not count.
pub fn age(timing: &[(u64, u64)], quickest_us: i64) -> f64 {
    let (mut sum, mut total) = (0.0, 0.0);
    for w in timing.windows(2) {
        let lasts = w[1].1.saturating_sub(w[0].1) as f64;
        // Nothing has happened for so long: it is as old as the world there.
        if lasts < 100_000.0 {
            sum += ((w[0].1 as i64 - w[0].0 as i64 - quickest_us) as f64 + lasts / 2.0) * lasts;
            total += lasts;
        }
    }
    sum / f64::max(total, 1.0) / 1000.0
}

/// How evenly the pictures came: gaps between them at the host and here, and
/// how much later than the fastest one they arrived. In milliseconds, as the
/// median, the 95th and 99th percentile and the worst.
pub fn evenness(timing: &[(u64, u64)]) -> String {
    let spread = |mut values: Vec<f64>| {
        values.sort_by(f64::total_cmp);
        let at = |p: f64| values[((values.len() - 1) as f64 * p) as usize] / 1000.0;
        format!(
            "{:.1}/{:.1}/{:.1}/{:.1}",
            at(0.5),
            at(0.95),
            at(0.99),
            at(1.0)
        )
    };
    if timing.len() < 2 {
        return "too few pictures".to_string();
    }
    let gaps = |pick: fn(&(u64, u64)) -> u64| {
        let gap = |w: &[(u64, u64)]| pick(&w[1]) as f64 - pick(&w[0]) as f64;
        timing.windows(2).map(gap).collect::<Vec<_>>()
    };
    let delay = |t: &(u64, u64)| t.1 as f64 - t.0 as f64;
    let fastest = timing.iter().map(delay).fold(f64::INFINITY, f64::min);
    format!(
        "gap_host_ms={} gap_here_ms={} late_ms={}",
        spread(gaps(|t| t.0)),
        spread(gaps(|t| t.1)),
        spread(timing.iter().map(|t| delay(t) - fastest).collect())
    )
}
