//! Capture and encode through an `ffmpeg` child process.
//!
//! This is the Windows video path: `ddagrab` (Desktop Duplication) feeds the
//! GPU's encoder without leaving video memory. ffmpeg writes FLV to its
//! stdout, which frames every access unit with its size, so no frame has to
//! wait for the next one to be recognised.

use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use sr_core::{Codec, EncodedFrame, Error, Level, Result};

use crate::level::allowance;
use crate::pipeline::{mono_us, VideoLink};
use crate::tuning::LONG_GOP_SECONDS;

/// Largest FLV tag accepted.
const MAX_TAG: usize = 16 * 1024 * 1024;

/// One encoded picture.
#[derive(Debug, PartialEq, Eq)]
pub struct Picture {
    /// How it is encoded.
    pub codec: Codec,
    /// Whether a decoder can start here.
    pub keyframe: bool,
    /// Annex B for H.264 and HEVC, plain units for AV1. A keyframe begins with
    /// the parameter sets or the sequence header.
    pub data: Vec<u8>,
}

/// Encoded pictures out of an FLV stream.
pub struct FlvReader<R> {
    input: R,
    header_read: bool,
    /// What every keyframe has to begin with, in the form it is sent.
    headers: Vec<u8>,
    nal_len_size: usize,
}

impl<R: Read> FlvReader<R> {
    /// Read FLV from `input`.
    pub fn new(input: R) -> Self {
        FlvReader {
            input,
            header_read: false,
            headers: Vec::new(),
            nal_len_size: 4,
        }
    }

    fn read_vec(&mut self, len: usize) -> io::Result<Vec<u8>> {
        let mut buf = vec![0u8; len];
        self.input.read_exact(&mut buf)?;
        Ok(buf)
    }

    /// The next picture; `None` at the end of the stream.
    pub fn next_frame(&mut self) -> io::Result<Option<Picture>> {
        let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
        if !self.header_read {
            let header = match self.read_vec(9) {
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                other => other?,
            };
            if &header[..3] != b"FLV" {
                return Err(bad("not an FLV stream"));
            }
            self.read_vec(4)?; // size of the (absent) previous tag
            self.header_read = true;
        }
        loop {
            let tag = match self.read_vec(11) {
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                other => other?,
            };
            let len = usize::from(tag[1]) << 16 | usize::from(tag[2]) << 8 | usize::from(tag[3]);
            if len > MAX_TAG {
                return Err(bad("FLV tag too large"));
            }
            let body = self.read_vec(len)?;
            self.read_vec(4)?;
            if tag[0] != 9 {
                continue;
            }
            let Some((codec, is_config, content)) = video_tag(&body) else {
                continue;
            };
            if is_config {
                self.read_config(codec, content)
                    .ok_or_else(|| bad("bad decoder configuration"))?;
                continue;
            }
            let keyframe = body[0] >> 4 & 7 == 1;
            // Some encoders repeat the sequence header themselves.
            let complete = codec == Codec::Av1 && Codec::of_keyframe(content).is_some();
            let mut data = Vec::with_capacity(self.headers.len() + content.len() + 16);
            if keyframe && !complete {
                data.extend_from_slice(&self.headers);
            }
            if codec == Codec::Av1 {
                data.extend_from_slice(content);
            } else {
                let mut rest = content;
                while rest.len() >= self.nal_len_size {
                    let (size, tail) = rest.split_at(self.nal_len_size);
                    let n = size.iter().fold(0usize, |n, &b| n << 8 | usize::from(b));
                    if n > tail.len() {
                        return Err(bad("NAL unit longer than its tag"));
                    }
                    data.extend_from_slice(&START_CODE);
                    data.extend_from_slice(&tail[..n]);
                    rest = &tail[n..];
                }
            }
            return Ok(Some(Picture {
                codec,
                keyframe,
                data,
            }));
        }
    }

    /// Take the parameter sets out of an MP4 decoder configuration record.
    fn read_config(&mut self, codec: Codec, record: &[u8]) -> Option<()> {
        self.headers.clear();
        // How many sets there are is in the low bits of these bytes, each
        // followed by its sets. HEVC has any number of such lists.
        let (mut at, lists, skip) = match codec {
            Codec::Av1 => {
                self.headers.extend_from_slice(record.get(4..)?);
                return Some(());
            }
            Codec::H264 => (5, 2, 0),
            // One byte says what kind of sets follow, their number takes two.
            Codec::Hevc => (23, usize::from(*record.get(22)?), 2),
        };
        let len_size = record.get(if codec == Codec::H264 { 4 } else { 21 })?;
        self.nal_len_size = usize::from(len_size & 3) + 1;
        for list in 0..lists {
            let count = *record.get(at + skip)?;
            let count = if codec == Codec::H264 && list == 0 {
                count & 0x1F
            } else {
                count
            };
            at += skip + 1;
            for _ in 0..count {
                let len = usize::from(*record.get(at)?) << 8 | usize::from(*record.get(at + 1)?);
                let set = record.get(at + 2..at + 2 + len)?;
                self.headers.extend_from_slice(&START_CODE);
                self.headers.extend_from_slice(set);
                at += 2 + len;
            }
        }
        Some(())
    }
}

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// What is in a video tag: the codec, whether it is the decoder's configuration
/// (otherwise it is a picture), and the content. `None` for anything else.
fn video_tag(body: &[u8]) -> Option<(Codec, bool, &[u8])> {
    let first = *body.first()?;
    if first & 0x80 == 0 {
        // As it always was. Three bytes say how much later the picture is shown.
        let is_config = match (first & 0x0F, *body.get(1)?) {
            (7, 0) => true,
            (7, 1) => false,
            _ => return None,
        };
        return Some((Codec::H264, is_config, body.get(5..)?));
    }
    // "Enhanced RTMP", which names the codec.
    let codec = match body.get(1..5)? {
        b"avc1" => Codec::H264,
        b"hvc1" => Codec::Hevc,
        b"av01" => Codec::Av1,
        _ => return None,
    };
    match first & 0x0F {
        0 => Some((codec, true, &body[5..])),
        // With those three bytes, which AV1 does not need.
        1 if codec != Codec::Av1 => Some((codec, false, body.get(8..)?)),
        1 | 3 => Some((codec, false, &body[5..])),
        _ => None,
    }
}

/// Who made a graphics card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    /// NVIDIA: encodes with NVENC.
    Nvidia,
    /// AMD: encodes with AMF (VCN).
    Amd,
    /// Intel: encodes with Quick Sync.
    Intel,
    /// Anything else.
    Other,
}

impl Vendor {
    /// From a Windows device id such as `PCI\VEN_10DE&DEV_2504&...`.
    pub fn from_device_id(id: &str) -> Self {
        let id = id.to_ascii_uppercase();
        if id.contains("VEN_10DE") {
            Vendor::Nvidia
        } else if id.contains("VEN_1002") {
            Vendor::Amd
        } else if id.contains("VEN_8086") {
            Vendor::Intel
        } else {
            Vendor::Other
        }
    }
}

/// One way to encode the captured desktop on Windows.
#[derive(Debug, PartialEq, Eq)]
pub struct Recipe {
    vendor: Vendor,
    codec: Codec,
    /// ffmpeg's encoder name.
    pub encoder: &'static str,
    /// Filter between capture and encoder. Without one the captured texture
    /// goes to the encoder as it is and never leaves video memory.
    filter: Option<&'static str>,
    options: &'static str,
    /// NVENC's quality controls, where supported.
    quality: Option<Quality>,
    /// Makes a frame that is forced to be a keyframe one that a decoder can
    /// start at. Old versions of ffmpeg do not know all of these.
    forced: &'static str,
    /// Whether the graphics card does the encoding.
    pub on_gpu: bool,
}

/// How an encoder adapts to the picture. The numbers are quantisers or quality
/// levels on the codec's own scale: the smaller, the better the picture and the
/// more data it takes. Measured on a game: about two points of VMAF (of 100)
/// below 250 kbit for every picture, for a sixth of the data with AV1 and 30 %
/// with H.264.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Quality {
    /// Anything finer looks the same.
    finest: u8,
    /// Constant-quality target (`-cq`) where nobody chose a data rate.
    usual: u8,
    /// How [`OURS`] encodes at each [`Level`], see [`LEVEL_OPTIONS`].
    ours: [&'static str; Level::ALL.len()],
    /// Its `-move_edge`: how much coarser the edges are while something moves.
    edge: u8,
}

/// What the numbers for a level are, apart from the pace.
///
/// What moves hides how coarse it is, what stands still does not. So our own
/// ffmpeg begins with `cq` and makes a picture finer step by step while it stands
/// still. While something moves only one picture of a few is good, and those in
/// between are coarser and live on it. How much data that takes can be told in
/// advance: 7 more halve a picture with AV1, 6 more with the others.
const LEVEL_OPTIONS: [&str; 6] = [
    "-cq",
    "-still_cq",
    "-still_step",
    "-move_cq",
    "-move_period",
    "-move_weak",
];
/// The two best levels differ only in what happens between two good pictures. The
/// third one has fewer good ones and does not sharpen each line that scrolls by.
/// The last two are coarser all over, and have fewer pictures.
const AV1_LEVELS: [&str; 5] = [
    "37/27/5/37/6/3",
    "37/27/5/37/12/7",
    "37/30/5/37/20/13.5",
    "42/32/5/43/15/13",
    "48/36/6/50/20/12",
];
/// Older codecs show the difference between good and weak pictures sooner.
const HEVC_LEVELS: [&str; 5] = [
    "28/20/3/28/4/1",
    "29/20/3/29/6/2",
    "29/24/4/29/12/7",
    "33/27/4/34/15/7",
    "39/31/5/40/20/8",
];
const H264_LEVELS: [&str; 5] = [
    "27/21/3/27/4/1",
    "28/22/3/28/6/3",
    "28/25/3/28/12/8",
    "33/28/4/34/15/8",
    "38/31/5/39/20/8",
];
/// How sharp AV1 makes what stands still at the two best levels, and in which
/// steps. Larger ones are enough where more pictures come, or where the encoder
/// takes less time for each.
const AV1_STILL: &str = "/27/5/";
const AV1_STILL_FAST: &str = "/24/7/";

/// How much data the pictures may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataRate {
    /// The most, in kbit/s.
    pub kbps: u32,
    /// True for a chosen rate, including the viewer's fine mode. A network
    /// ceiling by itself must leave automatic quality enabled.
    pub spend: bool,
    /// Applies only to automatic rates.
    pub level: Level,
}

impl DataRate {
    /// For encoders that know nothing but a data rate: what `level` leaves of this
    /// one, which is for `fps` pictures a second.
    pub(crate) fn at_level(self, fps: u32) -> DataRate {
        if self.spend {
            return self;
        }
        // Per picture.
        let percent = match self.level {
            Level::Quality => 130,
            Level::Balanced => 100,
            Level::Saving => 55,
            Level::Ultra => 44,
            Level::Extreme => 25,
        };
        let kbps = u64::from(self.kbps) * percent * u64::from(self.paced(fps));
        DataRate {
            // The usual floor must not raise a smaller network budget.
            kbps: (kbps / 100 / u64::from(fps.max(1))).max(u64::from(self.kbps.min(300))) as u32,
            ..self
        }
    }

    /// How many of `fps` pictures a second there are at its level.
    pub(crate) fn paced(self, fps: u32) -> u32 {
        match allowance(self.level).pace {
            pace if pace > 0 && !self.spend => fps.min(pace),
            _ => fps,
        }
    }

    /// Prefer 100 ms of buffering. At low rates the usual 500 kbit allowance
    /// for keyframes could queue over a second. Cap it at 250 ms or one frame.
    fn buffer_kbit(self, fps: u32) -> u32 {
        (self.kbps / 10)
            .max(500.min(self.kbps.div_ceil(4)))
            .max(self.kbps.div_ceil(fps))
    }
}

/// The capture shrinks the picture itself, on the graphics card.
const IN_CAPTURE: &str = "";

const CPU_NV12: &str =
    "hwdownload,format=bgra,scale=out_color_matrix=bt709:out_range=tv,format=nv12";
const CPU_420: &str =
    "hwdownload,format=bgra,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p";
const CPU_RESIZE: &str = "hwdownload,format=bgra,scale={w}:{h}:flags=area:out_color_matrix=bt709:out_range=tv,format=nv12";

/// Ways to shrink the captured picture, the best first. They replace the
/// recipe's own filter; `{w}` and `{h}` stand for the size.
const SCALERS: [&str; 5] = [
    IN_CAPTURE,
    "scale_d3d11=width={w}:height={h}:format=nv12",
    "hwmap=derive_device=qsv,vpp_qsv=w={w}:h={h}:format=nv12",
    // NVIDIA: through main memory, but a third less work for the processor than
    // the last one.
    "hwdownload,format=bgra,hwupload_cuda,scale_cuda=w={w}:h={h}",
    CPU_RESIZE,
];

/// Tried in this order, after those for the installed card. Avoid look-ahead,
/// second passes and frame queues on the interactive path.
const RECIPES: [Recipe; 8] = [
    Recipe {
        vendor: Vendor::Nvidia,
        codec: Codec::H264,
        encoder: "h264_nvenc",
        filter: None,
        options: "-preset p1 -tune ull -multipass disabled -rc-lookahead 0 \
                  -zerolatency 1 -delay 0",
        quality: Some(Quality {
            finest: 13,
            usual: 28,
            ours: H264_LEVELS,
            edge: 4,
        }),
        forced: "-forced-idr 1",
        on_gpu: true,
    },
    Recipe {
        vendor: Vendor::Amd,
        codec: Codec::H264,
        encoder: "h264_amf",
        filter: None,
        options: "-usage ultralowlatency -quality speed -rc cbr -latency 1 -async_depth 1 \
                  -preanalysis 0 -vbaq 0 -frame_skipping 0",
        quality: None,
        forced: "-forced_idr 1",
        on_gpu: true,
    },
    // ffmpeg before 8.0 does not hand BGRA textures to AMF.
    Recipe {
        vendor: Vendor::Amd,
        codec: Codec::H264,
        encoder: "h264_amf",
        filter: Some("hwdownload,format=bgra,format=bgr0"),
        options: "-usage ultralowlatency -quality speed -rc cbr",
        quality: None,
        forced: "-forced_idr 1",
        on_gpu: true,
    },
    Recipe {
        vendor: Vendor::Intel,
        codec: Codec::H264,
        encoder: "h264_qsv",
        filter: Some("hwmap=derive_device=qsv,vpp_qsv=format=nv12"),
        options: "-preset veryfast -async_depth 1 -low_power 1",
        quality: None,
        forced: "-forced_idr 1",
        on_gpu: true,
    },
    Recipe {
        vendor: Vendor::Intel,
        codec: Codec::H264,
        encoder: "h264_qsv",
        filter: Some("hwmap=derive_device=qsv,format=qsv"),
        options: "-preset veryfast -async_depth 1",
        quality: None,
        forced: "-forced_idr 1",
        on_gpu: true,
    },
    // Whatever encoder the graphics driver registered with Windows.
    Recipe {
        vendor: Vendor::Other,
        codec: Codec::H264,
        encoder: "h264_mf",
        filter: Some(CPU_NV12),
        options: "-hw_encoding 1 -rate_control cbr -scenario display_remoting",
        quality: None,
        forced: "",
        on_gpu: true,
    },
    Recipe {
        vendor: Vendor::Other,
        codec: Codec::H264,
        encoder: "libx264",
        filter: Some(CPU_420),
        options: "-preset veryfast -tune zerolatency",
        quality: None,
        forced: "-forced-idr 1",
        on_gpu: false,
    },
    Recipe {
        vendor: Vendor::Other,
        codec: Codec::H264,
        encoder: "h264_mf",
        filter: Some(CPU_NV12),
        options: "-rate_control cbr -scenario display_remoting",
        quality: None,
        forced: "",
        on_gpu: false,
    },
];

/// Codecs that need less data for the same picture, for clients that know them.
/// Only where a recipe above for the same card works.
const BETTER: [Recipe; 2] = [
    Recipe {
        vendor: Vendor::Nvidia,
        codec: Codec::Hevc,
        encoder: "hevc_nvenc",
        filter: None,
        options: "-preset p1 -tune ull -multipass disabled -rc-lookahead 0 \
                  -zerolatency 1 -delay 0",
        quality: Some(Quality {
            finest: 13,
            usual: 29,
            ours: HEVC_LEVELS,
            edge: 4,
        }),
        forced: "-forced-idr 1",
        on_gpu: true,
    },
    // From the RTX 40 series on. Counting in ten bits saves an eighth of the
    // data and keeps dark areas smooth, though what comes in has only eight.
    // Choose the NVENC preset together with the sharpening steps in Setup::ffmpeg.
    Recipe {
        vendor: Vendor::Nvidia,
        codec: Codec::Av1,
        encoder: "av1_nvenc",
        filter: None,
        options: "-tune ull -highbitdepth 1 -multipass disabled -rc-lookahead 0 \
                  -zerolatency 1 -delay 0",
        quality: Some(Quality {
            finest: 24,
            usual: 39,
            ours: AV1_LEVELS,
            edge: 6,
        }),
        forced: "-forced-idr 1",
        on_gpu: true,
    },
];

/// Every recipe, those for `vendor` first.
pub fn recipes_for(vendor: Vendor) -> Vec<&'static Recipe> {
    let mut all: Vec<_> = RECIPES.iter().collect();
    if vendor != Vendor::Other {
        all.sort_by_key(|r| r.vendor != vendor);
    }
    all
}

/// Features that actually worked in a trial encode. An older bundle may have
/// motion controls for AV1 but only still-picture sharpening for H.264 and HEVC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd)]
enum Adaptation {
    Plain,
    Still,
    Motion,
    /// The level can change while it runs.
    Live,
}

/// How this machine's desktop is captured and encoded, found out by trying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    program: PathBuf,
    capture: &'static Capture,
    recipe: &'static Recipe,
    /// Those of [`BETTER`] that work here.
    better: [Option<&'static Recipe>; BETTER.len()],
    adaptation: [Adaptation; 3],
    /// Whether ffmpeg makes a keyframe when it is told to.
    keyframes: bool,
    /// One of [`SCALERS`], if any works here.
    scaler: Option<&'static str>,
}

/// An ffmpeg program with its input and encoder arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ffmpeg {
    /// The program.
    pub program: PathBuf,
    /// Its arguments, without those for the output.
    pub args: Vec<String>,
    /// Whether [`FfmpegStream::request_keyframe`] works with `args`.
    pub keyframes: bool,
    /// Whether it takes a limit from [`FfmpegStream::steer`].
    pub limits: bool,
    /// If it also takes a level from there: what to tell it for each.
    pub levels: Option<[String; Level::ALL.len()]>,
    /// It needs little of the processor, so it may go before everything else.
    pub urgent: bool,
    /// The display it captures, if that yields a picture only when something
    /// changes there.
    pub display: Option<u32>,
}

impl Ffmpeg {
    /// With arguments that the user wrote. If they contain what [`Setup::ffmpeg`]
    /// uses for it, keyframes come on request and the data rate can be limited.
    pub fn from_args(program: PathBuf, args: &str) -> Ffmpeg {
        let has = |part: &str| args.contains(part);
        Ffmpeg {
            program,
            args: args.split_whitespace().map(String::from).collect(),
            keyframes: has(CLOCK_FILTER) && has(KEYFRAME_AT_JUMP),
            limits: has(LIMIT_FILTER),
            levels: None,
            urgent: false,
            display: None,
        }
    }

    /// What its encoder has to know at a `limit` in kbit/s, 0 for none, and at
    /// this level.
    fn told(&self, limit: u32, level: Level) -> String {
        match &self.levels {
            Some(levels) => format!("{limit}/{}", levels[level as usize]),
            None => limit.to_string(),
        }
    }
}

/// A way to capture a display.
#[derive(Debug, PartialEq, Eq)]
struct Capture {
    /// `{fps}`, `{display}` and `{monitor}` (its Windows handle) are filled in.
    /// `-r` tells the encoder the rate where the capture itself has none.
    /// `{size}` is the place for the size, if it can shrink the picture, and
    /// `{pointer}` the one for `no_pointer`.
    input: &'static str,
    /// Leaves the mouse pointer out of the picture.
    no_pointer: &'static str,
    /// Yields a picture only when something changes.
    only_changes: bool,
}

/// The best first.
const CAPTURES: [Capture; 3] = [
    // Hands over every change at once. `select` keeps to the limit on average
    // only, because what it drops stays unseen until the next change.
    Capture {
        input: "-f lavfi -r {fps} -i gfxcapture=hmonitor={monitor}:max_framerate=500\
                :resize_mode=scale_aspect{size}{pointer},\
                select='if(gte(t+0.002,ld(0)),1+0*st(0,max(ld(0),t-2/{fps})+1/{fps}),0)'",
        no_pointer: ":capture_cursor=0",
        only_changes: true,
    },
    // Desktop Duplication sleeps between pictures. Where possible, also
    // wait for a change instead of encoding a copy at every tick.
    Capture {
        input: "-f lavfi -r {fps} -i ddagrab=framerate={fps}:output_idx={display}:dup_frames=0{pointer}",
        no_pointer: ":draw_mouse=0",
        only_changes: true,
    },
    // Older builds do not know dup_frames.
    Capture {
        input: "-f lavfi -r {fps} -i ddagrab=framerate={fps}:output_idx={display}{pointer}",
        no_pointer: ":draw_mouse=0",
        only_changes: false,
    },
];

impl Capture {
    /// ffmpeg's arguments for this, with or without the mouse `pointer`.
    fn args(&self, display: u32, fps: u32, size: Option<(u32, u32)>, pointer: bool) -> String {
        let size = size.map(|(w, h)| format!(":width={w}:height={h}"));
        self.input
            .replace("{pointer}", if pointer { "" } else { self.no_pointer })
            .replace("{fps}", &fps.to_string())
            .replace("{monitor}", &monitor(display).to_string())
            .replace("{display}", &display.to_string())
            .replace("{size}", &size.unwrap_or_default())
    }
}

/// What Windows calls this display.
fn monitor(display: u32) -> usize {
    #[cfg(windows)]
    return crate::windows::monitor(display);
    #[cfg(not(windows))]
    return display as usize;
}

/// Whether `gfxcapture` works without the yellow frame that Windows 10 draws
/// around what it captures.
fn windows_11() -> bool {
    #[cfg(windows)]
    return crate::windows::build() >= 22000;
    #[cfg(not(windows))]
    return true;
}

impl Setup {
    /// ffmpeg's encoder and whether it runs on the graphics card.
    pub fn encoder(&self) -> (&'static str, bool) {
        (self.recipe.encoder, self.recipe.on_gpu)
    }

    /// The recipe for a client that knows `best` and all codecs before it.
    fn recipe(&self, best: Codec) -> &'static Recipe {
        let better = self.better.iter().rev().flatten();
        better
            .copied()
            .find(|r| r.codec as u8 <= best as u8)
            .unwrap_or(self.recipe)
    }

    /// The codec such a client gets.
    pub fn codec(&self, best: Codec) -> Codec {
        self.recipe(best).codec
    }

    /// Whether a running encoder can follow the viewer's network limit.
    pub(crate) fn takes_limits(&self, best: Codec) -> bool {
        self.adaptation[self.codec(best) as usize] != Adaptation::Plain
    }

    /// Capture `display` at `fps`, shrunk to `size` if there is one, for a
    /// client that knows `codec`. With the mouse `pointer`, unless the client draws
    /// that itself.
    pub fn ffmpeg(
        &self,
        codec: Codec,
        display: u32,
        fps: u32,
        rate: DataRate,
        size: Option<(u32, u32)>,
        pointer: bool,
    ) -> Ffmpeg {
        let recipe = self.recipe(codec);
        let mode = self.adaptation[recipe.codec as usize];
        let wanted_fps = fps.max(1);
        // The others only get as many pictures as they are to encode.
        let live = mode == Adaptation::Live && !rate.spend;
        let fps = if live {
            wanted_fps
        } else {
            rate.paced(wanted_fps)
        };
        let in_capture = size.filter(|_| self.scaler == Some(IN_CAPTURE));
        let filter = self.scaler.filter(|&s| s != IN_CAPTURE);
        let scale = size.zip(filter).map(|((w, h), scaler)| {
            scaler
                .replace("{w}", &w.to_string())
                .replace("{h}", &h.to_string())
        });
        // NVENC converts packed RGB with limited-range BT.601. Software
        // conversion uses BT.709 explicitly. Don't guess other drivers' matrices.
        let conversion = size.and(filter).or(recipe.filter);
        let color = match conversion {
            // Media Foundation can ignore encoder color options. Write the VUI in the SPS.
            Some(CPU_RESIZE | CPU_NV12) if recipe.encoder == "h264_mf" => {
                "-bsf:v h264_metadata=video_full_range_flag=0:colour_primaries=1:\
                 transfer_characteristics=13:matrix_coefficients=1"
            }
            Some(CPU_RESIZE | CPU_NV12 | CPU_420) => {
                "-color_primaries bt709 -color_trc iec61966-2-1 -colorspace bt709 -color_range tv"
            }
            None if recipe.vendor == Vendor::Nvidia => {
                "-color_primaries bt709 -color_trc iec61966-2-1 -colorspace bt470bg -color_range tv"
            }
            _ => "",
        };
        let mut filters: Vec<&str> = scale.as_deref().or(recipe.filter).into_iter().collect();
        // Keyframes take much data, or cost sharpness where the rate buffer below
        // keeps them from arriving in a late burst. So have few of them where they
        // come on request.
        let mut gop = fps;
        let mut keyframes = String::new();
        if self.keyframes {
            gop = fps * LONG_GOP_SECONDS;
            filters.push(CLOCK_FILTER);
            keyframes = format!("{} {KEYFRAME_AT_JUMP}", recipe.forced);
        }
        let limits = mode != Adaptation::Plain;
        if limits {
            filters.push(LIMIT_FILTER);
        }
        let filter = if filters.is_empty() {
            String::new()
        } else {
            format!("-vf {}", filters.join(","))
        };
        // A little more work per frame saves bits on scrolling text. Keep the
        // faster preset at high frame rates and for a client's explicit rate.
        let preset = match recipe.encoder {
            "av1_nvenc" if mode >= Adaptation::Motion && !rate.spend && fps <= 60 => "-preset p5",
            "av1_nvenc" => "-preset p4",
            _ => "",
        };
        let level = rate.level as usize;
        let mut kbps = rate.kbps;
        let aim = match recipe.quality {
            // x264 can stop spending bits once the detail is there. The same
            // VBV cap below still applies to motion and to forced keyframes.
            None if recipe.encoder == "libx264" => {
                let crf = if rate.spend {
                    16
                } else {
                    [24, 26, 29, 34, 40][level]
                };
                format!("-crf {crf} -aq-mode 2")
            }
            None => {
                kbps = rate.at_level(wanted_fps).kbps;
                format!("-b:v {kbps}k")
            }
            Some(q) if rate.spend => format!("-rc vbr -b:v {kbps}k -qmin {}", q.finest),
            Some(q) if mode == Adaptation::Plain => {
                let cq = q.usual + [0, 2, 5, 9, 14][level] - 2;
                format!("-rc vbr -cq {cq} -b:v 0")
            }
            Some(q) => {
                let values = self.values(recipe, q, fps, rate.level);
                let mut aim = String::from("-rc vbr -b:v 0");
                let known = if mode == Adaptation::Still { 3 } else { 6 };
                for (name, value) in LEVEL_OPTIONS.iter().zip(values.split('/')).take(known) {
                    aim += &format!(" {name} {value}");
                }
                if mode >= Adaptation::Motion {
                    aim += &format!(" -move_edge {}", q.edge);
                }
                if live {
                    aim += &format!(" -move_pace {}", allowance(rate.level).pace);
                }
                aim
            }
        };
        let capture = self.capture.args(display, fps, in_capture, pointer);
        let buffer = DataRate { kbps, ..rate }.buffer_kbit(fps);
        let args = format!(
            "{capture} {filter} -c:v {} {preset} {} {color} {keyframes} {aim} -maxrate {kbps}k \
             -bufsize {buffer}k -bf 0 -fps_mode passthrough -g {gop}",
            recipe.encoder, recipe.options,
        );
        let quality = recipe.quality.filter(|_| live);
        Ffmpeg {
            program: self.program.clone(),
            // None of the arguments contains a space.
            args: args.split_whitespace().map(String::from).collect(),
            keyframes: self.keyframes,
            limits,
            levels: quality.map(|q| Level::ALL.map(|l| self.values(recipe, q, fps, l))),
            urgent: recipe.on_gpu,
            display: self.capture.only_changes.then_some(display),
        }
    }

    /// The numbers that [`OURS`] goes by at `level`: those of [`LEVEL_OPTIONS`]
    /// and the pace.
    fn values(&self, recipe: &Recipe, quality: Quality, fps: u32, level: Level) -> String {
        let mut values = quality.ours[level as usize].to_string();
        let old = self.adaptation[recipe.codec as usize] == Adaptation::Still;
        if recipe.codec == Codec::Av1 && (fps > 60 || old) {
            values = values.replacen(AV1_STILL, AV1_STILL_FAST, 1);
        }
        format!("{values}/{}", allowance(level).pace)
    }
}

const PROGRAM: &str = if cfg!(windows) {
    "ffmpeg.exe"
} else {
    "ffmpeg"
};

/// The small ffmpeg that comes with this program, see
/// `scripts/make-windows-ffmpeg.sh`. It knows only NVIDIA's encoders, and two
/// things more than any other, see [`LEVEL_OPTIONS`] and [`FfmpegStream::steer`].
const OURS: &str = "fernlicht-ffmpeg.exe";

fn is_ours(program: &Path) -> bool {
    program.file_name().is_some_and(|name| name == OURS)
}

/// Where [`OURS`] is, if it is there and this machine has NVIDIA's encoder. The
/// name of the graphics card does not tell: a virtual display has its own.
pub fn ours() -> Option<PathBuf> {
    let windows = PathBuf::from(std::env::var_os("SystemRoot")?);
    ours_in(&beside()?, &windows.join("System32"))
}

fn ours_in(folder: &Path, system: &Path) -> Option<PathBuf> {
    let path = folder.join(OURS);
    // Comes with the graphics driver.
    let encoder = system.join("nvEncodeAPI64.dll");
    (path.is_file() && encoder.is_file()).then_some(path)
}

/// The folder this program is in.
fn beside() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

/// `ffmpeg.exe` given by the user, next to this program, from `PATH`, or
/// where winget puts it.
pub fn find_program(configured: Option<&str>) -> PathBuf {
    if let Some(path) = configured {
        return PathBuf::from(path);
    }
    installed().unwrap_or_else(|| PathBuf::from(PROGRAM))
}

/// Where ffmpeg is on this machine, if it is there at all.
pub fn installed() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    beside()
        .into_iter()
        .chain(std::env::split_paths(&path))
        .map(|dir| dir.join(PROGRAM))
        .find(|p| p.is_file())
        .or_else(|| from_winget(&PathBuf::from(std::env::var_os("LOCALAPPDATA")?)))
}

/// A program does not see what is added to `PATH` after its start, so look at
/// the place itself.
fn from_winget(local_app_data: &Path) -> Option<PathBuf> {
    let winget = local_app_data.join("Microsoft").join("WinGet");
    let link = winget.join("Links").join(PROGRAM);
    if link.is_file() {
        return Some(link);
    }
    let folders = |dir: &Path| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        entries.map(|e| e.path()).collect()
    };
    let mut found: Vec<_> = folders(&winget.join("Packages"))
        .into_iter()
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.to_ascii_lowercase().contains("ffmpeg")
        })
        .flat_map(|package| folders(&package))
        .map(|version| version.join("bin").join(PROGRAM))
        .filter(|p| p.is_file())
        .collect();
    found.sort();
    found.pop()
}

fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    #[cfg(windows)]
    {
        // Without a console of our own, ffmpeg would open one.
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    cmd
}

/// The very first use of CUDA compiles its programs, which took 13 seconds. The
/// driver keeps them, unless ffmpeg is ended before it is done.
const TRY_TIMEOUT: Duration = Duration::from_secs(30);
/// Capture-only probes run no encoder and compile no CUDA kernels, so a stuck
/// candidate (for example `dup_frames=0` on a quiet desktop that ignores the
/// nudge pixel) should fail over promptly.
const CAPTURE_TRY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
enum Probe {
    Works,
    Rejected(String),
    TimedOut,
}

/// Let ffmpeg encode a few frames. An error means ffmpeg itself cannot run.
fn try_args(ffmpeg: &Ffmpeg) -> Result<Probe> {
    try_args_within(ffmpeg, TRY_TIMEOUT)
}

fn try_args_within(ffmpeg: &Ffmpeg, timeout: Duration) -> Result<Probe> {
    let program = &ffmpeg.program;
    #[cfg(windows)]
    let _nudge = ffmpeg
        .display
        .map(|d| crate::windows::Nudge::new(d, Arc::default()));
    let mut child = command(program)
        .arg("-nostdin")
        .stdin(Stdio::null())
        .args(&ffmpeg.args)
        .args(["-frames:v", "3", "-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            Error::platform(format!(
                "cannot run {} ({e}); install it with: winget install ffmpeg",
                program.display()
            ))
        })?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(Probe::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if status.success() {
        return Ok(Probe::Works);
    }
    let mut said = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut said);
    }
    let why = said
        .lines()
        .next()
        .map_or_else(|| status.to_string(), |s| s.trim().to_owned());
    Ok(Probe::Rejected(why))
}

/// The best way that works on this machine: with [`OURS`] if possible, or else
/// with the ffmpeg that is `configured` or installed. Takes a few seconds.
pub fn choose(configured: Option<&str>, vendor: Vendor, display: u32) -> Result<Setup> {
    if let Some(program) = ours().filter(|_| configured.is_none()) {
        match detect(&program, vendor, display) {
            Ok(setup) => return Ok(setup),
            Err(e) => log::info!("{OURS} does not work here: {e}"),
        }
    }
    detect(&find_program(configured), vendor, display)
}

const PROBE_FPS: u32 = 60;
const PROBE_RATE: DataRate = DataRate {
    kbps: 10_000,
    spend: false,
    level: Level::Balanced,
};

impl Setup {
    fn trial(&self, codec: Codec, display: u32, size: Option<(u32, u32)>) -> Ffmpeg {
        self.ffmpeg(codec, display, PROBE_FPS, PROBE_RATE, size, true)
    }

    /// Probe complete argument sets. A binary may accept a flag that the
    /// installed driver cannot actually use. Remember the result per codec.
    fn probe(&mut self, display: u32, recipe: &Recipe) -> Result<bool> {
        use Adaptation::*;
        let modes: &[Adaptation] = if is_ours(&self.program) && recipe.quality.is_some() {
            &[Live, Motion, Still, Plain]
        } else {
            &[Plain]
        };
        for &mode in modes {
            self.adaptation[recipe.codec as usize] = mode;
            let trial = self.trial(recipe.codec, display, None);
            if self.keyframes {
                if obeys(&trial) {
                    return Ok(true);
                }
            } else {
                match try_args(&trial)? {
                    Probe::Works => return Ok(true),
                    Probe::Rejected(why) => {
                        log::debug!("{} ({mode:?}) not usable: {why}", recipe.encoder);
                    }
                    // Trying other options won't wake a stalled capture.
                    Probe::TimedOut => break,
                }
            }
        }
        Ok(false)
    }
}

/// Prefer the card's encoder over a software fallback, even if it needs a
/// different capture method. Only run each capture-only probe once.
fn find_pair(program: &Path, vendor: Vendor, display: u32) -> Result<Setup> {
    let mut available = [None; CAPTURES.len()];
    let first = if windows_11() { 0 } else { 1 };
    for recipe in recipes_for(vendor) {
        if is_ours(program) && recipe.vendor != Vendor::Nvidia {
            continue;
        }
        for (i, capture) in CAPTURES.iter().enumerate().skip(first) {
            if capture.only_changes && available[i].is_none() {
                let plain = Ffmpeg {
                    args: capture
                        .args(display, PROBE_FPS, None, true)
                        .split_whitespace()
                        .map(String::from)
                        .collect(),
                    program: program.to_path_buf(),
                    keyframes: false,
                    limits: false,
                    levels: None,
                    urgent: false,
                    display: Some(display),
                };
                available[i] = Some(try_args_within(&plain, CAPTURE_TRY_TIMEOUT)? == Probe::Works);
            }
            if available[i] == Some(false) {
                continue;
            }
            let mut setup = Setup {
                program: program.to_path_buf(),
                capture,
                recipe,
                better: [None; BETTER.len()],
                adaptation: [Adaptation::Plain; 3],
                keyframes: false,
                scaler: None,
            };
            if setup.probe(display, recipe)? {
                return Ok(setup);
            }
        }
    }
    Err(Error::platform(
        "ffmpeg could not capture the screen with any H.264 encoder \
         (needs ffmpeg 6.1+ and an unlocked desktop)",
    ))
}

/// The best encoder that works with `program`, the one of the graphics card
/// `vendor` first. Takes a few seconds.
pub fn detect(program: &Path, vendor: Vendor, display: u32) -> Result<Setup> {
    log::info!("ffmpeg: {}", program.display());
    let mut setup = find_pair(program, vendor, display)?;
    let (capture, recipe) = (setup.capture, setup.recipe);
    if capture.only_changes {
        log::info!("capture waits for display changes");
    }
    if recipe.on_gpu {
        log::info!("video encoder: {} (graphics card)", recipe.encoder);
    } else {
        log::warn!(
            "video encoder: {} (processor). The graphics card's encoder does not \
             work here; updating the graphics driver and ffmpeg usually helps",
            recipe.encoder
        );
    }
    let on_request = Setup {
        keyframes: true,
        ..setup.clone()
    };
    if obeys(&on_request.trial(recipe.codec, display, None)) {
        setup = on_request;
    } else {
        log::info!("no keyframes on request: one is sent every second instead");
    }
    for scaler in SCALERS {
        if scaler == IN_CAPTURE && !capture.input.contains("{size}") {
            continue;
        }
        let scaled = Setup {
            scaler: Some(scaler),
            ..setup.clone()
        };
        let size = Some((1280, 720));
        match try_args(&scaled.trial(recipe.codec, display, size))? {
            Probe::Works => {
                setup = scaled;
                break;
            }
            Probe::Rejected(why) => log::debug!("{scaler} not usable: {why}"),
            Probe::TimedOut => log::debug!("{scaler} timed out"),
        }
    }
    for (i, better) in BETTER.iter().enumerate() {
        if better.vendor != recipe.vendor {
            continue;
        }
        let mut with = setup.clone();
        with.better[i] = Some(better);
        if with.probe(display, better)? {
            log::info!("clients that know {} get that", better.codec);
            setup = with;
        } else {
            log::info!("{} not usable", better.encoder);
        }
    }
    Ok(setup)
}

/// Whether `ffmpeg` really makes a keyframe when it is told to.
fn obeys(ffmpeg: &Ffmpeg) -> bool {
    struct Watch(std::sync::mpsc::Sender<bool>);
    impl VideoLink for Watch {
        fn send_frame(&mut self, frame: &EncodedFrame) -> Result<()> {
            let _ = self.0.send(frame.keyframe);
            Ok(())
        }
        fn poll(&mut self, _now_us: u64) {}
    }
    let (tx, frames) = std::sync::mpsc::channel();
    let (errors, _) = sync_channel(1);
    let level = PROBE_RATE.level;
    let Ok(stream) = FfmpegStream::spawn(ffmpeg, 0, level, Watch(tx), errors) else {
        return false;
    };
    // Let the first keyframe pass, but ask before a flat desktop can settle.
    for _ in 0..5 {
        if frames.recv_timeout(Duration::from_secs(5)).is_err() {
            return false;
        }
    }
    stream.request_keyframe();
    let asked = Instant::now();
    while asked.elapsed() < Duration::from_secs(2) {
        match frames.recv_timeout(Duration::from_millis(500)) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(_) => return false,
        }
    }
    false
}

/// Pause before ffmpeg is started again.
const RESTART_DELAY: Duration = Duration::from_millis(300);
/// How long ffmpeg may fail to deliver pictures before the session ends.
const RESTART_WINDOW: Duration = Duration::from_secs(30);

/// Start ffmpeg writing FLV into a pipe, with what it is `told` about its very
/// first picture already, see [`Ffmpeg::told`].
fn start(ffmpeg: &Ffmpeg, told: &str) -> Result<(Child, ChildStdout)> {
    let mut cmd = command(&ffmpeg.program);
    let mut args = ffmpeg.args.clone();
    if ffmpeg.limits {
        let limited = LIMIT_FILTER.replace("value=0", &format!("value={told}"));
        for arg in &mut args {
            *arg = arg.replace(LIMIT_FILTER, &limited);
        }
    }
    if ffmpeg.keyframes || ffmpeg.limits {
        // It looks at its input once per status period, half a second otherwise.
        cmd.args(["-stats_period", "0.005"]).stdin(Stdio::piped());
    } else {
        cmd.arg("-nostdin").stdin(Stdio::null());
    }
    let mut child = cmd
        .args(&args)
        .args(["-f", "flv", "-flvflags", "no_duration_filesize"])
        .args(["-flush_packets", "1", "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .inspect(|_child| {
            #[cfg(windows)]
            if ffmpeg.urgent {
                crate::windows::raise_priority(_child);
            }
        })
        .map_err(|e| Error::platform(format!("cannot run {}: {e}", ffmpeg.program.display())))?;
    if let Some(stderr) = child.stderr.take() {
        // Ends together with ffmpeg.
        let _ = std::thread::Builder::new()
            .name("sr-ffmpeg-log".into())
            .spawn(move || forward_log(stderr));
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::platform("ffmpeg has no stdout"))?;
    Ok((child, stdout))
}

/// Pass on what ffmpeg complains about, without its chatter about commands.
fn forward_log(stderr: ChildStderr) {
    for line in io::BufReader::new(stderr).split(b'\n') {
        let Ok(line) = line else { return };
        let line = String::from_utf8_lossy(&line);
        let line = line.trim();
        if !(line.is_empty()
            || line.starts_with("Enter command:")
            || line.starts_with("Command reply for stream"))
        {
            log::warn!("ffmpeg: {line}");
        }
    }
}

fn end(child: Option<Child>) {
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// The pictures that came so far.
#[derive(Debug, Default)]
pub struct Seen {
    /// When the last one did, by [`mono_us`].
    pub last_us: AtomicU64,
    /// How many.
    pub pictures: AtomicU32,
    /// Length of the latest delta picture. Zero for a keyframe or no picture.
    delta_bytes: AtomicU32,
    /// Requests since the last keyframe. Capture must run until it arrives.
    asked: AtomicU32,
    /// The current level's [`pace`](crate::level::Allowance::pace) and
    /// [`touches`](crate::level::Allowance::touches), 0 for all there may be.
    pace: AtomicU32,
    touches: AtomicU32,
    /// How often it became a better one, which what stands still has to show.
    improved: AtomicU32,
}

impl Seen {
    fn follow(&self, level: Level) {
        let a = allowance(level);
        self.pace.store(a.pace, Ordering::Relaxed);
        self.touches.store(a.touches, Ordering::Relaxed);
    }
}

/// Decides when a display that stands still has to be nudged, because only a
/// change on it yields a picture.
#[derive(Debug, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Stillness {
    pictures: u32,
    /// Pictures left to sharpen the last change.
    remaining: u32,
    /// Nudges whose picture did not come yet.
    open: u32,
    /// Consecutive nudges that yielded almost no additional detail.
    tiny: u32,
    last_nudge: u64,
    /// See [`Seen`].
    improved: u32,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Stillness {
    /// After a change, so many pictures follow fast: the encoder needs them to
    /// make what now stands still sharp. Sparing levels do with fewer.
    const FAST: u32 = 40;
    // NVENC can spend three small frames deciding to start sharpening.
    // Allow four more for its quality steps before using the final hide.
    const SETTLED: u32 = 7;
    const TINY_BYTES: u32 = 160;
    const FAST_US: u64 = 20_000;
    const START_US: u64 = 100_000;

    /// Whether to change the pixel now. A probe has no reader, so it stays
    /// in the startup phase until ffmpeg has seen enough pictures.
    pub fn nudge(&mut self, now: u64, seen: &Seen) -> bool {
        let pictures = seen.pictures.load(Ordering::Acquire);
        let came = pictures.wrapping_sub(self.pictures);
        self.pictures = pictures;
        let since = now.saturating_sub(self.last_nudge);
        let fast = match seen.touches.load(Ordering::Relaxed) {
            0 => Self::FAST,
            touches => touches,
        };
        // Between two pictures of a slow pace nothing stands still yet.
        let pause = match seen.pace.load(Ordering::Relaxed) {
            0 => 0,
            pace => 1_000_000 / u64::from(pace) + 5_000,
        };
        let improved = seen.improved.load(Ordering::Relaxed);
        // A dropped nudge must not swallow a real change much later.
        if since >= 250_000 {
            self.open = 0;
        }
        if came > self.open || seen.asked.load(Ordering::Relaxed) != 0 || improved != self.improved
        {
            self.improved = improved;
            self.remaining = fast;
            self.tiny = 0;
        } else if came > 0 {
            let bytes = seen.delta_bytes.load(Ordering::Relaxed);
            if came == 1 && (1..=Self::TINY_BYTES).contains(&bytes) {
                self.tiny += 1;
                if self.tiny >= Self::SETTLED {
                    self.remaining = self.remaining.min(1);
                }
            } else {
                // A real edit can be captured together with the final hide.
                // Only reopen an early stop, never extend the full budget.
                if self.tiny == Self::SETTLED {
                    self.remaining = fast;
                }
                self.tiny = 0;
            }
        }
        self.open = self.open.saturating_sub(came);
        let quiet = now.saturating_sub(seen.last_us.load(Ordering::Relaxed));
        if pictures == 0 {
            if since < Self::START_US || quiet < Self::START_US {
                return false;
            }
        } else {
            if self.remaining == 0 || quiet < pause.max(Self::FAST_US) {
                return false;
            }
            self.remaining -= 1;
            self.open = (self.open + 1).min(2);
        }
        self.last_nudge = now;
        true
    }

    /// Hiding the pixel is itself a change. Use it for the last nudge so
    /// that its picture does not start another round.
    pub fn hide(&self, now: u64) -> bool {
        (self.pictures != 0 && self.remaining == 0)
            || now.saturating_sub(self.last_nudge) >= 1_000_000
    }
}

/// Hands ffmpeg's pictures to the link, across restarts.
struct Pump<L> {
    link: L,
    frame_id: u32,
    seen: Arc<Seen>,
}

impl<L: VideoLink> Pump<L> {
    /// Returns why the stream ended. Calls `started` after the first picture.
    fn run(&mut self, stdout: ChildStdout, started: impl FnOnce()) -> String {
        let mut flv = FlvReader::new(io::BufReader::new(stdout));
        let mut started = Some(started);
        loop {
            match flv.next_frame() {
                Ok(Some(Picture {
                    codec,
                    keyframe,
                    data,
                })) => {
                    let frame = EncodedFrame::new(
                        self.frame_id,
                        mono_us(),
                        codec,
                        keyframe,
                        Bytes::from(data),
                    );
                    self.frame_id = self.frame_id.wrapping_add(1);
                    self.seen.last_us.store(mono_us(), Ordering::Relaxed);
                    if keyframe {
                        self.seen.asked.store(0, Ordering::Relaxed);
                    }
                    let delta = if keyframe { 0 } else { frame.data.len() as u32 };
                    self.seen.delta_bytes.store(delta, Ordering::Relaxed);
                    self.seen.pictures.fetch_add(1, Ordering::Release);
                    if let Err(e) = self.link.send_frame(&frame) {
                        log::debug!("frame not sent: {e}");
                    }
                    self.link.poll(mono_us());
                    if let Some(started) = started.take() {
                        started();
                    }
                }
                Ok(None) => return "ffmpeg stopped".to_string(),
                Err(e) => return format!("ffmpeg output: {e}"),
            }
        }
    }
}

#[derive(Default)]
struct Running {
    child: Option<Child>,
    stopping: bool,
    /// How often the current ffmpeg's clock was put forward.
    jumps: u32,
    last_request: Option<Instant>,
    /// What the encoder knows, see [`Ffmpeg::told`].
    told: String,
    level: Level,
}

impl Running {
    /// Give ffmpeg a command, which is meant for one of its filters.
    fn tell(&mut self, command: &str) {
        if let Some(stdin) = self.child.as_mut().and_then(|c| c.stdin.as_mut()) {
            // At once: it waits for the end of the line.
            if let Err(e) = stdin.write_all(format!("c{command}\n").as_bytes()) {
                log::debug!("ffmpeg does not listen: {e}");
            }
        }
    }
}

/// A running ffmpeg whose pictures are handed to the link.
///
/// Desktop Duplication ends whenever the desktop changes under it: a game that
/// switches the resolution, a UAC prompt, the lock screen. ffmpeg then exits
/// and is started again.
pub struct FfmpegStream {
    running: Arc<Mutex<Running>>,
    reader: Option<JoinHandle<()>>,
    seen: Arc<Seen>,
    ffmpeg: Ffmpeg,
    #[cfg(windows)]
    _nudge: Option<crate::windows::Nudge>,
}

/// The filter that takes a new formula for ffmpeg's clock.
const CLOCK_FILTER: &str = "setpts=PTS";
/// See [`FfmpegStream::request_keyframe`]: a jump in time stands for a request.
const KEYFRAME_AT_JUMP: &str = "-force_key_frames expr:gt(t-ld(0),0.4)+0*st(0,t)";
/// The filter that tells the encoder with every picture what the network
/// carries, and how good it is to be, see [`Ffmpeg::told`]. Only [`OURS`] can take
/// a new value and has encoders that listen.
const LIMIT_FILTER: &str = "metadata=add:key=limit:value=0";
/// How far a request for a keyframe puts ffmpeg's clock forward, in seconds.
/// A little more than [`KEYFRAME_AT_JUMP`] looks out for, which is well beyond
/// what the capture misses when a game keeps the PC busy, or that would make
/// keyframes nobody asked for.
const JUMP: f64 = 0.5;
/// Requests for a keyframe this close together count as one.
const REQUEST_INTERVAL: Duration = Duration::from_millis(250);
/// Unanswered requests after which ffmpeg is no longer asked. If it does not
/// read them, its input would fill up and the next one would block for ever.
const MAX_REQUESTS: u32 = 20;

fn lock(running: &Mutex<Running>) -> MutexGuard<'_, Running> {
    running.lock().unwrap_or_else(|e| e.into_inner())
}

impl FfmpegStream {
    /// Start `ffmpeg`, with a limit and a level as for [`FfmpegStream::steer`];
    /// errors end up in `errors`.
    pub fn spawn(
        ffmpeg: &Ffmpeg,
        limit: u32,
        level: Level,
        link: impl VideoLink + 'static,
        errors: SyncSender<Error>,
    ) -> Result<Self> {
        let told = ffmpeg.told(limit, level);
        let (child, mut stdout) = start(ffmpeg, &told)?;
        let running = Arc::new(Mutex::new(Running {
            child: Some(child),
            told,
            level,
            ..Running::default()
        }));
        let shared = Arc::clone(&running);
        let seen = Arc::new(Seen {
            last_us: AtomicU64::new(mono_us()),
            ..Seen::default()
        });
        if ffmpeg.levels.is_some() {
            seen.follow(level);
        }
        let mut pump = Pump {
            link,
            frame_id: 0,
            seen: Arc::clone(&seen),
        };
        #[cfg(windows)]
        let nudge = ffmpeg
            .display
            .map(|display| crate::windows::Nudge::new(display, Arc::clone(&seen)));
        let own = ffmpeg.clone();
        let mut failed_since = None;
        let reader = std::thread::Builder::new()
            .name("sr-ffmpeg".into())
            .spawn(move || loop {
                let mut why = pump.run(stdout, || {
                    failed_since = None;
                    // Windows knows no graphics priority for a process that has
                    // not used the graphics card yet.
                    #[cfg(windows)]
                    if let Some(child) = &lock(&shared).child {
                        crate::windows::raise_gpu_priority(child);
                    }
                });
                // A quiet desktop can have been healthy for hours without
                // a frame. Count downtime from the failure, not the picture.
                let failed = *failed_since.get_or_insert_with(Instant::now);
                stdout = loop {
                    let old = {
                        let mut running = lock(&shared);
                        if running.stopping {
                            return;
                        }
                        running.child.take()
                    };
                    end(old);
                    // Without a single picture it is not the desktop's fault.
                    if pump.seen.pictures.load(Ordering::Relaxed) == 0
                        || failed.elapsed() >= RESTART_WINDOW
                    {
                        let _ = errors.try_send(Error::platform(why));
                        return;
                    }
                    std::thread::sleep(RESTART_DELAY);
                    let mut running = lock(&shared);
                    if running.stopping {
                        return;
                    }
                    log::info!("{why}: starting it again");
                    match start(&own, &running.told) {
                        Ok((child, stdout)) => {
                            running.child = Some(child);
                            running.jumps = 0;
                            pump.seen.asked.store(1, Ordering::Relaxed);
                            break stdout;
                        }
                        Err(e) => why = e.to_string(),
                    }
                };
            });
        let reader = match reader {
            Ok(reader) => reader,
            Err(e) => {
                end(lock(&running).child.take());
                return Err(e.into());
            }
        };
        Ok(FfmpegStream {
            running,
            reader: Some(reader),
            seen,
            ffmpeg: ffmpeg.clone(),
            #[cfg(windows)]
            _nudge: nudge,
        })
    }

    /// Whether there was a picture yet. The first one is a keyframe.
    pub fn has_begun(&self) -> bool {
        self.seen.pictures.load(Ordering::Relaxed) > 0
    }

    /// Have ffmpeg make a keyframe within about a tenth of a second.
    ///
    /// ffmpeg has no such command. But its `setpts` filter takes a new formula
    /// while it runs, which lets the time jump by half a second, and a jump is
    /// what `-force_key_frames` looks out for.
    pub fn request_keyframe(&self) {
        if !self.ffmpeg.keyframes {
            // Older encoders need input to reach their next periodic keyframe.
            self.seen.asked.store(1, Ordering::Relaxed);
            return;
        }
        let mut running = lock(&self.running);
        if running
            .last_request
            .is_some_and(|t| t.elapsed() < REQUEST_INTERVAL)
            || self.seen.asked.load(Ordering::Relaxed) >= MAX_REQUESTS
        {
            return;
        }
        running.last_request = Some(Instant::now());
        running.jumps += 1;
        let ahead = f64::from(running.jumps) * JUMP;
        self.seen.asked.fetch_add(1, Ordering::Relaxed);
        running.tell(&format!("setpts -1 expr PTS+{ahead}/TB"));
    }

    /// Have ffmpeg make its pictures take no more than `limit` kbit/s from the
    /// next one on, or as much as they like with 0, and be as good as `level` says.
    /// See [`FfmpegStream::takes_limits`] and [`FfmpegStream::takes_levels`] for
    /// whether that does anything.
    pub fn steer(&self, limit: u32, level: Level) {
        let told = self.ffmpeg.told(limit, level);
        let mut running = lock(&self.running);
        if !self.ffmpeg.limits || running.told == told {
            return;
        }
        if self.takes_levels() && running.level != level {
            self.seen.follow(level);
            if level < running.level {
                self.seen.improved.fetch_add(1, Ordering::Relaxed);
            }
            running.level = level;
        }
        running.tell(&format!("metadata -1 value {told}"));
        running.told = told;
    }

    /// Whether the data rate can be limited while it runs.
    pub fn takes_limits(&self) -> bool {
        self.ffmpeg.limits
    }

    /// Whether the level can change while it runs.
    pub fn takes_levels(&self) -> bool {
        self.ffmpeg.levels.is_some()
    }
}

impl Drop for FfmpegStream {
    fn drop(&mut self) {
        let child = {
            let mut running = lock(&self.running);
            running.stopping = true;
            running.child.take()
        };
        end(child);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Optional NVENC SDK 13.0 flags for hardware sweeps and probe-gated tuning.
///
/// Defaults keep current behavior untouched until measured on target GPUs via
/// `scripts/measure-windows-ffmpeg.ps1`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NvencTuning {
    /// Emit non-reference P-frames (`-nonref_p 1`) so degraded frames do not
    /// propagate artifacts into later frames.
    pub nonref_p: bool,
    /// Enable Spatial AQ (`-spatial-aq 1 -aq-strength <1..=15>`).
    pub spatial_aq: Option<u8>,
    /// Enable Temporal AQ (`-temporal-aq 1`).
    pub temporal_aq: bool,
    /// Number of forward reference frames (`-refs 1..=4` for AV1).
    pub refs: Option<u8>,
    /// Chroma QP offset (`-qp_cb_offset -12..=12`, applies to both U and V on AV1).
    pub chroma_qp_offset: Option<i8>,
}

impl NvencTuning {
    /// Render ffmpeg encoder arguments for the enabled fields.
    pub fn to_args(self) -> Vec<String> {
        let mut args = Vec::new();
        if self.nonref_p {
            args.extend(["-nonref_p".to_string(), "1".to_string()]);
        }
        if let Some(strength) = self.spatial_aq {
            args.extend([
                "-spatial-aq".to_string(),
                "1".to_string(),
                "-aq-strength".to_string(),
                strength.clamp(1, 15).to_string(),
            ]);
        }
        if self.temporal_aq {
            args.extend(["-temporal-aq".to_string(), "1".to_string()]);
        }
        if let Some(refs) = self.refs {
            args.extend(["-refs".to_string(), refs.clamp(1, 4).to_string()]);
        }
        if let Some(offset) = self.chroma_qp_offset {
            args.extend([
                "-qp_cb_offset".to_string(),
                offset.clamp(-12, 12).to_string(),
            ]);
        }
        args
    }
}

#[cfg(test)]
mod nvenc_tuning_tests {
    use super::*;

    #[test]
    fn nvenc_tuning_renders_and_clamps_expected_flags() {
        assert!(NvencTuning::default().to_args().is_empty());
        let args = NvencTuning {
            nonref_p: true,
            spatial_aq: Some(99),
            temporal_aq: true,
            refs: Some(8),
            chroma_qp_offset: Some(-20),
        }
        .to_args();
        assert_eq!(
            args,
            [
                "-nonref_p",
                "1",
                "-spatial-aq",
                "1",
                "-aq-strength",
                "15",
                "-temporal-aq",
                "1",
                "-refs",
                "4",
                "-qp_cb_offset",
                "-12",
            ]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(kind: u8, body: &[u8]) -> Vec<u8> {
        let n = body.len();
        let mut out = vec![
            kind,
            (n >> 16) as u8,
            (n >> 8) as u8,
            n as u8,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        out.extend_from_slice(body);
        out.extend_from_slice(&((n + 11) as u32).to_be_bytes());
        out
    }

    #[test]
    fn keyframes_carry_parameter_sets_and_start_codes() {
        let mut stream = b"FLV\x01\x01\0\0\0\x09\0\0\0\0".to_vec();
        stream.extend(tag(18, b"metadata is skipped"));
        // Config: 4-byte lengths, one SPS "67 aa", one PPS "68".
        stream.extend(tag(
            9,
            &[
                0x17, 0, 0, 0, 0, 1, 0x42, 0, 0x1F, 0xFF, 0xE1, 0, 2, 0x67, 0xAA, 1, 0, 1, 0x68,
            ],
        ));
        stream.extend(tag(9, &[0x17, 1, 0, 0, 0, 0, 0, 0, 2, 0x65, 0x11]));
        stream.extend(tag(9, &[0x27, 1, 0, 0, 0, 0, 0, 0, 1, 0x41]));

        let expected = [
            (
                true,
                vec![
                    0, 0, 0, 1, 0x67, 0xAA, 0, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65, 0x11,
                ],
            ),
            (false, vec![0, 0, 0, 1, 0x41]),
        ];
        assert_eq!(
            pictures(&stream),
            expected.map(|(k, d)| (Codec::H264, k, d))
        );
    }

    fn pictures(stream: &[u8]) -> Vec<(Codec, bool, Vec<u8>)> {
        let mut flv = FlvReader::new(stream);
        std::iter::from_fn(|| flv.next_frame().expect("a good stream"))
            .map(|p| (p.codec, p.keyframe, p.data))
            .collect()
    }

    #[test]
    fn newer_codecs_are_read_too() {
        let mut stream = b"FLV\x01\x01\0\0\0\x09\0\0\0\0".to_vec();
        // Lengths of 4 bytes and three lists with one set each.
        let mut config = b"\x90hvc1".to_vec();
        config.extend([&[1; 21][..], &[0xFF, 3]].concat());
        config.extend([0x20, 0, 1, 0, 2, 0x40, 1]);
        config.extend([0x21, 0, 1, 0, 2, 0x42, 1]);
        config.extend([0x22, 0, 1, 0, 2, 0x44, 1]);
        stream.extend(tag(9, &config));
        stream.extend(tag(9, b"\x93hvc1\0\0\0\x02\x26\x01"));
        stream.extend(tag(9, b"\xA1hvc1\0\0\0\0\0\0\x02\x02\x01"));
        // Colors for HDR and other extras are skipped.
        stream.extend(tag(9, b"\x94hvc1whatever"));
        stream.extend(tag(9, b"\x90vp09whatever"));
        let sets = [
            0, 0, 0, 1, 0x40, 1, 0, 0, 0, 1, 0x42, 1, 0, 0, 0, 1, 0x44, 1,
        ];
        let key = [&sets[..], &[0, 0, 0, 1, 0x26, 1]].concat();
        let expected = [
            (Codec::Hevc, true, key),
            (Codec::Hevc, false, vec![0, 0, 0, 1, 2, 1]),
        ];
        assert_eq!(pictures(&stream), expected);
        assert_eq!(Codec::of_keyframe(&expected[0].2), Some(Codec::Hevc));

        let mut stream = b"FLV\x01\x01\0\0\0\x09\0\0\0\0".to_vec();
        stream.extend(tag(9, b"\x90av01\x81\x09\x0C\0\x0A\x01\x55"));
        stream.extend(tag(9, b"\x91av01\x32\x01\x77"));
        stream.extend(tag(9, b"\xA1av01\x32\x01\x78"));
        stream.extend(tag(9, b"\x91av01\x0A\x01\x56\x32\x01\x79"));
        let expected = [
            (true, vec![0x0A, 1, 0x55, 0x32, 1, 0x77]),
            (false, vec![0x32, 1, 0x78]),
            (true, vec![0x0A, 1, 0x56, 0x32, 1, 0x79]),
        ];
        assert_eq!(pictures(&stream), expected.map(|(k, d)| (Codec::Av1, k, d)));
    }

    #[test]
    fn garbage_and_truncated_input_do_not_panic() {
        assert!(FlvReader::new(&b"not flv at all"[..]).next_frame().is_err());
        assert!(FlvReader::new(&b""[..])
            .next_frame()
            .expect("eof")
            .is_none());
        let mut long_nal = b"FLV\x01\x01\0\0\0\x09\0\0\0\0".to_vec();
        long_nal.extend(tag(9, &[0x27, 1, 0, 0, 0, 0, 0, 1, 0, 0x41]));
        assert!(FlvReader::new(&long_nal[..]).next_frame().is_err());
    }

    #[test]
    fn windows_arguments_name_the_display_and_keyframe_interval() {
        let mut setup = Setup {
            program: "ffmpeg".into(),
            capture: &CAPTURES[2],
            recipe: &RECIPES[0],
            better: [None; BETTER.len()],
            adaptation: [Adaptation::Plain; 3],
            keyframes: false,
            scaler: None,
        };
        let args = |setup: &Setup, size, spend| {
            let codec = Codec::H264;
            let rate = DataRate {
                kbps: 18_000,
                spend,
                level: Level::Balanced,
            };
            let ffmpeg = setup.ffmpeg(codec, 1, 60, rate, size, true);
            assert_eq!(ffmpeg.program, setup.program);
            assert_eq!(ffmpeg.keyframes, setup.keyframes);
            // Without the pointer everything else is the same.
            let apart = setup.ffmpeg(codec, 1, 60, rate, size, false).args.join(" ");
            let all = ffmpeg.args.join(" ");
            assert!(
                apart.contains(setup.capture.no_pointer) && apart.contains(" -i "),
                "{apart}"
            );
            assert_eq!(apart.replace(setup.capture.no_pointer, ""), all);
            all
        };
        let plain = args(&setup, Some((1280, 720)), false);
        let input = "-r 60 -i ddagrab=framerate=60:output_idx=1 -c:v h264_nvenc";
        assert!(plain.contains(input), "{plain}");
        let rate = " -rc vbr -cq 28 -b:v 0 -maxrate 18000k -bufsize 1800k ";
        assert!(plain.contains(rate), "{plain}");
        assert!(plain.contains("-color_trc iec61966-2-1 -colorspace bt470bg -color_range tv"));
        let chosen = args(&setup, None, true);
        let rate = " -rc vbr -b:v 18000k -qmin 13 -maxrate 18000k -bufsize 1800k ";
        assert!(chosen.contains(rate), "{chosen}");
        assert!(plain.ends_with("-g 60"), "{plain}");

        setup.capture = &CAPTURES[1];
        let changes = args(&setup, None, false);
        assert!(changes.contains("ddagrab=framerate=60:output_idx=1:dup_frames=0 "));

        setup.capture = &CAPTURES[0];
        let best = args(&setup, None, false);
        assert!(best.contains("-r 60 -i gfxcapture=hmonitor="), "{best}");
        assert!(best.contains("+1/60),0)' -c:v h264_nvenc"), "{best}");

        setup.keyframes = true;
        setup.scaler = Some(SCALERS[1]);
        let all = args(&setup, Some((1280, 720)), false);
        let filter = "-vf scale_d3d11=width=1280:height=720:format=nv12,setpts=PTS -c:v";
        assert!(all.contains(filter), "{all}");
        assert!(!all.contains("-colorspace"));
        setup.scaler = Some(CPU_RESIZE);
        let cpu = args(&setup, Some((1280, 720)), false);
        assert!(cpu.contains("scale=1280:720:flags=area:out_color_matrix=bt709:out_range=tv"));
        assert!(cpu.contains("-colorspace bt709 -color_range tv"));
        assert!(
            all.contains("-forced-idr 1 -force_key_frames expr:"),
            "{all}"
        );
        assert!(all.ends_with("-g 3600"), "{all}");
        assert!(args(&setup, None, false).contains("-vf setpts=PTS -c:v"));

        for recipe in RECIPES.iter().filter(|r| r.encoder == "h264_mf") {
            setup.recipe = recipe;
            for size in [None, Some((1280, 720))] {
                let mf = args(&setup, size, false);
                assert!(mf.contains("-bsf:v h264_metadata=video_full_range_flag=0:colour_primaries=1:transfer_characteristics=13:matrix_coefficients=1"));
            }
            setup.scaler = Some(SCALERS[1]);
            assert!(!args(&setup, Some((1280, 720)), false).contains("h264_metadata"));
            setup.scaler = Some(CPU_RESIZE);
        }
        setup.recipe = &RECIPES[0];

        setup.program = Path::new("here").join(OURS);
        setup.adaptation = [Adaptation::Motion; 3];
        let h264_ours = args(&setup, None, false);
        assert!(
            h264_ours.contains(
                " -rc vbr -b:v 0 -cq 28 -still_cq 22 -still_step 3 -move_cq 28 -move_period 6 \
             -move_weak 3 -move_edge 4 -maxrate 18000k "
            ),
            "{h264_ours}"
        );
        setup.recipe = &BETTER[0];
        let hevc_ours = args(&setup, None, false);
        assert!(
            hevc_ours.contains(
                " -rc vbr -b:v 0 -cq 29 -still_cq 20 -still_step 3 -move_cq 29 -move_period 6 \
             -move_weak 2 -move_edge 4 -maxrate 18000k "
            ),
            "{hevc_ours}"
        );

        setup.program = "ffmpeg".into();
        setup.adaptation = [Adaptation::Plain; 3];
        setup.recipe = &BETTER[1];
        let alike = args(&setup, None, false);
        let rate = " -rc vbr -cq 39 -b:v 0 -maxrate 18000k -bufsize 1800k ";
        assert!(alike.contains(rate), "{alike}");
        assert!(alike.contains("av1_nvenc -preset p4 "));
        setup.program = Path::new("here").join(OURS);
        setup.adaptation = [Adaptation::Motion; 3];
        let ours = args(&setup, None, false);
        let rate = " -rc vbr -b:v 0 -cq 37 -still_cq 27 -still_step 5 -move_cq 37 -move_period 12 \
                    -move_weak 7 -move_edge 6 -maxrate 18000k ";
        assert!(ours.contains(rate), "{ours}");
        assert!(ours.contains("av1_nvenc -preset p5 "));
        let fine = args(&setup, None, true);
        assert!(fine.contains(" -b:v 18000k -qmin 24 ") && fine.contains("-preset p4 "));
        setup.scaler = Some(IN_CAPTURE);
        let small = args(&setup, Some((1280, 720)), false);
        assert!(small.contains(":resize_mode=scale_aspect:width=1280:height=720,select="));
        let filters = " -vf setpts=PTS,metadata=add:key=limit:value=0 -c:v av1_nvenc ";
        assert!(small.contains(filters), "{small}");

        setup.recipe = &RECIPES[1];
        let rate = " -b:v 18000k -maxrate 18000k -bufsize 1800k ";
        for spend in [false, true] {
            let constant = args(&setup, None, spend);
            assert!(constant.contains("-c:v h264_amf "), "{constant}");
            assert!(constant.contains(rate), "{constant}");
        }

        setup.program = "ffmpeg".into();
        setup.adaptation = [Adaptation::Plain; 3];
        setup.recipe = RECIPES.iter().find(|r| r.encoder == "libx264").unwrap();
        for (spend, quality) in [(false, "-crf 26 -aq-mode 2"), (true, "-crf 16 -aq-mode 2")] {
            let software = args(&setup, None, spend);
            assert!(software.contains("-c:v libx264 -preset veryfast -tune zerolatency "));
            assert!(software.contains(&format!("{quality} -maxrate 18000k -bufsize 1800k -bf 0 ")));
            assert!(!software.contains("-b:v "));
            assert!(software.contains("-colorspace bt709 -color_range tv"));
        }
    }

    #[test]
    fn av1_only_spends_extra_encode_time_at_up_to_sixty_fps_in_automatic_mode() {
        let mut setup = Setup {
            program: OURS.into(),
            capture: &CAPTURES[0],
            recipe: &RECIPES[0],
            better: [Some(&BETTER[0]), Some(&BETTER[1])],
            adaptation: [Adaptation::Motion; 3],
            keyframes: true,
            scaler: None,
        };
        let rate = DataRate {
            kbps: 4_000,
            spend: false,
            level: Level::Balanced,
        };
        for (fps, preset, still) in [
            (30, "p5", "27 -still_step 5"),
            (60, "p5", "27 -still_step 5"),
            (61, "p4", "24 -still_step 7"),
            (240, "p4", "24 -still_step 7"),
        ] {
            let args = setup.ffmpeg(Codec::Av1, 0, fps, rate, None, true).args;
            assert_eq!(args.iter().filter(|s| *s == "-preset").count(), 1);
            let args = args.join(" ");
            assert!(args.contains(&format!("av1_nvenc -preset {preset} ")));
            assert!(args.contains(&format!("-still_cq {still} ")));
        }
        setup.adaptation[Codec::Av1 as usize] = Adaptation::Still;
        let legacy = setup
            .ffmpeg(Codec::Av1, 0, 60, rate, None, true)
            .args
            .join(" ");
        assert!(legacy.contains("-preset p4 ") && !legacy.contains("-move_cq"));
    }

    /// On a machine with an NVIDIA card and our own ffmpeg.
    fn ours_with(adaptation: Adaptation) -> Setup {
        Setup {
            program: OURS.into(),
            capture: &CAPTURES[0],
            recipe: &RECIPES[0],
            better: [Some(&BETTER[0]), Some(&BETTER[1])],
            adaptation: [adaptation; 3],
            keyframes: true,
            scaler: None,
        }
    }

    #[test]
    fn a_level_is_the_same_at_the_start_and_later() {
        let setup = ours_with(Adaptation::Live);
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            for (fps, preset, still) in [(60, "p5", "27"), (120, "p4", "24")] {
                for level in Level::ALL {
                    let rate = DataRate {
                        kbps: 18_000,
                        spend: false,
                        level,
                    };
                    let ffmpeg = setup.ffmpeg(codec, 0, fps, rate, None, true);
                    let args = ffmpeg.args.join(" ");
                    let values = &ffmpeg.levels.as_ref().unwrap()[level as usize];
                    let mut numbers = values.split('/');
                    for name in LEVEL_OPTIONS.iter().chain(&["-move_pace"]) {
                        let option = format!(" {name} {} ", numbers.next().unwrap());
                        assert!(args.contains(&option), "{option} in {args}");
                    }
                    assert_eq!(numbers.next(), None);
                    assert_eq!(ffmpeg.told(1_500, level), format!("1500/{values}"));
                    // No picture is left out before the encoder can decide.
                    assert!(args.contains(&format!("-r {fps} ")));
                    if codec == Codec::Av1 {
                        assert!(args.contains(&format!("av1_nvenc -preset {preset} ")));
                        if level <= Level::Balanced {
                            assert!(args.contains(&format!("-still_cq {still} ")));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn each_level_takes_a_good_deal_less_than_the_one_before() {
        // How large pictures are on average while something moves: so much more
        // on the codec's scale halves one.
        let size = |values: &str, half: f64| {
            let v: Vec<f64> = values.split('/').map(|v| v.parse().unwrap()).collect();
            let (good, period, weak) = (v[3], v[4], v[5]);
            assert!(v[1] < v[0] && v[0] <= good, "{values}");
            assert!(good + weak <= if half > 6.0 { 63.0 } else { 51.0 });
            let of = |quality: f64| (-quality / half).exp2();
            (of(good) + (period - 1.0) * of(good + weak)) / period
        };
        for (levels, half) in [(AV1_LEVELS, 7.0), (HEVC_LEVELS, 6.0), (H264_LEVELS, 6.0)] {
            let sizes = levels.map(|l| size(l, half));
            for (i, pair) in sizes.windows(2).enumerate() {
                let share = pair[1] / pair[0];
                assert!((0.4..0.85).contains(&share), "{half} {i}: {share}");
            }
            let least = sizes[4] / sizes[1];
            assert!((0.1..0.2).contains(&least), "{half}: {least}");
        }
        // Measured on an RTX 5070: 9.11, 6.34 and 3.48 Mbit/s.
        let av1 = AV1_LEVELS.map(|l| size(l, 7.0));
        assert!((av1[0] / av1[1] - 9.11 / 6.34).abs() < 0.03);
        assert!((av1[2] / av1[1] - 3.48 / 6.34).abs() < 0.03);
    }

    #[test]
    fn encoders_that_cannot_change_the_level_start_with_it() {
        let args = |setup: &Setup, codec, spend, level| {
            let rate = DataRate {
                kbps: 15_000,
                spend,
                level,
            };
            let ffmpeg = setup.ffmpeg(codec, 0, 60, rate, None, true);
            assert_eq!(setup.takes_limits(codec), ffmpeg.limits);
            assert_eq!(ffmpeg.levels, None);
            assert_eq!(ffmpeg.told(700, Level::Ultra), "700");
            ffmpeg.args.join(" ")
        };
        // An older bundle still has all numbers but the pace.
        let motion = args(
            &ours_with(Adaptation::Motion),
            Codec::Av1,
            false,
            Level::Ultra,
        );
        assert!(motion.contains("-move_cq 43 -move_period 15 -move_weak 13 -move_edge 6 "));
        assert!(!motion.contains("-move_pace") && motion.contains("-r 30 "));
        let still = args(
            &ours_with(Adaptation::Still),
            Codec::Av1,
            false,
            Level::Extreme,
        );
        assert!(still.contains("-cq 48 -still_cq 36 -still_step 6 -maxrate"));
        assert!(still.contains("-r 20 "));
        // Any other ffmpeg.
        let mut setup = ours_with(Adaptation::Plain);
        let of = |setup: &Setup, codec| Level::ALL.map(|l| args(setup, codec, false, l));
        for (args, cq) in of(&setup, Codec::Av1).iter().zip([37, 39, 42, 46, 51]) {
            assert!(
                args.contains(&format!("-rc vbr -cq {cq} -b:v 0 ")),
                "{args}"
            );
        }
        // Encoders that know only a data rate.
        (setup.recipe, setup.better) = (&RECIPES[1], [None; 2]);
        let rates = [
            (19_500, 60),
            (15_000, 60),
            (8_250, 60),
            (3_300, 30),
            (1_250, 20),
        ];
        for (args, (kbps, fps)) in of(&setup, Codec::H264).iter().zip(rates) {
            let rate = format!("-b:v {kbps}k -maxrate {kbps}k ");
            assert!(args.contains(&rate) && args.contains(&format!("-r {fps} ")));
        }
        setup.recipe = RECIPES.iter().find(|r| r.encoder == "libx264").unwrap();
        for (args, crf) in of(&setup, Codec::H264).iter().zip([24, 26, 29, 34, 40]) {
            assert!(args.contains(&format!("-crf {crf} ")), "{args}");
        }
        // A chosen rate is used as it is, whatever the encoder.
        for adaptation in [Adaptation::Live, Adaptation::Plain] {
            let mut setup = ours_with(adaptation);
            for recipe in [&RECIPES[0], &RECIPES[1], setup.recipe] {
                (setup.recipe, setup.better) = (recipe, [None; 2]);
                let all = Level::ALL.map(|l| args(&setup, Codec::H264, true, l));
                assert!(all[0].contains("-b:v 15000k") && all[0].contains("-r 60 "));
                assert!(all.iter().all(|a| *a == all[0]));
            }
        }
    }

    #[test]
    fn a_low_ceiling_keeps_the_buffer_short() {
        let rate = |kbps| DataRate {
            kbps,
            spend: false,
            level: Level::Balanced,
        };
        assert_eq!(rate(400).buffer_kbit(60), 100);
        assert_eq!(rate(400).buffer_kbit(2), 200);
        assert_eq!(rate(3_000).buffer_kbit(60), 500);
        assert_eq!(rate(18_000).buffer_kbit(60), 1_800);
        assert_eq!(rate(160).at_level(15).kbps, 160);
    }

    #[test]
    fn our_own_ffmpeg_needs_the_encoder_of_the_graphics_driver() {
        let dir = std::env::temp_dir().join(format!("sr-ours-{}", std::process::id()));
        let system = dir.join("System32");
        std::fs::create_dir_all(&system).unwrap();
        std::fs::write(system.join("nvEncodeAPI64.dll"), "").unwrap();
        assert_eq!(ours_in(&dir, &system), None, "it is not there");
        std::fs::write(dir.join(OURS), "").unwrap();
        assert_eq!(ours_in(&dir, &system), Some(dir.join(OURS)));
        assert_eq!(ours_in(&dir, &dir), None, "no NVIDIA card");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_still_display_is_sharpened_then_left_alone() {
        let seen = Seen::default();
        let mut still = Stillness::default();
        // Looks every 25 ms; every nudge yields one picture, 15 ms later.
        let (mut now, mut answer) = (0, 0);
        let mut nudges = |rounds: u32, others: u32| {
            let mut count = 0;
            for _ in 0..rounds {
                now += 25_000;
                let came = answer + others;
                if came > 0 {
                    seen.pictures.fetch_add(came, Ordering::Relaxed);
                    seen.last_us.store(now - 10_000, Ordering::Relaxed);
                }
                answer = still.nudge(now, &seen).into();
                count += answer;
            }
            count
        };
        assert_eq!(nudges(4, 0), 1, "even an idle desktop starts a probe");
        assert_eq!(nudges(40, 2), 0, "a game keeps the pictures coming");
        // Every second look, because by the next one that picture is too new.
        let fast = 2 * Stillness::FAST;
        assert_eq!(
            nudges(fast, 0),
            Stillness::FAST,
            "then all at once nothing moves"
        );
        assert_eq!(nudges(40 * 60, 0), 0, "no artificial video for a minute");
        seen.asked.store(1, Ordering::Relaxed);
        assert_eq!(nudges(1, 0), 1, "a keyframe request wakes the capture");
        assert!(
            nudges(2 * fast, 0) > Stillness::FAST,
            "wait for a periodic keyframe too"
        );
        seen.asked.store(0, Ordering::Relaxed);
        nudges(fast, 0);
        assert_eq!(nudges(40, 0), 0);
        nudges(1, 1);
        assert_eq!(nudges(fast, 0), Stillness::FAST, "one change is enough");
    }

    #[test]
    fn a_flat_screen_stops_early_but_bursts_and_requests_keep_it_awake() {
        let seen = Seen::default();
        let mut still = Stillness::default();
        let mut now = 0;
        let mut answer = |bytes| {
            now += 25_000;
            seen.delta_bytes.store(bytes, Ordering::Relaxed);
            seen.pictures.fetch_add(1, Ordering::Release);
            let due = still.nudge(now, &seen);
            (due, still.hide(now))
        };
        assert_eq!(answer(0), (true, false));
        for _ in 1..Stillness::SETTLED {
            assert_eq!(answer(40), (true, false));
        }
        assert_eq!(answer(24_000), (true, false), "sharpening has just begun");
        seen.asked.store(1, Ordering::Relaxed);
        for _ in 0..Stillness::FAST {
            assert_eq!(answer(40), (true, false), "a keyframe is outstanding");
        }
        seen.asked.store(0, Ordering::Relaxed);
        assert_eq!(answer(0), (true, false));
        for _ in 1..Stillness::SETTLED {
            assert_eq!(answer(40), (true, false));
        }
        assert_eq!(answer(40), (true, true), "hide on the final nudge");
        assert_eq!(answer(40), (false, true));
        assert_eq!(answer(40), (true, false), "a new edit starts a new round");
        for _ in 0..Stillness::SETTLED {
            answer(40);
        }
        assert_eq!(
            answer(12_000),
            (true, false),
            "an edit coincided with the hide"
        );
        for _ in 1..Stillness::FAST {
            assert!(answer(12_000).0);
        }
        assert!(!answer(12_000).0, "a full round still ends");
    }

    #[test]
    fn a_missing_nudge_does_not_hide_the_next_change() {
        let seen = Seen::default();
        let mut still = Stillness::default();
        seen.pictures.store(1, Ordering::Relaxed);
        for i in 1..=Stillness::FAST {
            let now = u64::from(i) * 25_000;
            assert!(still.nudge(now, &seen));
            assert_eq!(still.hide(now), i == Stillness::FAST);
            if i == 1 {
                assert!(!still.hide(0));
            }
        }
        assert!(!still.nudge(2_000_000, &seen));
        seen.pictures.store(2, Ordering::Relaxed);
        seen.last_us.store(2_000_000, Ordering::Relaxed);
        assert!(still.nudge(2_025_000, &seen));
    }

    #[test]
    fn a_client_gets_the_best_codec_that_both_sides_know() {
        let [hevc, av1] = [0, 1].map(|i| Some(&BETTER[i]));
        let codecs = |better| {
            let setup = Setup {
                program: "ffmpeg".into(),
                capture: &CAPTURES[0],
                recipe: &RECIPES[0],
                better,
                adaptation: [Adaptation::Plain; 3],
                keyframes: true,
                scaler: None,
            };
            [Codec::H264, Codec::Hevc, Codec::Av1].map(|best| {
                let rate = DataRate {
                    kbps: 9_000,
                    spend: false,
                    level: Level::Balanced,
                };
                let ffmpeg = setup.ffmpeg(best, 0, 60, rate, None, true);
                let codec = setup.codec(best);
                let encoder = format!("-c:v {codec}_nvenc");
                assert!(ffmpeg.args.join(" ").contains(&encoder), "{encoder}");
                codec
            })
        };
        assert_eq!(codecs([None, None]), [Codec::H264; 3]);
        assert_eq!(
            codecs([hevc, None]),
            [Codec::H264, Codec::Hevc, Codec::Hevc]
        );
        assert_eq!(codecs([None, av1]), [Codec::H264, Codec::H264, Codec::Av1]);
        assert_eq!(codecs([hevc, av1]), [Codec::H264, Codec::Hevc, Codec::Av1]);
    }

    #[test]
    fn a_fresh_winget_installation_is_found() {
        let home = std::env::temp_dir().join(format!("sr-winget-{}", std::process::id()));
        assert_eq!(from_winget(&home), None);
        let package = home.join("Microsoft/WinGet/Packages/Gyan.FFmpeg_Microsoft.Winget.Source");
        for version in ["ffmpeg-8.0-full_build", "ffmpeg-8.1-full_build"] {
            let bin = package.join(version).join("bin");
            std::fs::create_dir_all(&bin).expect("folder");
            std::fs::write(bin.join(PROGRAM), "").expect("file");
        }
        let newest = package
            .join("ffmpeg-8.1-full_build")
            .join("bin")
            .join(PROGRAM);
        assert_eq!(from_winget(&home), Some(newest));
        std::fs::remove_dir_all(home).expect("cleanup");
    }

    #[test]
    fn the_installed_card_is_tried_first_and_the_processor_last() {
        let encoders = |v| recipes_for(v).iter().map(|r| r.encoder).collect::<Vec<_>>();
        let id = "PCI\\VEN_10DE&DEV_2504&SUBSYS_00000000&REV_A1";
        assert_eq!(Vendor::from_device_id(id), Vendor::Nvidia);
        assert_eq!(encoders(Vendor::Nvidia)[0], "h264_nvenc");
        let amd = Vendor::from_device_id("PCI\\VEN_1002&DEV_73DF");
        assert_eq!(encoders(amd)[..3], ["h264_amf", "h264_amf", "h264_nvenc"]);
        assert_eq!(encoders(Vendor::Intel)[0], "h264_qsv");
        for vendor in [Vendor::Nvidia, Vendor::Amd, Vendor::Intel, Vendor::Other] {
            let all = recipes_for(vendor);
            assert_eq!(all.len(), RECIPES.len());
            let first_cpu = all.iter().position(|r| !r.on_gpu).expect("fallback");
            assert!(all[first_cpu..].iter().all(|r| !r.on_gpu), "{vendor:?}");
        }
    }

    /// Stands in for ffmpeg: ignores its arguments and runs `script`.
    #[cfg(unix)]
    fn fake_ffmpeg(name: &str, script: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("sr-{name}-{}", std::process::id()));
        // A shell writes the file. If it were open in here, a program that another
        // test starts at that moment would inherit it, and Linux does not run a
        // file that is still open for writing ("Text file busy").
        let written = Command::new("sh")
            .args(["-c", r#"printf '%s\n' "$1" > "$0" && chmod 755 "$0""#])
            .arg(&path)
            .arg(format!("#!/bin/sh\n{script}"))
            .status()
            .expect("run sh");
        assert!(written.success(), "write script");
        path
    }

    #[cfg(unix)]
    struct Collect(std::sync::mpsc::Sender<u32>);

    #[cfg(unix)]
    impl VideoLink for Collect {
        fn send_frame(&mut self, frame: &EncodedFrame) -> Result<()> {
            let _ = self.0.send(frame.frame_id);
            Ok(())
        }
        fn poll(&mut self, _now_us: u64) {}
    }

    #[cfg(unix)]
    #[test]
    fn older_bundles_negotiate_each_codec_and_retry_continuous_capture() {
        // Both change-only inputs pass the capture probe but fail on encode.
        // H.264 accepts still, HEVC only plain CQ and AV1 all motion options.
        let fake = fake_ffmpeg(
            "compat",
            r#"
            case "$*" in
                *"-force_key_frames"*) exit 1 ;;
                *"-c:v "*) ;;
                *) exit 0 ;;
            esac
            case "$*" in
                *move_pace*|*h264_nvenc*move_cq*) exit 1 ;; # an old binary can fail silently
                *gfxcapture*|*dup_frames=0*|*hevc_nvenc*still_cq*)
                    echo "unsupported arguments" >&2
                    exit 1 ;;
            esac
        "#,
        );
        let dir = fake.with_extension("bundle");
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join(OURS);
        std::fs::rename(fake, &program).unwrap();
        let setup = detect(&program, Vendor::Nvidia, 0).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        let h264 = setup.trial(Codec::H264, 0, None);
        assert_eq!(h264.display, None);
        assert!(h264.limits);
        let args = h264.args.join(" ");
        assert!(args.contains("ddagrab") && !args.contains("dup_frames"));
        assert!(args.contains("-still_cq") && !args.contains("-move_cq"));
        let hevc = setup.trial(Codec::Hevc, 0, None);
        assert!(!hevc.limits);
        assert!(hevc.args.join(" ").contains("-cq 29 -b:v 0 -maxrate"));
        let av1 = setup.trial(Codec::Av1, 0, None);
        let motion = "-move_cq 37 -move_period 12 -move_weak 7 -move_edge 6 ";
        assert!(av1.limits && av1.levels.is_none() && av1.args.join(" ").contains(motion));
    }

    #[cfg(unix)]
    fn ffmpeg(program: &Path, args: &str, keyframes: bool) -> Ffmpeg {
        Ffmpeg {
            program: program.to_path_buf(),
            args: args.split_whitespace().map(String::from).collect(),
            keyframes,
            limits: false,
            levels: None,
            urgent: false,
            display: None,
        }
    }

    /// With the real ffmpeg, where there is one.
    #[cfg(unix)]
    #[test]
    fn a_real_ffmpeg_makes_keyframes_on_request() {
        let Some(program) = installed() else {
            return;
        };
        let args = |force: &str| {
            format!(
                "-re -f lavfi -i testsrc2=rate=60:size=320x240 -vf setpts=PTS -c:v libx264 \
                 -preset ultrafast -tune zerolatency -forced-idr 1 {force} \
                 -bf 0 -fps_mode passthrough -g 600"
            )
        };
        let able = Ffmpeg::from_args(program.clone(), &args(KEYFRAME_AT_JUMP));
        assert!(able.keyframes && !able.limits);
        assert!(obeys(&able));
        assert!(!Ffmpeg::from_args(program.clone(), &args("")).keyframes);
        assert!(!obeys(&ffmpeg(&program, &args(""), true)));
    }

    #[cfg(unix)]
    #[test]
    fn a_stream_that_breaks_off_is_started_again() {
        // One FLV header and one P frame per run, then the program ends.
        let script = "printf 'FLV\\001\\001\\000\\000\\000\\011\\000\\000\\000\\000'\n\
                      printf '\\011\\000\\000\\012\\000\\000\\000\\000\\000\\000\\000'\n\
                      printf '\\047\\001\\000\\000\\000\\000\\000\\000\\001\\101'\n\
                      printf '\\000\\000\\000\\025'";
        let program = fake_ffmpeg("restart", script);
        let (tx, frames) = std::sync::mpsc::channel();
        let (err_tx, errors) = std::sync::mpsc::sync_channel(4);
        let level = Level::default();
        let ffmpeg = ffmpeg(&program, "", false);
        let stream = FfmpegStream::spawn(&ffmpeg, 0, level, Collect(tx), err_tx).expect("spawn");
        for id in 0..3 {
            let got = frames.recv_timeout(Duration::from_secs(10));
            assert_eq!(got, Ok(id), "frame ids go on across restarts");
        }
        let start = Instant::now();
        drop(stream);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(errors.try_recv().is_err(), "a restart is no error");
        let _ = std::fs::remove_file(program);
    }

    #[cfg(unix)]
    #[test]
    fn a_limit_and_a_level_apply_at_once_and_after_a_restart() {
        // One P frame, then a line from the host, then the program ends.
        let script = "echo \"$*\" | grep -o 'value=[0-9/]*' >> \"$0.heard\"
                      printf 'FLV\\001\\001\\000\\000\\000\\011\\000\\000\\000\\000'\n\
                      printf '\\011\\000\\000\\012\\000\\000\\000\\000\\000\\000\\000'\n\
                      printf '\\047\\001\\000\\000\\000\\000\\000\\000\\001\\101'\n\
                      printf '\\000\\000\\000\\025'\n\
                      if read -r line; then printf '%s\\n' \"$line\" >> \"$0.heard\"; fi";
        let program = fake_ffmpeg("limit", script);
        let heard = PathBuf::from(format!("{}.heard", program.display()));
        let names = ["7/1", "7/2", "7/3", "4/30", "5/20"].map(String::from);
        for (levels, expected) in [
            (None, ["4000", "3000", "3000"]),
            (Some(names), ["4000/7/2", "3000/5/20", "3000/5/20"]),
        ] {
            let mut able = Ffmpeg {
                limits: true,
                levels,
                ..ffmpeg(&program, "", false)
            };
            able.args.push(format!("-vf {LIMIT_FILTER}"));
            let (tx, frames) = std::sync::mpsc::channel();
            let (err_tx, _errors) = std::sync::mpsc::sync_channel(4);
            let level = Level::Balanced;
            let stream =
                FfmpegStream::spawn(&able, 4_000, level, Collect(tx), err_tx).expect("spawn");
            frames
                .recv_timeout(Duration::from_secs(10))
                .expect("a frame");
            assert!(stream.takes_limits());
            assert_eq!(stream.takes_levels(), able.levels.is_some());
            stream.steer(4_000, level);
            stream.steer(3_000, Level::Extreme);
            frames
                .recv_timeout(Duration::from_secs(10))
                .expect("a frame of the next run");
            drop(stream);
            let all = std::fs::read_to_string(&heard).expect("commands");
            let [first, then, again] = expected;
            let expected = format!("value={first}\ncmetadata -1 value {then}\nvalue={again}\n");
            assert_eq!(all, expected);
            let _ = std::fs::remove_file(&heard);
        }

        // Any other program goes its own way.
        let (tx, _frames) = std::sync::mpsc::channel();
        let (err_tx, _errors) = std::sync::mpsc::sync_channel(4);
        let other = ffmpeg(&program, "", false);
        let stream =
            FfmpegStream::spawn(&other, 0, Level::Ultra, Collect(tx), err_tx).expect("spawn");
        assert!(!stream.takes_limits() && !stream.takes_levels());
        stream.steer(3_000, Level::Extreme);
        assert!(!heard.exists() || !std::fs::read_to_string(&heard).unwrap().contains("3000"));
        let _ = std::fs::remove_file(heard);
        let _ = std::fs::remove_file(program);
    }

    #[cfg(unix)]
    #[test]
    fn a_stalled_probe_is_distinct_from_unsupported_arguments() {
        let program = fake_ffmpeg("stalled", "echo 'starting' >&2; exec sleep 5");
        let trial = ffmpeg(&program, "", false);
        assert_eq!(
            try_args_within(&trial, Duration::from_millis(100)).unwrap(),
            Probe::TimedOut
        );
        let _ = std::fs::remove_file(program);
    }

    #[cfg(unix)]
    #[test]
    fn a_stream_that_never_worked_is_an_error() {
        let program = fake_ffmpeg("broken", "echo 'driver too old' >&2; exit 1");
        assert_eq!(
            try_args(&ffmpeg(&program, "", false)).expect("runs"),
            Probe::Rejected("driver too old".to_string())
        );
        let (tx, _frames) = std::sync::mpsc::channel();
        let (err_tx, errors) = std::sync::mpsc::sync_channel(4);
        let other = ffmpeg(&program, "", false);
        let level = Level::default();
        let _stream = FfmpegStream::spawn(&other, 0, level, Collect(tx), err_tx).expect("spawn");
        assert!(errors.recv_timeout(Duration::from_secs(10)).is_ok());
        let _ = std::fs::remove_file(program);
    }
}
