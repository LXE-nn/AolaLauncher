use crate::gesture::{GestureConfig, TouchMode};
use crate::pacing::{DynamicResConfig, FPS_FOLLOW_DISPLAY as PACING_FOLLOW};
use ruffle_core::battle_visuals;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

pub const FPS_FOLLOW_DISPLAY: u32 = PACING_FOLLOW;
pub const PERF_BALANCED: u8 = 0;
pub const PERF_HIGH: u8 = 1;
pub const PERF_POWER_SAVER: u8 = 2;
pub const PERF_CUSTOM: u8 = 3;
pub const GFX_AUTO: u8 = 0;
pub const GFX_VULKAN: u8 = 1;
pub const GFX_GLES: u8 = 2;
pub const ASPECT_FIT: u8 = 0;
pub const ASPECT_FILL: u8 = 1;
/// Stage quality: 0 = medium (流畅), 1 = high (均衡), 2 = best (高清).
/// Keep v0.7.9 default unchanged to prevent any quality regression or unexpected GPU overhead.
pub const QUALITY_MEDIUM: u8 = 0;
pub const QUALITY_HIGH: u8 = 1;
pub const QUALITY_BEST: u8 = 2;

static TARGET_FPS: AtomicU32 = AtomicU32::new(60);
static INTERP_MODE: AtomicU8 = AtomicU8::new(1);
static SPINE_HIGH_FPS: AtomicBool = AtomicBool::new(true);
static VSYNC_ENABLED: AtomicBool = AtomicBool::new(true);
static PERF_HUD_VISIBLE: AtomicBool = AtomicBool::new(false);
static MUTED: AtomicBool = AtomicBool::new(false);
static VOLUME_PCT: AtomicU8 = AtomicU8::new(100);
static SPEED_BITS: AtomicU64 = AtomicU64::new(1.0_f64.to_bits());
static RENDER_SCALE_PCT: AtomicU32 = AtomicU32::new(100);
static PERF_MODE: AtomicU8 = AtomicU8::new(PERF_BALANCED);
static GFX_BACKEND_PREF: AtomicU8 = AtomicU8::new(GFX_AUTO);
static ASPECT_MODE: AtomicU8 = AtomicU8::new(ASPECT_FIT);
static STAGE_QUALITY: AtomicU8 = AtomicU8::new(QUALITY_MEDIUM);
static H5_PET_HD: AtomicBool = AtomicBool::new(true);
static H5_ACT_ICON: AtomicBool = AtomicBool::new(true);

// GPU latency queue depth: 1 = 极低延迟, 2 = 均衡 (default), 3 = 稳定优先
static GPU_LATENCY_MODE: AtomicU8 = AtomicU8::new(2);

// Touch / Gesture / Cursor / Hover / Magnifier settings
static TOUCH_MODE: AtomicU8 = AtomicU8::new(0); // 0=Direct, 1=VirtualCursor, 2=SmartHybrid
static TAP_SLOP_DP: AtomicU32 = AtomicU32::new(14);
static HOVER_ENABLED: AtomicBool = AtomicBool::new(true);
static HOVER_DELAY_MS: AtomicU32 = AtomicU32::new(350);
static HOVER_STICKY: AtomicBool = AtomicBool::new(false);

static MAGNIFIER_ENABLED: AtomicBool = AtomicBool::new(true);
static MAGNIFIER_ZOOM_X10: AtomicU32 = AtomicU32::new(20); // 2.0x
static MAGNIFIER_SIZE_DP: AtomicU32 = AtomicU32::new(132);
static MAGNIFIER_CIRCLE: AtomicBool = AtomicBool::new(true);
static MAGNIFIER_OBSERVE_ONLY: AtomicBool = AtomicBool::new(false);

static CURSOR_SENS_PCT: AtomicU32 = AtomicU32::new(135);
static CURSOR_ACCEL_ENABLED: AtomicBool = AtomicBool::new(true);
static CURSOR_ACCEL_PCT: AtomicU32 = AtomicU32::new(45);
static CURSOR_AUTO_PAN: AtomicBool = AtomicBool::new(true);
static CURSOR_SIZE_PCT: AtomicU32 = AtomicU32::new(100);
static CURSOR_ALPHA_PCT: AtomicU32 = AtomicU32::new(95);
static CURSOR_COLOR_IDX: AtomicU8 = AtomicU8::new(0); // 0=白, 1=青蓝, 2=亮黄, 3=品红
static CURSOR_MEM_X_E4: AtomicU32 = AtomicU32::new(5000);
static CURSOR_MEM_Y_E4: AtomicU32 = AtomicU32::new(5000);

static MAX_ZOOM_X10: AtomicU32 = AtomicU32::new(30); // 3.0x
static SCROLL_SENS_PCT: AtomicU32 = AtomicU32::new(120);
static SCROLL_INVERT: AtomicBool = AtomicBool::new(false);
static SCROLL_INERTIA: AtomicBool = AtomicBool::new(true);

// Optional Dynamic Resolution (STRICTLY DEFAULT OFF!)
static DYN_RES_ENABLED: AtomicBool = AtomicBool::new(false);
static DYN_RES_MIN_PCT: AtomicU32 = AtomicU32::new(75);
static DYN_RES_MAX_PCT: AtomicU32 = AtomicU32::new(100);
static DYN_RES_TARGET_FPS: AtomicU32 = AtomicU32::new(60);
static DYN_RES_COOLDOWN_S: AtomicU32 = AtomicU32::new(6);
static DYN_RES_RECOVERY: AtomicU8 = AtomicU8::new(1);

pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("AOLA_ANDROID_DATA_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(dir).join("XingQiAndroid");
    }
    PathBuf::from("/data/local/tmp/xingqi_android")
}

fn prefs_path() -> PathBuf {
    data_dir().join("xingqi-android-prefs.json")
}

fn battle_visuals_path() -> PathBuf {
    data_dir().join("BattleVisuals.json")
}

pub fn load() {
    if let Ok(text) = std::fs::read_to_string(prefs_path())
        && let Ok(v) = serde_json::from_str::<Value>(&text)
    {
        if let Some(fps) = v.get("target_fps").and_then(|x| x.as_u64()) {
            TARGET_FPS.store(fps as u32, Ordering::Relaxed);
        }
        if let Some(m) = v.get("interp_mode").and_then(|x| x.as_u64()) {
            INTERP_MODE.store((m as u8).min(2), Ordering::Relaxed);
        }
        if let Some(b) = v.get("spine_high_fps").and_then(|x| x.as_bool()) {
            SPINE_HIGH_FPS.store(b, Ordering::Relaxed);
        }
        if let Some(b) = v.get("vsync").and_then(|x| x.as_bool()) {
            VSYNC_ENABLED.store(b, Ordering::Relaxed);
        }
        if let Some(b) = v.get("perf_hud").and_then(|x| x.as_bool()) {
            PERF_HUD_VISIBLE.store(b, Ordering::Relaxed);
        }
        if let Some(b) = v.get("muted").and_then(|x| x.as_bool()) {
            MUTED.store(b, Ordering::Relaxed);
        }
        if let Some(vol) = v.get("volume_pct").and_then(|x| x.as_u64()) {
            VOLUME_PCT.store((vol as u8).min(100), Ordering::Relaxed);
        }
        if let Some(s) = v.get("speed").and_then(|x| x.as_f64()) {
            SPEED_BITS.store(s.clamp(0.5, 3.0).to_bits(), Ordering::Relaxed);
        }
        if let Some(sc) = v.get("render_scale_pct").and_then(|x| x.as_u64()) {
            RENDER_SCALE_PCT.store((sc as u32).clamp(50, 150), Ordering::Relaxed);
        }
        if let Some(pm) = v.get("perf_mode").and_then(|x| x.as_u64()) {
            PERF_MODE.store((pm as u8).min(3), Ordering::Relaxed);
        }
        if let Some(gb) = v.get("gfx_backend").and_then(|x| x.as_u64()) {
            GFX_BACKEND_PREF.store((gb as u8).min(2), Ordering::Relaxed);
        }
        if let Some(am) = v.get("aspect_mode").and_then(|x| x.as_u64()) {
            ASPECT_MODE.store((am as u8).min(1), Ordering::Relaxed);
        }
        if let Some(q) = v.get("stage_quality").and_then(|x| x.as_u64()) {
            STAGE_QUALITY.store((q as u8).min(2), Ordering::Relaxed);
        }
        if let Some(b) = v.get("h5_pet_hd").and_then(|x| x.as_bool()) {
            H5_PET_HD.store(b, Ordering::Relaxed);
        }
        if let Some(b) = v.get("h5_act_icon").and_then(|x| x.as_bool()) {
            H5_ACT_ICON.store(b, Ordering::Relaxed);
        }
        if let Some(gl) = v.get("gpu_latency_mode").and_then(|x| x.as_u64()) {
            GPU_LATENCY_MODE.store((gl as u8).clamp(1, 3), Ordering::Relaxed);
        }

        // Backward-compatible migration from v0.7.9 `cursor_mode` bool -> `touch_mode`
        if let Some(tm) = v.get("touch_mode").and_then(|x| x.as_u64()) {
            TOUCH_MODE.store((tm as u8).min(2), Ordering::Relaxed);
        } else if let Some(b) = v.get("cursor_mode").and_then(|x| x.as_bool()) {
            TOUCH_MODE.store(if b { 1 } else { 0 }, Ordering::Relaxed);
        }

        if let Some(x) = v.get("tap_slop_dp").and_then(|x| x.as_u64()) {
            TAP_SLOP_DP.store((x as u32).clamp(6, 28), Ordering::Relaxed);
        }
        if let Some(b) = v.get("hover_enabled").and_then(|x| x.as_bool()) {
            HOVER_ENABLED.store(b, Ordering::Relaxed);
        }
        if let Some(x) = v.get("hover_delay_ms").and_then(|x| x.as_u64()) {
            HOVER_DELAY_MS.store((x as u32).clamp(200, 800), Ordering::Relaxed);
        }
        if let Some(b) = v.get("hover_sticky").and_then(|x| x.as_bool()) {
            HOVER_STICKY.store(b, Ordering::Relaxed);
        }
        if let Some(b) = v.get("magnifier_enabled").and_then(|x| x.as_bool()) {
            MAGNIFIER_ENABLED.store(b, Ordering::Relaxed);
        }
        if let Some(x) = v.get("magnifier_zoom_x10").and_then(|x| x.as_u64()) {
            MAGNIFIER_ZOOM_X10.store((x as u32).clamp(15, 30), Ordering::Relaxed);
        }
        if let Some(x) = v.get("magnifier_size_dp").and_then(|x| x.as_u64()) {
            MAGNIFIER_SIZE_DP.store((x as u32).clamp(90, 200), Ordering::Relaxed);
        }
        if let Some(b) = v.get("magnifier_circle").and_then(|x| x.as_bool()) {
            MAGNIFIER_CIRCLE.store(b, Ordering::Relaxed);
        }
        if let Some(b) = v.get("magnifier_observe_only").and_then(|x| x.as_bool()) {
            MAGNIFIER_OBSERVE_ONLY.store(b, Ordering::Relaxed);
        }
        if let Some(cs) = v.get("cursor_sens_pct").and_then(|x| x.as_u64()) {
            CURSOR_SENS_PCT.store((cs as u32).clamp(50, 300), Ordering::Relaxed);
        }
        if let Some(b) = v.get("cursor_accel_enabled").and_then(|x| x.as_bool()) {
            CURSOR_ACCEL_ENABLED.store(b, Ordering::Relaxed);
        }
        if let Some(x) = v.get("cursor_accel_pct").and_then(|x| x.as_u64()) {
            CURSOR_ACCEL_PCT.store((x as u32).clamp(0, 120), Ordering::Relaxed);
        }
        if let Some(b) = v.get("cursor_auto_pan").and_then(|x| x.as_bool()) {
            CURSOR_AUTO_PAN.store(b, Ordering::Relaxed);
        }
        if let Some(x) = v.get("cursor_size_pct").and_then(|x| x.as_u64()) {
            CURSOR_SIZE_PCT.store((x as u32).clamp(70, 180), Ordering::Relaxed);
        }
        if let Some(x) = v.get("cursor_alpha_pct").and_then(|x| x.as_u64()) {
            CURSOR_ALPHA_PCT.store((x as u32).clamp(40, 100), Ordering::Relaxed);
        }
        if let Some(x) = v.get("cursor_color_idx").and_then(|x| x.as_u64()) {
            CURSOR_COLOR_IDX.store((x as u8).min(3), Ordering::Relaxed);
        }
        if let Some(x) = v.get("cursor_mem_x").and_then(|x| x.as_u64()) {
            CURSOR_MEM_X_E4.store((x as u32).min(10000), Ordering::Relaxed);
        }
        if let Some(x) = v.get("cursor_mem_y").and_then(|x| x.as_u64()) {
            CURSOR_MEM_Y_E4.store((x as u32).min(10000), Ordering::Relaxed);
        }
        if let Some(x) = v.get("max_zoom_x10").and_then(|x| x.as_u64()) {
            MAX_ZOOM_X10.store((x as u32).clamp(25, 40), Ordering::Relaxed);
        }
        if let Some(x) = v.get("scroll_sens_pct").and_then(|x| x.as_u64()) {
            SCROLL_SENS_PCT.store((x as u32).clamp(40, 300), Ordering::Relaxed);
        }
        if let Some(b) = v.get("scroll_invert").and_then(|x| x.as_bool()) {
            SCROLL_INVERT.store(b, Ordering::Relaxed);
        }
        if let Some(b) = v.get("scroll_inertia").and_then(|x| x.as_bool()) {
            SCROLL_INERTIA.store(b, Ordering::Relaxed);
        }
        if let Some(b) = v.get("dyn_res_enabled").and_then(|x| x.as_bool()) {
            DYN_RES_ENABLED.store(b, Ordering::Relaxed);
        }
        if let Some(x) = v.get("dyn_res_min_pct").and_then(|x| x.as_u64()) {
            DYN_RES_MIN_PCT.store((x as u32).clamp(50, 100), Ordering::Relaxed);
        }
        if let Some(x) = v.get("dyn_res_max_pct").and_then(|x| x.as_u64()) {
            DYN_RES_MAX_PCT.store((x as u32).clamp(75, 150), Ordering::Relaxed);
        }
        if let Some(x) = v.get("dyn_res_target_fps").and_then(|x| x.as_u64()) {
            DYN_RES_TARGET_FPS.store((x as u32).clamp(30, 144), Ordering::Relaxed);
        }
        if let Some(x) = v.get("dyn_res_cooldown_s").and_then(|x| x.as_u64()) {
            DYN_RES_COOLDOWN_S.store((x as u32).clamp(3, 30), Ordering::Relaxed);
        }
        if let Some(x) = v.get("dyn_res_recovery").and_then(|x| x.as_u64()) {
            DYN_RES_RECOVERY.store((x as u8).min(2), Ordering::Relaxed);
        }
    }
    load_battle_visuals();
    apply_core_flags();
}

pub fn save() {
    let path = prefs_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut map = serde_json::Map::new();
    map.insert("target_fps".into(), json!(target_fps()));
    map.insert("interp_mode".into(), json!(interp_mode()));
    map.insert("spine_high_fps".into(), json!(spine_high_fps()));
    map.insert("vsync".into(), json!(vsync_enabled()));
    map.insert("perf_hud".into(), json!(perf_hud_visible()));
    map.insert("muted".into(), json!(muted()));
    map.insert("volume_pct".into(), json!(volume_pct()));
    map.insert("speed".into(), json!(speed_multiplier()));
    map.insert("render_scale_pct".into(), json!(render_scale_pct()));
    map.insert("perf_mode".into(), json!(perf_mode()));
    map.insert("gfx_backend".into(), json!(gfx_backend_pref()));
    map.insert("aspect_mode".into(), json!(aspect_mode()));
    map.insert("stage_quality".into(), json!(stage_quality()));
    map.insert("h5_pet_hd".into(), json!(h5_pet_hd()));
    map.insert("h5_act_icon".into(), json!(h5_act_icon()));
    map.insert("gpu_latency_mode".into(), json!(gpu_latency_mode()));
    map.insert("touch_mode".into(), json!(touch_mode() as u8));
    map.insert("cursor_mode".into(), json!(cursor_mode()));
    map.insert("tap_slop_dp".into(), json!(tap_slop_dp()));
    map.insert("hover_enabled".into(), json!(hover_enabled()));
    map.insert("hover_delay_ms".into(), json!(hover_delay_ms()));
    map.insert("hover_sticky".into(), json!(hover_sticky()));
    map.insert("magnifier_enabled".into(), json!(magnifier_enabled()));
    map.insert("magnifier_zoom_x10".into(), json!(magnifier_zoom_x10()));
    map.insert("magnifier_size_dp".into(), json!(magnifier_size_dp()));
    map.insert("magnifier_circle".into(), json!(magnifier_circle()));
    map.insert("magnifier_observe_only".into(), json!(magnifier_observe_only()));
    map.insert("cursor_sens_pct".into(), json!(cursor_sensitivity_pct()));
    map.insert("cursor_accel_enabled".into(), json!(cursor_accel_enabled()));
    map.insert("cursor_accel_pct".into(), json!(cursor_accel_pct()));
    map.insert("cursor_auto_pan".into(), json!(cursor_auto_pan()));
    map.insert("cursor_size_pct".into(), json!(cursor_size_pct()));
    map.insert("cursor_alpha_pct".into(), json!(cursor_alpha_pct()));
    map.insert("cursor_color_idx".into(), json!(cursor_color_idx()));
    map.insert("cursor_mem_x".into(), json!(CURSOR_MEM_X_E4.load(Ordering::Relaxed)));
    map.insert("cursor_mem_y".into(), json!(CURSOR_MEM_Y_E4.load(Ordering::Relaxed)));
    map.insert("max_zoom_x10".into(), json!(max_zoom_x10()));
    map.insert("scroll_sens_pct".into(), json!(scroll_sensitivity_pct()));
    map.insert("scroll_invert".into(), json!(scroll_invert()));
    map.insert("scroll_inertia".into(), json!(scroll_inertia()));
    map.insert("dyn_res_enabled".into(), json!(dyn_res_enabled()));
    map.insert("dyn_res_min_pct".into(), json!(dyn_res_min_pct()));
    map.insert("dyn_res_max_pct".into(), json!(dyn_res_max_pct()));
    map.insert("dyn_res_target_fps".into(), json!(dyn_res_target_fps()));
    map.insert("dyn_res_cooldown_s".into(), json!(dyn_res_cooldown_s()));
    map.insert("dyn_res_recovery".into(), json!(dyn_res_recovery()));
    let payload = Value::Object(map);
    let _ = std::fs::write(path, payload.to_string());
}

fn load_battle_visuals() {
    let Ok(text) = std::fs::read_to_string(battle_visuals_path()) else {
        return;
    };
    let Ok(s) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    let options = battle_visuals::Options {
        opening: s["opening"].as_bool().unwrap_or_default(),
        appear_movie: s["appearMovie"].as_bool().unwrap_or_default(),
        shenling_movie: s["shenlingMovie"].as_bool().unwrap_or_default(),
        switch_effect: s["switchEffect"].as_bool().unwrap_or_default(),
        bg_switch: s["bgSwitch"].as_bool().unwrap_or_default(),
        escape: s["escape"].as_bool().unwrap_or_default(),
        passive_followup: s["passiveFollowup"].as_bool().unwrap_or_default(),
        contract_attack: s["contractAttack"].as_bool().unwrap_or_default(),
        skip_skill_movie: s["skipSkillMovie"].as_bool().unwrap_or_default(),
        weapon_effect: s["weaponEffect"].as_bool().unwrap_or_default(),
        item_movie: s["itemMovie"].as_bool().unwrap_or_default(),
        effects: s["effects"].as_bool().unwrap_or_default(),
        damage: s["damage"].as_bool().unwrap_or_default(),
        die_movie: s["dieMovie"].as_bool().unwrap_or_default(),
        skill_name: s["skillName"].as_bool().unwrap_or_default(),
        transform_effect: s["transformEffect"].as_bool().unwrap_or_default(),
        standing_pose: s["standingPose"].as_bool().unwrap_or_default(),
        fast_big_bleed: s["fastBigBleed"].as_bool().unwrap_or_default(),
    };
    battle_visuals::set_options(options);
}

pub fn save_battle_visuals(options: battle_visuals::Options) {
    let path = battle_visuals_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let payload = json!({
        "opening": options.opening,
        "appearMovie": options.appear_movie,
        "shenlingMovie": options.shenling_movie,
        "switchEffect": options.switch_effect,
        "bgSwitch": options.bg_switch,
        "escape": options.escape,
        "passiveFollowup": options.passive_followup,
        "contractAttack": options.contract_attack,
        "skipSkillMovie": options.skip_skill_movie,
        "weaponEffect": options.weapon_effect,
        "itemMovie": options.item_movie,
        "effects": options.effects,
        "damage": options.damage,
        "dieMovie": options.die_movie,
        "skillName": options.skill_name,
        "transformEffect": options.transform_effect,
        "standingPose": options.standing_pose,
        "fastBigBleed": options.fast_big_bleed,
    });
    let _ = std::fs::write(path, payload.to_string());
}

fn apply_core_flags() {
    ruffle_core::aola_motion_interp::set_interp_mode(interp_mode());
    ruffle_core::aola_motion_interp::set_spine_high_fps(spine_high_fps());
    ruffle_core::aola_motion_interp::set_speed_multiplier(speed_multiplier());
    ruffle_core::aola_h5_pet::set_enabled(h5_pet_hd());
    ruffle_core::aola_h5_pet::set_act_icon_enabled(h5_act_icon());
}

/// Applies a high-level performance preset WITHOUT ever degrading stage quality or render resolution.
pub fn apply_perf_preset(mode: u8) {
    let m = mode.min(PERF_CUSTOM);
    PERF_MODE.store(m, Ordering::Relaxed);
    match m {
        PERF_POWER_SAVER => {
            TARGET_FPS.store(30, Ordering::Relaxed);
            GPU_LATENCY_MODE.store(3, Ordering::Relaxed);
            DYN_RES_ENABLED.store(false, Ordering::Relaxed);
        }
        PERF_BALANCED => {
            TARGET_FPS.store(60, Ordering::Relaxed);
            INTERP_MODE.store(1, Ordering::Relaxed);
            ruffle_core::aola_motion_interp::set_interp_mode(1);
            GPU_LATENCY_MODE.store(2, Ordering::Relaxed);
            DYN_RES_ENABLED.store(false, Ordering::Relaxed);
        }
        PERF_HIGH => {
            TARGET_FPS.store(FPS_FOLLOW_DISPLAY, Ordering::Relaxed);
            INTERP_MODE.store(1, Ordering::Relaxed);
            ruffle_core::aola_motion_interp::set_interp_mode(1);
            GPU_LATENCY_MODE.store(2, Ordering::Relaxed);
            DYN_RES_ENABLED.store(false, Ordering::Relaxed);
        }
        _ => {}
    }
    save();
}

pub fn target_fps() -> u32 { TARGET_FPS.load(Ordering::Relaxed) }
pub fn set_target_fps(fps: u32) { TARGET_FPS.store(fps, Ordering::Relaxed); save(); }
pub fn interp_mode() -> u8 { INTERP_MODE.load(Ordering::Relaxed) }
pub fn set_interp_mode(mode: u8) { let m = mode.min(2); INTERP_MODE.store(m, Ordering::Relaxed); ruffle_core::aola_motion_interp::set_interp_mode(m); save(); }
pub fn spine_high_fps() -> bool { SPINE_HIGH_FPS.load(Ordering::Relaxed) }
pub fn set_spine_high_fps(enabled: bool) { SPINE_HIGH_FPS.store(enabled, Ordering::Relaxed); ruffle_core::aola_motion_interp::set_spine_high_fps(enabled); save(); }
pub fn vsync_enabled() -> bool { VSYNC_ENABLED.load(Ordering::Relaxed) }
pub fn set_vsync_enabled(enabled: bool) { VSYNC_ENABLED.store(enabled, Ordering::Relaxed); save(); }
pub fn perf_hud_visible() -> bool { PERF_HUD_VISIBLE.load(Ordering::Relaxed) }
pub fn set_perf_hud_visible(visible: bool) { PERF_HUD_VISIBLE.store(visible, Ordering::Relaxed); save(); }
pub fn muted() -> bool { MUTED.load(Ordering::Relaxed) }
pub fn set_muted(m: bool) { MUTED.store(m, Ordering::Relaxed); save(); }
pub fn volume_pct() -> u8 { VOLUME_PCT.load(Ordering::Relaxed).min(100) }
pub fn set_volume_pct(pct: u8) { VOLUME_PCT.store(pct.min(100), Ordering::Relaxed); save(); }
pub fn effective_volume() -> f32 { if muted() { 0.0 } else { f32::from(volume_pct()) / 100.0 } }
pub fn speed_multiplier() -> f64 { f64::from_bits(SPEED_BITS.load(Ordering::Relaxed)).clamp(0.5, 3.0) }
pub fn set_speed_multiplier(s: f64) { let c = s.clamp(0.5, 3.0); SPEED_BITS.store(c.to_bits(), Ordering::Relaxed); ruffle_core::aola_motion_interp::set_speed_multiplier(c); save(); }
pub fn render_scale_pct() -> u32 { RENDER_SCALE_PCT.load(Ordering::Relaxed).clamp(50, 150) }
pub fn set_render_scale_pct(pct: u32) { RENDER_SCALE_PCT.store(pct.clamp(50, 150), Ordering::Relaxed); save(); }
pub fn perf_mode() -> u8 { PERF_MODE.load(Ordering::Relaxed).min(PERF_CUSTOM) }
pub fn set_perf_mode(mode: u8) { apply_perf_preset(mode); }
pub fn perf_mode_label(mode: u8) -> &'static str {
    match mode {
        PERF_HIGH => "极致流畅",
        PERF_POWER_SAVER => "省电模式",
        PERF_CUSTOM => "自定义",
        _ => "均衡模式",
    }
}
pub fn gfx_backend_pref() -> u8 { GFX_BACKEND_PREF.load(Ordering::Relaxed).min(2) }
pub fn set_gfx_backend_pref(pref: u8) { GFX_BACKEND_PREF.store(pref.min(2), Ordering::Relaxed); save(); }
pub fn aspect_mode() -> u8 { ASPECT_MODE.load(Ordering::Relaxed).min(1) }
pub fn set_aspect_mode(mode: u8) { ASPECT_MODE.store(mode.min(1), Ordering::Relaxed); save(); }
pub fn stage_quality() -> u8 { STAGE_QUALITY.load(Ordering::Relaxed).min(2) }
pub fn set_stage_quality(q: u8) { STAGE_QUALITY.store(q.min(2), Ordering::Relaxed); save(); }
pub fn stage_quality_enum() -> ruffle_render::quality::StageQuality {
    match stage_quality() {
        QUALITY_MEDIUM => ruffle_render::quality::StageQuality::Medium,
        QUALITY_BEST => ruffle_render::quality::StageQuality::Best,
        _ => ruffle_render::quality::StageQuality::High,
    }
}
pub fn h5_pet_hd() -> bool { H5_PET_HD.load(Ordering::Relaxed) }
pub fn set_h5_pet_hd(enabled: bool) { H5_PET_HD.store(enabled, Ordering::Relaxed); ruffle_core::aola_h5_pet::set_enabled(enabled); save(); }
pub fn h5_act_icon() -> bool { H5_ACT_ICON.load(Ordering::Relaxed) }
pub fn set_h5_act_icon(enabled: bool) { H5_ACT_ICON.store(enabled, Ordering::Relaxed); ruffle_core::aola_h5_pet::set_act_icon_enabled(enabled); save(); }

pub fn gpu_latency_mode() -> u8 { GPU_LATENCY_MODE.load(Ordering::Relaxed).clamp(1, 3) }
pub fn set_gpu_latency_mode(m: u8) { GPU_LATENCY_MODE.store(m.clamp(1, 3), Ordering::Relaxed); save(); }
pub fn gpu_latency_label(m: u8) -> &'static str {
    match m {
        1 => "极低延迟 (1)",
        3 => "稳定优先 (3)",
        _ => "均衡 (2)",
    }
}

pub fn touch_mode() -> TouchMode { TouchMode::from_u8(TOUCH_MODE.load(Ordering::Relaxed)) }
pub fn set_touch_mode(mode: TouchMode) { TOUCH_MODE.store(mode as u8, Ordering::Relaxed); save(); }
pub fn cursor_mode() -> bool { touch_mode() == TouchMode::VirtualCursor }
pub fn set_cursor_mode(enabled: bool) {
    set_touch_mode(if enabled { TouchMode::VirtualCursor } else { TouchMode::Direct });
}

pub fn tap_slop_dp() -> u32 { TAP_SLOP_DP.load(Ordering::Relaxed).clamp(6, 28) }
pub fn set_tap_slop_dp(v: u32) { TAP_SLOP_DP.store(v.clamp(6, 28), Ordering::Relaxed); save(); }
pub fn hover_enabled() -> bool { HOVER_ENABLED.load(Ordering::Relaxed) }
pub fn set_hover_enabled(v: bool) { HOVER_ENABLED.store(v, Ordering::Relaxed); save(); }
pub fn hover_delay_ms() -> u32 { HOVER_DELAY_MS.load(Ordering::Relaxed).clamp(200, 800) }
pub fn set_hover_delay_ms(v: u32) { HOVER_DELAY_MS.store(v.clamp(200, 800), Ordering::Relaxed); save(); }
pub fn hover_sticky() -> bool { HOVER_STICKY.load(Ordering::Relaxed) }
pub fn set_hover_sticky(v: bool) { HOVER_STICKY.store(v, Ordering::Relaxed); save(); }

pub fn magnifier_enabled() -> bool { MAGNIFIER_ENABLED.load(Ordering::Relaxed) }
pub fn set_magnifier_enabled(v: bool) { MAGNIFIER_ENABLED.store(v, Ordering::Relaxed); save(); }
pub fn magnifier_zoom_x10() -> u32 { MAGNIFIER_ZOOM_X10.load(Ordering::Relaxed).clamp(15, 30) }
pub fn set_magnifier_zoom_x10(v: u32) { MAGNIFIER_ZOOM_X10.store(v.clamp(15, 30), Ordering::Relaxed); save(); }
pub fn magnifier_size_dp() -> u32 { MAGNIFIER_SIZE_DP.load(Ordering::Relaxed).clamp(90, 200) }
pub fn set_magnifier_size_dp(v: u32) { MAGNIFIER_SIZE_DP.store(v.clamp(90, 200), Ordering::Relaxed); save(); }
pub fn magnifier_circle() -> bool { MAGNIFIER_CIRCLE.load(Ordering::Relaxed) }
pub fn set_magnifier_circle(v: bool) { MAGNIFIER_CIRCLE.store(v, Ordering::Relaxed); save(); }
pub fn magnifier_observe_only() -> bool { MAGNIFIER_OBSERVE_ONLY.load(Ordering::Relaxed) }
pub fn set_magnifier_observe_only(v: bool) { MAGNIFIER_OBSERVE_ONLY.store(v, Ordering::Relaxed); save(); }

pub fn cursor_sensitivity_pct() -> u32 { CURSOR_SENS_PCT.load(Ordering::Relaxed).clamp(50, 300) }
pub fn set_cursor_sensitivity_pct(pct: u32) { CURSOR_SENS_PCT.store(pct.clamp(50, 300), Ordering::Relaxed); save(); }
pub fn cursor_accel_enabled() -> bool { CURSOR_ACCEL_ENABLED.load(Ordering::Relaxed) }
pub fn set_cursor_accel_enabled(v: bool) { CURSOR_ACCEL_ENABLED.store(v, Ordering::Relaxed); save(); }
pub fn cursor_accel_pct() -> u32 { CURSOR_ACCEL_PCT.load(Ordering::Relaxed).clamp(0, 120) }
pub fn set_cursor_accel_pct(v: u32) { CURSOR_ACCEL_PCT.store(v.clamp(0, 120), Ordering::Relaxed); save(); }
pub fn cursor_auto_pan() -> bool { CURSOR_AUTO_PAN.load(Ordering::Relaxed) }
pub fn set_cursor_auto_pan(v: bool) { CURSOR_AUTO_PAN.store(v, Ordering::Relaxed); save(); }
pub fn cursor_size_pct() -> u32 { CURSOR_SIZE_PCT.load(Ordering::Relaxed).clamp(70, 180) }
pub fn set_cursor_size_pct(v: u32) { CURSOR_SIZE_PCT.store(v.clamp(70, 180), Ordering::Relaxed); save(); }
pub fn cursor_alpha_pct() -> u32 { CURSOR_ALPHA_PCT.load(Ordering::Relaxed).clamp(40, 100) }
pub fn set_cursor_alpha_pct(v: u32) { CURSOR_ALPHA_PCT.store(v.clamp(40, 100), Ordering::Relaxed); save(); }
pub fn cursor_color_idx() -> u8 { CURSOR_COLOR_IDX.load(Ordering::Relaxed).min(3) }
pub fn set_cursor_color_idx(v: u8) { CURSOR_COLOR_IDX.store(v.min(3), Ordering::Relaxed); save(); }
pub fn cursor_color_rgb() -> [f32; 3] {
    match cursor_color_idx() {
        1 => [0.35, 0.88, 1.0],
        2 => [1.0, 0.90, 0.28],
        3 => [1.0, 0.45, 0.85],
        _ => [1.0, 1.0, 1.0],
    }
}
pub fn saved_cursor_uv() -> [f32; 2] {
    [
        (CURSOR_MEM_X_E4.load(Ordering::Relaxed) as f32 / 10000.0).clamp(0.02, 0.98),
        (CURSOR_MEM_Y_E4.load(Ordering::Relaxed) as f32 / 10000.0).clamp(0.02, 0.98),
    ]
}
pub fn remember_cursor_uv(uv: [f32; 2]) {
    CURSOR_MEM_X_E4.store((uv[0].clamp(0.0, 1.0) * 10000.0).round() as u32, Ordering::Relaxed);
    CURSOR_MEM_Y_E4.store((uv[1].clamp(0.0, 1.0) * 10000.0).round() as u32, Ordering::Relaxed);
}

pub fn max_zoom_x10() -> u32 { MAX_ZOOM_X10.load(Ordering::Relaxed).clamp(25, 40) }
pub fn set_max_zoom_x10(v: u32) { MAX_ZOOM_X10.store(v.clamp(25, 40), Ordering::Relaxed); save(); }
pub fn scroll_sensitivity_pct() -> u32 { SCROLL_SENS_PCT.load(Ordering::Relaxed).clamp(40, 300) }
pub fn set_scroll_sensitivity_pct(v: u32) { SCROLL_SENS_PCT.store(v.clamp(40, 300), Ordering::Relaxed); save(); }
pub fn scroll_invert() -> bool { SCROLL_INVERT.load(Ordering::Relaxed) }
pub fn set_scroll_invert(v: bool) { SCROLL_INVERT.store(v, Ordering::Relaxed); save(); }
pub fn scroll_inertia() -> bool { SCROLL_INERTIA.load(Ordering::Relaxed) }
pub fn set_scroll_inertia(v: bool) { SCROLL_INERTIA.store(v, Ordering::Relaxed); save(); }

pub fn dyn_res_enabled() -> bool { DYN_RES_ENABLED.load(Ordering::Relaxed) }
pub fn set_dyn_res_enabled(v: bool) { DYN_RES_ENABLED.store(v, Ordering::Relaxed); save(); }
pub fn dyn_res_min_pct() -> u32 { DYN_RES_MIN_PCT.load(Ordering::Relaxed).clamp(50, 100) }
pub fn set_dyn_res_min_pct(v: u32) { DYN_RES_MIN_PCT.store(v.clamp(50, 100), Ordering::Relaxed); save(); }
pub fn dyn_res_max_pct() -> u32 { DYN_RES_MAX_PCT.load(Ordering::Relaxed).clamp(75, 150) }
pub fn set_dyn_res_max_pct(v: u32) { DYN_RES_MAX_PCT.store(v.clamp(75, 150), Ordering::Relaxed); save(); }
pub fn dyn_res_target_fps() -> u32 { DYN_RES_TARGET_FPS.load(Ordering::Relaxed).clamp(30, 144) }
pub fn set_dyn_res_target_fps(v: u32) { DYN_RES_TARGET_FPS.store(v.clamp(30, 144), Ordering::Relaxed); save(); }
pub fn dyn_res_cooldown_s() -> u32 { DYN_RES_COOLDOWN_S.load(Ordering::Relaxed).clamp(3, 30) }
pub fn set_dyn_res_cooldown_s(v: u32) { DYN_RES_COOLDOWN_S.store(v.clamp(3, 30), Ordering::Relaxed); save(); }
pub fn dyn_res_recovery() -> u8 { DYN_RES_RECOVERY.load(Ordering::Relaxed).min(2) }
pub fn set_dyn_res_recovery(v: u8) { DYN_RES_RECOVERY.store(v.min(2), Ordering::Relaxed); save(); }

pub fn gesture_config() -> GestureConfig {
    GestureConfig {
        mode: touch_mode(),
        tap_slop_dp: tap_slop_dp() as f32,
        hover_enabled: hover_enabled(),
        hover_delay_ms: hover_delay_ms(),
        hover_sticky: hover_sticky(),
        magnifier_enabled: magnifier_enabled(),
        magnifier_zoom: magnifier_zoom_x10() as f32 / 10.0,
        magnifier_size_dp: magnifier_size_dp() as f32,
        magnifier_circle: magnifier_circle(),
        magnifier_observe_only: magnifier_observe_only(),
        cursor_sensitivity: cursor_sensitivity_pct() as f32 / 100.0,
        cursor_accel_enabled: cursor_accel_enabled(),
        cursor_accel_strength: cursor_accel_pct() as f32 / 100.0,
        cursor_auto_pan: cursor_auto_pan(),
        max_zoom: max_zoom_x10() as f32 / 10.0,
        scroll_sensitivity: scroll_sensitivity_pct() as f32 / 100.0,
        scroll_invert: scroll_invert(),
        scroll_inertia: scroll_inertia(),
    }
}

pub fn dyn_res_config() -> DynamicResConfig {
    DynamicResConfig {
        enabled: dyn_res_enabled(),
        min_scale_pct: dyn_res_min_pct(),
        max_scale_pct: dyn_res_max_pct(),
        target_fps: dyn_res_target_fps(),
        cooldown_secs: dyn_res_cooldown_s(),
        recovery_speed: dyn_res_recovery(),
    }
}

pub fn target_fps_label(fps: u32) -> &'static str {
    match fps {
        0 => "原生",
        30 => "30 FPS",
        45 => "45 FPS",
        60 => "60 FPS",
        90 => "90 FPS",
        120 => "120 FPS",
        144 => "144 FPS",
        FPS_FOLLOW_DISPLAY => "跟随屏幕",
        _ => "60 FPS",
    }
}
