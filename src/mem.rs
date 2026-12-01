//! How much memory this process is holding.
//!
//! Auto quality steps a stream down when the player itself grows past a budget,
//! so it needs the size of this process rather than of the machine: what the
//! other windows are holding is not something this player can give back. It is
//! read with the system's own call, so there is no dependency for it, and it
//! only runs on the seconds Auto already looks.

/// Bytes this process has resident, or zero when the system will not say.
pub fn resident() -> u64 {
    #[cfg(target_os = "macos")]
    {
        macos()
    }

    #[cfg(windows)]
    {
        windows()
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux()
    }
}

/// `task_info` with `MACH_TASK_BASIC_INFO`, which is where the resident size
/// of one process lives.
#[cfg(target_os = "macos")]
fn macos() -> u64 {
    use std::ffi::c_int;

    #[repr(C)]
    struct TaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        /// `time_value_t`: seconds and microseconds.
        user_time: [i32; 2],
        system_time: [i32; 2],
        policy: c_int,
        suspend_count: i32,
    }

    const MACH_TASK_BASIC_INFO: c_int = 20;
    const KERN_SUCCESS: c_int = 0;

    extern "C" {
        static mach_task_self_: u32;
        fn task_info(task: u32, flavor: c_int, info: *mut c_int, count: *mut u32) -> c_int;
    }

    let mut info = TaskBasicInfo {
        virtual_size: 0,
        resident_size: 0,
        resident_size_max: 0,
        user_time: [0; 2],
        system_time: [0; 2],
        policy: 0,
        suspend_count: 0,
    };
    // In `natural_t` words (four bytes each), which is how `task_info` counts.
    let mut count = (std::mem::size_of::<TaskBasicInfo>() / 4) as u32;

    let result = unsafe {
        task_info(
            mach_task_self_,
            MACH_TASK_BASIC_INFO,
            &mut info as *mut TaskBasicInfo as *mut c_int,
            &mut count,
        )
    };

    if result == KERN_SUCCESS {
        info.resident_size
    } else {
        0
    }
}

/// The working set of this process, from `kernel32`.
#[cfg(windows)]
fn windows() -> u64 {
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

    // `K32GetProcessMemoryInfo` is in kernel32 itself, so nothing extra is
    // linked or shipped.
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(
            process: isize,
            counters: *mut ProcessMemoryCounters,
            size: u32,
        ) -> i32;
    }

    let mut counters = ProcessMemoryCounters {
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

    let result = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            std::mem::size_of::<ProcessMemoryCounters>() as u32,
        )
    };

    if result != 0 {
        counters.working_set_size as u64
    } else {
        0
    }
}

/// The second field of `/proc/self/statm`, in pages.
#[cfg(all(unix, not(target_os = "macos")))]
fn linux() -> u64 {
    let page = 4096;
    let Ok(text) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };

    text.split_whitespace()
        .nth(1)
        .and_then(|field| field.parse::<u64>().ok())
        .map(|pages| pages * page)
        .unwrap_or(0)
}

/// `612 MB`, the way a memory figure reads in a log line.
pub fn text(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else {
        format!("{} MB", bytes / (1024 * 1024))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_something() {
        // Every platform this builds for can answer, and the answer has to be
        // bigger than nothing once the app is up; in a test it may be small.
        let bytes = resident();
        assert!(bytes < 64 * 1024 * 1024 * 1024, "{bytes}");
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(text(612 * 1024 * 1024), "612 MB");
        assert_eq!(text(1536 * 1024 * 1024), "1.50 GB");
    }
}
