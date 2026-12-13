use crate::player::PlayerController;
use std::cell::Cell;
use std::time::{Duration, Instant};

const CHECK_INTERVAL: Duration = Duration::from_secs(30);
const GENTLE_INTERVAL: Duration = Duration::from_secs(90);
const WS_TRIM_COOLDOWN: Duration = Duration::from_secs(45);
// Only trigger emergency full GC / verified-method eviction near real OOM risk.
// Normal Aola Star private memory is 2.6-3.6 GB (same as MyPro); aggressive eviction
// at 2.4 GB caused 150-300ms frame freezes every 20s!
const TIER1_PM_MB: u64 = 3600;
const TIER2_PM_MB: u64 = 5200;
const WS_TRIM_THRESHOLD_MB: u64 = 960;

#[cfg(all(windows, not(feature = "tracy")))]
unsafe extern "C" {
    fn mi_collect(force: bool);
}

#[cfg(windows)]
mod win_mem {
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};

    #[repr(C)]
    struct ProcessMemoryCountersEx {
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
        private_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            ppsmem_counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
        fn K32EmptyWorkingSet(process: *mut c_void) -> i32;
    }

    pub fn trim_cold_working_set() {
        unsafe {
            let _ = K32EmptyWorkingSet(GetCurrentProcess());
        }
    }

    /// Returns `(working_set_bytes, private_bytes)` for the current process.
    pub fn process_memory_bytes() -> Option<(u64, u64)> {
        let mut counters: ProcessMemoryCountersEx = unsafe { zeroed() };
        counters.cb = size_of::<ProcessMemoryCountersEx>() as u32;
        let ok = unsafe {
            K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb)
        };
        if ok != 0 {
            Some((counters.working_set_size as u64, counters.private_usage as u64))
        } else {
            None
        }
    }
}

fn purge_allocator() {
    #[cfg(all(windows, not(feature = "tracy")))]
    unsafe {
        mi_collect(true);
    }
}

pub fn tick(player_controller: &PlayerController) {
    thread_local! {
        static LAST_CHECK: Cell<Option<Instant>> = const { Cell::new(None) };
        static LAST_RECLAIM: Cell<Option<Instant>> = const { Cell::new(None) };
        static LAST_WS_TRIM: Cell<Option<Instant>> = const { Cell::new(None) };
    }

    let now = Instant::now();
    let should_check = LAST_CHECK.with(|cell| match cell.get() {
        None => {
            cell.set(Some(now));
            false
        }
        Some(prev) if now.duration_since(prev) >= CHECK_INTERVAL => {
            cell.set(Some(now));
            true
        }
        Some(_) => false,
    });
    if !should_check {
        return;
    }

    #[cfg(windows)]
    let mem_before = win_mem::process_memory_bytes();
    #[cfg(not(windows))]
    let mem_before: Option<(u64, u64)> = None;

    let pm_before_mb = mem_before.map_or(0, |(_, pm)| pm / (1024 * 1024));
    let ws_before_mb = mem_before.map_or(0, |(ws, _)| ws / (1024 * 1024));

    // Decoupled from main-thread GC/reclaim: trim cold working set asynchronously on a
    // background thread whenever WS >= 960 MB (cooldown 45s), keeping Task Manager memory
    // smooth and low like MyPro with ZERO main-thread frame stalls.
    let mut trimmed_ws = false;
    #[cfg(windows)]
    {
        let trim_due = LAST_WS_TRIM.with(|cell| {
            cell.get()
                .is_none_or(|prev| now.duration_since(prev) >= WS_TRIM_COOLDOWN)
        });
        if ws_before_mb >= WS_TRIM_THRESHOLD_MB && trim_due {
            LAST_WS_TRIM.with(|cell| cell.set(Some(now)));
            trimmed_ws = true;
            let _ = std::thread::Builder::new()
                .name("aola-ws-trim".to_string())
                .spawn(win_mem::trim_cold_working_set);
        }
    }

    let aggressive = pm_before_mb >= TIER2_PM_MB;
    let gentle_due = LAST_RECLAIM.with(|cell| {
        cell.get()
            .is_none_or(|prev| now.duration_since(prev) >= GENTLE_INTERVAL)
    });

    if !aggressive && pm_before_mb < TIER1_PM_MB && !gentle_due {
        return;
    }

    let Some(mut player) = player_controller.get() else {
        return;
    };
    let (
        evicted_meshes,
        evicted_bitmaps,
        evicted_verified,
        evicted_verified_bytes,
        gc_before,
        gc_after,
        movies,
        swf_bytes,
        bmd_count,
        bmd_heap_bytes,
        bmd_mapped_bytes,
    ) = player.run_memory_reclaim(aggressive);
    drop(player);

    purge_allocator();
    LAST_RECLAIM.with(|cell| cell.set(Some(now)));

    #[cfg(windows)]
    let mem_after = win_mem::process_memory_bytes();
    #[cfg(not(windows))]
    let mem_after: Option<(u64, u64)> = None;

    let pm_after_mb = mem_after.map_or(0, |(_, pm)| pm / (1024 * 1024));
    let ws_after_mb = mem_after.map_or(0, |(ws, _)| ws / (1024 * 1024));

    tracing::info!(
        target: "aola_mem_summary",
        kind = "memory_governor",
        aggressive,
        trimmed_ws,
        pm_before_mb,
        pm_after_mb,
        ws_before_mb,
        ws_after_mb,
        movies,
        swf_mb = swf_bytes / (1024 * 1024),
        bmd_count,
        bmd_heap_mb = bmd_heap_bytes / (1024 * 1024),
        bmd_mapped_mb = bmd_mapped_bytes / (1024 * 1024),
        evicted_meshes,
        evicted_bitmaps,
        evicted_verified,
        evicted_verified_bytes,
        gc_before,
        gc_after,
        "memory governor cycle"
    );
}
