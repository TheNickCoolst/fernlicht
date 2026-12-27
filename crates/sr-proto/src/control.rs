//! Control messages (reliable, ordered).

use sr_core::{Codec, Level};

use crate::error::{Error, Result};
use crate::wire::{Reader, Writer};

// Control message subtype tags.
const CTRL_HELLO: u8 = 1;
const CTRL_CAPABILITIES: u8 = 2;
const CTRL_STREAM_START: u8 = 3;
const CTRL_STREAM_STOP: u8 = 4;
const CTRL_KEYFRAME_REQUEST: u8 = 5;
const CTRL_FRAME_LOST: u8 = 6;
const CTRL_CLIPBOARD: u8 = 7;
const CTRL_DISPLAY_LIST: u8 = 8;
const CTRL_SELECT_DISPLAY: u8 = 9;
const CTRL_GOODBYE: u8 = 10;
const CTRL_DAMAGE: u8 = 11;
const CTRL_NETWORK: u8 = 12;
const CTRL_POINTER: u8 = 13;
const CTRL_POINTER_SHAPE: u8 = 14;
const CTRL_THRIFT: u8 = 15;

/// Capability flags / codecs bitmask.
#[derive(Debug, Clone, PartialEq, Eq)]
/// Capabilities
pub struct Capabilities {
    /// Bitmask of supported codecs: bit0=H264, bit1=HEVC, bit2=AV1.
    pub codecs: u8,
    /// Maximum width.
    pub max_width: u16,
    /// Maximum height.
    pub max_height: u16,
    /// Maximum fps.
    pub max_fps: u8,
    /// HDR supported.
    pub hdr: bool,
    /// Audio supported.
    pub audio: bool,
    /// Feature flags.
    pub features: u32,
}

impl Capabilities {
    /// from_codecs
    pub fn from_codecs(
        codecs: &[Codec],
        max_w: u16,
        max_h: u16,
        max_fps: u8,
        hdr: bool,
        audio: bool,
    ) -> Self {
        let mut mask = 0u8;
        for c in codecs {
            match c {
                Codec::H264 => mask |= 1,
                Codec::Hevc => mask |= 2,
                Codec::Av1 => mask |= 4,
            }
        }
        Capabilities {
            codecs: mask,
            max_width: max_w,
            max_height: max_h,
            max_fps,
            hdr,
            audio,
            features: 0,
        }
    }

    /// codecs_list
    pub fn codecs_list(&self) -> Vec<Codec> {
        let mut v = Vec::new();
        if self.codecs & 1 != 0 {
            v.push(Codec::H264);
        }
        if self.codecs & 2 != 0 {
            v.push(Codec::Hevc);
        }
        if self.codecs & 4 != 0 {
            v.push(Codec::Av1);
        }
        v
    }

    /// encode
    pub fn encode(&self, w: &mut Writer<'_>) -> Result<()> {
        w.u8(self.codecs)?;
        w.u16(self.max_width)?;
        w.u16(self.max_height)?;
        w.u8(self.max_fps)?;
        w.u8(if self.hdr { 1 } else { 0 })?;
        w.u8(if self.audio { 1 } else { 0 })?;
        w.u32(self.features)?;
        Ok(())
    }

    /// decode
    pub fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Capabilities {
            codecs: r.u8()?,
            max_width: r.u16()?,
            max_height: r.u16()?,
            max_fps: r.u8()?,
            hdr: r.u8()? != 0,
            audio: r.u8()? != 0,
            features: r.u32()?,
        })
    }
}

/// Stream configuration chosen after negotiation.
#[derive(Debug, Clone, PartialEq, Eq)]
/// StreamConfig
pub struct StreamConfig {
    /// Codec index: 0=H264,1=HEVC,2=AV1.
    pub codec: u8,
    /// width
    pub width: u16,
    /// height
    pub height: u16,
    /// fps
    pub fps: u8,
    /// bitrate_kbps
    pub bitrate_kbps: u32,
    /// Who draws the mouse pointer: 0 the host, into the picture, or
    /// [`POINTER_APART`].
    pub cursor_mode: u8,
    /// audio
    pub audio: bool,
    /// display_id
    pub display_id: u8,
}

/// The client draws the pointer itself, so that it follows the mouse at once. The
/// host leaves it out of the picture and says with [`Pointer`] what it looks like.
pub const POINTER_APART: u8 = 1;

impl StreamConfig {
    /// encode
    pub fn encode(&self, w: &mut Writer<'_>) -> Result<()> {
        w.u8(self.codec)?;
        w.u16(self.width)?;
        w.u16(self.height)?;
        w.u8(self.fps)?;
        w.u32(self.bitrate_kbps)?;
        w.u8(self.cursor_mode)?;
        w.u8(if self.audio { 1 } else { 0 })?;
        w.u8(self.display_id)?;
        Ok(())
    }

    /// decode
    pub fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(StreamConfig {
            codec: r.u8()?,
            width: r.u16()?,
            height: r.u16()?,
            fps: r.u8()?,
            bitrate_kbps: r.u32()?,
            cursor_mode: r.u8()?,
            audio: r.u8()? != 0,
            display_id: r.u8()?,
        })
    }
}

/// Display info entry.
#[derive(Debug, Clone, PartialEq, Eq)]
/// DisplayInfo
pub struct DisplayInfo {
    /// id
    pub id: u8,
    /// width
    pub width: u16,
    /// height
    pub height: u16,
    /// primary
    pub primary: bool,
    /// name
    pub name: String,
}

impl DisplayInfo {
    /// encode
    pub fn encode(&self, w: &mut Writer<'_>) -> Result<()> {
        if self.name.len() > crate::MAX_DISPLAY_NAME {
            return Err(Error::TooLarge(self.name.len()));
        }
        w.u8(self.id)?;
        w.u16(self.width)?;
        w.u16(self.height)?;
        w.u8(if self.primary { 1 } else { 0 })?;
        w.u8(self.name.len() as u8)?;
        w.str_raw(&self.name)?;
        Ok(())
    }

    /// decode
    pub fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let id = r.u8()?;
        let width = r.u16()?;
        let height = r.u16()?;
        let primary = r.u8()? != 0;
        let n = r.u8()? as usize;
        if n > crate::MAX_DISPLAY_NAME {
            return Err(Error::TooLarge(n));
        }
        let bytes = r.bytes(n)?;
        let name = std::str::from_utf8(bytes)
            .map_err(|_| Error::InvalidUtf8)?
            .to_string();
        Ok(DisplayInfo {
            id,
            width,
            height,
            primary,
            name,
        })
    }
}

/// Why a host stops streaming: nothing special.
pub const STOP_PLAIN: u8 = 0;
/// Why a host stops streaming: another client has asked for it, and it goes on with that.
pub const STOP_TAKEN_OVER: u8 = 1;

/// Control message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlMessage {
    /// Version negotiation hello.
    Hello {
        /// Minimum supported version.
        min_version: u16,
        /// Maximum supported version.
        max_version: u16,
        /// Random nonce.
        nonce: u32,
    },
    /// Capability advertisement.
    Capabilities(Capabilities),
    /// Start streaming with the chosen config.
    StreamStart(StreamConfig),
    /// Stop streaming.
    StreamStop {
        /// Stop reason code, see [`STOP_PLAIN`].
        reason: u8,
    },
    /// Request a keyframe.
    KeyframeRequest {
        /// Stream id.
        stream_id: u8,
    },
    /// Report a lost frame range for reference invalidation.
    FrameLost {
        /// First lost frame id.
        first_frame: u32,
        /// Last lost frame id (inclusive).
        last_frame: u32,
    },
    /// Clipboard text.
    Clipboard {
        /// UTF-8 text.
        text: String,
    },
    /// Available displays.
    DisplayList {
        /// Display entries.
        displays: Vec<DisplayInfo>,
    },
    /// Select a display.
    SelectDisplay {
        /// Display id.
        display_id: u8,
    },
    /// Goodbye.
    Goodbye {
        /// Goodbye reason code.
        reason: u8,
    },
    /// Damage rectangles for a frame (partial update).
    Damage {
        /// Frame id the damage applies to.
        frame_id: u32,
        /// Damaged rectangles (normalized or pixel coords, caller-defined).
        rects: Vec<Rect>,
    },
    /// What the client sees of the network. Hosts that do not know this message
    /// ignore it.
    Network(Network),
    /// The mouse pointer has changed. Only with [`POINTER_APART`].
    Pointer(Pointer),
    /// What a pointer looks like that a [`Pointer`] is about to name.
    PointerShape(PointerShape),
    /// How much data the video may take, or does. Whoever does not know this
    /// message ignores it.
    Thrift(Thrift),
}

/// The host's mouse pointer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pointer {
    /// Counts up, because messages may overtake each other.
    pub number: u32,
    /// Which [`PointerShape`] it has; 0 while it is hidden.
    pub shape: u32,
    /// Where it is in the picture (0..=65535), unless that is where the client
    /// has put it.
    pub at: Option<(u16, u16)>,
    /// The size of the display it is on: a shape has so many of its pixels.
    pub display: (u16, u16),
}

/// What a pointer looks like, or a part of that if it does not fit into one
/// message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointerShape {
    /// Its name in [`Pointer`]. Never 0, and never given to another one.
    pub shape: u32,
    /// Size in pixels, at most [`MAX_POINTER_SIDE`] each.
    pub width: u16,
    /// See `width`.
    pub height: u16,
    /// The pixel that points at something.
    pub hot_x: u16,
    /// See `hot_x`.
    pub hot_y: u16,
    /// Which part this is, counted from 0.
    pub part: u16,
    /// How many there are.
    pub parts: u16,
    /// The parts in a row are what [`crate::cursor::pack_pixels`] made.
    pub data: Vec<u8>,
}

/// Longest side of a [`PointerShape`].
pub const MAX_POINTER_SIDE: u16 = 256;
/// Most data of a [`PointerShape`], so that it fits into a datagram.
pub const MAX_POINTER_PART: usize = 1000;
/// More parts than any shape has, even where datagrams are small.
const MAX_POINTER_PARTS: u16 = 700;

impl PointerShape {
    fn is_valid(&self) -> bool {
        let side = |v| (1..=MAX_POINTER_SIDE).contains(&v);
        self.shape != 0
            && side(self.width)
            && side(self.height)
            && self.hot_x < self.width
            && self.hot_y < self.height
            && self.parts <= MAX_POINTER_PARTS
            && self.part < self.parts
            && self.data.len() <= MAX_POINTER_PART
    }
}

/// What the receiving side of the video knows about the way there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Network {
    /// Counts up, because messages may overtake each other.
    pub number: u16,
    /// The most video that gets through in time, in kbit/s. Zero means that no
    /// limit is known.
    pub limit_kbps: u32,
    /// Of a thousand packets, so many get lost and should be made up for with
    /// parity. 0 if there are few, or if asking for them again is quick enough.
    pub loss_permille: u16,
}

/// How much data the video may take. A host answers with what it does, and again
/// whenever that changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Thrift {
    /// Counts up, because messages may overtake each other.
    pub number: u16,
    /// From a client: the level it wants. From a host: the one it is at.
    pub level: Level,
    /// From a client: `level` is only the best one, and the host finds out by
    /// itself what the network carries. From a host: that is how it chose `level`.
    pub automatic: bool,
}

/// A damage rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    /// X origin.
    pub x: u16,
    /// Y origin.
    pub y: u16,
    /// Width.
    pub width: u16,
    /// Height.
    pub height: u16,
}

impl ControlMessage {
    /// Encode into `buf`. Returns bytes written.
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize> {
        let mut w = Writer::new(buf);
        match self {
            ControlMessage::Hello {
                min_version,
                max_version,
                nonce,
            } => {
                w.u8(CTRL_HELLO)?;
                w.u16(*min_version)?;
                w.u16(*max_version)?;
                w.u32(*nonce)?;
            }
            ControlMessage::Capabilities(c) => {
                w.u8(CTRL_CAPABILITIES)?;
                c.encode(&mut w)?;
            }
            ControlMessage::StreamStart(cfg) => {
                w.u8(CTRL_STREAM_START)?;
                cfg.encode(&mut w)?;
            }
            ControlMessage::StreamStop { reason } => {
                w.u8(CTRL_STREAM_STOP)?;
                w.u8(*reason)?;
            }
            ControlMessage::KeyframeRequest { stream_id } => {
                w.u8(CTRL_KEYFRAME_REQUEST)?;
                w.u8(*stream_id)?;
            }
            ControlMessage::FrameLost {
                first_frame,
                last_frame,
            } => {
                w.u8(CTRL_FRAME_LOST)?;
                w.u32(*first_frame)?;
                w.u32(*last_frame)?;
            }
            ControlMessage::Clipboard { text } => {
                if text.len() > crate::MAX_CLIPBOARD_BYTES {
                    return Err(Error::TooLarge(text.len()));
                }
                if text.len() > u32::MAX as usize {
                    return Err(Error::TooLarge(text.len()));
                }
                w.u8(CTRL_CLIPBOARD)?;
                w.u32(text.len() as u32)?;
                w.str_raw(text)?;
            }
            ControlMessage::DisplayList { displays } => {
                if displays.len() > u8::MAX as usize {
                    return Err(Error::TooLarge(displays.len()));
                }
                w.u8(CTRL_DISPLAY_LIST)?;
                w.u8(displays.len() as u8)?;
                for d in displays {
                    d.encode(&mut w)?;
                }
            }
            ControlMessage::SelectDisplay { display_id } => {
                w.u8(CTRL_SELECT_DISPLAY)?;
                w.u8(*display_id)?;
            }
            ControlMessage::Goodbye { reason } => {
                w.u8(CTRL_GOODBYE)?;
                w.u8(*reason)?;
            }
            ControlMessage::Damage { frame_id, rects } => {
                if rects.len() > u8::MAX as usize {
                    return Err(Error::TooLarge(rects.len()));
                }
                w.u8(CTRL_DAMAGE)?;
                w.u32(*frame_id)?;
                w.u8(rects.len() as u8)?;
                for r in rects {
                    w.u16(r.x)?;
                    w.u16(r.y)?;
                    w.u16(r.width)?;
                    w.u16(r.height)?;
                }
            }
            ControlMessage::Network(n) => {
                w.u8(CTRL_NETWORK)?;
                w.u16(n.number)?;
                w.u32(n.limit_kbps)?;
                w.u16(n.loss_permille)?;
            }
            ControlMessage::Pointer(p) => {
                w.u8(CTRL_POINTER)?;
                w.u32(p.number)?;
                w.u32(p.shape)?;
                w.u16(p.display.0)?;
                w.u16(p.display.1)?;
                w.u8(p.at.is_some().into())?;
                if let Some((x, y)) = p.at {
                    w.u16(x)?;
                    w.u16(y)?;
                }
            }
            ControlMessage::PointerShape(s) => {
                if !s.is_valid() {
                    return Err(Error::InvalidValue("pointer shape"));
                }
                w.u8(CTRL_POINTER_SHAPE)?;
                w.u32(s.shape)?;
                for v in [s.width, s.height, s.hot_x, s.hot_y, s.part, s.parts] {
                    w.u16(v)?;
                }
                w.slice(&s.data)?;
            }
            ControlMessage::Thrift(t) => {
                w.u8(CTRL_THRIFT)?;
                w.u16(t.number)?;
                w.u8(t.level as u8)?;
                w.u8(t.automatic.into())?;
            }
        }
        Ok(w.finish())
    }

    /// Decode from payload bytes.
    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let tag = r.u8()?;
        let msg = match tag {
            CTRL_HELLO => {
                let min_version = r.u16()?;
                let max_version = r.u16()?;
                let nonce = r.u32()?;
                ControlMessage::Hello {
                    min_version,
                    max_version,
                    nonce,
                }
            }
            CTRL_CAPABILITIES => {
                let c = Capabilities::decode(&mut r)?;
                ControlMessage::Capabilities(c)
            }
            CTRL_STREAM_START => {
                let cfg = StreamConfig::decode(&mut r)?;
                ControlMessage::StreamStart(cfg)
            }
            CTRL_STREAM_STOP => {
                let reason = r.u8()?;
                ControlMessage::StreamStop { reason }
            }
            CTRL_KEYFRAME_REQUEST => {
                let stream_id = r.u8()?;
                ControlMessage::KeyframeRequest { stream_id }
            }
            CTRL_FRAME_LOST => {
                let first_frame = r.u32()?;
                let last_frame = r.u32()?;
                ControlMessage::FrameLost {
                    first_frame,
                    last_frame,
                }
            }
            CTRL_CLIPBOARD => {
                let len = r.u32()? as usize;
                if len > crate::MAX_CLIPBOARD_BYTES {
                    return Err(Error::TooLarge(len));
                }
                if len > r.remaining() {
                    return Err(Error::TooLarge(len));
                }
                let bytes = r.bytes(len)?;
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| Error::InvalidUtf8)?
                    .to_string();
                ControlMessage::Clipboard { text }
            }
            CTRL_DISPLAY_LIST => {
                let count = r.u8()? as usize;
                let mut displays = Vec::with_capacity(count);
                for _ in 0..count {
                    displays.push(DisplayInfo::decode(&mut r)?);
                }
                ControlMessage::DisplayList { displays }
            }
            CTRL_SELECT_DISPLAY => {
                let display_id = r.u8()?;
                ControlMessage::SelectDisplay { display_id }
            }
            CTRL_GOODBYE => {
                let reason = r.u8()?;
                ControlMessage::Goodbye { reason }
            }
            CTRL_DAMAGE => {
                let frame_id = r.u32()?;
                let count = r.u8()? as usize;
                let mut rects = Vec::with_capacity(count);
                for _ in 0..count {
                    rects.push(Rect {
                        x: r.u16()?,
                        y: r.u16()?,
                        width: r.u16()?,
                        height: r.u16()?,
                    });
                }
                ControlMessage::Damage { frame_id, rects }
            }
            CTRL_NETWORK => ControlMessage::Network(Network {
                number: r.u16()?,
                limit_kbps: r.u32()?,
                loss_permille: r.u16()?,
            }),
            CTRL_POINTER => ControlMessage::Pointer(Pointer {
                number: r.u32()?,
                shape: r.u32()?,
                display: (r.u16()?, r.u16()?),
                at: match r.u8()? {
                    0 => None,
                    _ => Some((r.u16()?, r.u16()?)),
                },
            }),
            CTRL_POINTER_SHAPE => {
                let shape = PointerShape {
                    shape: r.u32()?,
                    width: r.u16()?,
                    height: r.u16()?,
                    hot_x: r.u16()?,
                    hot_y: r.u16()?,
                    part: r.u16()?,
                    parts: r.u16()?,
                    data: r.bytes(r.remaining())?.to_vec(),
                };
                if !shape.is_valid() {
                    return Err(Error::InvalidValue("pointer shape"));
                }
                ControlMessage::PointerShape(shape)
            }
            CTRL_THRIFT => ControlMessage::Thrift(Thrift {
                number: r.u16()?,
                level: Level::from_number(r.u8()?).ok_or(Error::InvalidValue("level"))?,
                automatic: r.u8()? != 0,
            }),
            _ => return Err(Error::UnknownControl(tag)),
        };
        r.finish()?;
        Ok(msg)
    }
}
