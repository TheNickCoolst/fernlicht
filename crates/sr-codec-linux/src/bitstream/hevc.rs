//! HEVC (H.265) Annex-B parameter-set writers.
//!
//! Minimal writers that produce Annex-B NAL units suitable for VA-API packed
//! headers / decoder parameter buffers. The RBSP bodies are intentionally
//! minimal (trailing bits only) so the NAL units are well-formed enough for
//! `ParamSets` absorption and round-tripping through the Annex-B helpers.

use crate::bitstream::bitio::{add_emulation_prevention, BitWriter};

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// HEVC NAL unit types.
pub const NAL_VPS: u8 = 32;
/// HEVC NAL unit type: sequence parameter set.
pub const NAL_SPS: u8 = 33;
/// HEVC NAL unit type: picture parameter set.
pub const NAL_PPS: u8 = 34;

/// Build a two-byte HEVC NAL header for `nal_type` (base layer, temporal id 0).
fn hevc_nal_header(nal_type: u8) -> [u8; 2] {
    // forbidden_zero_bit=0, nal_unit_type, nuh_layer_id=0, nuh_temporal_id_plus1=1
    [(nal_type << 1), 1]
}

/// Wrap a NAL header and RBSP into an Annex-B NAL unit.
fn annexb_nal_hevc(nal_type: u8, rbsp: &[u8]) -> Vec<u8> {
    let ebsp = add_emulation_prevention(rbsp);
    let mut out = Vec::with_capacity(6 + ebsp.len());
    out.extend_from_slice(&START_CODE);
    out.extend_from_slice(&hevc_nal_header(nal_type));
    out.extend_from_slice(&ebsp);
    out
}

/// Minimal trailing-bits RBSP.
fn trailing_rbsp() -> Vec<u8> {
    let mut w = BitWriter::with_capacity(1);
    w.write_bit(true);
    w.align_zero();
    w.into_vec()
}

/// Write a minimal VPS Annex-B NAL unit.
pub fn write_vps_annexb() -> Vec<u8> {
    annexb_nal_hevc(NAL_VPS, &trailing_rbsp())
}

/// Write a minimal SPS Annex-B NAL unit.
pub fn write_sps_annexb(width: u32, height: u32) -> Vec<u8> {
    // Encode dimensions as ue codes so the NAL is non-trivial but still minimal.
    let mut w = BitWriter::with_capacity(8);
    w.write_ue(0); // sps_video_parameter_set_id
    w.write_ue(0); // sps_max_sub_layers_minus1
    w.write_bit(false); // sps_temporal_id_nesting_flag
                        // profile_tier_level (minimal): skip
    w.write_ue(0); // sps_seq_parameter_set_id
    w.write_ue(1); // chroma_format_idc = 1 (4:2:0)
    if 1 == 3 {
        w.write_bit(false); // separate_colour_plane_flag
    }
    w.write_ue(width.saturating_sub(1) / 8); // pic_width_in_luma_samples (coarse)
    w.write_ue(height.saturating_sub(1) / 8);
    w.rbsp_trailing_bits();
    let rbsp = w.into_vec();
    annexb_nal_hevc(NAL_SPS, &rbsp)
}

/// Write a minimal PPS Annex-B NAL unit.
pub fn write_pps_annexb() -> Vec<u8> {
    let mut w = BitWriter::with_capacity(4);
    w.write_ue(0); // pps_pic_parameter_set_id
    w.write_ue(0); // pps_seq_parameter_set_id
    w.write_bit(false); // dependent_slice_segments_enabled_flag
    w.write_bit(false); // output_flag_present_flag
    w.write_bits(0, 3); // num_extra_slice_header_bits
    w.write_bit(false); // sign_data_hiding_enabled_flag
    w.write_bit(false); // cabac_init_present_flag
    w.write_ue(0); // num_ref_idx_l0_default_active_minus1
    w.write_ue(0); // num_ref_idx_l1_default_active_minus1
    w.write_se(0); // init_qp_minus26
    w.write_bit(false); // constrained_intra_pred_flag
    w.write_bit(false); // transform_skip_enabled_flag
    w.write_bit(false); // cu_qp_delta_enabled_flag
    w.write_se(0); // pps_cb_qp_offset
    w.write_se(0); // pps_cr_qp_offset
    w.write_bit(false); // pps_slice_chroma_qp_offsets_present_flag
    w.write_bit(false); // weighted_pred_flag
    w.write_bit(false); // weighted_bipred_flag
    w.write_bit(false); // transquant_bypass_enabled_flag
    w.write_bit(false); // tiles_enabled_flag
    w.write_bit(false); // entropy_coding_sync_enabled_flag
    w.write_bit(true); // loop_filter_across_slices_enabled_flag
    w.write_bit(false); // deblocking_filter_control_present_flag
    w.write_bit(false); // pps_scaling_list_data_present_flag
    w.write_bit(false); // lists_modification_present_flag
    w.write_ue(0); // log2_parallel_merge_level_minus2
    w.write_bit(false); // slice_segment_header_extension_present_flag
    w.rbsp_trailing_bits();
    let rbsp = w.into_vec();
    annexb_nal_hevc(NAL_PPS, &rbsp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annexb::{NaluIter, ParamSets};
    use sr_core::Codec;

    #[test]
    fn hevc_writers_produce_nals() {
        let vps = write_vps_annexb();
        let sps = write_sps_annexb(1920, 1080);
        let pps = write_pps_annexb();
        assert_eq!(&vps[..4], &[0, 0, 0, 1]);
        assert_eq!(&sps[..4], &[0, 0, 0, 1]);
        assert_eq!(&pps[..4], &[0, 0, 0, 1]);
        // NAL type check via first byte after start code.
        assert_eq!(vps[4] >> 1, NAL_VPS);
        assert_eq!(sps[4] >> 1, NAL_SPS);
        assert_eq!(pps[4] >> 1, NAL_PPS);
    }

    #[test]
    fn hevc_param_sets_absorb() {
        let vps = write_vps_annexb();
        let sps = write_sps_annexb(640, 480);
        let pps = write_pps_annexb();
        let mut au = Vec::new();
        au.extend_from_slice(&vps);
        au.extend_from_slice(&sps);
        au.extend_from_slice(&pps);
        let mut ps = ParamSets::default();
        assert!(ps.absorb_annexb(Codec::Hevc, &au));
        assert!(ps.is_complete(Codec::Hevc));
        let packed = ps.packed_annexb(Codec::Hevc);
        assert!(!packed.is_empty());
        // Re-parse NAL count.
        assert_eq!(NaluIter::new(&packed).count(), 3);
    }

    #[test]
    fn hevc_nalu_iter_roundtrip() {
        let sps = write_sps_annexb(128, 96);
        let nals: Vec<&[u8]> = NaluIter::new(&sps).collect();
        assert_eq!(nals.len(), 1);
    }
}
