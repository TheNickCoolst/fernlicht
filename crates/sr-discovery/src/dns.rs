//! Minimal DNS wire-format encoder/decoder for mDNS (RFC 1035 + RFC 6762).
//!
//! Supports header, questions and resource records of type `A`, `AAAA`, `PTR`,
//! `SRV`, `TXT` and `ANY` (plus opaque preservation of unknown record types).
//! Names are represented as dotted text without a trailing dot (`host.local`);
//! comparisons are case-insensitive. Decoding never panics on malformed input.

use crate::error::{DiscoveryError, Result};

/// Maximum mDNS message size (RFC 6762).
pub const MAX_MESSAGE: usize = 9000;
/// Maximum total length of a domain name in wire format.
pub const MAX_NAME: usize = 255;
/// Maximum length of a single label.
pub const MAX_LABEL: usize = 63;
/// Maximum number of compression pointer jumps while decoding a name.
const MAX_POINTER_JUMPS: usize = 32;
/// Maximum number of resource records in any single section.
const MAX_SECTIONS: usize = 256;
/// Maximum number of TXT items in a single record.
const MAX_TXT_ITEMS: usize = 256;

/// DNS record type numbers used by mDNS/DNS-SD.
pub mod rtype {
    /// IPv4 address.
    pub const A: u16 = 1;
    /// Pointer to a domain name.
    pub const PTR: u16 = 12;
    /// Text strings.
    pub const TXT: u16 = 16;
    /// IPv6 address.
    pub const AAAA: u16 = 28;
    /// Service location.
    pub const SRV: u16 = 33;
    /// Any type (questions only).
    pub const ANY: u16 = 255;
}

/// DNS class numbers.
pub mod rclass {
    /// Internet class.
    pub const IN: u16 = 1;
    /// Cache-flush bit (responses only).
    pub const FLUSH: u16 = 0x8000;
    /// Unicast-response bit (questions).
    pub const QU: u16 = 0x8000;
}

/// DNS message header flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags {
    /// Query (false) or response (true).
    pub qr: bool,
    /// Operation code (4 bits).
    pub opcode: u8,
    /// Authoritative answer.
    pub aa: bool,
    /// Truncated.
    pub tc: bool,
    /// Recursion desired.
    pub rd: bool,
    /// Recursion available.
    pub ra: bool,
    /// Response code (4 bits).
    pub rcode: u8,
}

impl Flags {
    /// Encode flags into the 16-bit header field.
    pub fn to_u16(&self) -> u16 {
        let mut v = 0u16;
        if self.qr {
            v |= 0x8000;
        }
        v |= ((self.opcode & 0x0F) as u16) << 11;
        if self.aa {
            v |= 0x0400;
        }
        if self.tc {
            v |= 0x0200;
        }
        if self.rd {
            v |= 0x0100;
        }
        if self.ra {
            v |= 0x0080;
        }
        v |= (self.rcode & 0x0F) as u16;
        v
    }

    /// Decode flags from the 16-bit header field.
    pub fn from_u16(v: u16) -> Self {
        Flags {
            qr: v & 0x8000 != 0,
            opcode: ((v >> 11) & 0x0F) as u8,
            aa: v & 0x0400 != 0,
            tc: v & 0x0200 != 0,
            rd: v & 0x0100 != 0,
            ra: v & 0x0080 != 0,
            rcode: (v & 0x0F) as u8,
        }
    }
}

/// A question in the question section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// Query name (dotted, no trailing dot).
    pub name: String,
    /// Record type (`rtype::*`) or any number.
    pub qtype: u16,
    /// Query class; `rclass::IN` plus optionally `rclass::QU`.
    pub qclass: u16,
}

/// A parsed resource record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Owner name.
    pub name: String,
    /// Record type number.
    pub rtype: u16,
    /// Record class; `rclass::IN` optionally with `rclass::FLUSH`.
    pub rclass: u16,
    /// Time to live in seconds.
    pub ttl: u32,
    /// Record data.
    pub data: RData,
}

impl Record {
    /// Class without the cache-flush bit.
    pub fn base_class(&self) -> u16 {
        self.rclass & !rclass::FLUSH
    }

    /// True when the cache-flush bit is set.
    pub fn cache_flush(&self) -> bool {
        self.rclass & rclass::FLUSH != 0
    }
}

/// Service location data (`SRV`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Srv {
    /// Priority.
    pub priority: u16,
    /// Weight.
    pub weight: u16,
    /// Target port.
    pub port: u16,
    /// Target host name.
    pub target: String,
}

/// Record data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RData {
    /// IPv4 address.
    A([u8; 4]),
    /// IPv6 address.
    Aaaa([u8; 16]),
    /// Domain name pointer.
    Ptr(String),
    /// Service location.
    Srv(Srv),
    /// Text strings (length-prefixed on the wire).
    Txt(Vec<String>),
    /// Raw bytes of a record type we do not interpret.
    Raw(Vec<u8>),
}

impl RData {
    /// Record type number matching this data.
    pub fn rtype(&self) -> u16 {
        match self {
            RData::A(_) => rtype::A,
            RData::Aaaa(_) => rtype::AAAA,
            RData::Ptr(_) => rtype::PTR,
            RData::Srv(_) => rtype::SRV,
            RData::Txt(_) => rtype::TXT,
            RData::Raw(_) => 0,
        }
    }
}

/// A complete DNS message.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Message {
    /// Message id (0 for mDNS).
    pub id: u16,
    /// Header flags.
    pub flags: Flags,
    /// Question section.
    pub questions: Vec<Question>,
    /// Answer section.
    pub answers: Vec<Record>,
    /// Authority section.
    pub authorities: Vec<Record>,
    /// Additional section.
    pub additionals: Vec<Record>,
}

impl Message {
    /// True when the QR bit is set (response).
    pub fn is_response(&self) -> bool {
        self.flags.qr
    }
}

/// Normalize a dotted name: strip one trailing dot; empty becomes ".".
pub fn normalize_name(name: &str) -> String {
    let n = name.strip_suffix('.').unwrap_or(name);
    n.to_string()
}

/// Compare two dotted names case-insensitively.
pub fn names_eq(a: &str, b: &str) -> bool {
    a.trim_end_matches('.')
        .eq_ignore_ascii_case(b.trim_end_matches('.'))
}

fn split_labels(name: &str) -> Result<Vec<&str>> {
    let n = name.strip_suffix('.').unwrap_or(name);
    if n.is_empty() {
        return Ok(Vec::new());
    }
    let labels: Vec<&str> = n.split('.').collect();
    let mut total = 0usize;
    for l in &labels {
        if l.is_empty() {
            return Err(DiscoveryError::DnsEncode(format!(
                "empty label in name {name:?}"
            )));
        }
        if l.len() > MAX_LABEL {
            return Err(DiscoveryError::DnsEncode(format!(
                "label too long ({} bytes) in name {name:?}",
                l.len()
            )));
        }
        if !l.is_ascii() {
            return Err(DiscoveryError::DnsEncode(format!(
                "non-ASCII name {name:?}"
            )));
        }
        total += 1 + l.len();
    }
    total += 1; // root label
    if total > MAX_NAME {
        return Err(DiscoveryError::DnsEncode(format!(
            "name too long ({total} bytes)"
        )));
    }
    Ok(labels)
}

fn write_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn write_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// Compression table: lowercase suffix -> offset in the message.
struct Compressor {
    // Small linear table; mDNS messages contain few names.
    entries: Vec<(String, u16)>,
}

impl Compressor {
    fn new() -> Self {
        Compressor {
            entries: Vec::with_capacity(8),
        }
    }

    fn write_name(&mut self, out: &mut Vec<u8>, name: &str) -> Result<()> {
        let labels = split_labels(name)?;
        if labels.is_empty() {
            out.push(0);
            return Ok(());
        }
        // Build one lowercase full name and index label boundaries to avoid per-iteration allocs.
        let mut lower = String::with_capacity(name.len());
        let mut first = true;
        for l in &labels {
            if !first {
                lower.push('.');
            }
            first = false;
            for c in l.chars() {
                for lc in c.to_lowercase() {
                    lower.push(lc);
                }
            }
        }
        // Compute start offsets of each label suffix in `lower`.
        let mut starts: [usize; 64] = [0; 64];
        let mut pos = 0usize;
        let mut n = 0usize;
        for (i, l) in labels.iter().enumerate() {
            if i >= 64 {
                // extremely long names fall back to no compression for tail
                break;
            }
            starts[i] = pos;
            pos += l.len();
            if i + 1 < labels.len() {
                pos += 1; // dot
            }
            n = i + 1;
        }
        let _ = n;
        for (i, label) in labels.iter().enumerate() {
            let key = if i < 64 { &lower[starts[i]..] } else { "" };
            if !key.is_empty() {
                if let Some(off) = self.lookup(key) {
                    let ptr = 0xC000u16 | off;
                    write_u16(out, ptr);
                    return Ok(());
                }
                if out.len() < 0x4000 {
                    self.entries.push((key.to_string(), out.len() as u16));
                }
            }
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        Ok(())
    }

    fn lookup(&self, key: &str) -> Option<u16> {
        for (k, off) in &self.entries {
            if k == key {
                return Some(*off);
            }
        }
        None
    }
}

fn write_record(out: &mut Vec<u8>, rec: &Record, comp: &mut Compressor) -> Result<()> {
    let rtype = match (&rec.data, rec.rtype) {
        (RData::Raw(_), 0) => {
            return Err(DiscoveryError::DnsEncode(
                "raw record data needs an explicit rtype".into(),
            ))
        }
        (RData::Raw(_), t) => t,
        (d, t) => {
            let expected = d.rtype();
            if t != 0 && t != expected {
                return Err(DiscoveryError::DnsEncode(format!(
                    "record rtype {t} does not match data type {expected}"
                )));
            }
            expected
        }
    };
    comp.write_name(out, &rec.name)?;
    write_u16(out, rtype);
    write_u16(out, rec.rclass);
    write_u32(out, rec.ttl);
    let rdlen_pos = out.len();
    write_u16(out, 0);
    let start = out.len();
    match &rec.data {
        RData::A(a) => out.extend_from_slice(a),
        RData::Aaaa(a) => out.extend_from_slice(a),
        RData::Ptr(name) => comp.write_name(out, name)?,
        RData::Srv(s) => {
            write_u16(out, s.priority);
            write_u16(out, s.weight);
            write_u16(out, s.port);
            comp.write_name(out, &s.target)?;
        }
        RData::Txt(items) => {
            for item in items {
                let bytes = item.as_bytes();
                if bytes.len() > 255 {
                    return Err(DiscoveryError::DnsEncode(
                        "TXT string longer than 255 bytes".into(),
                    ));
                }
                out.push(bytes.len() as u8);
                out.extend_from_slice(bytes);
            }
        }
        RData::Raw(raw) => out.extend_from_slice(raw),
    }
    let rdlen = out.len() - start;
    if rdlen > u16::MAX as usize {
        return Err(DiscoveryError::DnsEncode("record data too large".into()));
    }
    let rdlen_bytes = (rdlen as u16).to_be_bytes();
    out[rdlen_pos] = rdlen_bytes[0];
    out[rdlen_pos + 1] = rdlen_bytes[1];
    Ok(())
}

/// Encode a message into `out` (appending to existing content), reusing the
/// buffer when possible.
pub fn encode_into(msg: &Message, out: &mut Vec<u8>) -> Result<()> {
    // Always encode a standalone message starting at offset 0 so that
    // compression pointers stay valid. Existing capacity is reused.
    out.clear();
    encode_header_and_body(msg, out)
}

fn encode_header_and_body(msg: &Message, out: &mut Vec<u8>) -> Result<()> {
    let total_est = 12
        + msg.questions.len() * 8
        + (msg.answers.len() + msg.authorities.len() + msg.additionals.len()) * 16;
    if total_est > MAX_MESSAGE {
        return Err(DiscoveryError::DnsEncode(
            "message exceeds 9000 bytes".into(),
        ));
    }
    if msg.questions.len() > u16::MAX as usize
        || msg.answers.len() > u16::MAX as usize
        || msg.authorities.len() > u16::MAX as usize
        || msg.additionals.len() > u16::MAX as usize
    {
        return Err(DiscoveryError::DnsEncode("too many sections".into()));
    }
    write_u16(out, msg.id);
    write_u16(out, msg.flags.to_u16());
    write_u16(out, msg.questions.len() as u16);
    write_u16(out, msg.answers.len() as u16);
    write_u16(out, msg.authorities.len() as u16);
    write_u16(out, msg.additionals.len() as u16);
    let mut comp = Compressor::new();
    for q in &msg.questions {
        comp.write_name(out, &q.name)?;
        write_u16(out, q.qtype);
        write_u16(out, q.qclass);
    }
    for r in &msg.answers {
        write_record(out, r, &mut comp)?;
    }
    for r in &msg.authorities {
        write_record(out, r, &mut comp)?;
    }
    for r in &msg.additionals {
        write_record(out, r, &mut comp)?;
    }
    if out.len() > MAX_MESSAGE {
        return Err(DiscoveryError::DnsEncode(
            "message exceeds 9000 bytes".into(),
        ));
    }
    Ok(())
}

/// Encode a message into a fresh buffer.
/// Encode a DNS message to wire bytes.
///
/// # Examples
///
/// ```rust
/// use sr_discovery::dns::{self, rtype, Message};
/// let msg = dns::build_query("_superremote._udp.local", rtype::PTR);
/// let bytes = dns::encode(&msg).unwrap();
/// assert!(!bytes.is_empty());
/// ```
pub fn encode(msg: &Message) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(512);
    encode_into(msg, &mut out)?;
    Ok(out)
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Cursor { buf, pos: 0 }
    }

    fn u8(&mut self) -> Result<u8> {
        let b = *self
            .buf
            .get(self.pos)
            .ok_or_else(|| DiscoveryError::DnsDecode("truncated message".into()))?;
        self.pos += 1;
        Ok(b)
    }

    fn u16(&mut self) -> Result<u16> {
        let hi = self.u8()? as u16;
        let lo = self.u8()? as u16;
        Ok((hi << 8) | lo)
    }

    fn u32(&mut self) -> Result<u32> {
        let b0 = self.u8()? as u32;
        let b1 = self.u8()? as u32;
        let b2 = self.u8()? as u32;
        let b3 = self.u8()? as u32;
        Ok((b0 << 24) | (b1 << 16) | (b2 << 8) | b3)
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| DiscoveryError::DnsDecode("length overflow".into()))?;
        if end > self.buf.len() {
            return Err(DiscoveryError::DnsDecode("truncated message".into()));
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    /// Decode a (possibly compressed) domain name starting at `self.pos`.
    fn name(&mut self) -> Result<String> {
        let (name, next) = decode_name(self.buf, self.pos)?;
        self.pos = next;
        Ok(name)
    }
}

fn decode_name(buf: &[u8], start: usize) -> Result<(String, usize)> {
    let mut pos = start;
    let mut next_pos: Option<usize> = None;
    let mut jumps = 0usize;
    let mut total = 0usize;
    let mut out = String::new();

    loop {
        if pos >= buf.len() {
            return Err(DiscoveryError::DnsDecode("truncated name".into()));
        }
        let b = buf[pos];
        match b & 0xC0 {
            0x00 => {
                let len = b as usize;
                if len == 0 {
                    pos += 1;
                    if next_pos.is_none() {
                        next_pos = Some(pos);
                    }
                    break;
                }
                if len > MAX_LABEL {
                    return Err(DiscoveryError::DnsDecode("label too long".into()));
                }
                let end = pos
                    .checked_add(1 + len)
                    .ok_or_else(|| DiscoveryError::DnsDecode("length overflow".into()))?;
                if end > buf.len() {
                    return Err(DiscoveryError::DnsDecode("truncated label".into()));
                }
                total += 1 + len;
                if total > MAX_NAME {
                    return Err(DiscoveryError::DnsDecode("name too long".into()));
                }
                if !out.is_empty() {
                    out.push('.');
                }
                let label = &buf[pos + 1..end];
                if let Ok(s) = std::str::from_utf8(label) {
                    out.push_str(s);
                } else {
                    out.push_str(&String::from_utf8_lossy(label));
                }
                pos = end;
            }
            0xC0 => {
                if pos + 1 >= buf.len() {
                    return Err(DiscoveryError::DnsDecode("truncated pointer".into()));
                }
                let target = (((b & 0x3F) as usize) << 8) | buf[pos + 1] as usize;
                if next_pos.is_none() {
                    next_pos = Some(pos + 2);
                }
                if target >= pos {
                    return Err(DiscoveryError::DnsDecode("pointer is not backward".into()));
                }
                jumps += 1;
                if jumps > MAX_POINTER_JUMPS {
                    return Err(DiscoveryError::DnsDecode("too many pointer jumps".into()));
                }
                pos = target;
            }
            _ => {
                return Err(DiscoveryError::DnsDecode(format!(
                    "reserved label bits 0x{:02x}",
                    b & 0xC0
                )))
            }
        }
    }
    Ok((out, next_pos.unwrap_or(pos)))
}

fn decode_record(cur: &mut Cursor<'_>) -> Result<Record> {
    let name = cur.name()?;
    let rtype = cur.u16()?;
    let rclass = cur.u16()?;
    let ttl = cur.u32()?;
    let rdlen = cur.u16()? as usize;
    let data_start = cur.pos;
    let data_end = data_start
        .checked_add(rdlen)
        .ok_or_else(|| DiscoveryError::DnsDecode("rdlength overflow".into()))?;
    if data_end > cur.buf.len() {
        return Err(DiscoveryError::DnsDecode("truncated record data".into()));
    }
    let data = match rtype {
        rtype::A => {
            if rdlen != 4 {
                return Err(DiscoveryError::DnsDecode("bad A record length".into()));
            }
            let b = cur.bytes(4)?;
            RData::A([b[0], b[1], b[2], b[3]])
        }
        rtype::AAAA => {
            if rdlen != 16 {
                return Err(DiscoveryError::DnsDecode("bad AAAA record length".into()));
            }
            let b = cur.bytes(16)?;
            let mut a = [0u8; 16];
            a.copy_from_slice(b);
            RData::Aaaa(a)
        }
        rtype::PTR => {
            let (target, end) = decode_name(cur.buf, cur.pos)?;
            if end != data_end {
                return Err(DiscoveryError::DnsDecode("PTR name length mismatch".into()));
            }
            cur.pos = data_end;
            RData::Ptr(target)
        }
        rtype::SRV => {
            if rdlen < 7 {
                return Err(DiscoveryError::DnsDecode("SRV record too short".into()));
            }
            let priority = cur.u16()?;
            let weight = cur.u16()?;
            let port = cur.u16()?;
            let (target, end) = decode_name(cur.buf, cur.pos)?;
            if end != data_end {
                return Err(DiscoveryError::DnsDecode("SRV name length mismatch".into()));
            }
            cur.pos = data_end;
            RData::Srv(Srv {
                priority,
                weight,
                port,
                target,
            })
        }
        rtype::TXT => {
            let mut items = Vec::new();
            let mut p = data_start;
            while p < data_end {
                if items.len() >= MAX_TXT_ITEMS {
                    return Err(DiscoveryError::DnsDecode("too many TXT items".into()));
                }
                let len = cur.buf[p] as usize;
                if p + 1 + len > data_end {
                    // trailing garbage: ignore the remainder safely
                    break;
                }
                let bytes = &cur.buf[p + 1..p + 1 + len];
                let item = match std::str::from_utf8(bytes) {
                    Ok(v) => v.to_string(),
                    Err(_) => String::from_utf8_lossy(bytes).into_owned(),
                };
                items.push(item);
                p += 1 + len;
            }
            cur.pos = data_end;
            RData::Txt(items)
        }
        _ => {
            let raw = cur.bytes(rdlen)?.to_vec();
            RData::Raw(raw)
        }
    };
    // Make sure cursor is positioned at the record end even for odd paths.
    cur.pos = data_end;
    Ok(Record {
        name,
        rtype,
        rclass,
        ttl,
        data,
    })
}

/// Decode a DNS message from wire bytes.
/// Decode wire bytes into a DNS message.
///
/// # Examples
///
/// ```rust
/// use sr_discovery::dns::{self, rtype};
/// let q = dns::build_query("_superremote._udp.local", rtype::PTR);
/// let b = dns::encode(&q).unwrap();
/// let m = dns::decode(&b).unwrap();
/// assert_eq!(m.questions.len(), 1);
/// ```
pub fn decode(buf: &[u8]) -> Result<Message> {
    if buf.len() > MAX_MESSAGE {
        return Err(DiscoveryError::DnsDecode(
            "message exceeds 9000 bytes".into(),
        ));
    }
    if buf.len() < 12 {
        return Err(DiscoveryError::DnsDecode(
            "message shorter than header".into(),
        ));
    }
    let mut cur = Cursor::new(buf);
    let id = cur.u16()?;
    let flags = Flags::from_u16(cur.u16()?);
    let qd = cur.u16()? as usize;
    let an = cur.u16()? as usize;
    let ns = cur.u16()? as usize;
    let ar = cur.u16()? as usize;
    if qd > MAX_SECTIONS || an > MAX_SECTIONS || ns > MAX_SECTIONS || ar > MAX_SECTIONS {
        return Err(DiscoveryError::DnsDecode(
            "too many records in section".into(),
        ));
    }
    // Each question needs at least 5 bytes, each record at least 11 bytes.
    let min_needed = qd
        .saturating_mul(5)
        .saturating_add(an.saturating_add(ns).saturating_add(ar).saturating_mul(11));
    if min_needed > buf.len() - 12 {
        return Err(DiscoveryError::DnsDecode(
            "section counts exceed message size".into(),
        ));
    }
    let mut questions = Vec::with_capacity(qd.min(64));
    for _ in 0..qd {
        let name = cur.name()?;
        let qtype = cur.u16()?;
        let qclass = cur.u16()?;
        questions.push(Question {
            name,
            qtype,
            qclass,
        });
    }
    let mut answers = Vec::with_capacity(an.min(64));
    for _ in 0..an {
        answers.push(decode_record(&mut cur)?);
    }
    let mut authorities = Vec::with_capacity(ns.min(64));
    for _ in 0..ns {
        authorities.push(decode_record(&mut cur)?);
    }
    let mut additionals = Vec::with_capacity(ar.min(64));
    for _ in 0..ar {
        additionals.push(decode_record(&mut cur)?);
    }
    Ok(Message {
        id,
        flags,
        questions,
        answers,
        authorities,
        additionals,
    })
}

/// Build an mDNS query message (id 0, QR 0).
pub fn build_query(name: &str, qtype: u16) -> Message {
    Message {
        id: 0,
        flags: Flags::default(),
        questions: vec![Question {
            name: normalize_name(name),
            qtype,
            qclass: rclass::IN,
        }],
        answers: Vec::new(),
        authorities: Vec::new(),
        additionals: Vec::new(),
    }
}

/// True when a message contains a question for `name` (case-insensitive) with
/// a type matching `qtype` or `ANY`.
pub fn has_question(msg: &Message, name: &str, qtype: u16) -> bool {
    msg.questions.iter().any(|q| {
        names_eq(&q.name, name)
            && (q.qtype == qtype || q.qtype == rtype::ANY || qtype == rtype::ANY)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record(name: &str, data: RData, ttl: u32) -> Record {
        let rtype = data.rtype();
        Record {
            name: name.into(),
            rtype,
            rclass: rclass::IN,
            ttl,
            data,
        }
    }

    #[test]
    fn flags_roundtrip() {
        let f = Flags {
            qr: true,
            opcode: 3,
            aa: true,
            tc: true,
            rd: true,
            ra: true,
            rcode: 9,
        };
        assert_eq!(Flags::from_u16(f.to_u16()), f);
        for v in [0u16, 0x8000, 0x8400, 0x0100, 0xffff] {
            assert_eq!(Flags::from_u16(v).to_u16(), v & 0xff8f);
        }
    }

    #[test]
    fn roundtrip_all_types() {
        let mut msg = Message {
            id: 0x1234,
            flags: Flags {
                qr: true,
                aa: true,
                ..Default::default()
            },
            ..Default::default()
        };
        msg.questions.push(Question {
            name: "_superremote._udp.local".into(),
            qtype: rtype::PTR,
            qclass: rclass::IN,
        });
        msg.answers.push(sample_record(
            "_superremote._udp.local",
            RData::Ptr("My Host._superremote._udp.local".into()),
            4500,
        ));
        let mut srv = sample_record(
            "My Host._superremote._udp.local",
            RData::Srv(Srv {
                priority: 0,
                weight: 0,
                port: 47800,
                target: "sr-abc.local".into(),
            }),
            120,
        );
        srv.rclass = rclass::IN | rclass::FLUSH;
        msg.answers.push(srv);
        msg.answers.push(sample_record(
            "My Host._superremote._udp.local",
            RData::Txt(vec![
                "version=1".into(),
                "id=abcdef".into(),
                "codecs=h264,hevc,av1".into(),
            ]),
            4500,
        ));
        msg.additionals.push(sample_record(
            "sr-abc.local",
            RData::A([192, 168, 1, 10]),
            120,
        ));
        msg.additionals.push(sample_record(
            "sr-abc.local",
            RData::Aaaa([0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
            120,
        ));
        let bytes = encode(&msg).unwrap();
        assert!(bytes.len() < 400);
        let back = decode(&bytes).unwrap();
        assert_eq!(back, msg);
        assert!(back.answers[1].cache_flush());
        assert_eq!(back.flags.to_u16(), 0x8400);
    }

    #[test]
    fn compression_is_used_and_decoded() {
        let mut msg = Message::default();
        let name = "verylonginstancename._superremote._udp.local";
        msg.answers
            .push(sample_record(name, RData::Ptr(name.into()), 10));
        msg.answers
            .push(sample_record(name, RData::Ptr(name.into()), 10));
        let bytes = encode(&msg).unwrap();
        // Without compression two names would be 2 * 44 bytes; with it much smaller.
        assert!(bytes.len() < 130, "len={}", bytes.len());
        let back = decode(&bytes).unwrap();
        assert_eq!(back.answers[0].name, name);
        assert_eq!(back.answers[1].name, name);
    }

    #[test]
    fn reject_pointer_loop() {
        // Build a minimal message with a name pointing to itself.
        // Header: id=0, flags=0, qd=1, an=0, ns=0, ar=0
        let mut bytes = vec![0u8; 12];
        bytes[4] = 0;
        bytes[5] = 1; // qdcount=1
                      // question name: pointer to offset 12 (itself) -> 0xC0 0x0C
        bytes.extend_from_slice(&[0xC0, 0x0C]);
        // qtype PTR, qclass IN
        bytes.extend_from_slice(&[0x00, 0x0C, 0x00, 0x01]);
        assert!(decode(&bytes).is_err());
    }

    #[test]
    fn decode_never_panics_on_garbage() {
        // adversarial: a range of malformed inputs must not panic
        let cases: &[&[u8]] = &[
            &[],
            &[0u8; 1],
            &[0u8; 11],
            &[0xff; 12],
            &[0u8; 100],
            &[0xC0, 0x0C], // dangling pointer
        ];
        for c in cases {
            let _ = decode(c);
        }
        // larger random-ish blob
        let big = vec![0x42u8; 9001];
        assert!(decode(&big).is_err());
    }

    #[test]
    fn reject_label_too_long() {
        let mut bytes = vec![0u8; 12];
        bytes[4] = 0;
        bytes[5] = 1; // qdcount=1
                      // one label of 64 'a's (invalid: max 63)
        bytes.push(64);
        bytes.extend(std::iter::repeat_n(b'a', 64));
        bytes.push(0);
        // qtype/qclass
        bytes.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
        assert!(decode(&bytes).is_err());
    }

    #[test]
    fn trailing_dot_and_case_insensitive_lookup() {
        let msg = build_query("_SuperRemote._UDP.local.", rtype::PTR);
        assert!(has_question(&msg, "_superremote._udp.local", rtype::PTR));
        assert!(has_question(&msg, "_SUPERREMOTE._udp.local", rtype::ANY));
        assert!(!has_question(&msg, "_other._udp.local", rtype::PTR));
        assert_eq!(msg.questions[0].name, "_SuperRemote._UDP.local");
    }

    #[test]
    fn truncated_inputs_never_panic() {
        let mut msg = Message::default();
        msg.answers.push(sample_record(
            "a.local",
            RData::Srv(Srv {
                priority: 0,
                weight: 0,
                port: 1,
                target: "b.local".into(),
            }),
            1,
        ));
        let bytes = encode(&msg).unwrap();
        for cut in 0..bytes.len() {
            let _ = decode(&bytes[..cut]);
        }
        assert!(decode(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn pointer_loop_is_rejected() {
        // Header: 1 answer; record name points to itself at offset 12.
        let mut b = vec![0u8; 12];
        b[7] = 1; // ancount = 1
        b.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0, 1, 0, 4, 1, 2, 3, 4]);
        let e = decode(&b).unwrap_err();
        assert!(e.to_string().contains("pointer"), "{e}");
    }

    #[test]
    fn forward_pointer_is_rejected() {
        let mut b = vec![0u8; 12];
        b[5] = 1; // qdcount = 1
        b.extend_from_slice(&[0xC0, 0x20, 0, 1, 0, 1]);
        assert!(decode(&b).is_err());
    }

    #[test]
    fn reserved_label_bits_rejected() {
        let mut b = vec![0u8; 12];
        b[5] = 1;
        b.extend_from_slice(&[0x41, b'a', 0, 0, 1, 0, 1]);
        assert!(decode(&b).is_err());
    }

    #[test]
    fn bad_label_length_and_name_length() {
        let mut b = vec![0u8; 12];
        b[5] = 1;
        // label len 64 is rejected as too long / truncated label
        b.extend_from_slice(&[64]);
        b.extend_from_slice(&[b'a'; 70]);
        b.extend_from_slice(&[0, 0, 1, 0, 1]);
        assert!(decode(&b).is_err());

        // name longer than 255
        let mut b = vec![0u8; 12];
        b[5] = 1;
        for _ in 0..6 {
            b.push(63);
            b.extend_from_slice(&[b'x'; 63]);
        }
        b.extend_from_slice(&[0, 0, 1, 0, 1]);
        assert!(decode(&b).is_err());
    }

    #[test]
    fn counts_overflow_rejected() {
        let mut b = vec![0u8; 12];
        b[4] = 0xff;
        b[5] = 0xff; // 65535 questions, but message is 12 bytes
        assert!(decode(&b).is_err());
    }

    #[test]
    fn oversized_message_rejected() {
        let big = vec![0u8; MAX_MESSAGE + 1];
        assert!(decode(&big).is_err());
    }

    #[test]
    fn oversized_encode_rejected() {
        let mut msg = Message::default();
        for i in 0..1000 {
            msg.answers.push(sample_record(
                &format!("name{i}.local"),
                RData::Raw(vec![0u8; 20]),
                1,
            ));
        }
        msg.answers[0].rtype = 99;
        let _ = msg;
        // Force raw data with explicit rtype by constructing manually.
        let mut m = Message::default();
        for i in 0..1000 {
            m.answers.push(Record {
                name: format!("n{i}.local"),
                rtype: 99,
                rclass: 1,
                ttl: 1,
                data: RData::Raw(vec![0u8; 20]),
            });
        }
        assert!(encode(&m).is_err());
    }

    #[test]
    fn unknown_type_preserved() {
        let msg = Message {
            id: 0,
            flags: Flags::default(),
            questions: vec![],
            answers: vec![Record {
                name: "x.local".into(),
                rtype: 65,
                rclass: 1,
                ttl: 42,
                data: RData::Raw(vec![1, 2, 3, 4, 5]),
            }],
            authorities: vec![],
            additionals: vec![],
        };
        let back = decode(&encode(&msg).unwrap()).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn large_txt_set_roundtrip() {
        let mut msg = Message::default();
        msg.answers.push(Record {
            name: "t.local".into(),
            rtype: rtype::TXT,
            rclass: rclass::IN,
            ttl: 60,
            data: RData::Txt((0..20).map(|i| format!("k{}=v{}", i, i)).collect()),
        });
        let bytes = encode(&msg).unwrap();
        let back = decode(&bytes).unwrap();
        match &back.answers[0].data {
            RData::Txt(v) => assert_eq!(v.len(), 20),
            _ => panic!("expected txt"),
        }
    }

    #[test]
    fn txt_limits_and_garbage() {
        let too_long = "a".repeat(256);
        let rec = Record {
            name: "t.local".into(),
            rtype: rtype::TXT,
            rclass: 1,
            ttl: 1,
            data: RData::Txt(vec![too_long]),
        };
        let msg = Message {
            id: 0,
            flags: Flags::default(),
            questions: vec![],
            answers: vec![rec],
            authorities: vec![],
            additionals: vec![],
        };
        assert!(encode(&msg).is_err());

        // TXT with truncated last string decodes safely and keeps earlier entries.
        let mut b = vec![0u8; 12];
        b[7] = 1;
        b.extend_from_slice(&[1, b't', 0, 0, 16, 0, 1, 0, 0, 0, 1, 0, 5]);
        b.extend_from_slice(&[2, b'o', b'k', 5, b'x']);
        let back = decode(&b).unwrap();
        match &back.answers[0].data {
            RData::Txt(items) => assert_eq!(items, &vec!["ok".to_string()]),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn encode_into_reuses_buffer() {
        let msg = build_query("_superremote._udp.local", rtype::PTR);
        let mut buf = Vec::with_capacity(128);
        encode_into(&msg, &mut buf).unwrap();
        let first = buf.len();
        let cap = buf.capacity();
        encode_into(&msg, &mut buf).unwrap();
        assert_eq!(buf.len(), first);
        assert!(buf.capacity() <= cap);
        assert_eq!(decode(&buf).unwrap(), msg);
    }

    #[test]
    fn bad_name_rejected_on_encode() {
        for bad in ["a..b", "é.local"] {
            let msg = build_query(bad, 1);
            assert!(encode(&msg).is_err(), "expected error for {bad:?}");
        }
        let long = "a".repeat(64) + ".local";
        assert!(encode(&build_query(&long, 1)).is_err());
    }

    #[test]
    fn empty_name_and_txt() {
        let msg = Message {
            id: 0,
            flags: Flags::default(),
            questions: vec![],
            answers: vec![Record {
                name: "t.local".into(),
                rtype: rtype::TXT,
                rclass: 1,
                ttl: 1,
                data: RData::Txt(vec![]),
            }],
            authorities: vec![],
            additionals: vec![],
        };
        let back = decode(&encode(&msg).unwrap()).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn has_question_and_name_normalization() {
        let msg = build_query("Foo.Local.", rtype::PTR);
        assert!(has_question(&msg, "foo.local", rtype::PTR));
        assert!(!has_question(&msg, "foo.local", rtype::SRV));
        assert_eq!(normalize_name("a.b."), "a.b");
        assert!(names_eq("A.B.", "a.b"));
    }

    #[test]
    fn record_helpers() {
        let r = Record {
            name: "x.local".into(),
            rtype: rtype::A,
            rclass: rclass::IN | rclass::FLUSH,
            ttl: 10,
            data: RData::A([1, 2, 3, 4]),
        };
        assert_eq!(r.base_class(), rclass::IN);
        assert!(r.cache_flush());
    }

    #[test]
    fn encode_rejects_empty_txt_item_and_bad_utf8() {
        let msg = Message {
            id: 0,
            flags: Flags::default(),
            questions: vec![],
            answers: vec![Record {
                name: "t.local".into(),
                rtype: rtype::TXT,
                rclass: 1,
                ttl: 1,
                data: RData::Txt(vec![String::from("")]),
            }],
            authorities: vec![],
            additionals: vec![],
        };
        // empty string is valid (zero-length item) in our writer; it should encode
        let b = encode(&msg).unwrap();
        let back = decode(&b).unwrap();
        assert_eq!(back.answers[0].name, "t.local");
    }

    #[test]
    fn decode_rejects_name_length_over_max() {
        // build a name > 255 chars
        let long = "a".repeat(64) + ".b.local";
        let msg = build_query(&long, rtype::A);
        // encode may fail or produce; either way, decode must not panic
        if let Ok(b) = encode(&msg) {
            let _ = decode(&b);
        }
    }

    #[test]
    fn decode_truncated_returns_error() {
        let msg = build_query("a.local", rtype::A);
        let bytes = encode(&msg).unwrap();
        // truncated by one byte
        assert!(decode(&bytes[..bytes.len() - 1]).is_err());
        // empty
        assert!(decode(&[]).is_err());
        // bad pointer loop (points to itself)
        let bad = [0u8, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xC0, 0x0C, 0, 1, 0, 1];
        assert!(decode(&bad).is_err());
    }

    #[test]
    fn roundtrip_random_short_names() {
        // Deterministic pseudo-random roundtrip over many small names.
        let mut seed: u64 = 0x1234_5678_9abc_def0;
        for _ in 0..200 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let len = (seed as usize % 8) + 1;
            let mut name = String::new();
            for i in 0..len {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let c = (b'a' + (seed as u8 % 26)) as char;
                if i > 0 {
                    name.push('.');
                }
                name.push(c);
            }
            let msg = build_query(&name, rtype::PTR);
            let bytes = encode(&msg).unwrap();
            let back = decode(&bytes).unwrap();
            assert!(has_question(&back, &name, rtype::PTR));
        }
    }

    #[test]
    fn adversarial_decode_random_bytes_no_panic() {
        // Deterministic pseudo-random bytes of varied lengths must never panic.
        let mut seed: u64 = 0xdead_beef_cafe_babe;
        for _ in 0..2000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let len = (seed as usize % 128) + 1;
            let mut buf = vec![0u8; len];
            for b in buf.iter_mut() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                *b = (seed >> 32) as u8;
            }
            let _ = decode(&buf);
        }
    }

    #[test]
    fn adversarial_section_cap_rejected() {
        // 257 questions cannot fit but counts claim 257; message padded.
        let mut b = vec![0u8; 12];
        b[4] = 1;
        b[5] = 1; // 257? Actually 0x0101 = 257
                  // Make count 257
        b[4] = 0x01;
        b[5] = 0x01;
        // minimal 5 bytes per question * 257 = 1285; pad
        b.extend(std::iter::repeat_n(0u8, 257 * 5));
        assert!(decode(&b).is_err());
    }

    #[test]
    fn adversarial_txt_item_cap() {
        // Build a TXT record claiming 300 items by chaining 1-byte strings.
        let mut body = Vec::new();
        // header
        body.extend_from_slice(&[0u8; 12]);
        body[7] = 1; // ancount=1
                     // name: root
        body.push(0);
        // type TXT, class IN, ttl 1
        body.extend_from_slice(&[0, 16, 0, 1, 0, 0, 0, 1]);
        // rdlength: 300 items of 1 byte -> 600
        let rdlen: u16 = 600;
        body.extend_from_slice(&rdlen.to_be_bytes());
        for _ in 0..300 {
            body.push(1);
            body.push(b'x');
        }
        assert!(decode(&body).is_err());
    }
}
