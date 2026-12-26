//! Real Android display refresh-rate resolution, drift-free fractional frame pacing,
//! and optional (default-off) hysteresis dynamic resolution scaling.

use std::time::{Duration, Instant};

pub const FPS_FOLLOW_DISPLAY: u32 = u32::MAX;
pub const PERF_BALANCED: u8 = 0;
pub const PERF_HIGH: u8 = 1;
pub const PERF_POWER_SAVER: u8 = 2;
pub const PERF_CUSTOM: u8 = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayRefreshInfo {
    /// Currently active display refresh rate in Hz (from Android Display.getRefreshRate()).
    pub current_hz: f32,
    /// Maximum refresh rate supported by the display across available Display.Modes.
    pub max_supported_hz: f32,
    /// Sorted, deduplicated integer refresh rates supported by this display (e.g. [60, 90, 120]).
    pub supported_hz: Vec<u32>,
    /// True once Android has delivered real DisplayManager info via JNI.
    pub verified_from_os: bool,
}

impl Default for DisplayRefreshInfo {
    fn default() -> Self {
        Self {
            current_hz: 60.0,
            max_supported_hz: 60.0,
            supported_hz: vec![60],
            verified_from_os: false,
        }
    }
}

impl DisplayRefreshInfo {
    pub fn from_jni(current_hz: f32, max_hz: f32, supported_csv: &str) -> Self {
        let cur = if current_hz.is_finite() && current_hz >= 24.0 && current_hz <= 360.0 {
            current_hz
        } else {
            60.0
        };
        let mut supported: Vec<u32> = supported_csv
            .split(',')
            .filter_map(|s| s.trim().parse::<f32>().ok())
            .filter(|&hz| hz.is_finite() && (24.0..=360.0).contains(&hz))
            .map(|hz| hz.round() as u32)
            .collect();
        let cur_round = cur.round() as u32;
        if !supported.contains(&cur_round) {
            supported.push(cur_round);
        }
        supported.sort_unstable();
        supported.dedup();
        let max_v = max_hz
            .max(cur)
            .max(supported.last().copied().unwrap_or(60) as f32)
            .clamp(24.0, 360.0);
        Self {
            current_hz: cur,
            max_supported_hz: max_v,
            supported_hz: supported,
            verified_from_os: true,
        }
    }

    pub fn supports_144(&self) -> bool {
        self.max_supported_hz >= 140.0
            || self.supported_hz.iter().any(|&hz| hz >= 140)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameLimitReason {
    NativeLogic,
    None,
    UserTarget,
    DisplayCap,
    VsyncCap,
    PowerSaver,
    ThermalThrottle,
}

impl FrameLimitReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::NativeLogic => "原生逻辑帧率（不补帧）",
            Self::None => "无限制（跟随屏幕）",
            Self::UserTarget => "用户目标帧率",
            Self::DisplayCap => "系统/屏幕刷新率上限",
            Self::VsyncCap => "垂直同步对齐屏幕",
            Self::PowerSaver => "省电模式限帧 (30 FPS)",
            Self::ThermalThrottle => "系统温控保护限帧",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectiveFpsPlan {
    pub user_target_fps: u32,
    pub effective_fps: u32,
    pub display_hz: f32,
    pub max_display_hz: f32,
    pub limit_reason: FrameLimitReason,
}

/// Computes the real effective rendering FPS and exact limiting reason without
/// ever assuming a 60Hz cap on high-refresh devices or over-reporting when OS locks to 60Hz.
pub fn resolve_effective_fps(
    desired_fps: u32,
    display: &DisplayRefreshInfo,
    vsync: bool,
    perf_mode: u8,
    thermal_status: i32,
) -> EffectiveFpsPlan {
    let cur_hz_u32 = display.current_hz.round().clamp(24.0, 360.0) as u32;
    let max_hz_u32 = display.max_supported_hz.round().clamp(24.0, 360.0) as u32;

    if desired_fps == 0 {
        return EffectiveFpsPlan {
            user_target_fps: 0,
            effective_fps: 0,
            display_hz: display.current_hz,
            max_display_hz: display.max_supported_hz,
            limit_reason: FrameLimitReason::NativeLogic,
        };
    }

    let (mut fps, mut reason) = if desired_fps == FPS_FOLLOW_DISPLAY {
        (cur_hz_u32, FrameLimitReason::None)
    } else if desired_fps > cur_hz_u32 && vsync {
        let r = if cur_hz_u32 < max_hz_u32 {
            FrameLimitReason::DisplayCap
        } else {
            FrameLimitReason::VsyncCap
        };
        (cur_hz_u32, r)
    } else if desired_fps > cur_hz_u32 {
        // Without VSync, surface presentation is still bounded by active display scanout on Android
        // unless Mailbox is available; cap reported effective target honestly to current display Hz
        // when OS restricts display refresh rate.
        (cur_hz_u32, FrameLimitReason::DisplayCap)
    } else {
        (desired_fps, FrameLimitReason::UserTarget)
    };

    match perf_mode {
        PERF_POWER_SAVER => {
            if fps > 30 {
                fps = 30;
                reason = FrameLimitReason::PowerSaver;
            }
        }
        PERF_BALANCED | PERF_HIGH | PERF_CUSTOM => {
            if thermal_status >= 4 && fps > 30 {
                fps = 30;
                reason = FrameLimitReason::ThermalThrottle;
            } else if thermal_status == 3 && fps > 45 {
                fps = 45;
                reason = FrameLimitReason::ThermalThrottle;
            }
        }
        _ => {}
    }

    EffectiveFpsPlan {
        user_target_fps: desired_fps,
        effective_fps: fps,
        display_hz: display.current_hz,
        max_display_hz: display.max_supported_hz,
        limit_reason: reason,
    }
}

/// Drift-free fractional phase pacer for arbitrary (display_hz, target_fps) ratios
/// such as 120Hz->90FPS (3:4), 90Hz->60FPS (2:3), 144Hz->60FPS (5:12), 120Hz->60FPS (1:2).
#[derive(Clone, Debug)]
pub struct FractionalPacer {
    phase_ns: f64,
    last_vsync_ns: Option<i64>,
    last_target_fps: u32,
}

impl Default for FractionalPacer {
    fn default() -> Self {
        Self {
            phase_ns: 0.0,
            last_vsync_ns: None,
            last_target_fps: 0,
        }
    }
}

impl FractionalPacer {
    pub fn reset(&mut self) {
        self.phase_ns = 0.0;
        self.last_vsync_ns = None;
    }

    /// Feed a Choreographer frame timestamp (nanoseconds) and effective target FPS.
    /// Returns `true` when this VSync tick should present a frame.
    pub fn on_vsync(&mut self, frame_time_nanos: i64, target_fps: u32, display_hz: f32) -> bool {
        if target_fps == 0 {
            self.last_vsync_ns = Some(frame_time_nanos);
            self.last_target_fps = 0;
            return true;
        }
        if self.last_target_fps != target_fps {
            self.last_target_fps = target_fps;
            self.phase_ns = 0.0;
        }
        let target_period_ns = 1_000_000_000.0 / f64::from(target_fps.max(1));
        let display_period_ns = 1_000_000_000.0 / f64::from(display_hz.clamp(24.0, 360.0));

        // When target >= ~96% of display refresh, present on every VSync with zero phase skip.
        if f64::from(target_fps) >= f64::from(display_hz) * 0.96 {
            self.last_vsync_ns = Some(frame_time_nanos);
            self.phase_ns = 0.0;
            return true;
        }

        let dt_ns = match self.last_vsync_ns {
            Some(prev) if frame_time_nanos > prev => {
                ((frame_time_nanos - prev) as f64).clamp(1_000_000.0, 100_000_000.0)
            }
            _ => {
                self.last_vsync_ns = Some(frame_time_nanos);
                self.phase_ns = 0.0;
                return true;
            }
        };
        self.last_vsync_ns = Some(frame_time_nanos);

        self.phase_ns += dt_ns;
        // Tolerance of 0.35 * display_period absorbs minor Choreographer jitter without double-skip.
        if self.phase_ns + display_period_ns * 0.35 >= target_period_ns {
            self.phase_ns = (self.phase_ns - target_period_ns).clamp(-target_period_ns * 0.5, target_period_ns * 0.5);
            true
        } else {
            false
        }
    }
}

/// Optional (DEFAULT OFF) Dynamic Resolution controller using long-term EMA + hysteresis + cooldown.
/// Never reacts to single-frame spikes (skill animations or SWF loads).
#[derive(Clone, Debug)]
pub struct DynamicResConfig {
    pub enabled: bool,
    pub min_scale_pct: u32,
    pub max_scale_pct: u32,
    pub target_fps: u32,
    pub cooldown_secs: u32,
    /// Recovery aggressiveness: 0 = slow (10s), 1 = normal (6s), 2 = fast (4s)
    pub recovery_speed: u8,
}

impl Default for DynamicResConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            min_scale_pct: 75,
            max_scale_pct: 100,
            target_fps: 60,
            cooldown_secs: 6,
            recovery_speed: 1,
        }
    }
}

pub struct DynamicResController {
    ema_frame_ms: f64,
    samples: u32,
    current_scale_pct: u32,
    last_adjust: Option<Instant>,
    overload_since: Option<Instant>,
    headroom_since: Option<Instant>,
}

impl Default for DynamicResController {
    fn default() -> Self {
        Self {
            ema_frame_ms: 16.6,
            samples: 0,
            current_scale_pct: 100,
            last_adjust: None,
            overload_since: None,
            headroom_since: None,
        }
    }
}

impl DynamicResController {
    pub fn reset(&mut self, base_scale_pct: u32) {
        self.samples = 0;
        self.current_scale_pct = base_scale_pct.clamp(50, 150);
        self.last_adjust = None;
        self.overload_since = None;
        self.headroom_since = None;
    }

    #[allow(dead_code)]
    pub fn current_scale_pct(&self) -> u32 {
        self.current_scale_pct
    }

    /// Feed an observed frame time (in ms) at `now`. Returns `Some(new_scale_pct)` only when
    /// `cfg.enabled` is true AND sustained hysteresis + cooldown conditions are met.
    pub fn update(
        &mut self,
        now: Instant,
        frame_ms: f64,
        cfg: &DynamicResConfig,
        user_base_scale_pct: u32,
    ) -> Option<u32> {
        if !cfg.enabled {
            let base = user_base_scale_pct.clamp(50, 150);
            if self.current_scale_pct != base {
                self.current_scale_pct = base;
                self.overload_since = None;
                self.headroom_since = None;
                return Some(base);
            }
            return None;
        }
        let min_pct = cfg.min_scale_pct.clamp(50, 100);
        let max_pct = cfg.max_scale_pct.clamp(min_pct, 150);
        if self.current_scale_pct < min_pct || self.current_scale_pct > max_pct {
            self.current_scale_pct = user_base_scale_pct.clamp(min_pct, max_pct);
        }

        // Clamp single outliers so loading hitches never poison EMA.
        let clamped_ms = frame_ms.clamp(2.0, 80.0);
        if self.samples == 0 {
            self.ema_frame_ms = clamped_ms;
        } else {
            self.ema_frame_ms = self.ema_frame_ms * 0.92 + clamped_ms * 0.08;
        }
        self.samples = self.samples.saturating_add(1);
        if self.samples < 45 {
            return None;
        }

        let cooldown = Duration::from_secs(u64::from(cfg.cooldown_secs.clamp(3, 30)));
        if self
            .last_adjust
            .is_some_and(|t| now.saturating_duration_since(t) < cooldown)
        {
            return None;
        }

        let budget_ms = 1000.0 / f64::from(cfg.target_fps.clamp(30, 144));
        let high_thresh = budget_ms * 1.18;
        let low_thresh = budget_ms * 0.78;
        let sustain_down = Duration::from_secs(3);
        let sustain_up = Duration::from_secs(match cfg.recovery_speed {
            0 => 10,
            2 => 4,
            _ => 6,
        });

        if self.ema_frame_ms > high_thresh {
            self.headroom_since = None;
            let start = *self.overload_since.get_or_insert(now);
            if now.saturating_duration_since(start) >= sustain_down && self.current_scale_pct > min_pct {
                let next = self.current_scale_pct.saturating_sub(5).max(min_pct);
                self.current_scale_pct = next;
                self.last_adjust = Some(now);
                self.overload_since = None;
                return Some(next);
            }
        } else if self.ema_frame_ms < low_thresh {
            self.overload_since = None;
            let start = *self.headroom_since.get_or_insert(now);
            if now.saturating_duration_since(start) >= sustain_up && self.current_scale_pct < max_pct {
                let next = (self.current_scale_pct + 5).min(max_pct);
                self.current_scale_pct = next;
                self.last_adjust = Some(now);
                self.headroom_since = None;
                return Some(next);
            }
        } else {
            self.overload_since = None;
            self.headroom_since = None;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_refresh_120hz_follow_and_90fps_not_capped_at_60() {
        let disp = DisplayRefreshInfo::from_jni(120.0, 120.0, "60,90,120");
        let follow = resolve_effective_fps(FPS_FOLLOW_DISPLAY, &disp, true, PERF_BALANCED, 0);
        assert_eq!(follow.effective_fps, 120);
        assert_eq!(follow.limit_reason, FrameLimitReason::None);

        let f90 = resolve_effective_fps(90, &disp, true, PERF_BALANCED, 0);
        assert_eq!(f90.effective_fps, 90);
        assert_eq!(f90.limit_reason, FrameLimitReason::UserTarget);
    }

    #[test]
    fn os_locked_60hz_reports_honest_cap() {
        let disp = DisplayRefreshInfo::from_jni(60.0, 120.0, "60,120");
        let f120 = resolve_effective_fps(120, &disp, true, PERF_BALANCED, 0);
        assert_eq!(f120.effective_fps, 60);
        assert_eq!(f120.limit_reason, FrameLimitReason::DisplayCap);
    }

    #[test]
    fn thermal_and_power_saver_limits() {
        let disp = DisplayRefreshInfo::from_jni(120.0, 120.0, "60,120");
        let ps = resolve_effective_fps(120, &disp, true, PERF_POWER_SAVER, 0);
        assert_eq!(ps.effective_fps, 30);
        assert_eq!(ps.limit_reason, FrameLimitReason::PowerSaver);

        let th = resolve_effective_fps(120, &disp, true, PERF_BALANCED, 3);
        assert_eq!(th.effective_fps, 45);
        assert_eq!(th.limit_reason, FrameLimitReason::ThermalThrottle);
    }

    #[test]
    fn fractional_pacer_non_integer_ratios() {
        // 120Hz -> 90FPS over 120 ticks (1 second) should produce ~90 presents
        let mut p = FractionalPacer::default();
        let step_120 = 1_000_000_000i64 / 120;
        let mut count_90 = 0;
        for i in 0..120 {
            if p.on_vsync(i * step_120, 90, 120.0) {
                count_90 += 1;
            }
        }
        assert!((88..=92).contains(&count_90), "expected ~90, got {count_90}");

        // 90Hz -> 60FPS over 90 ticks (1 second) should produce ~60 presents
        p.reset();
        let step_90 = 1_000_000_000i64 / 90;
        let mut count_60 = 0;
        for i in 0..90 {
            if p.on_vsync(i * step_90, 60, 90.0) {
                count_60 += 1;
            }
        }
        assert!((58..=62).contains(&count_60), "expected ~60, got {count_60}");

        // 144Hz -> 60FPS over 144 ticks (1 second) should produce ~60 presents
        p.reset();
        let step_144 = 1_000_000_000i64 / 144;
        let mut count_144_60 = 0;
        for i in 0..144 {
            if p.on_vsync(i * step_144, 60, 144.0) {
                count_144_60 += 1;
            }
        }
        assert!((58..=62).contains(&count_144_60), "expected ~60, got {count_144_60}");
    }

    #[test]
    fn dynamic_res_default_off_and_hysteresis() {
        let cfg_off = DynamicResConfig::default();
        assert!(!cfg_off.enabled);
        let mut ctrl = DynamicResController::default();
        let t0 = Instant::now();
        for i in 0..100 {
            assert_eq!(ctrl.update(t0 + Duration::from_millis(i * 40), 40.0, &cfg_off, 100), None);
        }

        // Enabled: single spike must NOT drop resolution; sustained overload DOES drop by 5%
        let cfg_on = DynamicResConfig { enabled: true, ..Default::default() };
        ctrl.reset(100);
        // 50 normal frames + 1 big spike
        for i in 0..50 {
            assert_eq!(ctrl.update(t0 + Duration::from_millis(i * 16), 14.0, &cfg_on, 100), None);
        }
        assert_eq!(ctrl.update(t0 + Duration::from_millis(820), 75.0, &cfg_on, 100), None);

        // Sustained 25ms frames for 5 seconds at 60fps target (budget 16.6ms, high thresh 19.6ms)
        let mut dropped = None;
        for i in 0..250 {
            let t = t0 + Duration::from_millis(1000 + i * 25);
            if let Some(s) = ctrl.update(t, 25.0, &cfg_on, 100) {
                dropped = Some(s);
                break;
            }
        }
        assert_eq!(dropped, Some(95));
    }
}
