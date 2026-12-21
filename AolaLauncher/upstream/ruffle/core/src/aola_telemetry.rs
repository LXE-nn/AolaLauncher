//! Low-overhead runtime performance, memory, and resource-lifecycle telemetry.
//!
//! Design goals:
//! - Lock-free `AtomicU64` counters on all hot paths (zero allocations, zero mutex contention).
//! - Fixed-size 512-sample ring buffer for frame intervals; P95/P99 computed lazily only when
//!   a snapshot is requested (never per-frame).
//! - Tracks eviction-then-reload churn (resources reloaded shortly after eviction) to detect
//!   cache thrashing without sacrificing gameplay smoothness.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

const FRAME_RING_LEN: usize = 512;

static FRAME_COUNT: AtomicU64 = AtomicU64::new(0);
static STUTTER_50MS: AtomicU64 = AtomicU64::new(0);
static STUTTER_100MS: AtomicU64 = AtomicU64::new(0);
static STUTTER_200MS: AtomicU64 = AtomicU64::new(0);

static LAST_AVM2_US: AtomicU64 = AtomicU64::new(0);
static MAX_AVM2_US: AtomicU64 = AtomicU64::new(0);
static LAST_RENDER_US: AtomicU64 = AtomicU64::new(0);
static MAX_RENDER_US: AtomicU64 = AtomicU64::new(0);
static LAST_GC_US: AtomicU64 = AtomicU64::new(0);
static TOTAL_GC_CYCLES: AtomicU64 = AtomicU64::new(0);
static LAST_GC_RECLAIMED_BYTES: AtomicU64 = AtomicU64::new(0);
static LAST_RECLAIM_US: AtomicU64 = AtomicU64::new(0);
static MAX_RECLAIM_US: AtomicU64 = AtomicU64::new(0);

static PRIVATE_BYTES: AtomicU64 = AtomicU64::new(0);
static WORKING_SET_BYTES: AtomicU64 = AtomicU64::new(0);
static PAGE_FAULT_COUNT: AtomicU64 = AtomicU64::new(0);
static GPU_USED_BYTES: AtomicU64 = AtomicU64::new(0);
static GPU_RESERVED_BYTES: AtomicU64 = AtomicU64::new(0);

static SWF_MOVIE_COUNT: AtomicU64 = AtomicU64::new(0);
static SWF_UNIQUE_COUNT: AtomicU64 = AtomicU64::new(0);
static SWF_TOTAL_BYTES: AtomicU64 = AtomicU64::new(0);
static BMD_COUNT: AtomicU64 = AtomicU64::new(0);
static BMD_HEAP_BYTES: AtomicU64 = AtomicU64::new(0);
static BMD_MAPPED_BYTES: AtomicU64 = AtomicU64::new(0);

static SPINE_ASSETS_COUNT: AtomicU64 = AtomicU64::new(0);
static SPINE_GPU_TEXTURES: AtomicU64 = AtomicU64::new(0);
static SPINE_RGBA_BYTES: AtomicU64 = AtomicU64::new(0);
static MOD_PACKS_COUNT: AtomicU64 = AtomicU64::new(0);
static MOD_RGBA_BYTES: AtomicU64 = AtomicU64::new(0);

static BG_DOWNLOADS_ACTIVE: AtomicU64 = AtomicU64::new(0);
static BG_DECODES_ACTIVE: AtomicU64 = AtomicU64::new(0);
static BG_QUEUE_BACKLOG: AtomicU64 = AtomicU64::new(0);
static RELOAD_AFTER_EVICT_COUNT: AtomicU64 = AtomicU64::new(0);

static GOVERNOR_STATE_CODE: AtomicU64 = AtomicU64::new(0);
static IN_BATTLE_FLAG: AtomicU64 = AtomicU64::new(0);
static LAST_SCENE_SWITCH_MS: AtomicU64 = AtomicU64::new(0);
static TRANSITION_TRIM_HINT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[inline]
pub fn mark_transition_trim_hint() {
    TRANSITION_TRIM_HINT.store(true, Ordering::Relaxed);
    crate::aola_motion_interp::mark_scene_cut();
}

#[inline]
pub fn take_transition_trim_hint() -> bool {
    TRANSITION_TRIM_HINT.swap(false, Ordering::Relaxed)
}

struct FrameRing {
    samples_us: [u32; FRAME_RING_LEN],
    cursor: usize,
    filled: usize,
}

impl FrameRing {
    const fn new() -> Self {
        Self {
            samples_us: [0; FRAME_RING_LEN],
            cursor: 0,
            filled: 0,
        }
    }

    fn push(&mut self, dt_us: u32) {
        self.samples_us[self.cursor] = dt_us;
        self.cursor = (self.cursor + 1) % FRAME_RING_LEN;
        if self.filled < FRAME_RING_LEN {
            self.filled += 1;
        }
    }
}

static FRAME_RING: OnceLock<Mutex<FrameRing>> = OnceLock::new();

fn frame_ring() -> &'static Mutex<FrameRing> {
    FRAME_RING.get_or_init(|| Mutex::new(FrameRing::new()))
}

#[inline]
fn update_max(slot: &AtomicU64, val: u64) {
    let mut prev = slot.load(Ordering::Relaxed);
    while val > prev {
        match slot.compare_exchange_weak(prev, val, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => prev = actual,
        }
    }
}

/// Record one presented frame interval in microseconds.
#[inline]
pub fn record_frame_interval_us(dt_us: u64) {
    FRAME_COUNT.fetch_add(1, Ordering::Relaxed);
    if dt_us >= 50_000 {
        STUTTER_50MS.fetch_add(1, Ordering::Relaxed);
    }
    if dt_us >= 100_000 {
        STUTTER_100MS.fetch_add(1, Ordering::Relaxed);
    }
    if dt_us >= 200_000 {
        STUTTER_200MS.fetch_add(1, Ordering::Relaxed);
    }
    if let Ok(mut ring) = frame_ring().try_lock() {
        ring.push(dt_us.min(u32::MAX as u64) as u32);
    }
}

#[inline]
pub fn record_avm2_us(us: u64) {
    LAST_AVM2_US.store(us, Ordering::Relaxed);
    update_max(&MAX_AVM2_US, us);
}

#[inline]
pub fn record_render_us(us: u64) {
    LAST_RENDER_US.store(us, Ordering::Relaxed);
    update_max(&MAX_RENDER_US, us);
}

#[inline]
pub fn record_gc(us: u64, cycles_delta: u64, reclaimed_bytes: u64) {
    LAST_GC_US.store(us, Ordering::Relaxed);
    TOTAL_GC_CYCLES.fetch_add(cycles_delta, Ordering::Relaxed);
    LAST_GC_RECLAIMED_BYTES.store(reclaimed_bytes, Ordering::Relaxed);
}

#[inline]
pub fn record_reclaim_us(us: u64) {
    LAST_RECLAIM_US.store(us, Ordering::Relaxed);
    update_max(&MAX_RECLAIM_US, us);
}

#[inline]
pub fn update_process_memory(private_bytes: u64, working_set_bytes: u64, page_faults: u64) {
    PRIVATE_BYTES.store(private_bytes, Ordering::Relaxed);
    WORKING_SET_BYTES.store(working_set_bytes, Ordering::Relaxed);
    PAGE_FAULT_COUNT.store(page_faults, Ordering::Relaxed);
}

#[inline]
pub fn update_gpu_memory(used_bytes: u64, reserved_bytes: u64) {
    GPU_USED_BYTES.store(used_bytes, Ordering::Relaxed);
    GPU_RESERVED_BYTES.store(reserved_bytes, Ordering::Relaxed);
}

#[inline]
pub fn update_swf_and_bitmap_stats(
    movies: u64,
    unique_movies: u64,
    swf_bytes: u64,
    bmd_count: u64,
    bmd_heap_bytes: u64,
    bmd_mapped_bytes: u64,
) {
    SWF_MOVIE_COUNT.store(movies, Ordering::Relaxed);
    SWF_UNIQUE_COUNT.store(unique_movies, Ordering::Relaxed);
    SWF_TOTAL_BYTES.store(swf_bytes, Ordering::Relaxed);
    BMD_COUNT.store(bmd_count, Ordering::Relaxed);
    BMD_HEAP_BYTES.store(bmd_heap_bytes, Ordering::Relaxed);
    BMD_MAPPED_BYTES.store(bmd_mapped_bytes, Ordering::Relaxed);
}

#[inline]
pub fn update_spine_stats(assets: u64, gpu_textures: u64, rgba_bytes: u64) {
    SPINE_ASSETS_COUNT.store(assets, Ordering::Relaxed);
    SPINE_GPU_TEXTURES.store(gpu_textures, Ordering::Relaxed);
    SPINE_RGBA_BYTES.store(rgba_bytes, Ordering::Relaxed);
}

#[inline]
pub fn update_mod_stats(packs: u64, rgba_bytes: u64) {
    MOD_PACKS_COUNT.store(packs, Ordering::Relaxed);
    MOD_RGBA_BYTES.store(rgba_bytes, Ordering::Relaxed);
}

#[inline]
pub fn inc_bg_downloads() {
    BG_DOWNLOADS_ACTIVE.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub fn dec_bg_downloads() {
    BG_DOWNLOADS_ACTIVE.fetch_sub(1, Ordering::Relaxed);
}

#[inline]
pub fn inc_bg_decodes() {
    BG_DECODES_ACTIVE.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub fn dec_bg_decodes() {
    BG_DECODES_ACTIVE.fetch_sub(1, Ordering::Relaxed);
}

#[inline]
pub fn set_bg_backlog(backlog: u64) {
    BG_QUEUE_BACKLOG.store(backlog, Ordering::Relaxed);
}

#[inline]
pub fn record_reload_after_evict() {
    RELOAD_AFTER_EVICT_COUNT.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub fn set_governor_state(code: u64) {
    GOVERNOR_STATE_CODE.store(code, Ordering::Relaxed);
}

#[inline]
pub fn set_in_battle(in_battle: bool) {
    IN_BATTLE_FLAG.store(u64::from(in_battle), Ordering::Relaxed);
}

#[inline]
pub fn is_in_battle() -> bool {
    IN_BATTLE_FLAG.load(Ordering::Relaxed) != 0
}

#[inline]
pub fn mark_scene_switch_ms(now_ms: u64) {
    LAST_SCENE_SWITCH_MS.store(now_ms, Ordering::Relaxed);
}

#[inline]
pub fn last_scene_switch_ms() -> u64 {
    LAST_SCENE_SWITCH_MS.load(Ordering::Relaxed)
}

#[derive(Clone, Debug, Default)]
pub struct TelemetrySnapshot {
    pub frames: u64,
    pub actual_fps: f64,
    pub avg_frame_ms: f64,
    pub p95_frame_ms: f64,
    pub p99_frame_ms: f64,
    pub stutter_50ms: u64,
    pub stutter_100ms: u64,
    pub stutter_200ms: u64,
    pub last_avm2_us: u64,
    pub max_avm2_us: u64,
    pub last_render_us: u64,
    pub max_render_us: u64,
    pub last_gc_us: u64,
    pub total_gc_cycles: u64,
    pub last_gc_reclaimed_bytes: u64,
    pub last_reclaim_us: u64,
    pub max_reclaim_us: u64,
    pub private_bytes: u64,
    pub working_set_bytes: u64,
    pub page_faults: u64,
    pub gpu_used_bytes: u64,
    pub gpu_reserved_bytes: u64,
    pub swf_movies: u64,
    pub swf_unique: u64,
    pub swf_bytes: u64,
    pub bmd_count: u64,
    pub bmd_heap_bytes: u64,
    pub bmd_mapped_bytes: u64,
    pub spine_assets: u64,
    pub spine_gpu_textures: u64,
    pub spine_rgba_bytes: u64,
    pub mod_packs: u64,
    pub mod_rgba_bytes: u64,
    pub bg_downloads: u64,
    pub bg_decodes: u64,
    pub bg_backlog: u64,
    pub reload_after_evict: u64,
    pub governor_state: u64,
}

pub fn governor_state_label(code: u64) -> &'static str {
    match code {
        0 => "常规维护",
        1 => "低收益退避",
        2 => "内存压力",
        3 => "紧急回收",
        4 => "战斗/加载避让",
        _ => "未知",
    }
}

pub fn snapshot() -> TelemetrySnapshot {
    let (avg_ms, p95_ms, p99_ms) = if let Ok(ring) = frame_ring().lock() {
        if ring.filled == 0 {
            (0.0, 0.0, 0.0)
        } else {
            let mut buf = Vec::with_capacity(ring.filled);
            buf.extend_from_slice(&ring.samples_us[..ring.filled]);
            let sum: u64 = buf.iter().map(|&v| u64::from(v)).sum();
            let avg = (sum as f64 / buf.len() as f64) / 1000.0;
            buf.sort_unstable();
            let p95_idx = ((buf.len() * 95) / 100).min(buf.len() - 1);
            let p99_idx = ((buf.len() * 99) / 100).min(buf.len() - 1);
            (avg, buf[p95_idx] as f64 / 1000.0, buf[p99_idx] as f64 / 1000.0)
        }
    } else {
        (0.0, 0.0, 0.0)
    };
    let actual_fps = if avg_ms > 0.01 { 1000.0 / avg_ms } else { 0.0 };

    TelemetrySnapshot {
        frames: FRAME_COUNT.load(Ordering::Relaxed),
        actual_fps,
        avg_frame_ms: avg_ms,
        p95_frame_ms: p95_ms,
        p99_frame_ms: p99_ms,
        stutter_50ms: STUTTER_50MS.load(Ordering::Relaxed),
        stutter_100ms: STUTTER_100MS.load(Ordering::Relaxed),
        stutter_200ms: STUTTER_200MS.load(Ordering::Relaxed),
        last_avm2_us: LAST_AVM2_US.load(Ordering::Relaxed),
        max_avm2_us: MAX_AVM2_US.load(Ordering::Relaxed),
        last_render_us: LAST_RENDER_US.load(Ordering::Relaxed),
        max_render_us: MAX_RENDER_US.load(Ordering::Relaxed),
        last_gc_us: LAST_GC_US.load(Ordering::Relaxed),
        total_gc_cycles: TOTAL_GC_CYCLES.load(Ordering::Relaxed),
        last_gc_reclaimed_bytes: LAST_GC_RECLAIMED_BYTES.load(Ordering::Relaxed),
        last_reclaim_us: LAST_RECLAIM_US.load(Ordering::Relaxed),
        max_reclaim_us: MAX_RECLAIM_US.load(Ordering::Relaxed),
        private_bytes: PRIVATE_BYTES.load(Ordering::Relaxed),
        working_set_bytes: WORKING_SET_BYTES.load(Ordering::Relaxed),
        page_faults: PAGE_FAULT_COUNT.load(Ordering::Relaxed),
        gpu_used_bytes: GPU_USED_BYTES.load(Ordering::Relaxed),
        gpu_reserved_bytes: GPU_RESERVED_BYTES.load(Ordering::Relaxed),
        swf_movies: SWF_MOVIE_COUNT.load(Ordering::Relaxed),
        swf_unique: SWF_UNIQUE_COUNT.load(Ordering::Relaxed),
        swf_bytes: SWF_TOTAL_BYTES.load(Ordering::Relaxed),
        bmd_count: BMD_COUNT.load(Ordering::Relaxed),
        bmd_heap_bytes: BMD_HEAP_BYTES.load(Ordering::Relaxed),
        bmd_mapped_bytes: BMD_MAPPED_BYTES.load(Ordering::Relaxed),
        spine_assets: SPINE_ASSETS_COUNT.load(Ordering::Relaxed),
        spine_gpu_textures: SPINE_GPU_TEXTURES.load(Ordering::Relaxed),
        spine_rgba_bytes: SPINE_RGBA_BYTES.load(Ordering::Relaxed),
        mod_packs: MOD_PACKS_COUNT.load(Ordering::Relaxed),
        mod_rgba_bytes: MOD_RGBA_BYTES.load(Ordering::Relaxed),
        bg_downloads: BG_DOWNLOADS_ACTIVE.load(Ordering::Relaxed),
        bg_decodes: BG_DECODES_ACTIVE.load(Ordering::Relaxed),
        bg_backlog: BG_QUEUE_BACKLOG.load(Ordering::Relaxed),
        reload_after_evict: RELOAD_AFTER_EVICT_COUNT.load(Ordering::Relaxed),
        governor_state: GOVERNOR_STATE_CODE.load(Ordering::Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_percentiles_and_stutter_counts() {
        for i in 1..=100u64 {
            record_frame_interval_us(i * 1_000);
        }
        let s = snapshot();
        assert!(s.frames >= 100);
        assert!(s.p95_frame_ms >= 90.0);
        assert!(s.p99_frame_ms >= 95.0);
        assert!(s.stutter_50ms >= 50);
        assert!(s.stutter_100ms >= 1);
    }
}
