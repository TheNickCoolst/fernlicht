//! Color and HDR metadata helpers for `sr-codec-windows`.
//!
//! Maps [`sr_core::ColorInfo`] to the constants used by the Media Foundation
//! and NVENC backends, and carries HDR10 mastering-display / content-light-level
//! metadata (MaxCLL, MaxFALL) so the host can attach it to the encoded stream.
//!
//! All helpers are pure and allocation-free so they can run on the control path
//! (and be unit-tested on every OS).

use sr_core::{
    ColorInfo, ColorPrimaries, ColorRange, MatrixCoefficients, PixelFormat, TransferFunction,
};

/// Bit depth of a pixel format.
/// # Examples
/// ```
/// use sr_codec_windows::color::bit_depth_for_format;
/// use sr_core::PixelFormat;
/// assert_eq!(bit_depth_for_format(PixelFormat::P010), 10);
/// assert_eq!(bit_depth_for_format(PixelFormat::Nv12), 8);
/// ```
#[inline]
pub const fn bit_depth_for_format(format: PixelFormat) -> u32 {
    match format {
        PixelFormat::P010 => 10,
        PixelFormat::Bgra8 | PixelFormat::Nv12 => 8,
    }
}

/// True when the color info describes an HDR transfer (PQ or HLG).
/// # Examples
/// ```
/// use sr_codec_windows::color::is_hdr;
/// assert!(is_hdr(sr_core::ColorInfo::HDR10));
/// assert!(!is_hdr(sr_core::ColorInfo::SDR));
/// ```
#[inline]
pub const fn is_hdr(color: ColorInfo) -> bool {
    color.is_hdr()
}

/// True when the color info uses full (PC) range.
/// # Examples
/// ```
/// use sr_codec_windows::color::is_full_range;
/// let full = sr_core::ColorInfo { range: sr_core::ColorRange::Full, ..sr_core::ColorInfo::SDR };
/// assert!(is_full_range(full));
/// ```
#[inline]
pub const fn is_full_range(color: ColorInfo) -> bool {
    color.is_full_range()
}

/// Choose the pixel format best suited to `color`. HDR needs 10-bit P010;
/// everything else defaults to 8-bit NV12 (the encoder's preferred input).
/// # Examples
/// ```
/// use sr_codec_windows::color::format_for_color;
/// use sr_core::PixelFormat;
/// assert_eq!(format_for_color(sr_core::ColorInfo::HDR10, true), PixelFormat::P010);
/// assert_eq!(format_for_color(sr_core::ColorInfo::SDR, true), PixelFormat::Nv12);
/// ```
#[inline]
pub const fn format_for_color(color: ColorInfo, _prefer_10bit: bool) -> PixelFormat {
    if color.is_hdr() {
        PixelFormat::P010
    } else {
        PixelFormat::Nv12
    }
}

// ---------------------------------------------------------------------------
// Media Foundation / NVENC color-space identifiers (small, stable ids).
// ---------------------------------------------------------------------------

/// Media Foundation color primaries id.
/// # Examples
/// ```
/// use sr_codec_windows::color::mf_primaries;
/// assert_eq!(mf_primaries(sr_core::ColorInfo::SDR), 1);
/// ```
#[inline]
pub const fn mf_primaries(color: ColorInfo) -> u32 {
    match color.primaries {
        ColorPrimaries::Bt709 => 1,
        ColorPrimaries::Bt2020 => 9,
        ColorPrimaries::DciP3 => 10,     // DCI-P3 (best-effort id)
        ColorPrimaries::DisplayP3 => 12, // Display P3
    }
}

/// Media Foundation transfer function id.
/// # Examples
/// ```
/// use sr_codec_windows::color::mf_transfer;
/// assert!(mf_transfer(sr_core::ColorInfo::HDR10) > 0);
/// ```
#[inline]
pub const fn mf_transfer(color: ColorInfo) -> u32 {
    match color.transfer {
        TransferFunction::Sdr => 1,
        TransferFunction::Pq => 16,  // SMPTE ST 2084
        TransferFunction::Hlg => 18, // ARIB STD-B67
        TransferFunction::Linear => 8,
    }
}

/// Media Foundation matrix coefficients id.
/// # Examples
/// ```
/// use sr_codec_windows::color::mf_matrix;
/// let _ = mf_matrix(sr_core::ColorInfo::SDR);
/// ```
#[inline]
pub const fn mf_matrix(color: ColorInfo) -> u32 {
    match color.matrix {
        MatrixCoefficients::Bt709 => 1,
        MatrixCoefficients::Bt2020Ncl => 9,
        MatrixCoefficients::Bt2020Cl => 10,
        MatrixCoefficients::Identity => 0,
    }
}

/// Media Foundation color range id (0 = limited/studio, 1 = full).
/// # Examples
/// ```
/// use sr_codec_windows::color::mf_range;
/// use sr_core::ColorRange;
/// let full = sr_core::ColorInfo { range: ColorRange::Full, ..sr_core::ColorInfo::SDR };
/// assert_eq!(mf_range(full), 1);
/// ```
#[inline]
pub const fn mf_range(color: ColorInfo) -> u32 {
    match color.range {
        ColorRange::Limited => 0,
        ColorRange::Full => 1,
    }
}

/// NVENC color primaries id (mirrors MF mapping for VUI).
#[inline]
pub const fn nvenc_primaries(color: ColorInfo) -> u32 {
    mf_primaries(color)
}

/// NVENC transfer function id.
#[inline]
pub const fn nvenc_transfer(color: ColorInfo) -> u32 {
    mf_transfer(color)
}

/// NVENC matrix coefficients id.
#[inline]
pub const fn nvenc_matrix(color: ColorInfo) -> u32 {
    mf_matrix(color)
}

// ---------------------------------------------------------------------------
// HDR10 metadata.
// ---------------------------------------------------------------------------

/// Content Light Level Info (MaxCLL / MaxFALL). Carried in the CLL SEI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContentLightLevel {
    /// Maximum content light level in cd/m^2.
    pub max_content_light_level: u16,
    /// Maximum frame-average light level in cd/m^2.
    pub max_frame_average_light_level: u16,
}

impl ContentLightLevel {
    /// True when the levels are within the spec range (<= 10000 cd/m^2).
    /// # Examples
    /// ```
    /// use sr_codec_windows::color::ContentLightLevel;
    /// let c = ContentLightLevel { max_content_light_level: 1000, max_frame_average_light_level: 400 };
    /// assert!(c.is_valid());
    /// ```
    #[inline]
    pub const fn is_valid(&self) -> bool {
        self.max_content_light_level <= 10000 && self.max_frame_average_light_level <= 10000
    }

    /// CLL SEI payload size in bytes (MaxCLL + MaxFALL, 2 bytes each).
    #[inline]
    pub const fn payload_size(&self) -> usize {
        4
    }
}

/// Mastering Display Color Volume (MDCV) metadata. Carried in the MDCV SEI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MasteringDisplayColorVolume {
    /// Display primaries (x, y) in units of 0.00002, order R, G, B.
    pub display_primaries: [(u16, u16); 3],
    /// White point (x, y) in units of 0.00002.
    pub white_point: (u16, u16),
    /// Maximum mastering luminance in units of 1/10000 cd/m^2.
    pub max_luminance: u32,
    /// Minimum mastering luminance in units of 1/10000 cd/m^2.
    pub min_luminance: u32,
}

impl Default for MasteringDisplayColorVolume {
    fn default() -> Self {
        // BT.2020 / D65 defaults (common HDR10 mastering).
        MasteringDisplayColorVolume {
            display_primaries: [(34000, 16000), (13250, 34500), (7500, 3000)],
            white_point: (15635, 16450),
            max_luminance: 1000 * 10000,
            min_luminance: 1, // ~0.0001 cd/m^2
        }
    }
}

impl MasteringDisplayColorVolume {
    /// True when luminance range is sane (min <= max) and max <= 10000 cd/m^2.
    /// # Examples
    /// ```
    /// use sr_codec_windows::color::MasteringDisplayColorVolume;
    /// let m = MasteringDisplayColorVolume::default();
    /// assert!(m.is_valid());
    /// ```
    #[inline]
    pub const fn is_valid(&self) -> bool {
        self.min_luminance <= self.max_luminance && self.max_luminance <= 10000 * 10000
    }

    /// MDCV SEI payload size in bytes (fixed 24 bytes).
    #[inline]
    pub const fn payload_size(&self) -> usize {
        24
    }
}

/// Combined HDR stream descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HdrStreamInfo {
    /// Base color info.
    pub color: ColorInfo,
    /// Optional content light level.
    pub cll: Option<ContentLightLevel>,
    /// Optional mastering display color volume.
    pub mdcv: Option<MasteringDisplayColorVolume>,
}

impl Default for HdrStreamInfo {
    fn default() -> Self {
        HdrStreamInfo {
            color: ColorInfo::SDR,
            cll: None,
            mdcv: None,
        }
    }
}

impl HdrStreamInfo {
    /// True when this stream is HDR.
    #[inline]
    pub const fn is_hdr(&self) -> bool {
        self.color.is_hdr()
    }

    /// Total SEI payload size (0 for SDR without metadata).
    #[inline]
    pub fn sei_payload_size(&self) -> usize {
        let mut n = 0usize;
        if let Some(c) = &self.cll {
            n += c.payload_size();
        }
        if let Some(m) = &self.mdcv {
            n += m.payload_size();
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_depth_for_formats() {
        assert_eq!(bit_depth_for_format(PixelFormat::Bgra8), 8);
        assert_eq!(bit_depth_for_format(PixelFormat::Nv12), 8);
        assert_eq!(bit_depth_for_format(PixelFormat::P010), 10);
    }

    #[test]
    fn is_hdr_and_full_range() {
        assert!(is_hdr(ColorInfo::HDR10));
        assert!(is_hdr(ColorInfo::HLG));
        assert!(!is_hdr(ColorInfo::SDR));
        let full = ColorInfo {
            range: ColorRange::Full,
            ..ColorInfo::SDR
        };
        assert!(is_full_range(full));
        assert!(!is_full_range(ColorInfo::SDR));
    }

    #[test]
    fn format_for_color_selects_p010_for_hdr() {
        assert_eq!(format_for_color(ColorInfo::HDR10, true), PixelFormat::P010);
        assert_eq!(format_for_color(ColorInfo::HLG, true), PixelFormat::P010);
        assert_eq!(format_for_color(ColorInfo::SDR, true), PixelFormat::Nv12);
    }

    #[test]
    fn mf_mappings_stable() {
        assert_eq!(mf_primaries(ColorInfo::SDR), 1);
        assert_eq!(mf_primaries(ColorInfo::HDR10), 9);
        assert_eq!(mf_transfer(ColorInfo::SDR), 1);
        assert_eq!(mf_transfer(ColorInfo::HDR10), 16);
        assert_eq!(mf_transfer(ColorInfo::HLG), 18);
        assert_eq!(mf_matrix(ColorInfo::SDR), 1);
        assert_eq!(mf_matrix(ColorInfo::HDR10), 9);
        assert_eq!(mf_range(ColorInfo::SDR), 0);
        let full = ColorInfo {
            range: ColorRange::Full,
            ..ColorInfo::SDR
        };
        assert_eq!(mf_range(full), 1);
    }

    #[test]
    fn nvenc_mappings_mirror_mf() {
        let c = ColorInfo::HDR10;
        assert_eq!(nvenc_primaries(c), mf_primaries(c));
        assert_eq!(nvenc_transfer(c), mf_transfer(c));
        assert_eq!(nvenc_matrix(c), mf_matrix(c));
    }

    #[test]
    fn mf_mappings_no_panic_on_all_variants() {
        for p in [
            ColorPrimaries::Bt709,
            ColorPrimaries::Bt2020,
            ColorPrimaries::DciP3,
            ColorPrimaries::DisplayP3,
        ] {
            for t in [
                TransferFunction::Sdr,
                TransferFunction::Pq,
                TransferFunction::Hlg,
                TransferFunction::Linear,
            ] {
                for m in [
                    MatrixCoefficients::Bt709,
                    MatrixCoefficients::Bt2020Ncl,
                    MatrixCoefficients::Bt2020Cl,
                    MatrixCoefficients::Identity,
                ] {
                    for r in [ColorRange::Limited, ColorRange::Full] {
                        let c = ColorInfo {
                            primaries: p,
                            transfer: t,
                            matrix: m,
                            range: r,
                        };
                        let _ = mf_primaries(c);
                        let _ = mf_transfer(c);
                        let _ = mf_matrix(c);
                        let _ = mf_range(c);
                    }
                }
            }
        }
    }

    #[test]
    fn content_light_level_validity() {
        let c = ContentLightLevel {
            max_content_light_level: 1000,
            max_frame_average_light_level: 400,
        };
        assert!(c.is_valid());
        assert_eq!(c.payload_size(), 4);
        let bad = ContentLightLevel {
            max_content_light_level: 20000,
            max_frame_average_light_level: 0,
        };
        assert!(!bad.is_valid());
    }

    #[test]
    fn mastering_display_defaults_valid() {
        let m = MasteringDisplayColorVolume::default();
        assert!(m.is_valid());
        assert_eq!(m.payload_size(), 24);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn mastering_display_invalid_luminance() {
        let mut m = MasteringDisplayColorVolume::default();
        m.min_luminance = m.max_luminance + 1;
        assert!(!m.is_valid());
        let mut m2 = MasteringDisplayColorVolume::default();
        m2.max_luminance = 20000 * 10000;
        assert!(!m2.is_valid());
    }

    #[test]
    fn hdr_stream_info_sdr_no_sei() {
        let h = HdrStreamInfo::default();
        assert!(!h.is_hdr());
        assert_eq!(h.sei_payload_size(), 0);
    }

    #[test]
    fn hdr_stream_info_hdr_with_metadata() {
        let h = HdrStreamInfo {
            color: ColorInfo::HDR10,
            cll: Some(ContentLightLevel {
                max_content_light_level: 1000,
                max_frame_average_light_level: 400,
            }),
            mdcv: Some(MasteringDisplayColorVolume::default()),
        };
        assert!(h.is_hdr());
        assert_eq!(h.sei_payload_size(), 4 + 24);
    }
}
