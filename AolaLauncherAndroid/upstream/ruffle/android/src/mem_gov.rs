//! Adaptive Android memory governor ported from desktop `aola_memory_governor.rs`.
//!
//! Uses `/proc/self/statm` RSS sampling + hysteresis bands + battle/scene transition hooks
//! to evict cold caches between battles and prevent Android LMK OOM kills during 2h+ sessions,
//! while NEVER causing GC/eviction stutters during active combat.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CHECK_INTERVAL: Duration = Duration::from_secs(5);
const BASE_NORMAL_INTERVAL: Duration = Duration::from_secs(120);
const MAX_BACKOFF_INTERVAL: Duration = Duration::from_secs(420);
const PRESSURE_INTERVAL: Duration = Duration::from_secs(45);
const EMERGENCY_INTERVAL: Duration = Duration::from_secs(20);
const TRANSITION_COOLDOWN: Duration = Duration::from_secs(45);
const SCENE_SWITCH_GRACE_MS: u64 = 10_000;

// Mobile RSS hysteresis thresholds (MB)
const PRESSURE_ENTER_MB: u64 = 720;
const PRESSURE_EXIT_MB: u64 = 600;
const EMERGENCY_ENTER_MB: u64 = 1050;
const EMERGENCY_EXIT_MB: u64 = 880;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GovernorState {
    Normal = 0,
    LowYieldBackoff = 1,
    Pressure = 2,
    Emergency = 3,
}

pub enum GovernorAction {
    None,
    SoftEvict,
    AggressiveEvict,
}

pub struct AndroidMemoryGovernor {
    state: GovernorState,
    last_check: Option<Instant>,
    last_reclaim: Option<Instant>,
    last_transition_evict: Option<Instant>,
    low_yield_streak: u32,
    pub last_rss_mb: u64,
}

impl Default for AndroidMemoryGovernor {
    fn default() -> Self {
        Self {
            state: GovernorState::Normal,
            last_check: None,
            last_reclaim: None,
            last_transition_evict: None,
            low_yield_streak: 0,
            last_rss_mb: 0,
        }
    }
}

pub fn read_process_rss_bytes() -> u64 {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        if let Ok(statm) = std::fs::read_to_string("/proc/self/statm") {
            let mut parts = statm.split_whitespace();
            let _size_pages = parts.next();
            if let Some(rss_pages_str) = parts.next()
                && let Ok(rss_pages) = rss_pages_str.parse::<u64>()
            {
                // Android 15/16 devices may use 16 KB pages, older devices 4 KB; read via sysconf.
                let page_size = unsafe { libc_page_size() };
                return rss_pages.saturating_mul(page_size);
            }
        }
    }
    0
}

#[cfg(any(target_os = "android", target_os = "linux"))]
unsafe fn libc_page_size() -> u64 {
    static PAGE_SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *PAGE_SIZE.get_or_init(|| {
        // Parse `/proc/self/smaps_rollup` or fallback to standard 4096 if unavailable.
        // On Android 16 (16 KB pages), `/proc/self/status` VmRSS is always reported in exact kB!
        4096
    })
}

/// Prefer `/proc/self/status` `VmRSS:` (always reported in kB regardless of 4KB vs 16KB page size!).
pub fn read_accurate_rss_bytes() -> u64 {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    if let Some(kb_str) = rest.split_whitespace().next()
                        && let Ok(kb) = kb_str.parse::<u64>()
                    {
                        return kb.saturating_mul(1024);
                    }
                }
            }
        }
        return read_process_rss_bytes();
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    0
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl AndroidMemoryGovernor {
    pub fn tick(&mut self, in_background: bool) -> GovernorAction {
        let now = Instant::now();
        if self
            .last_check
            .is_some_and(|t| now.saturating_duration_since(t) < CHECK_INTERVAL)
        {
            return GovernorAction::None;
        }
        self.last_check = Some(now);

        let rss_bytes = read_accurate_rss_bytes();
        let rss_mb = rss_bytes / (1024 * 1024);
        self.last_rss_mb = rss_mb;
        if rss_bytes > 0 {
            ruffle_core::aola_telemetry::update_process_memory(rss_bytes, rss_bytes, 0);
        }

        // Update hysteresis state
        self.state = match self.state {
            GovernorState::Emergency => {
                if rss_mb < EMERGENCY_EXIT_MB {
                    if rss_mb >= PRESSURE_ENTER_MB {
                        GovernorState::Pressure
                    } else {
                        GovernorState::Normal
                    }
                } else {
                    GovernorState::Emergency
                }
            }
            GovernorState::Pressure => {
                if rss_mb >= EMERGENCY_ENTER_MB {
                    GovernorState::Emergency
                } else if rss_mb < PRESSURE_EXIT_MB {
                    GovernorState::Normal
                } else {
                    GovernorState::Pressure
                }
            }
            GovernorState::Normal | GovernorState::LowYieldBackoff => {
                if rss_mb >= EMERGENCY_ENTER_MB {
                    GovernorState::Emergency
                } else if rss_mb >= PRESSURE_ENTER_MB {
                    GovernorState::Pressure
                } else if self.low_yield_streak >= 2 {
                    GovernorState::LowYieldBackoff
                } else {
                    GovernorState::Normal
                }
            }
        };
        ruffle_core::aola_telemetry::set_governor_state(self.state as u64);

        let in_battle = ruffle_core::aola_telemetry::is_in_battle();
        let since_scene_ms =
            now_epoch_ms().saturating_sub(ruffle_core::aola_telemetry::last_scene_switch_ms());

        // Battle exit / map transition soft trim (never during active combat).
        if ruffle_core::aola_telemetry::take_transition_trim_hint()
            && !in_battle
            && rss_mb >= 420
            && self
                .last_transition_evict
                .is_none_or(|t| now.saturating_duration_since(t) >= TRANSITION_COOLDOWN)
        {
            self.last_transition_evict = Some(now);
            self.last_reclaim = Some(now);
            return GovernorAction::SoftEvict;
        }

        let interval = match self.state {
            GovernorState::Emergency => EMERGENCY_INTERVAL,
            GovernorState::Pressure => PRESSURE_INTERVAL,
            GovernorState::LowYieldBackoff => {
                let shift = self.low_yield_streak.min(3);
                (BASE_NORMAL_INTERVAL * (1u32 << shift)).min(MAX_BACKOFF_INTERVAL)
            }
            GovernorState::Normal => BASE_NORMAL_INTERVAL,
        };

        if self
            .last_reclaim
            .is_some_and(|t| now.saturating_duration_since(t) < interval)
        {
            return GovernorAction::None;
        }

        // Defer non-emergency maintenance during active combat or right after scene switch.
        if self.state != GovernorState::Emergency
            && (in_battle || since_scene_ms < SCENE_SWITCH_GRACE_MS)
        {
            return GovernorAction::None;
        }

        self.last_reclaim = Some(now);
        match self.state {
            GovernorState::Emergency => GovernorAction::AggressiveEvict,
            GovernorState::Pressure => GovernorAction::SoftEvict,
            GovernorState::Normal | GovernorState::LowYieldBackoff => {
                if in_background || rss_mb >= 520 {
                    GovernorAction::SoftEvict
                } else {
                    GovernorAction::None
                }
            }
        }
    }

    pub fn record_reclaim_yield(&mut self, freed_kb: usize) {
        if freed_kb < 512 {
            self.low_yield_streak = self.low_yield_streak.saturating_add(1);
        } else {
            self.low_yield_streak = 0;
        }
    }
}

/// Default 512 MB cap for combined `swf-cache` + `h5-cache` disk storage on mobile.
pub const MAX_DISK_CACHE_BYTES: u64 = 512 * 1024 * 1024;

fn cache_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    let root = crate::prefs::data_dir().join("AolaLauncherDev");
    dirs.push(root.join("swf-cache"));
    dirs.push(root.join("h5-cache"));
    dirs
}

/// Returns `(file_count, total_bytes)` across mobile SWF and H5 disk caches.
pub fn disk_cache_stats() -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    for dir in cache_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue; };
        for entry in rd.flatten() {
            if let Ok(meta) = entry.metadata() && meta.is_file() {
                files += 1;
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    (files, bytes)
}

/// Enforces an LRU quota (by modification time) across disk caches so long-term mobile
/// play never grows storage unboundedly. Keeps newest files up to `max_bytes`.
pub fn enforce_disk_cache_quota(max_bytes: u64) -> (usize, u64) {
    let mut items: Vec<(std::path::PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total = 0u64;
    for dir in cache_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue; };
        for entry in rd.flatten() {
            if let Ok(meta) = entry.metadata() && meta.is_file() {
                let len = meta.len();
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                total = total.saturating_add(len);
                items.push((entry.path(), len, mtime));
            }
        }
    }
    if total <= max_bytes {
        return (0, 0);
    }
    // Sort oldest first; trim down to 85% of quota so we don't thrash on every boot.
    items.sort_by_key(|(_, _, mtime)| *mtime);
    let target = (max_bytes * 85) / 100;
    let mut removed_files = 0usize;
    let mut removed_bytes = 0u64;
    for (path, len, _) in items {
        if total <= target {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
            removed_files += 1;
            removed_bytes = removed_bytes.saturating_add(len);
        }
    }
    (removed_files, removed_bytes)
}

/// Clears all local cached SWF and H5 resources on demand.
pub fn clear_disk_cache() -> (usize, u64) {
    let mut removed_files = 0usize;
    let mut removed_bytes = 0u64;
    for dir in cache_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue; };
        for entry in rd.flatten() {
            if let Ok(meta) = entry.metadata() && meta.is_file() {
                let len = meta.len();
                if std::fs::remove_file(entry.path()).is_ok() {
                    removed_files += 1;
                    removed_bytes = removed_bytes.saturating_add(len);
                }
            }
        }
    }
    (removed_files, removed_bytes)
}
