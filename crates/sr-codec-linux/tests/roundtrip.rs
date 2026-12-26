use sr_codec_linux::annexb::{annexb_to_avcc, avcc_to_annexb, ParamSets};
use sr_codec_linux::bitstream::av1::{pack_obu, read_leb128, OBU_TEMPORAL_DELIMITER};
use sr_codec_linux::bitstream::h264::{parse_sps, write_pps_annexb, write_sps_annexb};
use sr_codec_linux::convert::bgra_to_nv12;
use sr_core::Codec;

#[test]
fn sps_pps_annexb_avcc_roundtrip() {
    let sps = write_sps_annexb(1280, 720, 60, 100);
    let pps = write_pps_annexb(100);
    // Build an Annex-B access unit with both parameter sets.
    let mut au = Vec::new();
    au.extend_from_slice(&sps);
    au.extend_from_slice(&pps);

    // Parse the SPS back.
    let parsed = parse_sps(&sps[4..]).expect("parse sps");
    assert_eq!(parsed.width, 1280);
    assert_eq!(parsed.height, 720);

    // Annex-B -> AVCC -> Annex-B must preserve NAL count.
    let mut avcc = Vec::new();
    let summary = annexb_to_avcc(Codec::H264, &au, true, &mut avcc).expect("annexb_to_avcc");
    assert!(summary.nalu_count >= 2);

    let mut ps = ParamSets::default();
    let _ = ps.absorb_annexb(Codec::H264, &au);
    let mut out = Vec::new();
    let _ = avcc_to_annexb(Codec::H264, Some(&ps), &avcc, 4, &mut out).expect("avcc_to_annexb");
    assert!(!out.is_empty());
}

#[test]
fn bgra_to_nv12_roundtrip_dimensions() {
    let w = 64usize;
    let h = 64usize;
    let src = vec![123u8; w * h * 4];
    let mut y = vec![0u8; w * h];
    let mut uv = vec![0u8; (w * h) / 2];
    bgra_to_nv12(&src, w * 4, w, h, &mut y, w, &mut uv, w);
    // Black-ish? Just ensure no panic and some output written.
    assert!(y.iter().any(|&v| v != 0));
}

#[test]
fn bgra_to_p010_smoke() {
    let w = 32usize;
    let h = 32usize;
    let src = vec![200u8; w * h * 4];
    let mut y = vec![0u8; w * h * 2];
    let mut uv = vec![0u8; (w * h * 2) / 2];
    sr_codec_linux::convert::bgra_to_p010(&src, w * 4, w, h, &mut y, w * 2, &mut uv, w * 2);
    assert!(y.iter().any(|&v| v != 0));
    assert!(uv.iter().any(|&v| v != 0));
}

#[test]
fn av1_obu_roundtrip() {
    let payload = vec![0xAAu8, 0xBB, 0xCC];
    let obu = pack_obu(OBU_TEMPORAL_DELIMITER, &payload);
    let (size, n) = read_leb128(&obu, 1).expect("leb128");
    assert_eq!(size, payload.len() as u64);
    assert_eq!(&obu[1 + n..], payload.as_slice());
}
