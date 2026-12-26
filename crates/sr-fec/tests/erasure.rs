//! Randomized and exhaustive erasure-recovery tests through the public API.

use sr_fec::{Decoder, Encoder, FecError};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed ^ 0x9e37_79b9_7f4a_7c15)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }
    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| (self.next_u64() & 0xff) as u8).collect()
    }
}

/// Encode and recover from a subset of shards; check exact bytes.
fn roundtrip(
    k: usize,
    r: usize,
    shard_len: usize,
    erased: &[usize],
    seed: u64,
) -> Result<(), String> {
    let mut rng = Rng::new(seed);
    let mut enc = Encoder::new(k, r).map_err(|e| e.to_string())?;
    let mut dec = Decoder::new(k, r).map_err(|e| e.to_string())?;
    let data: Vec<Vec<u8>> = (0..k).map(|_| rng.bytes(shard_len)).collect();
    let data_refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
    let mut parity: Vec<Vec<u8>> = (0..r).map(|_| vec![0u8; shard_len]).collect();
    let mut parity_refs: Vec<&mut [u8]> = parity.iter_mut().map(|p| p.as_mut_slice()).collect();
    enc.encode(&data_refs, &mut parity_refs)
        .map_err(|e| e.to_string())?;

    let all: Vec<&[u8]> = data
        .iter()
        .map(|d| d.as_slice())
        .chain(parity.iter().map(|p| p.as_slice()))
        .collect();
    let received: Vec<(usize, &[u8])> = (0..k + r)
        .filter(|i| !erased.contains(i))
        .map(|i| (i, all[i]))
        .collect();
    let missing: Vec<usize> = erased.iter().copied().filter(|&i| i < k).collect();
    let mut outs: Vec<Vec<u8>> = missing.iter().map(|_| vec![0u8; shard_len]).collect();
    let mut out_refs: Vec<&mut [u8]> = outs.iter_mut().map(|o| o.as_mut_slice()).collect();
    dec.reconstruct(shard_len, &received, &missing, &mut out_refs)
        .map_err(|e| e.to_string())?;
    for (m, &idx) in missing.iter().enumerate() {
        if outs[m] != data[idx] {
            return Err(format!(
                "mismatch k={k} r={r} len={shard_len} erased={erased:?} data_idx={idx}"
            ));
        }
    }
    Ok(())
}

/// All subsets of size <= r over k + r indices (small grids).
fn all_subsets(n: usize, max_size: usize, mut f: impl FnMut(&[usize])) {
    fn rec(
        n: usize,
        max_size: usize,
        start: usize,
        cur: &mut Vec<usize>,
        f: &mut impl FnMut(&[usize]),
    ) {
        if cur.len() > max_size {
            return;
        }
        f(cur);
        if cur.len() == max_size {
            return;
        }
        for i in start..n {
            cur.push(i);
            rec(n, max_size, i + 1, cur, f);
            cur.pop();
        }
    }
    let mut cur = Vec::new();
    rec(n, max_size, 0, &mut cur, &mut f);
}

#[test]
fn exhaustive_erasure_patterns_small_grids() {
    let mut seed = 1u64;
    for k in 1..=5usize {
        for r in 1..=3usize {
            for shard_len in [1usize, 7, 16, 33, 100] {
                all_subsets(k + r, r, |erased| {
                    seed += 1;
                    if let Err(e) = roundtrip(k, r, shard_len, erased, seed) {
                        panic!("{e}");
                    }
                });
            }
        }
    }
}

#[test]
fn random_erasure_patterns_large_groups() {
    let mut rng = Rng::new(0xdead_beef);
    let ks = [4usize, 8, 12, 16, 24, 32, 48, 64];
    let rs = [1usize, 2, 3, 4, 8, 16];
    for _ in 0..120 {
        let k = ks[rng.below(ks.len())];
        let r = rs[rng.below(rs.len())].min(255 - k);
        let shard_len = 1 + rng.below(1400);
        // Erase between 1 and r shards at random.
        let num_erased = 1 + rng.below(r);
        let mut erased = Vec::new();
        while erased.len() < num_erased {
            let idx = rng.below(k + r);
            if !erased.contains(&idx) {
                erased.push(idx);
            }
        }
        let seed = rng.next_u64();
        if let Err(e) = roundtrip(k, r, shard_len, &erased, seed) {
            panic!("{e}");
        }
    }
}

#[test]
fn zero_erasure_and_no_missing_is_noop() {
    let k = 8;
    let r = 2;
    let data: Vec<Vec<u8>> = (0..k).map(|i| vec![i as u8; 64]).collect();
    let data_refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
    let mut parity = vec![vec![0u8; 64]; r];
    {
        let mut pref: Vec<&mut [u8]> = parity.iter_mut().map(|p| p.as_mut_slice()).collect();
        Encoder::new(k, r)
            .unwrap()
            .encode(&data_refs, &mut pref)
            .unwrap();
    }
    let all: Vec<&[u8]> = data
        .iter()
        .map(|d| d.as_slice())
        .chain(parity.iter().map(|p| p.as_slice()))
        .collect();
    let received: Vec<(usize, &[u8])> = all.iter().enumerate().map(|(i, s)| (i, *s)).collect();
    let mut dec = Decoder::new(k, r).unwrap();
    // No missing shards: Ok even with no output buffers.
    dec.reconstruct(64, &received, &[], &mut []).unwrap();
    // Only parity erased, nothing missing.
    let received_no_parity: Vec<(usize, &[u8])> = received[..k].to_vec();
    dec.reconstruct(64, &received_no_parity, &[], &mut [])
        .unwrap();
}

#[test]
fn works_with_zero_parity() {
    let k = 4;
    let mut enc = Encoder::new(k, 0).unwrap();
    let data: Vec<Vec<u8>> = (0..k).map(|i| vec![i as u8; 32]).collect();
    let refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
    enc.encode(&refs, &mut []).unwrap();
    let mut dec = Decoder::new(k, 0).unwrap();
    let received: Vec<(usize, &[u8])> = refs.iter().enumerate().map(|(i, s)| (i, *s)).collect();
    dec.reconstruct(32, &received, &[], &mut []).unwrap();
    // Missing a data shard cannot be recovered without parity.
    let mut out = vec![0u8; 32];
    let mut outs = [out.as_mut_slice()];
    let nine = [(0usize, refs[0]), (1, refs[1]), (2, refs[2])];
    assert_eq!(
        dec.reconstruct(32, &nine, &[3], &mut outs),
        Err(FecError::TooFewShards { have: 3, need: 4 })
    );
    out[0] = 0;
}

#[test]
fn k_eq_1_works() {
    let mut enc = Encoder::new(1, 3).unwrap();
    let data = [vec![0xabu8; 50]];
    let refs: [&[u8]; 1] = [data[0].as_slice()];
    let mut parity = vec![vec![0u8; 50]; 3];
    {
        let mut pref: Vec<&mut [u8]> = parity.iter_mut().map(|p| p.as_mut_slice()).collect();
        enc.encode(&refs, &mut pref).unwrap();
    }
    let mut dec = Decoder::new(1, 3).unwrap();
    let mut out = vec![0u8; 50];
    let mut outs = [out.as_mut_slice()];
    // Recover from parity shard 2 only.
    let rec: [(usize, &[u8]); 1] = [(3, parity[2].as_slice())];
    dec.reconstruct(50, &rec, &[0], &mut outs).unwrap();
    assert_eq!(out, data[0]);
}

#[test]
fn received_shard_order_and_all_shards_available() {
    let k = 4;
    let r = 2;
    let mut enc = Encoder::new(k, r).unwrap();
    let data: Vec<Vec<u8>> = (0..k).map(|i| vec![(i + 1) as u8; 40]).collect();
    let refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
    let mut parity = vec![vec![0u8; 40]; r];
    {
        let mut pref: Vec<&mut [u8]> = parity.iter_mut().map(|p| p.as_mut_slice()).collect();
        enc.encode(&refs, &mut pref).unwrap();
    }
    let all: Vec<&[u8]> = data
        .iter()
        .map(|d| d.as_slice())
        .chain(parity.iter().map(|p| p.as_slice()))
        .collect();
    // Reversed order with more than k shards; recover shards 0 and 2.
    let received: Vec<(usize, &[u8])> = (0..k + r).rev().map(|i| (i, all[i])).collect();
    let mut out0 = vec![0u8; 40];
    let mut out2 = vec![0u8; 40];
    let mut outs = [out0.as_mut_slice(), out2.as_mut_slice()];
    Decoder::new(k, r)
        .unwrap()
        .reconstruct(40, &received, &[0, 2], &mut outs)
        .unwrap();
    assert_eq!(out0, data[0]);
    assert_eq!(out2, data[2]);
}

#[test]
fn variable_length_packets_roundtrip() {
    let mut rng = Rng::new(77);
    for k in [4usize, 8, 16] {
        for r in [1usize, 2, 4] {
            for _ in 0..10 {
                let lengths: Vec<usize> = (0..k).map(|_| 1 + rng.below(1200)).collect();
                let max_len = *lengths.iter().max().unwrap();
                let data: Vec<Vec<u8>> = lengths.iter().map(|&l| rng.bytes(l)).collect();
                let mut enc = Encoder::new(k, r).unwrap();
                let mut parity = vec![vec![0u8; max_len]; r];
                let data_refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
                let mut parity_refs: Vec<&mut [u8]> =
                    parity.iter_mut().map(|p| p.as_mut_slice()).collect();
                let used = enc.encode_packets(&data_refs, &mut parity_refs).unwrap();
                assert_eq!(used, max_len);

                // Padded shards for the decoder.
                let padded: Vec<Vec<u8>> = data
                    .iter()
                    .chain(parity.iter())
                    .map(|s| {
                        let mut v = vec![0u8; max_len];
                        v[..s.len()].copy_from_slice(s);
                        v
                    })
                    .collect();
                // Erase some data shards and maybe some parity shards.
                let lose_data = 1 + rng.below(k.min(r));
                let mut erased: Vec<usize> = Vec::new();
                while erased.len() < lose_data {
                    let i = rng.below(k);
                    if !erased.contains(&i) {
                        erased.push(i);
                    }
                }
                erased.sort_unstable();
                let mut received: Vec<(usize, &[u8])> = Vec::new();
                for (i, shard) in padded.iter().enumerate() {
                    if !erased.contains(&i) || i >= k && rng.below(2) == 0 {
                        // keep enough: data shards not erased plus all parity
                        received.push((i, shard.as_slice()));
                    }
                }
                let missing: Vec<usize> = erased.clone();
                let mut outs: Vec<Vec<u8>> =
                    missing.iter().map(|&i| vec![0u8; lengths[i]]).collect();
                let mut out_refs: Vec<&mut [u8]> =
                    outs.iter_mut().map(|o| o.as_mut_slice()).collect();
                let mut dec = Decoder::new(k, r).unwrap();
                dec.reconstruct_packets(&received, &lengths, &missing, &mut out_refs)
                    .unwrap();
                for (m, &idx) in missing.iter().enumerate() {
                    assert_eq!(outs[m], data[idx], "k={k} r={r} idx={idx}");
                }
            }
        }
    }
}

#[test]
fn reconstruct_packets_reuses_scratch_and_handles_out_of_order() {
    let k = 6;
    let r = 3;
    let lengths = [100usize, 1200, 7, 533, 1200, 1];
    let max_len = 1200;
    let data: Vec<Vec<u8>> = lengths
        .iter()
        .map(|&l| (0..l).map(|i| (i * 7 + l) as u8).collect())
        .collect();
    let data_refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
    let mut enc = Encoder::new(k, r).unwrap();
    let mut parity = vec![vec![0u8; max_len]; r];
    {
        let mut pref: Vec<&mut [u8]> = parity.iter_mut().map(|p| p.as_mut_slice()).collect();
        enc.encode_packets(&data_refs, &mut pref).unwrap();
    }
    let padded: Vec<Vec<u8>> = data
        .iter()
        .chain(parity.iter())
        .map(|s| {
            let mut v = vec![0u8; max_len];
            v[..s.len()].copy_from_slice(s);
            v
        })
        .collect();
    let mut received: Vec<(usize, &[u8])> = Vec::new();
    for (i, s) in padded.iter().enumerate() {
        if i == 0 || i == 1 || i == 4 {
            continue; // erase two data shards and parity 4? (4 is data)
        }
        received.push((i, s.as_slice()));
    }
    let mut dec = Decoder::new(k, r).unwrap();
    for _ in 0..2 {
        let mut o0 = vec![0u8; lengths[1]];
        let mut o1 = vec![0u8; lengths[4]];
        {
            let mut outs = [o0.as_mut_slice(), o1.as_mut_slice()];
            dec.reconstruct_packets(&received, &lengths, &[1, 4], &mut outs)
                .unwrap();
        }
        assert_eq!(o0, data[1]);
        assert_eq!(o1, data[4]);
    }
}

#[test]
fn mismatched_shard_lengths_rejected() {
    let k = 4;
    let r = 2;
    let mut enc = Encoder::new(k, r).unwrap();
    let data = [vec![1u8; 10], vec![2u8; 10], vec![3u8; 9], vec![4u8; 10]];
    let refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
    let mut parity = vec![vec![0u8; 10]; r];
    let mut pref: Vec<&mut [u8]> = parity.iter_mut().map(|p| p.as_mut_slice()).collect();
    assert_eq!(
        enc.encode(&refs, &mut pref),
        Err(FecError::LengthMismatch {
            expected: 10,
            got: 9
        })
    );
    // Parity buffer too small.
    let mut p_small = vec![vec![0u8; 5]; r];
    let mut pref_small: Vec<&mut [u8]> = p_small.iter_mut().map(|p| p.as_mut_slice()).collect();
    let ok_data = [vec![1u8; 10], vec![2u8; 10], vec![3u8; 10], vec![4u8; 10]];
    let ok_refs: Vec<&[u8]> = ok_data.iter().map(|d| d.as_slice()).collect();
    assert_eq!(
        enc.encode(&ok_refs, &mut pref_small),
        Err(FecError::BufferTooSmall { needed: 10, got: 5 })
    );
}

#[test]
fn error_cases() {
    assert!(Encoder::new(0, 1).is_err());
    assert!(Encoder::new(250, 7).is_err());
    assert!(Decoder::new(0, 0).is_err());
    assert!(Encoder::new(64, 16).is_ok());

    let mut enc = Encoder::new(4, 2).unwrap();
    let data: Vec<Vec<u8>> = (0..4).map(|i| vec![i as u8; 16]).collect();
    let refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
    // Wrong data count.
    assert!(matches!(
        enc.encode(
            &refs[..3],
            &mut [vec![0u8; 16].as_mut_slice(), vec![0u8; 16].as_mut_slice()]
        ),
        Err(FecError::ShardCountMismatch {
            expected: 4,
            got: 3
        })
    ));
    // Wrong parity count.
    assert!(matches!(
        enc.encode(&refs, &mut [vec![0u8; 16].as_mut_slice()]),
        Err(FecError::ShardCountMismatch {
            expected: 2,
            got: 1
        })
    ));

    let mut dec = Decoder::new(4, 2).unwrap();
    let mut out = vec![0u8; 16];
    let mut outs = [out.as_mut_slice()];
    // Out-of-range received index.
    let rec: Vec<(usize, &[u8])> = (0..3)
        .map(|i| (i, data[i].as_slice()))
        .chain([(6usize, data[0].as_slice())])
        .collect();
    assert_eq!(
        dec.reconstruct(16, &rec, &[3], &mut outs),
        Err(FecError::InvalidIndex(6))
    );
    // Duplicate received index.
    let rec: Vec<(usize, &[u8])> = [
        (0, data[0].as_slice()),
        (0, data[0].as_slice()),
        (1, data[1].as_slice()),
        (2, data[2].as_slice()),
    ]
    .to_vec();
    assert_eq!(
        dec.reconstruct(16, &rec, &[3], &mut outs),
        Err(FecError::DuplicateIndex(0))
    );
    // Too few shards.
    let rec: Vec<(usize, &[u8])> = (0..3).map(|i| (i, data[i].as_slice())).collect();
    assert_eq!(
        dec.reconstruct(16, &rec, &[3], &mut outs),
        Err(FecError::TooFewShards { have: 3, need: 4 })
    );
    // Missing index out of range.
    let rec: Vec<(usize, &[u8])> = (0..4).map(|i| (i, data[i].as_slice())).collect();
    assert_eq!(
        dec.reconstruct(16, &rec, &[4], &mut outs),
        Err(FecError::InvalidIndex(4))
    );
    // Output buffer too small.
    let mut tiny = [0u8; 8];
    let mut tiny_out = [tiny.as_mut_slice()];
    assert_eq!(
        dec.reconstruct(16, &rec, &[3], &mut tiny_out),
        Err(FecError::BufferTooSmall { needed: 16, got: 8 })
    );
    // Mismatched out count.
    assert_eq!(
        dec.reconstruct(16, &rec, &[1, 2], &mut outs),
        Err(FecError::ShardCountMismatch {
            expected: 2,
            got: 1
        })
    );
    // Received shard too short.
    let short = [0u8; 8];
    let rec: Vec<(usize, &[u8])> = [
        (0, data[0].as_slice()),
        (1, data[1].as_slice()),
        (2, data[2].as_slice()),
        (3, short.as_slice()),
    ]
    .to_vec();
    assert_eq!(
        dec.reconstruct(16, &rec, &[3], &mut outs),
        Err(FecError::LengthMismatch {
            expected: 16,
            got: 8
        })
    );
    // Duplicate missing index.
    let rec: Vec<(usize, &[u8])> = (0..4).map(|i| (i, data[i].as_slice())).collect();
    let mut o1 = vec![0u8; 16];
    let mut o2 = vec![0u8; 16];
    let mut two = [o1.as_mut_slice(), o2.as_mut_slice()];
    assert_eq!(
        dec.reconstruct(16, &rec, &[1, 1], &mut two),
        Err(FecError::DuplicateIndex(1))
    );
}

#[test]
fn large_group_k64_r16() {
    let k = 64;
    let r = 16;
    let shard_len = 1200;
    let mut rng = Rng::new(4242);
    let data: Vec<Vec<u8>> = (0..k).map(|_| rng.bytes(shard_len)).collect();
    let refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
    let mut enc = Encoder::new(k, r).unwrap();
    let mut parity = vec![vec![0u8; shard_len]; r];
    {
        let mut pref: Vec<&mut [u8]> = parity.iter_mut().map(|p| p.as_mut_slice()).collect();
        enc.encode(&refs, &mut pref).unwrap();
    }
    let all: Vec<&[u8]> = data
        .iter()
        .map(|d| d.as_slice())
        .chain(parity.iter().map(|p| p.as_slice()))
        .collect();
    // Erase 8 data shards + 8 parity shards (worst case: recover from 8 data + 8 parity).
    let erased: Vec<usize> = (0..8).chain(k + 8..k + 16).collect();
    let received: Vec<(usize, &[u8])> = (0..k + r)
        .filter(|i| !erased.contains(i))
        .map(|i| (i, all[i]))
        .collect();
    let missing: Vec<usize> = (0..8).collect();
    let mut outs = vec![vec![0u8; shard_len]; 8];
    let mut out_refs: Vec<&mut [u8]> = outs.iter_mut().map(|o| o.as_mut_slice()).collect();
    Decoder::new(k, r)
        .unwrap()
        .reconstruct(shard_len, &received, &missing, &mut out_refs)
        .unwrap();
    for i in 0..8 {
        assert_eq!(outs[i], data[i]);
    }
}

#[test]
fn recover_all_data_from_parity_only() {
    let k = 16;
    let r = 16;
    let shard_len = 512;
    let mut rng = Rng::new(9);
    let data: Vec<Vec<u8>> = (0..k).map(|_| rng.bytes(shard_len)).collect();
    let refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
    let mut parity = vec![vec![0u8; shard_len]; r];
    {
        let mut pref: Vec<&mut [u8]> = parity.iter_mut().map(|p| p.as_mut_slice()).collect();
        Encoder::new(k, r)
            .unwrap()
            .encode(&refs, &mut pref)
            .unwrap();
    }
    let received: Vec<(usize, &[u8])> = parity
        .iter()
        .enumerate()
        .map(|(j, p)| (k + j, p.as_slice()))
        .collect();
    let missing: Vec<usize> = (0..k).collect();
    let mut outs = vec![vec![0u8; shard_len]; k];
    let mut out_refs: Vec<&mut [u8]> = outs.iter_mut().map(|o| o.as_mut_slice()).collect();
    Decoder::new(k, r)
        .unwrap()
        .reconstruct(shard_len, &received, &missing, &mut out_refs)
        .unwrap();
    for i in 0..k {
        assert_eq!(outs[i], data[i]);
    }
}
