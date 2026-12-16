//! Adaptive memory governor and Windows working-set policy.
//!
//! Replaces fixed-threshold / fixed-interval sweeps and periodic foreground working-set
//! trimming with a hysteresis state machine:
//! - `Normal` / `LowYieldBackoff`: idle maintenance with exponential backoff (120s -> 480s)
//!   when consecutive cycles yield little reclaim; deferred during active battle or recent
//!   scene transitions.
//! - `Pressure` / `Emergency`: entered using process private commit AND OS-wide memory load
//!   (`GlobalMemoryStatusEx`), with hysteresis bands to prevent rapid oscillation.
//! - `K32EmptyWorkingSet`: NEVER called periodically during active foreground play; only
//!   invoked asynchronously when minimized for >= 60s, under genuine OS-wide memory pressure,
//!   or when the user explicitly requests manual trim.

use crate::player::PlayerController;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CHECK_INTERVAL: Duration = Duration::from_secs(5);
const BASE_NORMAL_INTERVAL: Duration = Duration::from_secs(120);
const MAX_BACKOFF_INTERVAL: Duration = Duration::from_secs(480);
const PRESSURE_INTERVAL: Duration = Duration::from_secs(45);
const EMERGENCY_INTERVAL: Duration = Duration::from_secs(20);
const SCENE_SWITCH_GRACE_MS: u64 = 10_000;

// Hysteresis thresholds (in MB of private commit / % OS memory load)
const PRESSURE_ENTER_PM_MB: u64 = 3800;
const PRESSURE_EXIT_PM_MB: u64 = 3400;
const EMERGENCY_ENTER_PM_MB: u64 = 5400;
const EMERGENCY_EXIT_PM_MB: u64 = 4800;

const OS_PRESSURE_ENTER_LOAD: u32 = 82;
const OS_PRESSURE_EXIT_LOAD: u32 = 75;
const OS_EMERGENCY_ENTER_LOAD: u32 = 90;
const OS_EMERGENCY_EXIT_LOAD: u32 = 84;
const OS_EMERGENCY_AVAIL_MB: u64 = 1024;

// Working-set trim policy (NO blind rapid foreground timer!):
// Triggers on battle exit / map switch (cooldown 90s, WS >= 1200MB), long-session idle
// fallback (20m, WS >= 1400MB, out of battle), minimized >= 60s, OS memory pressure, or manual click.
const MINIMIZED_TRIM_DELAY: Duration = Duration::from_secs(60);
const MINIMIZED_TRIM_COOLDOWN: Duration = Duration::from_secs(300);
const TRANSITION_TRIM_COOLDOWN: Duration = Duration::from_secs(45);
const TRANSITION_TRIM_WS_MB: u64 = 900;
const LONG_SESSION_TRIM_INTERVAL: Duration = Duration::from_secs(1200);
const LONG_SESSION_TRIM_WS_MB: u64 = 1400;
const OS_PRESSURE_TRIM_LOAD: u32 = 88;
const OS_PRESSURE_TRIM_AVAIL_MB: u64 = 1536;
const OS_PRESSURE_TRIM_COOLDOWN: Duration = Duration::from_secs(120);

static WINDOW_MINIMIZED: AtomicBool = AtomicBool::new(false);
static SMART_WS_TRIM_ENABLED: AtomicBool = AtomicBool::new(true);
static MANUAL_TRIM_REQUESTED: AtomicBool = AtomicBool::new(false);
static MANUAL_RECLAIM_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn is_smart_ws_trim_enabled() -> bool {
    SMART_WS_TRIM_ENABLED.load(Ordering::Relaxed)
}

pub fn set_smart_ws_trim_enabled(enabled: bool) {
    SMART_WS_TRIM_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn set_window_minimized(minimized: bool) {
    WINDOW_MINIMIZED.store(minimized, Ordering::Relaxed);
}

pub fn request_manual_ws_trim() {
    MANUAL_TRIM_REQUESTED.store(true, Ordering::Relaxed);
}

pub fn request_manual_reclaim() {
    MANUAL_RECLAIM_REQUESTED.store(true, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GovernorState {
    Normal = 0,
    LowYieldBackoff = 1,
    Pressure = 2,
    Emergency = 3,
}

struct GovernorRuntime {
    state: GovernorState,
    last_check: Option<Instant>,
    last_reclaim: Option<Instant>,
    minimized_since: Option<Instant>,
    last_ws_trim: Option<Instant>,
    low_yield_streak: u32,
}

impl Default for GovernorRuntime {
    fn default() -> Self {
        Self {
            state: GovernorState::Normal,
            last_check: None,
            last_reclaim: None,
            minimized_since: None,
            last_ws_trim: None,
            low_yield_streak: 0,
        }
    }
}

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

    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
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
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }

    pub fn trim_cold_working_set() {
        unsafe {
            let _ = K32EmptyWorkingSet(GetCurrentProcess());
        }
    }

    /// Returns `(working_set_bytes, private_bytes, page_fault_count)`.
    pub fn process_memory_info() -> Option<(u64, u64, u64)> {
        let mut counters: ProcessMemoryCountersEx = unsafe { zeroed() };
        counters.cb = size_of::<ProcessMemoryCountersEx>() as u32;
        let ok =
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        if ok != 0 {
            Some((
                counters.working_set_size as u64,
                counters.private_usage as u64,
                u64::from(counters.page_fault_count),
            ))
        } else {
            None
        }
    }

    /// Returns `(memory_load_percent, avail_phys_mb)`.
    pub fn system_memory_pressure() -> Option<(u32, u64)> {
        let mut status: MemoryStatusEx = unsafe { zeroed() };
        status.dw_length = size_of::<MemoryStatusEx>() as u32;
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok != 0 {
            Some((status.dw_memory_load, status.ull_avail_phys / (1024 * 1024)))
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

fn next_state_with_hysteresis(
    prev: GovernorState,
    pm_mb: u64,
    os_load: u32,
    os_avail_mb: u64,
    low_yield_streak: u32,
) -> GovernorState {
    let enter_emergency = pm_mb >= EMERGENCY_ENTER_PM_MB
        || os_load >= OS_EMERGENCY_ENTER_LOAD
        || (os_avail_mb > 0 && os_avail_mb <= OS_EMERGENCY_AVAIL_MB);
    let stay_emergency = prev == GovernorState::Emergency
        && (pm_mb > EMERGENCY_EXIT_PM_MB || os_load > OS_EMERGENCY_EXIT_LOAD);
    if enter_emergency || stay_emergency {
        return GovernorState::Emergency;
    }

    let enter_pressure = pm_mb >= PRESSURE_ENTER_PM_MB || os_load >= OS_PRESSURE_ENTER_LOAD;
    let stay_pressure = prev == GovernorState::Pressure
        && (pm_mb > PRESSURE_EXIT_PM_MB || os_load > OS_PRESSURE_EXIT_LOAD);
    if enter_pressure || stay_pressure {
        return GovernorState::Pressure;
    }

    if low_yield_streak >= 2 {
        GovernorState::LowYieldBackoff
    } else {
        GovernorState::Normal
    }
}

pub fn tick(player_controller: &PlayerController) {
    thread_local! {
        static RUNTIME: RefCell<GovernorRuntime> = RefCell::new(GovernorRuntime::default());
    }

    let now = Instant::now();
    let manual_trim = MANUAL_TRIM_REQUESTED.swap(false, Ordering::Relaxed);
    let manual_reclaim = MANUAL_RECLAIM_REQUESTED.swap(false, Ordering::Relaxed);

    if manual_trim {
        #[cfg(windows)]
        {
            let _ = std::thread::Builder::new()
                .name("aola-ws-trim-manual".to_string())
                .spawn(win_mem::trim_cold_working_set);
        }
    }

    let should_check = RUNTIME.with_borrow_mut(|rt| {
        // Track continuous minimized duration.
        if WINDOW_MINIMIZED.load(Ordering::Relaxed) {
            rt.minimized_since.get_or_insert(now);
        } else {
            rt.minimized_since = None;
        }
        if manual_reclaim {
            rt.last_check = Some(now);
            return true;
        }
        match rt.last_check {
            None => {
                rt.last_check = Some(now);
                false
            }
            Some(prev) if now.duration_since(prev) >= CHECK_INTERVAL => {
                rt.last_check = Some(now);
                true
            }
            Some(_) => false,
        }
    });
    if !should_check {
        return;
    }
    ruffle_core::aola_h5_pet::schedule_safe_disk_cache_prune();

    #[cfg(windows)]
    let mem_before = win_mem::process_memory_info();
    #[cfg(not(windows))]
    let mem_before: Option<(u64, u64, u64)> = None;

    #[cfg(windows)]
    let (os_load, os_avail_mb) = win_mem::system_memory_pressure().unwrap_or((0, u64::MAX));
    #[cfg(not(windows))]
    let (os_load, os_avail_mb) = (0u32, u64::MAX);

    let (ws_before, pm_before, page_faults) = mem_before.unwrap_or((0, 0, 0));
    ruffle_core::aola_telemetry::update_process_memory(pm_before, ws_before, page_faults);

    let pm_before_mb = pm_before / (1024 * 1024);
    let ws_before_mb = ws_before / (1024 * 1024);

    // Working-set management:
    // 1. Battle exit / map switch (natural cold-page boundary, cooldown 90s, WS >= 1200MB)
    // 2. Long-session idle fallback (20m, WS >= 1400MB, out of battle)
    // 3. Minimized >= 60s (cooldown 5m)
    // 4. Genuine OS-wide memory pressure
    let mut trimmed_ws = false;
    #[cfg(windows)]
    {
        let smart_on = SMART_WS_TRIM_ENABLED.load(Ordering::Relaxed);
        let in_battle = ruffle_core::aola_telemetry::is_in_battle();
        // Only consume the transition hint once out of battle so entering the next battle
        // quickly never swallows a pending battle-exit / scene-switch trim!
        let had_transition = if smart_on && !in_battle {
            ruffle_core::aola_telemetry::take_transition_trim_hint()
        } else {
            false
        };
        let should_trim = RUNTIME.with_borrow_mut(|rt| {
            let min_ready = rt
                .minimized_since
                .is_some_and(|since| now.duration_since(since) >= MINIMIZED_TRIM_DELAY)
                && rt
                    .last_ws_trim
                    .is_none_or(|prev| now.duration_since(prev) >= MINIMIZED_TRIM_COOLDOWN);
            let transition_ready = smart_on
                && !in_battle
                && had_transition
                && ws_before_mb >= TRANSITION_TRIM_WS_MB
                && rt
                    .last_ws_trim
                    .is_none_or(|prev| now.duration_since(prev) >= TRANSITION_TRIM_COOLDOWN);
            let long_session_ready = smart_on
                && !in_battle
                && ws_before_mb >= LONG_SESSION_TRIM_WS_MB
                && rt
                    .last_ws_trim
                    .is_some_and(|prev| now.duration_since(prev) >= LONG_SESSION_TRIM_INTERVAL);
            let os_pressure_ready = (os_load >= OS_PRESSURE_TRIM_LOAD
                || (os_avail_mb > 0 && os_avail_mb <= OS_PRESSURE_TRIM_AVAIL_MB))
                && rt
                    .last_ws_trim
                    .is_none_or(|prev| now.duration_since(prev) >= OS_PRESSURE_TRIM_COOLDOWN);
            if min_ready || transition_ready || long_session_ready || os_pressure_ready {
                rt.last_ws_trim = Some(now);
                true
            } else {
                false
            }
        });
        if should_trim {
            trimmed_ws = true;
            let _ = std::thread::Builder::new()
                .name("aola-ws-trim".to_string())
                .spawn(win_mem::trim_cold_working_set);
        }
    }

    let (state, due) = RUNTIME.with_borrow_mut(|rt| {
        rt.state = next_state_with_hysteresis(
            rt.state,
            pm_before_mb,
            os_load,
            os_avail_mb,
            rt.low_yield_streak,
        );
        let interval = match rt.state {
            GovernorState::Normal => BASE_NORMAL_INTERVAL,
            GovernorState::LowYieldBackoff => {
                let mult = (rt.low_yield_streak.saturating_sub(1)).min(4);
                (BASE_NORMAL_INTERVAL * (1 + mult)).min(MAX_BACKOFF_INTERVAL)
            }
            GovernorState::Pressure => PRESSURE_INTERVAL,
            GovernorState::Emergency => EMERGENCY_INTERVAL,
        };
        let is_due = manual_reclaim
            || rt
                .last_reclaim
                .is_none_or(|prev| now.duration_since(prev) >= interval);
        (rt.state, is_due)
    });

    if !due {
        ruffle_core::aola_telemetry::set_governor_state(state as u64);
        return;
    }

    // Avoid non-emergency centralized cleanup during active battle or right after scene switch.
    if !manual_reclaim && state != GovernorState::Emergency {
        let in_battle = ruffle_core::aola_telemetry::is_in_battle();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let last_scene_ms = ruffle_core::aola_telemetry::last_scene_switch_ms();
        let recent_scene = last_scene_ms > 0 && now_ms.saturating_sub(last_scene_ms) < SCENE_SWITCH_GRACE_MS;
        if in_battle || recent_scene {
            ruffle_core::aola_telemetry::set_governor_state(4);
            return;
        }
    }

    ruffle_core::aola_telemetry::set_governor_state(state as u64);
    let aggressive = state == GovernorState::Emergency;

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

    // Only purge allocator when actual resources or GC cycles were reclaimed (or in Emergency).
    let had_yield = evicted_meshes > 0
        || evicted_bitmaps > 0
        || evicted_verified > 0
        || gc_after > gc_before
        || aggressive;
    if had_yield {
        purge_allocator();
    }

    #[cfg(windows)]
    let mem_after = win_mem::process_memory_info();
    #[cfg(not(windows))]
    let mem_after: Option<(u64, u64, u64)> = None;

    let (ws_after, pm_after, pf_after) = mem_after.unwrap_or((ws_before, pm_before, page_faults));
    ruffle_core::aola_telemetry::update_process_memory(pm_after, ws_after, pf_after);

    let pm_after_mb = pm_after / (1024 * 1024);
    let ws_after_mb = ws_after / (1024 * 1024);
    let pm_reclaimed_mb = pm_before_mb.saturating_sub(pm_after_mb);

    RUNTIME.with_borrow_mut(|rt| {
        rt.last_reclaim = Some(now);
        if evicted_meshes + evicted_bitmaps + evicted_verified == 0 && pm_reclaimed_mb < 32 {
            rt.low_yield_streak = rt.low_yield_streak.saturating_add(1).min(8);
        } else {
            rt.low_yield_streak = 0;
        }
    });

    tracing::info!(
        target: "aola_mem_summary",
        kind = "memory_governor",
        state = ruffle_core::aola_telemetry::governor_state_label(state as u64),
        aggressive,
        trimmed_ws,
        os_load,
        os_avail_mb,
        pm_before_mb,
        pm_after_mb,
        ws_before_mb,
        ws_after_mb,
        page_faults = pf_after,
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
