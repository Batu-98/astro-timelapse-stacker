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
    fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    fn GetDiskFreeSpaceExW(
        directory: *const u16,
        free_for_user: *mut u64,
        total: *mut u64,
        free: *mut u64,
    ) -> i32;
}

/// `MEMORYSTATUSEX`.
#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended_virtual: u64,
}

thread_local! {
    static FREE_MEMORY_FOR_TEST: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Test helper: [`available_memory_bytes`] returns `bytes` on this thread while `f` runs.
#[doc(hidden)]
pub fn with_free_memory_for_test<R>(bytes: u64, f: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FREE_MEMORY_FOR_TEST.set(None);
        }
    }
    FREE_MEMORY_FOR_TEST.set(Some(bytes));
    let _reset = Reset;
    f()
}

/// Physical memory other programs are not using, in bytes (`None` when it cannot be read).
pub fn available_memory_bytes() -> Option<u64> {
    if let Some(bytes) = FREE_MEMORY_FOR_TEST.get() {
        return Some(bytes);
    }

    #[cfg(windows)]
    {
        let mut status = MemoryStatusEx {
            length: std::mem::size_of::<MemoryStatusEx>() as u32,
            ..Default::default()
        };
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        (ok != 0).then_some(status.avail_phys)
    }

    #[cfg(target_os = "linux")]
    {
        let info = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = info.lines().find(|l| l.starts_with("MemAvailable:"))?;
        let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kb * 1024)
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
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

/// Free space for this user on the drive of `dir`, in bytes (`None` when it cannot be read).
/// `dir` does not have to exist yet.
pub fn free_disk_bytes(dir: &std::path::Path) -> Option<u64> {
    let dir = std::path::absolute(dir).ok()?;
    let existing = dir.ancestors().find(|p| p.is_dir())?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = existing.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0u64;
        let none = std::ptr::null_mut();
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, none, none) };
        (ok != 0).then_some(free)
    }

    #[cfg(not(windows))]
    {
        let _ = existing;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn available_memory_is_plausible() {
        let free = available_memory_bytes();
        if cfg!(any(windows, target_os = "linux")) {
            let free = free.expect("free memory is readable here");
            assert!(free > 1 << 20 && free < 1 << 50, "{free}");
        }
    }

    #[test]
    fn free_disk_space_is_plausible() {
        let there = free_disk_bytes(&std::env::temp_dir());
        let not_yet = free_disk_bytes(&std::env::temp_dir().join("tlstack_none").join("deep"));
        assert_eq!(there.is_some(), cfg!(windows));
        assert_eq!(not_yet.is_some(), cfg!(windows));
        if let Some(free) = there {
            assert!(free > 1 << 20 && free < 1 << 60, "{free}");
        }
    }
}
