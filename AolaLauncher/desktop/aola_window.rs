use crate::custom_event::RuffleEvent;
use std::cell::Cell;
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    event_loop::EventLoopProxy,
    window::Window,
};

pub const BASE_WIDTH: u32 = 960;
pub const BASE_HEIGHT: u32 = 560;

/// Resolution presets as exact multiples of Aola Star's native 960x560 stage.
pub const RESOLUTION_PRESETS: [(u16, u32, u32, &str); 7] = [
    (100, 960, 560, "960×560 (1x)"),
    (125, 1200, 700, "1200×700 (1.25x)"),
    (150, 1440, 840, "1440×840 (1.5x)"),
    (175, 1680, 980, "1680×980 (1.75x)"),
    (200, 1920, 1120, "1920×1120 (2x)"),
    (250, 2400, 1400, "2400×1400 (2.5x)"),
    (300, 2880, 1680, "2880×1680 (3x)"),
];

/// Special sentinel value for following the current monitor's refresh rate.
pub const FOLLOW_MONITOR_FPS: u16 = 999;

/// Display render frame rate presets (`0` = native SWF render cadence, `999` = follow monitor).
/// NOTE: Display render FPS is strictly decoupled from Flash SWF logic FPS.
pub const FPS_PRESETS: [(u16, &str); 7] = [
    (0, "原生模式"),
    (30, "30 FPS"),
    (60, "60 FPS"),
    (90, "90 FPS"),
    (120, "120 FPS"),
    (144, "144 FPS"),
    (FOLLOW_MONITOR_FPS, "跟随显示器"),
];

/// Background render FPS cap presets (`0` = follow foreground).
pub const BG_FPS_PRESETS: [(u16, &str); 4] = [
    (10, "10 FPS"),
    (15, "15 FPS"),
    (30, "30 FPS"),
    (0, "跟随前台"),
];

/// Motion interpolation presets.
pub const INTERP_PRESETS: [(u8, &str); 3] = [
    (0, "关闭"),
    (1, "标准"),
    (2, "增强"),
];

/// Game speed multiplier presets in percent (`100` = 1.0x).
pub const SPEED_PRESETS: [(u16, &str); 7] = [
    (50, "0.5x"),
    (100, "1.0x (原速)"),
    (125, "1.25x"),
    (150, "1.5x"),
    (200, "2.0x"),
    (300, "3.0x"),
    (400, "4.0x"),
];

/// Super-resolution shader modes (`0` = off, `1` = FSR RCAS, `2` = Anime4K f32, `3` = Anime4K Strong).
pub const SUPER_RES_PRESETS: [(u8, &str, &str); 4] = [
    (0, "关闭", "超分 关"),
    (1, "AMD FSR 锐化", "超分 FSR"),
    (2, "Anime4K 动漫超分 (海报推荐)", "超分 Anime4K"),
    (3, "Anime4K 强力超分", "超分 Anime4K+"),
];

thread_local! {
    static MOVIE_SIZE: Cell<(f64, f64)> = const { Cell::new((BASE_WIDTH as f64, BASE_HEIGHT as f64)) };
    static SCALE: Cell<Option<u16>> = const { Cell::new(None) };
    static PREFS_LOADED: Cell<bool> = const { Cell::new(false) };
    static RENDER_SCALE: Cell<u16> = const { Cell::new(100) };
    static SUPER_RES_MODE: Cell<u8> = const { Cell::new(1) };
    static TARGET_FPS: Cell<u16> = const { Cell::new(0) };
    static SPEED_PERCENT: Cell<u16> = const { Cell::new(100) };
    static MUTED: Cell<bool> = const { Cell::new(false) };
    static MOTION_INTERP: Cell<u8> = const { Cell::new(1) };
    static SPINE_HIGH_FPS: Cell<bool> = const { Cell::new(true) };
    static VSYNC_ENABLED: Cell<bool> = const { Cell::new(true) };
    static BG_FPS_CAP: Cell<u16> = const { Cell::new(0) };
    static PERF_OVERLAY: Cell<bool> = const { Cell::new(false) };
    static LAST_EFFECTIVE_RENDER_FPS: Cell<u16> = const { Cell::new(0) };
}

fn prefs_file() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| std::path::PathBuf::from(root).join("AolaLauncherDev/aola-prefs.ini"))
}

pub fn init_prefs() {
    if PREFS_LOADED.get() {
        return;
    }
    PREFS_LOADED.set(true);
    let Some(path) = prefs_file() else {
        return;
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };
    for line in content.lines() {
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let val = val.trim();
        match key.trim() {
            "fps" => {
                if let Ok(fps) = val.parse::<u16>()
                    && FPS_PRESETS.iter().any(|(v, _)| *v == fps)
                {
                    TARGET_FPS.set(fps);
                }
            }
            "speed" => {
                if let Ok(pct) = val.parse::<u16>()
                    && SPEED_PRESETS.iter().any(|(v, _)| *v == pct)
                {
                    SPEED_PERCENT.set(pct);
                }
            }
            "super_res" => {
                if let Ok(mode) = val.parse::<u8>()
                    && mode <= 3
                {
                    SUPER_RES_MODE.set(mode);
                }
            }
            "render_scale" => {
                if let Ok(scale) = val.parse::<u16>()
                    && [75, 100, 150, 200].contains(&scale)
                {
                    RENDER_SCALE.set(scale);
                }
            }
            "h5_pet_hd" => {
                if let Ok(v) = val.parse::<u8>() {
                    ruffle_core::aola_h5_pet::set_enabled(v != 0);
                }
            }
            "h5_act_icon" => {
                if let Ok(v) = val.parse::<u8>() {
                    ruffle_core::aola_h5_pet::set_act_icon_enabled(v != 0);
                }
            }
            "ai_sr" => {
                if let Ok(v) = val.parse::<u8>() {
                    ruffle_render_wgpu::aola_sr::set_enabled(v != 0);
                }
            }
            "muted" => {
                if let Ok(v) = val.parse::<u8>() {
                    MUTED.set(v != 0);
                }
            }
            "motion_interp" => {
                if let Ok(v) = val.parse::<u8>() && v <= 2 {
                    MOTION_INTERP.set(v);
                }
            }
            "spine_high_fps" => {
                if let Ok(v) = val.parse::<u8>() {
                    SPINE_HIGH_FPS.set(v != 0);
                }
            }
            "vsync" => {
                if let Ok(v) = val.parse::<u8>() {
                    VSYNC_ENABLED.set(v != 0);
                }
            }
            "bg_fps" => {
                if let Ok(v) = val.parse::<u16>()
                    && BG_FPS_PRESETS.iter().any(|(p, _)| *p == v)
                {
                    BG_FPS_CAP.set(v);
                }
            }
            "perf_overlay" => {
                if let Ok(v) = val.parse::<u8>() {
                    PERF_OVERLAY.set(v != 0);
                }
            }
            _ => {}
        }
    }
    sync_core_motion_settings();
}

fn sync_core_motion_settings() {
    ruffle_core::aola_motion_interp::set_interp_mode(MOTION_INTERP.get());
    ruffle_core::aola_motion_interp::set_spine_high_fps(SPINE_HIGH_FPS.get());
    ruffle_core::aola_motion_interp::set_speed_multiplier(
        f64::from(SPEED_PERCENT.get().max(25)) / 100.0,
    );
}

fn save_prefs() {
    let Some(path) = prefs_file() else {
        return;
    };
    let h5_hd = if ruffle_core::aola_h5_pet::is_enabled() { 1 } else { 0 };
    let h5_act = if ruffle_core::aola_h5_pet::is_act_icon_enabled() { 1 } else { 0 };
    let ai_sr = if ruffle_render_wgpu::aola_sr::is_enabled() { 1 } else { 0 };
    let muted = if MUTED.get() { 1 } else { 0 };
    let spine_hf = if SPINE_HIGH_FPS.get() { 1 } else { 0 };
    let vsync = if VSYNC_ENABLED.get() { 1 } else { 0 };
    let perf_ov = if PERF_OVERLAY.get() { 1 } else { 0 };
    let body = format!(
        "fps={}\nspeed={}\nsuper_res={}\nrender_scale={}\nh5_pet_hd={}\nh5_act_icon={}\nai_sr={}\nmuted={}\nmotion_interp={}\nspine_high_fps={}\nvsync={}\nbg_fps={}\nperf_overlay={}\n",
        TARGET_FPS.get(),
        SPEED_PERCENT.get(),
        SUPER_RES_MODE.get(),
        RENDER_SCALE.get(),
        h5_hd,
        h5_act,
        ai_sr,
        muted,
        MOTION_INTERP.get(),
        spine_hf,
        vsync,
        BG_FPS_CAP.get(),
        perf_ov,
    );
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(error) = std::fs::write(&path, body) {
        tracing::warn!("Could not save Aola preferences: {error}");
    }
}

pub fn set_h5_pet_hd(enabled: bool) {
    init_prefs();
    ruffle_core::aola_h5_pet::set_enabled(enabled);
    save_prefs();
}

pub fn set_h5_act_icon(enabled: bool) {
    init_prefs();
    ruffle_core::aola_h5_pet::set_act_icon_enabled(enabled);
    save_prefs();
}

pub fn set_ai_sr(enabled: bool) {
    init_prefs();
    ruffle_render_wgpu::aola_sr::set_enabled(enabled);
    save_prefs();
}

pub fn is_muted() -> bool {
    init_prefs();
    MUTED.get()
}

pub fn set_muted(muted: bool) {
    init_prefs();
    MUTED.set(muted);
    save_prefs();
}

pub fn super_res_mode() -> u8 {
    init_prefs();
    SUPER_RES_MODE.get()
}

pub fn set_super_res_mode(mode: u8) {
    init_prefs();
    if mode <= 3 {
        SUPER_RES_MODE.set(mode);
        save_prefs();
    }
}

#[allow(dead_code)]
pub fn spatial_scale() -> bool {
    init_prefs();
    SUPER_RES_MODE.get() != 0
}

#[allow(dead_code)]
pub fn set_spatial_scale(active: bool) {
    init_prefs();
    SUPER_RES_MODE.set(if active { 1 } else { 0 });
    save_prefs();
}

pub fn set_render_scale(scale: u16) {
    init_prefs();
    if [75, 100, 150, 200].contains(&scale) {
        RENDER_SCALE.set(scale);
        save_prefs();
    }
}

pub fn render_scale(width: u32, height: u32) -> f64 {
    if !enabled() {
        return 1.0;
    }
    init_prefs();
    (f64::from(RENDER_SCALE.get()) / 100.0)
        .min(4096.0 / f64::from(width.max(height).max(1)))
}

pub fn target_fps() -> u16 {
    init_prefs();
    TARGET_FPS.get()
}

pub fn set_target_fps(fps: u16) {
    init_prefs();
    if FPS_PRESETS.iter().any(|(v, _)| *v == fps) {
        TARGET_FPS.set(fps);
        save_prefs();
    }
}

pub fn speed_percent() -> u16 {
    init_prefs();
    SPEED_PERCENT.get()
}

pub fn set_speed_percent(pct: u16) {
    init_prefs();
    if SPEED_PRESETS.iter().any(|(v, _)| *v == pct) {
        SPEED_PERCENT.set(pct);
        sync_core_motion_settings();
        save_prefs();
    }
}

pub fn motion_interp_mode() -> u8 {
    init_prefs();
    MOTION_INTERP.get()
}

pub fn set_motion_interp_mode(mode: u8) {
    init_prefs();
    let clamped = mode.min(2);
    MOTION_INTERP.set(clamped);
    sync_core_motion_settings();
    save_prefs();
}

pub fn spine_high_fps() -> bool {
    init_prefs();
    SPINE_HIGH_FPS.get()
}

pub fn set_spine_high_fps(enabled: bool) {
    init_prefs();
    SPINE_HIGH_FPS.set(enabled);
    sync_core_motion_settings();
    save_prefs();
}

pub fn vsync_enabled() -> bool {
    init_prefs();
    VSYNC_ENABLED.get()
}

pub fn set_vsync_enabled(enabled: bool) {
    init_prefs();
    VSYNC_ENABLED.set(enabled);
    save_prefs();
}

pub fn bg_fps_cap() -> u16 {
    init_prefs();
    BG_FPS_CAP.get()
}

pub fn set_bg_fps_cap(fps: u16) {
    init_prefs();
    if BG_FPS_PRESETS.iter().any(|(v, _)| *v == fps) {
        BG_FPS_CAP.set(fps);
        save_prefs();
    }
}

pub fn perf_overlay_enabled() -> bool {
    init_prefs();
    PERF_OVERLAY.get()
}

pub fn set_perf_overlay_enabled(enabled: bool) {
    init_prefs();
    PERF_OVERLAY.set(enabled);
    save_prefs();
}

/// Resolves the active display render FPS target (`0` = native SWF render cadence).
pub fn resolve_effective_render_fps(window: &Window, focused: bool, minimized: bool) -> u16 {
    if minimized {
        LAST_EFFECTIVE_RENDER_FPS.set(0);
        return 0;
    }
    let monitor_hz = window
        .current_monitor()
        .or_else(|| window.primary_monitor())
        .and_then(|m| m.refresh_rate_millihertz())
        .map(|mhz| ((mhz + 500) / 1000).clamp(30, 240) as u16)
        .unwrap_or(60);
    let fg_setting = target_fps();
    let mut fg_fps = if fg_setting == FOLLOW_MONITOR_FPS {
        monitor_hz
    } else {
        fg_setting
    };
    // When VSync (Fifo) is enabled, targeting higher than monitor refresh causes
    // swapchain backpressure stalls (25ms judder); clamp cleanly to monitor_hz.
    if vsync_enabled() && fg_fps > monitor_hz {
        fg_fps = monitor_hz;
    }
    let effective = if !focused {
        let cap = bg_fps_cap();
        if cap == 0 {
            fg_fps
        } else if fg_fps == 0 {
            cap
        } else {
            fg_fps.min(cap)
        }
    } else {
        fg_fps
    };
    LAST_EFFECTIVE_RENDER_FPS.set(effective);
    effective
}

pub fn speed_multiplier() -> f64 {
    init_prefs();
    f64::from(SPEED_PERCENT.get().max(25)) / 100.0
}

pub fn enabled() -> bool {
    std::env::var_os("AOLA_START_URL").is_some() || std::env::var_os("AOLA_LOCAL_UI").is_some()
}

fn scale_file() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| std::path::PathBuf::from(root).join("AolaLauncherDev/window-scale.txt"))
}

pub fn preferred_scale() -> u16 {
    if let Some(scale) = SCALE.get() {
        return scale;
    }
    let scale = scale_file()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|value| value.trim().parse().ok())
        .filter(|scale| RESOLUTION_PRESETS.iter().any(|(s, _, _, _)| s == scale))
        .unwrap_or(150);
    SCALE.set(Some(scale));
    scale
}

pub fn show_scale_menu(ui: &mut egui::Ui, events: &EventLoopProxy<RuffleEvent>) {
    if !enabled() {
        return;
    }
    let current = preferred_scale();
    let current_label = RESOLUTION_PRESETS
        .iter()
        .find(|(s, _, _, _)| *s == current)
        .map_or("分辨率", |(_, w, h, _)| {
            match (*w, *h) {
                (960, 560) => "960×560",
                (1200, 700) => "1200×700",
                (1440, 840) => "1440×840",
                (1680, 980) => "1680×980",
                (1920, 1120) => "1920×1120",
                (2400, 1400) => "2400×1400",
                (2880, 1680) => "2880×1680",
                _ => "分辨率",
            }
        });
    ui.menu_button(format!("分辨率 {current_label}"), |ui| {
        for (scale, _, _, label) in RESOLUTION_PRESETS {
            if ui.selectable_label(scale == current, label).clicked() {
                let _ = events.send_event(RuffleEvent::AolaWindowScale(scale));
                ui.close();
            }
        }
    });
}

pub fn show_fps_menu(ui: &mut egui::Ui, events: &EventLoopProxy<RuffleEvent>) {
    if !enabled() {
        return;
    }
    let current = target_fps();
    let title = match current {
        0 => "帧率 原生".to_string(),
        FOLLOW_MONITOR_FPS => "帧率 跟随".to_string(),
        v => format!("帧率 {v}"),
    };
    ui.menu_button(title, |ui| {
        for (fps, label) in FPS_PRESETS {
            if ui.selectable_label(fps == current, label).clicked() {
                let _ = events.send_event(RuffleEvent::AolaFrameRate(fps));
                ui.close();
            }
        }
        ui.separator();
        let cur_interp = motion_interp_mode();
        let interp_label = INTERP_PRESETS
            .iter()
            .find(|(m, _)| *m == cur_interp)
            .map_or("标准", |(_, l)| *l);
        ui.menu_button(format!("运动插值：{interp_label}"), |ui| {
            for (mode, label) in INTERP_PRESETS {
                if ui.selectable_label(mode == cur_interp, label).clicked() {
                    set_motion_interp_mode(mode);
                    ui.close();
                }
            }
        });
        let mut spine_hf = spine_high_fps();
        if ui
            .checkbox(&mut spine_hf, "Spine 高帧率")
            .on_hover_text("允许 Spine 骨骼按实际渲染帧率独立采样（不加速逻辑）")
            .changed()
        {
            set_spine_high_fps(spine_hf);
        }
        let mut vsync = vsync_enabled();
        if ui.checkbox(&mut vsync, "垂直同步").changed() {
            set_vsync_enabled(vsync);
            let _ = events.send_event(RuffleEvent::AolaVsync(vsync));
        }
        let cur_bg = bg_fps_cap();
        let bg_label = BG_FPS_PRESETS
            .iter()
            .find(|(v, _)| *v == cur_bg)
            .map_or("15 FPS", |(_, l)| *l);
        ui.menu_button(format!("后台帧率限制：{bg_label}"), |ui| {
            for (cap, label) in BG_FPS_PRESETS {
                if ui.selectable_label(cap == cur_bg, label).clicked() {
                    set_bg_fps_cap(cap);
                    ui.close();
                }
            }
        });
        let mut perf_ov = perf_overlay_enabled();
        if ui.checkbox(&mut perf_ov, "性能监视器").changed() {
            set_perf_overlay_enabled(perf_ov);
        }
    });
}

#[cfg(windows)]
fn sample_process_cpu_percent() -> Option<f64> {
    use std::cell::RefCell;
    use std::time::Instant;
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    impl FileTime {
        fn as_u64(self) -> u64 {
            ((self.high as u64) << 32) | (self.low as u64)
        }
    }
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn GetProcessTimes(
            process: *mut std::ffi::c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }
    thread_local! {
        static STATE: RefCell<Option<(Instant, u64, f64)>> = const { RefCell::new(None) };
    }
    let mut c = FileTime::default();
    let mut e = FileTime::default();
    let mut k = FileTime::default();
    let mut u = FileTime::default();
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
    if ok == 0 {
        return None;
    }
    let total_100ns = k.as_u64().saturating_add(u.as_u64());
    let now = Instant::now();
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get() as f64)
        .unwrap_or(1.0)
        .max(1.0);
    STATE.with(|s| {
        let mut guard = s.borrow_mut();
        match *guard {
            None => {
                *guard = Some((now, total_100ns, 0.0));
                Some(0.0)
            }
            Some((prev_t, prev_cpu, cached_pct)) => {
                let dt = now.saturating_duration_since(prev_t).as_secs_f64();
                if dt >= 0.5 {
                    let delta_secs = total_100ns.saturating_sub(prev_cpu) as f64 * 1e-7;
                    let pct = ((delta_secs / (dt * cpus)) * 100.0).clamp(0.0, 100.0);
                    *guard = Some((now, total_100ns, pct));
                    Some(pct)
                } else {
                    Some(cached_pct)
                }
            }
        }
    })
}

#[cfg(not(windows))]
fn sample_process_cpu_percent() -> Option<f64> {
    None
}

/// Renders a real-time measured performance monitor overlay in the top-right corner.
pub fn show_perf_overlay(ctx: &egui::Context, window: &Window) {
    if !enabled() || !perf_overlay_enabled() {
        return;
    }
    let tel = ruffle_core::aola_telemetry::snapshot();
    let mot = ruffle_core::aola_motion_interp::perf_snapshot();
    let eff_fps = LAST_EFFECTIVE_RENDER_FPS.get();
    let target_str = if eff_fps == 0 {
        format!("原生 ({:.0} FPS)", mot.swf_logic_fps)
    } else {
        format!("{eff_fps} FPS")
    };
    let cpu_str = match sample_process_cpu_percent() {
        Some(pct) => format!("{pct:.1}%"),
        None => "暂不可用".to_string(),
    };
    let mem_str = if tel.private_bytes > 0 {
        format!("{:.0} MB", tel.private_bytes as f64 / (1024.0 * 1024.0))
    } else {
        "暂不可用".to_string()
    };
    let _ = window;
    egui::Area::new(egui::Id::new("aola_perf_overlay"))
        .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-10.0, 32.0))
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style())
                .fill(egui::Color32::from_rgba_unmultiplied(12, 18, 26, 205))
                .stroke(egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(80, 140, 180, 120),
                ))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.style_mut().override_text_style = Some(egui::TextStyle::Monospace);
                    ui.visuals_mut().override_text_color = Some(egui::Color32::from_rgb(234, 242, 248));
                    egui::Grid::new("aola_perf_grid")
                        .num_columns(2)
                        .spacing([12.0, 2.0])
                        .show(ui, |ui| {
                            ui.label("逻辑帧率");
                            ui.label(format!(
                                "{:.1} / {:.0} FPS",
                                mot.measured_logic_fps, mot.swf_logic_fps
                            ));
                            ui.end_row();

                            ui.label("目标渲染");
                            ui.label(target_str);
                            ui.end_row();

                            ui.label("实际呈现");
                            ui.label(format!("{:.1} FPS", tel.actual_fps));
                            ui.end_row();

                            ui.label("插值对象");
                            ui.label(format!("{}", mot.active_interp_objects));
                            ui.end_row();

                            ui.label("逻辑耗时");
                            ui.label(format!("{:.2} ms", mot.last_logic_us as f64 / 1000.0));
                            ui.end_row();

                            ui.label("渲染耗时");
                            ui.label(format!("{:.2} ms", tel.last_render_us as f64 / 1000.0));
                            ui.end_row();

                            ui.label("帧间隔 P99");
                            ui.label(format!("{:.2} ms", tel.p99_frame_ms));
                            ui.end_row();

                            ui.label("CPU 占用");
                            ui.label(cpu_str);
                            ui.end_row();

                            ui.label("进程内存");
                            ui.label(mem_str);
                            ui.end_row();

                            ui.label("插值缓存");
                            ui.label(format!(
                                "{} 项 ({:.1} KB)",
                                mot.cache_entries,
                                mot.cache_bytes as f64 / 1024.0
                            ));
                            ui.end_row();
                        });
                });
        });
}

pub fn show_super_res_menu(ui: &mut egui::Ui, events: &EventLoopProxy<RuffleEvent>) {
    if !enabled() {
        return;
    }
    let current = super_res_mode();
    let title = SUPER_RES_PRESETS
        .iter()
        .find(|(m, _, _)| *m == current)
        .map_or("超分", |(_, _, short)| *short);
    ui.menu_button(title, |ui| {
        for (mode, label, _) in SUPER_RES_PRESETS {
            if ui.selectable_label(mode == current, label).clicked() {
                let _ = events.send_event(RuffleEvent::AolaSuperRes(mode));
                ui.close();
            }
        }
        ui.separator();
        let mut h5_hd = ruffle_core::aola_h5_pet::is_enabled();
        if ui
            .checkbox(&mut h5_hd, "亚比高清立绘 (H5高清)")
            .changed()
        {
            set_h5_pet_hd(h5_hd);
        }
        let mut h5_act = ruffle_core::aola_h5_pet::is_act_icon_enabled();
        if ui
            .checkbox(&mut h5_act, "活动图标高清 (H5)")
            .changed()
        {
            set_h5_act_icon(h5_act);
        }
        let mut ai_sr = ruffle_render_wgpu::aola_sr::is_enabled();
        if ui
            .checkbox(&mut ai_sr, "显卡图标超分 (Compute 2x)")
            .changed()
        {
            set_ai_sr(ai_sr);
        }
    });
}

pub fn show_speed_menu(ui: &mut egui::Ui, events: &EventLoopProxy<RuffleEvent>) {
    if !enabled() {
        return;
    }
    let current = speed_percent();
    let title = if current == 100 {
        "变速 1x".to_string()
    } else {
        let num = format!("{:.2}", f64::from(current) / 100.0);
        format!("变速 {}x", num.trim_end_matches('0').trim_end_matches('.'))
    };
    ui.menu_button(title, |ui| {
        for (pct, label) in SPEED_PRESETS {
            if ui.selectable_label(pct == current, label).clicked() {
                let _ = events.send_event(RuffleEvent::AolaSpeed(pct));
                ui.close();
            }
        }
    });
    if ui
        .button("清转圈/提示")
        .on_hover_text("一键消除卡住的加载转圈与残留悬浮提示框")
        .clicked()
    {
        ruffle_core::aola_packet_tap::request_clear_loading();
    }
    if ui
        .button("释放内存")
        .on_hover_text("立即回收闲置缓存与贴图并执行工作集换页")
        .clicked()
    {
        crate::aola_memory_governor::request_manual_reclaim();
        crate::aola_memory_governor::request_manual_ws_trim();
    }
}

pub fn set_movie_size(width: f64, height: f64) {
    if width > 0.0 && height > 0.0 {
        MOVIE_SIZE.set((width, height));
    }
}

pub fn centered_size(window: &Window, menu_height: f64) -> PhysicalSize<u32> {
    let scale = preferred_scale();
    let (target_w, target_h) = RESOLUTION_PRESETS
        .iter()
        .find(|(s, _, _, _)| *s == scale)
        .map(|(_, w, h, _)| (f64::from(*w), f64::from(*h)))
        .unwrap_or_else(|| {
            let (mw, mh) = MOVIE_SIZE.get();
            (mw * f64::from(scale) / 100.0, mh * f64::from(scale) / 100.0)
        });
    let menu = menu_height * window.scale_factor();
    let mut fit: f64 = 1.0;
    let outer = window.outer_size();
    let inner = window.inner_size();
    let border_width = outer.width.saturating_sub(inner.width);
    let border_height = outer.height.saturating_sub(inner.height);
    let monitor = window.current_monitor().or_else(|| window.primary_monitor());
    if let Some(monitor) = monitor.as_ref() {
        let screen = monitor.size();
        let available_width = (f64::from(screen.width) * 0.98 - f64::from(border_width)).max(1.0);
        let available_height =
            (f64::from(screen.height) * 0.94 - f64::from(border_height) - menu).max(1.0);
        fit = fit
            .min(available_width / target_w)
            .min(available_height / target_h);
    }
    let size = PhysicalSize::new(
        (target_w * fit).round().max(1.0) as u32,
        (target_h * fit + menu).round().max(1.0) as u32,
    );
    if let Some(monitor) = monitor {
        let origin = monitor.position();
        let screen = monitor.size();
        window.set_outer_position(PhysicalPosition::new(
            origin.x + screen.width.saturating_sub(size.width + border_width) as i32 / 2,
            origin.y + screen.height.saturating_sub(size.height + border_height) as i32 / 2,
        ));
    }
    size
}

pub fn apply_scale(window: &Window, scale: u16, menu_height: f64) -> Option<PhysicalSize<u32>> {
    if !RESOLUTION_PRESETS.iter().any(|(s, _, _, _)| *s == scale) || window.fullscreen().is_some() {
        return None;
    }
    SCALE.set(Some(scale));
    if let Some(path) = scale_file() {
        let result = std::fs::create_dir_all(path.parent().expect("scale path has a directory"))
            .and_then(|()| std::fs::write(&path, format!("{scale}\n")));
        if let Err(error) = result {
            tracing::warn!("Could not save window resolution scale: {error}");
        }
    }
    let size = centered_size(window, menu_height);
    let _ = window.request_inner_size(size);
    Some(size)
}
