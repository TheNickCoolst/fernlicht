//! Fits a session to its client: what the client asked for, within what this
//! machine can deliver, and less of it while the network cannot keep up.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use sr_core::Codec;
use sr_proto::control::{StreamConfig, POINTER_APART};

use crate::config::Config;
use crate::{platform, pointer};

/// Safety interval for encoders that can send a keyframe on request.
/// A mostly static desktop should not need a full refresh every two seconds.
pub(crate) const LONG_GOP_SECONDS: u32 = 60;

/// Most pixels per second an H.264 decoder has to manage (level 5.2, which is
/// 4K at 60 fps or 1440p at 144).
const MAX_PIXEL_RATE: u64 = 2_073_600 * 256;
/// Bitrate for 1080p at 60 fps, from which the others follow.
const BASE_KBPS: f64 = 15_000.0;
const BASE_PIXELS: f64 = 1920.0 * 1080.0;
const BASE_FPS: f64 = 60.0;

/// What a client would like. Zero leaves the choice to the host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Wish {
    /// Box the picture has to fit in; it keeps its shape.
    pub width: u32,
    /// See `width`.
    pub height: u32,
    /// Pictures per second.
    pub fps: u32,
    /// Video bitrate in kbit/s.
    pub bitrate_kbps: u32,
    /// The best codec the client can show.
    pub codec: Codec,
    /// It draws the mouse pointer itself.
    pub pointer_apart: bool,
}

impl From<&StreamConfig> for Wish {
    fn from(c: &StreamConfig) -> Wish {
        Wish {
            width: c.width.into(),
            height: c.height.into(),
            fps: c.fps.into(),
            bitrate_kbps: c.bitrate_kbps,
            codec: Codec::from_number(c.codec).unwrap_or_default(),
            pointer_apart: c.cursor_mode == POINTER_APART,
        }
    }
}

/// `config` as `wish` would have it. Arguments the user wrote for ffmpeg say
/// all that itself and stay as they are.
pub fn tuned(config: &Config, wish: &Wish) -> Config {
    let pointer_apart = wish.pointer_apart && pointer::can_be_apart(config);
    if config.ffmpeg_args.is_some() {
        return Config {
            pointer_apart,
            ..config.clone()
        };
    }
    if wish.fps > 0 {
        platform::raise_refresh_rate(config, wish.fps);
    }
    let (display, refresh) = (
        platform::display_size(config),
        platform::refresh_rate(config),
    );
    Config {
        pointer_apart,
        ..tuned_for(config, wish, display, refresh)
    }
}

fn tuned_for(
    config: &Config,
    wish: &Wish,
    display: Option<(u32, u32)>,
    refresh: Option<u32>,
) -> Config {
    let mut out = config.clone();
    if let Some(setup) = &config.ffmpeg_setup {
        out.codec = setup.codec(wish.codec);
    }
    let bounds = (wish.width & !1, wish.height & !1);
    // Enlarging the picture is the client's job, that costs no bandwidth.
    let smaller = display.is_none_or(|(w, h)| bounds.0 < w || bounds.1 < h);
    if bounds.0 >= 16 && bounds.1 >= 16 && smaller {
        out.size = Some(bounds);
        out.native = false;
    }
    // A size or bitrate chosen on purpose is no reason to change the size.
    if wish.height > 0 || wish.bitrate_kbps > 0 {
        out.adaptive_resolution = false;
    }
    if wish.fps > 0 {
        out.fps = wish.fps.clamp(1, 240);
        // Displays call 59.94 pictures per second 59.
        if let Some(hz) = refresh.filter(|hz| out.fps > hz + 1) {
            out.fps = hz;
        }
    }
    let (w, h) = platform::capture_size(&out);
    let pixels = u64::from(w) * u64::from(h);
    if wish.fps > 0 {
        let most = (MAX_PIXEL_RATE / pixels.max(1)).clamp(30, 240) as u32;
        out.fps = out.fps.min(most);
    }
    if wish.bitrate_kbps > 0 {
        out.bitrate_kbps = wish.bitrate_kbps.clamp(500, 200_000);
        out.bitrate_chosen = true;
    } else if !config.bitrate_chosen {
        out.bitrate_kbps = suitable_bitrate(pixels, out.fps);
    }
    out
}

/// Which of the `rates` a display that runs at `now` should have for `fps`
/// pictures a second, if one of them is better: the lowest that is enough, else
/// the highest.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn better_rate(now: u32, rates: &[u32], fps: u32) -> Option<usize> {
    // Displays call 59.94 pictures per second 59.
    let enough = |rate: u32| rate + 1 >= fps;
    if enough(now) {
        return None;
    }
    let better = || rates.iter().enumerate().filter(|(_, &rate)| rate > now);
    let lowest = better()
        .filter(|(_, &rate)| enough(rate))
        .min_by_key(|(_, &rate)| rate);
    lowest
        .or_else(|| better().max_by_key(|(_, &rate)| rate))
        .map(|(i, _)| i)
}

/// Twice the pixels need less than twice the bits: neighbours are more alike.
/// But every picture gets the same share at any rate, because a game often
/// makes fewer pictures than asked for, and then they must not look worse.
fn suitable_bitrate(pixels: u64, fps: u32) -> u32 {
    let size = (pixels as f64 / BASE_PIXELS).powf(0.8);
    let kbps = BASE_KBPS * size * f64::from(fps) / BASE_FPS;
    (kbps.round() as u32).clamp(1_000, 80_000)
}

/// Losses this close together are one event: the client repeats its request
/// until it gets a new keyframe.
const SAME_LOSS: Duration = Duration::from_secs(1);
/// So many losses within the window are too many.
const WINDOW: Duration = Duration::from_secs(10);
const TOO_MANY: usize = 3;
/// First and longest time without losses before the bitrate goes up again.
const CALM: Duration = Duration::from_secs(20);
const MAX_CALM: Duration = Duration::from_secs(300);

/// Finds a bitrate the network can carry. Frames that are lost for good, in
/// spite of resending, freeze the picture; if that happens again and again,
/// a coarser picture is the better one.
#[derive(Debug, Clone)]
pub struct Congestion {
    target_kbps: u32,
    current_kbps: u32,
    losses: VecDeque<Instant>,
    last_change: Instant,
    calm: Duration,
}

impl Congestion {
    /// Start at `target_kbps`, which is also the most it ever uses.
    pub fn new(target_kbps: u32, now: Instant) -> Self {
        Congestion {
            target_kbps,
            current_kbps: target_kbps,
            losses: VecDeque::new(),
            last_change: now,
            calm: CALM,
        }
    }

    /// The bitrate in use.
    pub fn current(&self) -> u32 {
        self.current_kbps
    }

    /// The client could not show a frame.
    pub fn on_loss(&mut self, now: Instant) {
        if self
            .losses
            .back()
            .is_none_or(|t| now.duration_since(*t) >= SAME_LOSS)
        {
            self.losses.push_back(now);
        }
    }

    /// A new bitrate if it is time for one. `used_kbps` is what the pictures
    /// really took lately, often less than they were allowed to.
    pub fn poll(&mut self, now: Instant, used_kbps: u32) -> Option<u32> {
        while self
            .losses
            .front()
            .is_some_and(|t| now.duration_since(*t) >= WINDOW)
        {
            self.losses.pop_front();
        }
        let next = if self.losses.len() >= TOO_MANY {
            self.losses.clear();
            // Each time the way up fails, wait longer before the next try.
            self.calm = (self.calm * 2).min(MAX_CALM);
            let least = (self.target_kbps / 5).max(1_500).min(self.target_kbps);
            (self.current_kbps.min(used_kbps) * 7 / 10).max(least)
        } else if self.losses.is_empty()
            && self.current_kbps < self.target_kbps
            && now.duration_since(self.last_change) >= self.calm
        {
            // Where the limit was not reached, a higher one changes nothing.
            if used_kbps < self.current_kbps * 8 / 10 {
                self.target_kbps
            } else {
                (self.current_kbps * 14 / 10).min(self.target_kbps)
            }
        } else {
            return None;
        };
        self.last_change = now;
        let changed = next != self.current_kbps;
        self.current_kbps = next;
        changed.then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FHD: Option<(u32, u32)> = Some((1920, 1080));

    fn host() -> Config {
        Config {
            // No such display, so sizes come from the pattern.
            display: u32::MAX,
            pattern_width: 1920,
            pattern_height: 1080,
            ..Config::default()
        }
    }

    #[test]
    fn automatic_budget_scales_with_requested_fps_without_reducing_it() {
        for fps in [30, 60, 90, 120, 144, 240] {
            let wish = Wish {
                fps,
                ..Wish::default()
            };
            let c = tuned_for(&host(), &wish, FHD, Some(240));
            assert_eq!((c.fps, c.bitrate_kbps), (fps, 250 * fps));
        }
    }

    #[test]
    fn the_host_chooses_what_the_client_leaves_open() {
        let c = tuned_for(&host(), &Wish::default(), FHD, Some(144));
        assert_eq!((c.fps, c.size, c.bitrate_kbps), (60, None, 15_000));
        assert!(!c.bitrate_chosen);
        // A bitrate set on the host stays, unless the client has its own.
        let mut host = host();
        host.apply_kv("bitrate_kbps", "9000").unwrap();
        assert_eq!(
            tuned_for(&host, &Wish::default(), FHD, None).bitrate_kbps,
            9000
        );
        let wish = Wish {
            bitrate_kbps: 40_000,
            ..Wish::default()
        };
        let c = tuned_for(&host, &wish, FHD, None);
        assert_eq!((c.bitrate_kbps, c.bitrate_chosen), (40_000, true));
    }

    #[test]
    fn a_rate_beyond_the_display_or_the_codec_is_lowered() {
        let wish = Wish {
            fps: 120,
            ..Wish::default()
        };
        let fps = |refresh| tuned_for(&host(), &wish, FHD, refresh).fps;
        assert_eq!(fps(Some(60)), 60);
        assert_eq!(fps(Some(119)), 120, "119.88 Hz");
        assert_eq!(fps(Some(165)), 120);
        assert_eq!(fps(None), 120);
        assert_eq!(tuned_for(&host(), &wish, FHD, None).bitrate_kbps, 30_000);
        let mut uhd = host();
        (uhd.pattern_width, uhd.pattern_height) = (3840, 2160);
        let c = tuned_for(&uhd, &wish, Some((3840, 2160)), Some(144));
        assert_eq!(c.fps, 64);
        assert!(
            (40_000..60_000).contains(&c.bitrate_kbps),
            "{}",
            c.bitrate_kbps
        );
    }

    #[test]
    fn a_display_gets_the_lowest_rate_that_is_enough() {
        let rates = [60, 144, 120, 165];
        let best = |now, fps| better_rate(now, &rates, fps).map(|i| rates[i]);
        assert_eq!(best(60, 120), Some(120));
        assert_eq!(best(60, 144), Some(144));
        assert_eq!(best(60, 240), Some(165), "the most there is");
        assert_eq!(best(60, 60), None);
        assert_eq!(best(59, 60), None, "59.94 Hz");
        assert_eq!(best(165, 120), None, "never lower");
        assert_eq!(best(165, 240), None);
        assert_eq!(better_rate(60, &[], 144), None);
    }

    #[test]
    fn the_picture_is_only_ever_made_smaller() {
        let size = |w, h| {
            let wish = Wish {
                width: w,
                height: h,
                ..Wish::default()
            };
            tuned_for(&host(), &wish, FHD, None).size
        };
        assert_eq!(size(1280, 720), Some((1280, 720)));
        assert_eq!(size(2560, 1440), None);
        assert_eq!(size(1920, 1080), None);
        assert_eq!(size(3, 720), None, "nonsense");
    }

    #[test]
    fn repeated_losses_lower_the_bitrate_and_calm_raises_it() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut c = Congestion::new(20_000, start);
        // One bad moment, however often it is reported, changes nothing.
        for _ in 0..10 {
            c.on_loss(at(1));
        }
        assert_eq!(c.poll(at(1), 20_000), None);
        c.on_loss(at(3));
        c.on_loss(at(5));
        assert_eq!(c.poll(at(5), 20_000), Some(14_000));
        assert_eq!(c.poll(at(30), 14_000), None, "not calm for long enough");
        assert_eq!(c.poll(at(45), 14_000), Some(19_600));
        assert_eq!(c.poll(at(85), 19_000), Some(20_000));
        assert_eq!(c.poll(at(1000), 9_000), None);
        // It never goes below a fifth.
        for s in 0..200 {
            c.on_loss(at(2000 + s));
            c.poll(at(2000 + s), 20_000);
        }
        assert_eq!(c.current(), 4_000);
    }

    #[test]
    fn what_the_pictures_really_take_is_what_counts() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut c = Congestion::new(36_000, start);
        for s in [1, 3, 5] {
            c.on_loss(at(s));
        }
        assert_eq!(
            c.poll(at(5), 14_000),
            Some(9_800),
            "not a limit that nobody reaches"
        );
        assert_eq!(
            c.poll(at(46), 4_000),
            Some(36_000),
            "nor one step after the other"
        );
    }
}
