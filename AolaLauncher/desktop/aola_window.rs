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

/// Frame rate presets (`0` = native SWF frame rate).
pub const FPS_PRESETS: [(u16, &str); 6] = [
    (0, "原生帧率"),
    (30, "30 FPS"),
    (60, "60 FPS"),
    (90, "90 FPS"),
    (120, "120 FPS"),
    (144, "144 FPS"),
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
            _ => {}
        }
    }
}

fn save_prefs() {
    let Some(path) = prefs_file() else {
        return;
    };
    let h5_hd = if ruffle_core::aola_h5_pet::is_enabled() { 1 } else { 0 };
    let h5_act = if ruffle_core::aola_h5_pet::is_act_icon_enabled() { 1 } else { 0 };
    let ai_sr = if ruffle_render_wgpu::aola_sr::is_enabled() { 1 } else { 0 };
    let muted = if MUTED.get() { 1 } else { 0 };
    let body = format!(
        "fps={}\nspeed={}\nsuper_res={}\nrender_scale={}\nh5_pet_hd={}\nh5_act_icon={}\nai_sr={}\nmuted={}\n",
        TARGET_FPS.get(),
        SPEED_PERCENT.get(),
        SUPER_RES_MODE.get(),
        RENDER_SCALE.get(),
        h5_hd,
        h5_act,
        ai_sr,
        muted,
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
        save_prefs();
    }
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
    let title = if current == 0 {
        "帧率 原生".to_string()
    } else {
        format!("帧率 {current}")
    };
    ui.menu_button(title, |ui| {
        for (fps, label) in FPS_PRESETS {
            if ui.selectable_label(fps == current, label).clicked() {
                let _ = events.send_event(RuffleEvent::AolaFrameRate(fps));
                ui.close();
            }
        }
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
