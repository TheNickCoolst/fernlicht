//! Process metrics: own CPU time and RSS, cfg-gated per OS. Failure yields 0.

use std::time::Instant;

/// Sample process CPU time (microseconds) and resident set size (bytes).
pub fn sample() -> (u64, u64) {
    imp::sample()
}

/// Tracks CPU percent over intervals using wall-clock time and process CPU
/// time deltas.
pub struct CpuMeter {
    last_cpu_us: u64,
    last_instant: Instant,
}

impl Default for CpuMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuMeter {
    /// Start measuring from now.
    pub fn new() -> Self {
        let (cpu_us, _) = sample();
        CpuMeter {
            last_cpu_us: cpu_us,
            last_instant: Instant::now(),
        }
    }

    /// Percent of one core used since the last call (0.0..=100.0 * cores).
    pub fn percent(&mut self) -> f64 {
        let (cpu_us, _) = sample();
        let now = Instant::now();
        let wall_us = now.duration_since(self.last_instant).as_micros() as u64;
        let dcpu = cpu_us.saturating_sub(self.last_cpu_us);
        self.last_cpu_us = cpu_us;
        self.last_instant = now;
        if wall_us == 0 {
            0.0
        } else {
            dcpu as f64 * 100.0 / wall_us as f64
        }
    }
}

/// Resident set size in MiB.
pub fn rss_mb() -> f64 {
    sample().1 as f64 / (1024.0 * 1024.0)
}

#[cfg(target_os = "macos")]
mod imp {
    use core::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TimeValue {
        seconds: i32,
        microseconds: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct MachTaskBasicInfo64 {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: TimeValue,
        system_time: TimeValue,
        policy: i32,
        suspend_count: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Timeval {
        tv_sec: i64,
        tv_usec: i32,
    }

    /// `struct rusage` on Darwin: two `timeval`s followed by 16 `long`s.
    #[repr(C)]
    struct Rusage {
        ru_utime: Timeval,
        ru_stime: Timeval,
        ru_maxrss: i64,
        _rest: [i64; 16],
    }

    extern "C" {
        static mach_task_self_: u32;
        fn task_info(
            target_task: u32,
            flavor: u32,
            task_info_out: *mut c_void,
            task_info_out_cnt: *mut u32,
        ) -> i32;
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }

    const TASK_BASIC_INFO_64: u32 = 5;
    const RUSAGE_SELF: i32 = 0;

    pub fn sample() -> (u64, u64) {
        // CPU time comes from getrusage: precise process-wide user+system time.
        let mut cpu_us = 0u64;
        let mut ru = Rusage {
            ru_utime: Timeval::default(),
            ru_stime: Timeval::default(),
            ru_maxrss: 0,
            _rest: [0; 16],
        };
        if unsafe { getrusage(RUSAGE_SELF, &mut ru) } == 0 {
            let u = (ru.ru_utime.tv_sec.max(0) as u64)
                .saturating_mul(1_000_000)
                .saturating_add(ru.ru_utime.tv_usec.max(0) as u64);
            let s = (ru.ru_stime.tv_sec.max(0) as u64)
                .saturating_mul(1_000_000)
                .saturating_add(ru.ru_stime.tv_usec.max(0) as u64);
            cpu_us = u.saturating_add(s);
        }
        // RSS comes from the Mach task info.
        let mut rss = 0u64;
        let mut info = MachTaskBasicInfo64::default();
        let mut count = (core::mem::size_of::<MachTaskBasicInfo64>() / 4) as u32;
        let kr = unsafe {
            task_info(
                mach_task_self_,
                TASK_BASIC_INFO_64,
                &mut info as *mut MachTaskBasicInfo64 as *mut c_void,
                &mut count,
            )
        };
        if kr == 0 {
            rss = info.resident_size;
        }
        (cpu_us, rss)
    }
}

#[cfg(target_os = "linux")]
mod imp {
    pub fn sample() -> (u64, u64) {
        let mut cpu_us = 0u64;
        let mut rss = 0u64;
        if let Ok(stat) = std::fs::read_to_string("/proc/self/stat") {
            if let Some(idx) = stat.rfind(')') {
                let rest: Vec<&str> = stat[idx + 1..].split_whitespace().collect();
                // Field 3 (state) is rest[0]; utime = field 14 -> rest[11],
                // stime = field 15 -> rest[12]. Ticks are USER_HZ = 100.
                if rest.len() > 12 {
                    let ut: u64 = rest[11].parse().unwrap_or(0);
                    let st: u64 = rest[12].parse().unwrap_or(0);
                    cpu_us = ut.saturating_add(st).saturating_mul(10_000);
                }
            }
        }
        if let Ok(statm) = std::fs::read_to_string("/proc/self/statm") {
            let mut it = statm.split_whitespace();
            let _size = it.next();
            if let Some(r) = it.next() {
                let pages: u64 = r.parse().unwrap_or(0);
                rss = pages.saturating_mul(4096);
            }
        }
        (cpu_us, rss)
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use core::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessTimes(
            process: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    fn to_u64(f: FileTime) -> u64 {
        ((f.high as u64) << 32) | f.low as u64
    }

    pub fn sample() -> (u64, u64) {
        let mut cpu_us = 0u64;
        let mut rss = 0u64;
        unsafe {
            let h = GetCurrentProcess();
            let mut pmc = ProcessMemoryCounters {
                cb: 0,
                page_fault_count: 0,
                peak_working_set_size: 0,
                working_set_size: 0,
                quota_peak_paged_pool_usage: 0,
                quota_paged_pool_usage: 0,
                quota_peak_non_paged_pool_usage: 0,
                quota_non_paged_pool_usage: 0,
                pagefile_usage: 0,
                peak_pagefile_usage: 0,
            };
            pmc.cb = core::mem::size_of::<ProcessMemoryCounters>() as u32;
            if K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb) != 0 {
                rss = pmc.working_set_size as u64;
            }
            let mut creation = FileTime::default();
            let mut exit = FileTime::default();
            let mut kernel = FileTime::default();
            let mut user = FileTime::default();
            if GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user) != 0 {
                // 100 ns units -> microseconds
                cpu_us = to_u64(kernel).saturating_add(to_u64(user)) / 10;
            }
        }
        (cpu_us, rss)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod imp {
    pub fn sample() -> (u64, u64) {
        (0, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_returns_plausible_values() {
        // A fresh Linux process can still be below the first 10 ms CPU tick.
        // Exercise the sampler until a tick is visible, with a bounded wait.
        let start = std::time::Instant::now();
        let (cpu, rss) = loop {
            let values = sample();
            if values.0 > 0 || start.elapsed() >= std::time::Duration::from_secs(1) {
                break values;
            }
        };
        assert!(cpu > 0, "cpu time should be positive on supported OSes");
        assert!(rss > 0, "rss should be positive on supported OSes");
    }

    #[test]
    fn cpu_meter_returns_non_negative() {
        let mut m = CpuMeter::new();
        // Use a real time window so the microsecond CPU sample is meaningful
        // even when many tests run in parallel.
        std::thread::sleep(std::time::Duration::from_millis(30));
        let pct = m.percent();
        // Other test threads share the process, so the upper bound is loose
        // (percent of one core summed over all threads).
        assert!(pct.is_finite(), "pct={pct}");
        assert!(pct >= 0.0, "pct={pct}");
        assert!(pct <= 100.0 * 256.0, "pct={pct}");
    }

    #[test]
    fn rss_mb_is_positive() {
        assert!(rss_mb() > 0.0);
    }
}
