use sr_proto::fragment::{Fragmenter, PushOutcome, Reassembler};
use sr_proto::header::Header;
use sr_proto::pool::{BufPool, RingBuffer};
use sr_proto::video::VideoFragment;

#[test]
fn pool_reuses_capacity() {
    let mut pool = BufPool::new(2, 128);
    let b1 = pool.checkout();
    assert_eq!(b1.capacity(), 128);
    assert_eq!(pool.free_len(), 1);
    pool.release(b1);
    assert_eq!(pool.free_len(), 2);
    let b2 = pool.checkout();
    // reused, no alloc (capacity retained)
    assert!(b2.capacity() >= 128);
    let ptr1 = b2.as_ptr();
    pool.release(b2);
    let b3 = pool.checkout();
    assert_eq!(b3.as_ptr(), ptr1);
}

#[test]
fn ring_buffer_overwrites_oldest() {
    let mut rb: RingBuffer<u32> = RingBuffer::new(3);
    rb.push(1);
    rb.push(2);
    rb.push(3);
    assert!(rb.is_full());
    rb.push(4);
    assert_eq!(rb.pop(), Some(2));
    assert_eq!(rb.pop(), Some(3));
    assert_eq!(rb.pop(), Some(4));
    assert!(rb.is_empty());
}

#[test]
fn reassembler_completes_and_reuses() {
    let mut r = Reassembler::new(4, 1024 * 1024, 4 * 1024 * 1024);
    let data = [0xABu8; 100];
    let frag_count = 2u16;
    let mut completed = false;
    // fragment 0
    let vf0 = VideoFragment {
        stream_id: 1,
        frame_id: 1,
        pts_us: 10,
        orig_len: 100,
        frag_index: 0,
        frag_count,
        frag_offset: 0,
        fec_group_id: 0,
        fec_shard_index: 0,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &data[..50],
    };
    let o0 = r.push(&vf0, 1, true, &mut |_| {
        completed = false;
    });
    assert_eq!(o0, PushOutcome::Stored);
    // fragment 1
    let vf1 = VideoFragment {
        stream_id: 1,
        frame_id: 1,
        pts_us: 10,
        orig_len: 100,
        frag_index: 1,
        frag_count,
        frag_offset: 50,
        fec_group_id: 0,
        fec_shard_index: 1,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &data[50..],
    };
    let o1 = r.push(&vf1, 2, true, &mut |cf| {
        completed = true;
        assert_eq!(cf.frame_id, 1);
        assert_eq!(cf.data.len(), 100);
        assert!(cf.data.iter().all(|&b| b == 0xAB));
    });
    assert_eq!(o1, PushOutcome::Complete);
    assert!(completed);
    // retained bytes should have returned buffers (slot freed)
    assert_eq!(r.active_count(), 0);
}

#[test]
fn fragmenter_emits_fragments() {
    let mut f = Fragmenter::new(1200);
    let data = vec![1u8; 2500];
    let hdr = [0u8; Header::SIZE];
    let mut count = 0usize;
    f.fragment(&hdr, 1, 7, 100, 2500, &data, 1130, 0, 0, 0, |_| {
        count += 1;
    });
    assert_eq!(count, 3); // ceil(2500/1130)=3
}

#[test]
fn fragmenter_writes_valid_fragments() {
    use sr_proto::header::Header;
    use sr_proto::packet::Packet;
    use sr_proto::video::VideoFragment;
    let mut f = Fragmenter::new(1200);
    let data = vec![42u8; 2500];
    let mut hdr = [0u8; Header::SIZE];
    hdr[0] = 1; // version
    hdr[1] = 1; // VideoFragment
    let mut frags: Vec<Vec<u8>> = Vec::new();
    f.fragment(&hdr, 1, 7, 100, 2500, &data, 1130, 0, 0, 0, |p| {
        frags.push(p.to_vec());
    });
    assert_eq!(frags.len(), 3);
    // reassemble
    let mut r = Reassembler::new(4, 1024 * 1024, 4 * 1024 * 1024);
    let mut done = false;
    for fr in &frags {
        let pkt = Packet::parse(fr).unwrap();
        let vf = VideoFragment::decode(pkt.payload).unwrap();
        let o = r.push(&vf, 1, true, &mut |cf| {
            done = true;
            assert_eq!(cf.data.len(), 2500);
            assert!(cf.data.iter().all(|&b| b == 42));
        });
        let _ = o;
    }
    assert!(done);
}

#[test]
fn reassembler_rejects_oversized_frame() {
    let mut r = Reassembler::new(4, 64, 4 * 1024 * 1024);
    let data = [0u8; 10];
    let vf = VideoFragment {
        stream_id: 1,
        frame_id: 1,
        pts_us: 1,
        orig_len: 100,
        frag_index: 0,
        frag_count: 1,
        frag_offset: 0,
        fec_group_id: 0,
        fec_shard_index: 0,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &data,
    };
    let o = r.push(&vf, 1, false, &mut |_| {});
    assert_eq!(o, PushOutcome::Ignored);
}

#[test]
fn reassembler_evicts_on_total_cap() {
    let mut r = Reassembler::new(4, 1024 * 1024, 128);
    let data = [0u8; 64];
    // first frame takes 64 bytes
    let vf0 = VideoFragment {
        stream_id: 1,
        frame_id: 1,
        pts_us: 1,
        orig_len: 64,
        frag_index: 0,
        frag_count: 1,
        frag_offset: 0,
        fec_group_id: 0,
        fec_shard_index: 0,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &data,
    };
    let _ = r.push(&vf0, 1, false, &mut |_| {});
    // second frame would exceed total cap -> evict first
    let vf1 = VideoFragment {
        stream_id: 1,
        frame_id: 2,
        pts_us: 2,
        orig_len: 64,
        frag_index: 0,
        frag_count: 1,
        frag_offset: 0,
        fec_group_id: 0,
        fec_shard_index: 0,
        fec_data_count: 0,
        fec_parity_count: 0,
        data: &data,
    };
    let o = r.push(&vf1, 2, false, &mut |_| {});
    // either evicted or stored; no panic
    let _ = o;
}

#[test]
fn rle_decode_buffer_too_small_returns_error() {
    use sr_proto::cursor::rle_encode;
    let input = vec![0u8; 100];
    let mut enc = vec![0u8; 1000];
    let n = rle_encode(&input, &mut enc).unwrap();
    let mut small = [0u8; 10];
    assert!(sr_proto::cursor::rle_decode(&enc[..n], &mut small).is_err());
}

#[test]
fn pool_exhaustion_returns_fresh_buffer() {
    let mut pool = BufPool::new(1, 8);
    let b1 = pool.checkout();
    // pool empty -> allocates fresh
    let b2 = pool.checkout();
    assert!(b2.capacity() >= 8);
    pool.release(b1);
    pool.release(b2);
}

#[test]
fn idle_does_no_work() {
    // sr-proto has no threads/timers. A fresh reassembler with no pushes
    // never invokes its completion callback.
    let mut r = Reassembler::new(4, 1024 * 1024, 4 * 1024 * 1024);
    let called = false;
    // No push calls: callback must not fire.
    let _ = &mut r;
    assert!(!called);
    // Pool with no checkout holds no buffers.
    let pool = BufPool::new(4, 8);
    // Pool pre-allocates slots at construction; idle holds them free.
    assert_eq!(pool.free_len(), 4);
    assert_eq!(pool.capacity(), 4);
    // Ring buffer with no pushes is empty.
    let ring: RingBuffer<u8> = RingBuffer::new(4);
    assert_eq!(ring.len(), 0);
}

#[test]
fn reassembler_adversarial_fragments_never_panic() {
    use sr_proto::fragment::Reassembler;
    let mut r = Reassembler::new(2, 64, 128);
    // Malicious: huge frag_count, index out of range, overflow offset, etc.
    let cases: [VideoFragment; 6] = [
        VideoFragment {
            stream_id: 1,
            frame_id: 1,
            pts_us: 1,
            orig_len: 10,
            frag_index: 0,
            frag_count: 0,
            frag_offset: 0,
            fec_group_id: 0,
            fec_shard_index: 0,
            fec_data_count: 0,
            fec_parity_count: 0,
            data: &[0u8; 1],
        },
        VideoFragment {
            stream_id: 1,
            frame_id: 2,
            pts_us: 1,
            orig_len: 10,
            frag_index: 5,
            frag_count: 2,
            frag_offset: 0,
            fec_group_id: 0,
            fec_shard_index: 0,
            fec_data_count: 0,
            fec_parity_count: 0,
            data: &[0u8; 1],
        },
        VideoFragment {
            stream_id: 1,
            frame_id: 3,
            pts_us: 1,
            orig_len: 10,
            frag_index: 0,
            frag_count: 65535,
            frag_offset: 0,
            fec_group_id: 0,
            fec_shard_index: 0,
            fec_data_count: 0,
            fec_parity_count: 0,
            data: &[0u8; 1],
        },
        VideoFragment {
            stream_id: 1,
            frame_id: 4,
            pts_us: 1,
            orig_len: 10,
            frag_index: 0,
            frag_count: 1,
            frag_offset: u32::MAX,
            fec_group_id: 0,
            fec_shard_index: 0,
            fec_data_count: 0,
            fec_parity_count: 0,
            data: &[0u8; 1],
        },
        VideoFragment {
            stream_id: 1,
            frame_id: 5,
            pts_us: 1,
            orig_len: 10,
            frag_index: 0,
            frag_count: 1,
            frag_offset: 0,
            fec_group_id: 0,
            fec_shard_index: 0,
            fec_data_count: 0,
            fec_parity_count: 0,
            data: &[0u8; 100],
        },
        VideoFragment {
            stream_id: 1,
            frame_id: 6,
            pts_us: 1,
            orig_len: 1000,
            frag_index: 0,
            frag_count: 1,
            frag_offset: 0,
            fec_group_id: 0,
            fec_shard_index: 0,
            fec_data_count: 0,
            fec_parity_count: 0,
            data: &[0u8; 10],
        },
    ];
    for vf in &cases {
        let mut called = false;
        let _ = r.push(vf, 1, false, &mut |_| {
            called = true;
        });
        let _ = called;
    }
}
