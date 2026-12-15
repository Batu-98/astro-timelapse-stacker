/// Current and peak resident set size (working set) memory of this process in MiB.
#[derive(Clone, Copy, Debug)]
pub struct ProcessMemoryMb {
    pub rss_mb: f64,
    pub peak_rss_mb: f64,
}

#[cfg(windows)]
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

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
    fn K32GetProcessMemoryInfo(
        process: *mut std::ffi::c_void,
        ppsmem_counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
}

/// Query the operating system for the current process RSS and peak RSS in MiB.
pub fn process_memory_mb() -> Option<ProcessMemoryMb> {
    #[cfg(windows)]
    {
        let mut pmc = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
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
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) };
        if ok != 0 {
            const MIB: f64 = 1024.0 * 1024.0;
            return Some(ProcessMemoryMb {
                rss_mb: pmc.working_set_size as f64 / MIB,
                peak_rss_mb: pmc.peak_working_set_size as f64 / MIB,
            });
        }
        None
    }

    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let parse_kb = |key: &str| -> Option<f64> {
            let line = status.lines().find(|l| l.starts_with(key))?;
            let kb: f64 = line[key.len()..]
                .split_whitespace()
                .next()?
                .parse()
                .ok()?;
            Some(kb / 1024.0)
        };
        let rss_mb = parse_kb("VmRSS:")?;
        let peak_rss_mb = parse_kb("VmHWM:").unwrap_or(rss_mb);
        Some(ProcessMemoryMb {
            rss_mb,
            peak_rss_mb,
        })
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}
