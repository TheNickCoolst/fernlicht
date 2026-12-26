//! SuperRemote wire protocol (sr-proto).
//!
//! Hand-written little-endian encode/decode. No serde. No per-message heap
//! allocation on decode (payloads are borrowed).
//!
//! ## Layout
//!
//! * [`header`] — fixed 16-byte common header.
//! * [`packet`] — top-level packet parse/encode.
//! * [`video`]  — video fragment.
//! * [`audio`]  — audio packet.
//! * [`cursor`] — cursor position and shape (+ RLE).
//! * [`input`]  — input event batches.
//! * [`control`]— reliable control messages.
//! * [`feedback`]— receiver report (TWCC-like).
//! * [`nack`]   — NACK.
//! * [`ping`]   — ping/pong.
//! * [`ack`]    — control-channel ack.
//! * [`wire`]   — low-level readers/writers.
//! * [`error`]  — error type.
//! * [`pool`]   — reusable buffer pool (no hot-path allocation).
//! * [`fragment`]— zero-alloc fragmenter and bounded reassembler.
//! * [`budget`] — steady-state memory budget constants.
//!
//! ## Resource rules (hot path)
//!
//! * Decode returns borrowed slices (`&[u8]`, `&str` where valid). No `Vec`
//!   is built except for variable-length collections that the caller owns
//!   (e.g. input batches, feedback statuses).
//! * Encode writes into caller-provided `&mut [u8]` and returns bytes written.
//! * No `format!`/`String` on encode/decode paths (only on error creation).

#![forbid(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

/// ack
pub mod ack;
/// audio
pub mod audio;
/// budget
pub mod budget;
/// control
pub mod control;
/// cursor
pub mod cursor;
/// error
pub mod error;
/// feedback
pub mod feedback;
/// fragment
pub mod fragment;
/// header
pub mod header;
/// input
pub mod input;
/// nack
pub mod nack;
/// packet
pub mod packet;
/// ping
pub mod ping;
/// pool
pub mod pool;
/// rumble
pub mod rumble;
/// video
pub mod video;
/// wire
pub mod wire;

pub use error::{Error, Result};
pub use header::{
    Header, PacketType, FLAG_FEC_PARITY, FLAG_KEYFRAME, FLAG_LAST_FRAGMENT, FLAG_PADDING,
    FLAG_RETRANSMIT, PROTOCOL_VERSION,
};
pub use packet::Packet;
pub use sr_core::InputEvent;

/// Default MTU payload budget (bytes, total datagram).
pub const DEFAULT_MTU: usize = 1200;
/// AEAD tag overhead reserved (bytes), agreed with sr-crypto.
pub const AEAD_TAG_LEN: usize = 16;
/// AEAD counter prefix overhead reserved (bytes), agreed with sr-crypto.
pub const AEAD_COUNTER_LEN: usize = 8;
/// Total AEAD overhead per datagram (tag + counter).
pub const AEAD_OVERHEAD: usize = AEAD_TAG_LEN + AEAD_COUNTER_LEN;
/// Max video fragment payload at default MTU.
pub const DEFAULT_MAX_FRAGMENT_PAYLOAD: usize =
    DEFAULT_MTU - Header::SIZE - video::VideoFragment::HEADER_SIZE - AEAD_OVERHEAD;
/// Maximum input events per batch.
pub const MAX_INPUT_EVENTS: usize = 64;
/// Maximum redundant input batches carried in one packet.
pub const MAX_INPUT_REDUNDANCY: usize = 5;
/// Max display name bytes.
pub const MAX_DISPLAY_NAME: usize = 128;
/// Max clipboard bytes.
pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;
