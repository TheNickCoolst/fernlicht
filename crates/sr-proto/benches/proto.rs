use std::time::Instant;

use sr_proto::header::Header;
use sr_proto::video::VideoFragment;

fn main() {
    // Header encode/decode throughput
    let h = Header {
        version: 1,
        packet_type: 1,
        flags: 0,
        session_id: 1,
        seq: 1,
        timestamp_us: 1,
    };
    let mut buf = [0u8; 64];
    let iters = 1_000_000usize;
    let t = Instant::now();
    for _i in 0..iters {
        let _ = h.encode(&mut buf);
        let _ = Header::decode(&buf);
    }
    let dt = t.elapsed();
    println!("header roundtrip: {} iters in {:?}", iters, dt);

    // Video fragment encode
    let data = vec![0u8; 1130];
    let vf = VideoFragment {
        stream_id: 1,
        frame_id: 1,
        pts_us: 1,
        orig_len: 100000,
        frag_index: 0,
        frag_count: 89,
        frag_offset: 0,
        fec_group_id: 0,
        fec_shard_index: 0,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &data,
    };
    let mut vbuf = vec![0u8; 1200];
    let t = Instant::now();
    for _ in 0..iters {
        let _ = vf.encode(&mut vbuf);
        let _ = VideoFragment::decode(&vbuf);
    }
    let dt = t.elapsed();
    println!("video fragment roundtrip: {} iters in {:?}", iters, dt);
}
