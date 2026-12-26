//! Throughput benchmark for sr-fec (no external harness).
//!
//! Run with: `cargo bench -p sr-fec` or
//! `cargo run --release --bench throughput -p sr-fec`.
//! Measures encode GB/s of input data and decode GB/s of recovered data for
//! typical streaming group sizes.

use std::hint::black_box;
use std::time::Instant;

use sr_fec::{Decoder, Encoder};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn bench_encode(k: usize, r: usize, shard_len: usize) -> (f64, f64) {
    let mut rng = Rng(0x1234_5678);
    let data: Vec<Vec<u8>> = (0..k)
        .map(|_| (0..shard_len).map(|_| rng.next() as u8).collect())
        .collect();
    let refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
    let mut parity = vec![vec![0u8; shard_len]; r];
    let mut pref: Vec<&mut [u8]> = parity.iter_mut().map(|p| p.as_mut_slice()).collect();
    let mut enc = Encoder::new(k, r).unwrap();
    // Warmup.
    for _ in 0..10 {
        enc.encode(&refs, &mut pref).unwrap();
    }
    let bytes_per_iter = (k * shard_len) as f64;
    let mut iters = 0u64;
    let start = Instant::now();
    let mut elapsed = 0f64;
    while elapsed < 0.15 {
        for _ in 0..20 {
            enc.encode(black_box(&refs), &mut pref).unwrap();
        }
        iters += 20;
        elapsed = start.elapsed().as_secs_f64();
    }
    let gbps = bytes_per_iter * iters as f64 / elapsed / 1e9;
    let _ = black_box(&parity);
    (gbps, elapsed / iters as f64 * 1e6)
}

fn bench_decode(k: usize, r: usize, shard_len: usize, n_erased: usize) -> (f64, f64) {
    let mut rng = Rng(0x8765_4321);
    let data: Vec<Vec<u8>> = (0..k)
        .map(|_| (0..shard_len).map(|_| rng.next() as u8).collect())
        .collect();
    let refs: Vec<&[u8]> = data.iter().map(|d| d.as_slice()).collect();
    let mut parity = vec![vec![0u8; shard_len]; r];
    {
        let mut pref: Vec<&mut [u8]> = parity.iter_mut().map(|p| p.as_mut_slice()).collect();
        Encoder::new(k, r)
            .unwrap()
            .encode(&refs, &mut pref)
            .unwrap();
    }
    let all: Vec<&[u8]> = data
        .iter()
        .map(|d| d.as_slice())
        .chain(parity.iter().map(|p| p.as_slice()))
        .collect();
    // Erase the first n_erased data shards (needs the parity rows, dense inverse).
    let n_erased = n_erased.min(r).min(k);
    let erased: Vec<usize> = (0..n_erased).collect();
    let received: Vec<(usize, &[u8])> = (0..k + r)
        .filter(|i| !erased.contains(i))
        .map(|i| (i, all[i]))
        .collect();
    let missing: Vec<usize> = (0..n_erased).collect();
    let mut outs = vec![vec![0u8; shard_len]; n_erased];
    let mut out_refs: Vec<&mut [u8]> = outs.iter_mut().map(|o| o.as_mut_slice()).collect();
    let mut dec = Decoder::new(k, r).unwrap();
    for _ in 0..10 {
        dec.reconstruct(shard_len, &received, &missing, &mut out_refs)
            .unwrap();
    }
    let bytes_per_iter = (n_erased * shard_len).max(shard_len) as f64;
    let mut iters = 0u64;
    let start = Instant::now();
    let mut elapsed = 0f64;
    while elapsed < 0.15 {
        for _ in 0..20 {
            dec.reconstruct(black_box(shard_len), &received, &missing, &mut out_refs)
                .unwrap();
        }
        iters += 20;
        elapsed = start.elapsed().as_secs_f64();
    }
    let gbps = bytes_per_iter * iters as f64 / elapsed / 1e9;
    let _ = black_box(&outs);
    (gbps, elapsed / iters as f64 * 1e6)
}

fn main() {
    let kernel = Encoder::new(4, 1).unwrap().kernel_name();
    let shard_len = 1200;
    println!("sr-fec throughput benchmark (shard = {shard_len} B, kernel = {kernel})");
    println!("kind       k    r   erased   input GB/s   recovered GB/s   us/group");
    let ks = [4usize, 8, 16, 32, 64];
    let rs = [1usize, 2, 4, 8];
    for &k in &ks {
        for &r in &rs {
            if k + r > 256 {
                continue;
            }
            let (gbps, us) = bench_encode(k, r, shard_len);
            println!("encode  {k:4} {r:4}      -    {gbps:9.2}                    {us:8.2}");
            for &erased in &[1usize, (r / 2).max(1)] {
                let (dgbps, dus) = bench_decode(k, r, shard_len, erased);
                println!(
                    "decode  {k:4} {r:4} {erased:6}                  {dgbps:9.2}      {dus:8.2}"
                );
            }
        }
    }
    // Larger shards to show peak bandwidth (8 KiB = intra-frame FEC chunks).
    for &shard_len in &[8192usize, 16384] {
        for &(k, r) in &[(8usize, 2usize), (16, 4), (32, 8)] {
            let (gbps, _) = bench_encode(k, r, shard_len);
            println!("encode  {k:4} {r:4}      -    {gbps:9.2}   (shard {shard_len} B)");
        }
    }
}
