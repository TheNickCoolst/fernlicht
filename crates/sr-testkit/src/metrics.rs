//! Fixed-memory latency histogram and simple statistics helpers.
//!
//! The histogram uses 2048 buckets: 64 linear buckets for 0..=63 µs and then
//! 16 sub-buckets per power-of-two octave. Recording is O(1) and performs no
//! allocation; percentiles are exact to within one sub-bucket (about 6 % for
//! values in the upper octaves, stored as the bucket midpoint).

/// Number of buckets in [`LatencyHistogram`].
pub const BUCKETS: usize = 2048;
const LINEAR_BUCKETS: usize = 64;
const SUB_BITS: u32 = 4;
const SUB_BUCKETS: usize = 1 << SUB_BITS;

/// Log-linear latency histogram in microseconds.
#[derive(Debug, Clone)]
pub struct LatencyHistogram {
    counts: Box<[u64; BUCKETS]>,
    total: u64,
    sum: u64,
    min: u64,
    max: u64,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl LatencyHistogram {
    /// Create an empty histogram.
    /// Create an empty histogram.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_testkit::metrics::LatencyHistogram;
    /// let mut h = LatencyHistogram::new();
    /// h.record_us(100);
    /// assert_eq!(h.count(), 1);
    /// ```
    pub fn new() -> Self {
        LatencyHistogram {
            counts: Box::new([0u64; BUCKETS]),
            total: 0,
            sum: 0,
            min: u64::MAX,
            max: 0,
        }
    }

    fn bucket_for(us: u64) -> usize {
        if us < LINEAR_BUCKETS as u64 {
            return us as usize;
        }
        let e = 63 - us.leading_zeros(); // floor(log2(us)) >= 6
        let sub = ((us >> (e - SUB_BITS)) & (SUB_BUCKETS as u64 - 1)) as usize;
        let idx = LINEAR_BUCKETS + ((e - 6) as usize) * SUB_BUCKETS + sub;
        idx.min(BUCKETS - 1)
    }

    /// Representative value (bucket midpoint) for a bucket index.
    fn bucket_value(idx: usize) -> u64 {
        if idx < LINEAR_BUCKETS {
            return idx as u64;
        }
        let rel = idx - LINEAR_BUCKETS;
        let e = 6 + (rel / SUB_BUCKETS) as u32;
        let sub = (rel % SUB_BUCKETS) as u32;
        let low = 1u64 << e;
        let width = 1u64 << (e - SUB_BITS);
        let lo = low + (sub as u64) * width;
        lo + width / 2
    }

    /// Record one latency sample in microseconds.
    pub fn record_us(&mut self, us: u64) {
        let idx = Self::bucket_for(us);
        self.counts[idx] += 1;
        self.total += 1;
        self.sum = self.sum.saturating_add(us);
        if us < self.min {
            self.min = us;
        }
        if us > self.max {
            self.max = us;
        }
    }

    /// Number of recorded samples.
    pub fn count(&self) -> u64 {
        self.total
    }

    /// Arithmetic mean in microseconds (0 when empty).
    pub fn mean_us(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.sum as f64 / self.total as f64
        }
    }

    /// Smallest recorded sample (0 when empty).
    pub fn min_us(&self) -> u64 {
        if self.total == 0 {
            0
        } else {
            self.min
        }
    }

    /// Largest recorded sample (0 when empty).
    pub fn max_us(&self) -> u64 {
        self.max
    }

    /// Percentile in microseconds: `q` in 0.0..=1.0 (0.5 = p50, 0.95 = p95).
    ///
    /// Returns the bucket midpoint of the bucket that contains the requested
    /// rank. Empty histogram returns 0.
    pub fn percentile_us(&self, q: f64) -> u64 {
        if self.total == 0 {
            return 0;
        }
        let q = q.clamp(0.0, 1.0);
        // Rank as 1-based sample count; q == 0 returns the first sample.
        let target = ((q * self.total as f64).ceil() as u64).clamp(1, self.total);
        let mut cum = 0u64;
        for (idx, &c) in self.counts.iter().enumerate() {
            if c == 0 {
                continue;
            }
            cum += c;
            if cum >= target {
                return Self::bucket_value(idx);
            }
        }
        self.max
    }

    /// One-line summary: `n=... p50=...us p95=...us p99=...us max=...us mean=...us`.
    pub fn summary(&self) -> String {
        format!(
            "n={} p50={}us p95={}us p99={}us max={}us mean={:.1}us",
            self.count(),
            self.percentile_us(0.50),
            self.percentile_us(0.95),
            self.percentile_us(0.99),
            self.max_us(),
            self.mean_us()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted_percentile(samples: &mut [u64], q: f64) -> u64 {
        samples.sort_unstable();
        let idx = ((q * samples.len() as f64).ceil() as usize).clamp(1, samples.len()) - 1;
        samples[idx]
    }

    #[test]
    fn empty_histogram() {
        let h = LatencyHistogram::new();
        assert_eq!(h.count(), 0);
        assert_eq!(h.mean_us(), 0.0);
        assert_eq!(h.percentile_us(0.5), 0);
        assert_eq!(h.max_us(), 0);
        assert!(h.summary().contains("n=0"));
    }

    #[test]
    fn bucket_mapping_is_monotonic() {
        let mut last = 0usize;
        for v in [
            0u64,
            1,
            63,
            64,
            65,
            100,
            127,
            128,
            1000,
            16_000,
            10_000_000,
            u64::MAX / 2,
        ] {
            let b = LatencyHistogram::bucket_for(v);
            assert!(b >= last, "bucket for {v} went backwards");
            last = b;
        }
        assert_eq!(LatencyHistogram::bucket_for(0), 0);
        assert_eq!(LatencyHistogram::bucket_for(63), 63);
        assert!(LatencyHistogram::bucket_for(64) >= 64);
        assert!(LatencyHistogram::bucket_for(10_000_000) < BUCKETS);
    }

    #[test]
    fn percentiles_match_sorted_samples_within_bucket_error() {
        let mut samples: Vec<u64> = Vec::new();
        let mut state = 0x1234_5678u64;
        for i in 0..10_000u64 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            // Mix small and larger latencies (0..40 ms).
            let v = match i % 4 {
                0 => state % 100,
                1 => 100 + state % 2_000,
                2 => 2_000 + state % 10_000,
                _ => 12_000 + state % 28_000,
            };
            samples.push(v);
            // record after clone so sorted_percentile can reorder another copy
        }
        let mut h = LatencyHistogram::new();
        for &v in &samples {
            h.record_us(v);
        }
        assert_eq!(h.count(), samples.len() as u64);
        assert_eq!(h.max_us(), *samples.iter().max().unwrap());
        assert_eq!(h.min_us(), *samples.iter().min().unwrap());
        let mean_expect = samples.iter().map(|&v| v as f64).sum::<f64>() / samples.len() as f64;
        assert!((h.mean_us() - mean_expect).abs() < 1e-6);

        let mut sorted = samples.clone();
        for q in [0.0, 0.1, 0.25, 0.5, 0.75, 0.9, 0.95, 0.99, 1.0] {
            let expect = sorted_percentile(&mut sorted, q);
            let got = h.percentile_us(q);
            let tol = (expect / 12).max(2);
            assert!(
                got.abs_diff(expect) <= tol,
                "q={q}: got {got}, want {expect} ± {tol}"
            );
        }
    }

    #[test]
    fn small_values_are_exact() {
        let mut h = LatencyHistogram::new();
        for v in 0..64u64 {
            h.record_us(v);
        }
        assert_eq!(h.percentile_us(0.0), 0);
        assert_eq!(h.percentile_us(0.5), 31);
        assert_eq!(h.percentile_us(1.0), 63);
        assert_eq!(h.max_us(), 63);
        assert_eq!(h.min_us(), 0);
    }

    #[test]
    fn summary_format() {
        let mut h = LatencyHistogram::new();
        h.record_us(1000);
        h.record_us(2000);
        let s = h.summary();
        assert!(s.starts_with("n=2 "), "{s}");
        assert!(s.contains("p50="), "{s}");
        assert!(s.contains("max=2000us"), "{s}");
        assert!(s.contains("mean=1500.0us"), "{s}");
    }

    #[test]
    fn empty_min_is_zero() {
        let h = LatencyHistogram::new();
        assert_eq!(h.min_us(), 0);
        assert_eq!(h.max_us(), 0);
    }

    #[test]
    fn record_max_does_not_panic() {
        let mut h = LatencyHistogram::new();
        h.record_us(u64::MAX);
        assert_eq!(h.count(), 1);
        assert_eq!(h.min_us(), u64::MAX);
        assert_eq!(h.max_us(), u64::MAX);
        assert!(h.percentile_us(0.5) > 0);
        assert!(LatencyHistogram::bucket_for(u64::MAX) < BUCKETS);
    }

    #[test]
    fn percentile_clamps_q() {
        let mut h = LatencyHistogram::new();
        h.record_us(10);
        h.record_us(20);
        assert_eq!(h.percentile_us(-1.0), h.percentile_us(0.0));
        assert_eq!(h.percentile_us(2.0), h.percentile_us(1.0));
    }

    #[test]
    fn monotonic_buckets_include_extremes() {
        let mut last = 0usize;
        for v in [0u64, 1, u64::MAX / 2, u64::MAX] {
            let b = LatencyHistogram::bucket_for(v);
            assert!(b >= last);
            assert!(b < BUCKETS);
            last = b;
        }
    }

    #[test]
    fn default_matches_new() {
        let a = LatencyHistogram::default();
        let b = LatencyHistogram::new();
        assert_eq!(a.count(), b.count());
        assert_eq!(a.mean_us(), b.mean_us());
    }

    #[test]
    #[ignore]
    fn bench_metrics_record_percentile() {
        let mut h = LatencyHistogram::new();
        let iters = 1_000_000u32;
        let t = std::time::Instant::now();
        for i in 0..iters {
            h.record_us((i as u64 * 37) % 40_000);
        }
        let us = t.elapsed().as_micros();
        println!(
            "metrics record: {} iters in {} us = {:.2} ns/op",
            iters,
            us,
            us as f64 * 1000.0 / iters as f64
        );
        let t = std::time::Instant::now();
        for _ in 0..1000 {
            let _ = h.percentile_us(0.99);
        }
        let us = t.elapsed().as_micros();
        println!(
            "metrics p99 x1000: {} us = {:.2} us/call",
            us,
            us as f64 / 1000.0
        );
    }
}
