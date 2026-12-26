//! 星启 (AolaLauncher) Android ARM64 Native Runtime (v0.8.0).

mod backends;
mod battle_data_ui;
mod blit;
mod catalog;
mod crash_guard;
mod engine_thread;
mod entry;
mod gesture;
mod login_bridge;
mod map_activity_ui;
mod mem_gov;
mod mod_ui;
mod pacing;
mod panel_ui;
mod prefs;
mod team_script_ui;

use backends::AndroidUserEvent;
use blit::{CursorVisual, LoupeVisual};
use engine_thread::{EngineThread, StartPlayerArgs, TextureSnapshot};
use gesture::{GestureAction, GesturePhase, TouchGestureMachine, TouchMode};
use login_bridge::AndroidLoginSession;
use pacing::{DisplayRefreshInfo, DynamicResController, EffectiveFpsPlan, FractionalPacer};
use panel_ui::{AndroidPanelUi, PanelTab, PerfMetrics};
use ruffle_core::events::{
    KeyDescriptor, LogicalKey, MouseButton as RuffleMouseButton, MouseWheelDelta,
    NamedKey as RuffleNamedKey, PhysicalKey as RufflePhysicalKey, PlayerEvent, TextControlCode,
};
use ruffle_render_wgpu::descriptors::Descriptors;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use url::Url;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, Ime, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowAttributes, WindowId};

pub(crate) fn append_engine_trace(line: &str) {
    use std::io::Write;
    let path = prefs::data_dir().join("last_engine_trace.txt");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

fn reset_engine_trace(header: &str) {
    let path = prefs::data_dir().join("last_engine_trace.txt");
    let _ = std::fs::write(path, format!("{header}\n"));
}

#[cfg(target_os = "android")]
use android_activity::AndroidApp;

const AOLA_ASPECT: f32 = 960.0 / 560.0;

#[derive(Clone)]
struct PendingSession {
    mode: String,
    entry_url: String,
    scoped_cookies: Option<String>,
    session_id: i64,
}

#[derive(Clone, Default)]
struct LiveStatusSnapshot {
    stage: u8,
    stage_msg: String,
    error_code: String,
    error_msg: String,
    gfx_backend: String,
    display_hz: f32,
    display_max_hz: f32,
    limit_reason: String,
    logic_fps: f64,
    game_render_fps: f64,
    present_fps: f64,
    one_pct_low_fps: f64,
    frame_p99_ms: f64,
    thermal_status: i32,
    memory_pressure: i32,
    rss_mb: u64,
    target_fps: u32,
    effective_fps: u32,
    speed: f64,
    render_scale_pct: u32,
    perf_mode: u8,
    muted: bool,
    perf_hud: bool,
    interp_mode: u8,
    aspect_mode: u8,
    gpu_latency: u8,
    touch_mode: u8,
    dyn_res_enabled: bool,
}

static PENDING_SESSION: OnceLock<Mutex<Option<PendingSession>>> = OnceLock::new();
static GLOBAL_PROXY: OnceLock<Mutex<Option<EventLoopProxy<AndroidUserEvent>>>> = OnceLock::new();
static LIVE_STATUS: OnceLock<Mutex<LiveStatusSnapshot>> = OnceLock::new();

fn pending_session_slot() -> &'static Mutex<Option<PendingSession>> {
    PENDING_SESSION.get_or_init(|| Mutex::new(None))
}

fn global_proxy_slot() -> &'static Mutex<Option<EventLoopProxy<AndroidUserEvent>>> {
    GLOBAL_PROXY.get_or_init(|| Mutex::new(None))
}

fn live_status_slot() -> &'static Mutex<LiveStatusSnapshot> {
    LIVE_STATUS.get_or_init(|| Mutex::new(LiveStatusSnapshot::default()))
}

fn send_global_event(ev: AndroidUserEvent) {
    if let Ok(g) = global_proxy_slot().lock()
        && let Some(proxy) = g.as_ref()
    {
        let _ = proxy.send_event(ev);
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeSetSession<'local>(
    mut env: jni::JNIEnv<'local>,
    _class: jni::objects::JClass<'local>,
    mode: jni::objects::JString<'local>,
    entry_url: jni::objects::JString<'local>,
    scoped_cookies: jni::objects::JString<'local>,
    session_id: jni::sys::jlong,
) {
    let mode_str: String = env.get_string(&mode).map(|s| s.into()).unwrap_or_else(|_| "bench".to_string());
    let url_str: String = env.get_string(&entry_url).map(|s| s.into()).unwrap_or_default();
    let cookie_str: String = env.get_string(&scoped_cookies).map(|s| s.into()).unwrap_or_default();
    let scoped = if cookie_str.trim().is_empty() { None } else { Some(cookie_str) };
    if let Ok(mut slot) = pending_session_slot().lock() {
        *slot = Some(PendingSession {
            mode: mode_str,
            entry_url: url_str,
            scoped_cookies: scoped,
            session_id,
        });
    }
    send_global_event(AndroidUserEvent::NewSession);
}

#[cfg(target_os = "android")]
static VSYNC_WAKE_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeVsyncTick(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    frame_time_nanos: jni::sys::jlong,
) {
    if VSYNC_WAKE_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    send_global_event(AndroidUserEvent::VsyncTick(frame_time_nanos));
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeUpdateDisplayRefresh<'local>(
    mut env: jni::JNIEnv<'local>,
    _class: jni::objects::JClass<'local>,
    current_hz: jni::sys::jfloat,
    max_hz: jni::sys::jfloat,
    supported_csv: jni::objects::JString<'local>,
) {
    let csv: String = env.get_string(&supported_csv).map(|s| s.into()).unwrap_or_default();
    send_global_event(AndroidUserEvent::DisplayRefreshChanged {
        current_hz,
        max_hz,
        supported_csv: csv,
    });
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeNetworkChanged(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    available: jni::sys::jboolean,
) {
    send_global_event(AndroidUserEvent::NetworkChanged(available != 0));
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeSetPaused(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    paused: jni::sys::jboolean,
) {
    send_global_event(AndroidUserEvent::SetPaused(paused != 0));
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeSetBackground(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    background: jni::sys::jboolean,
) {
    send_global_event(AndroidUserEvent::SetBackground(background != 0));
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeSetOverlayOccluded(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    occluded: jni::sys::jboolean,
) {
    send_global_event(AndroidUserEvent::SetOverlayOccluded(occluded != 0));
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeMemoryPressure(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    level: jni::sys::jint,
) {
    send_global_event(AndroidUserEvent::MemoryPressure(level));
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeSetThermalState(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    status: jni::sys::jint,
) {
    send_global_event(AndroidUserEvent::ThermalState(status));
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeReload(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
) {
    send_global_event(AndroidUserEvent::ReloadCurrent);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeProbeNetwork(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
) {
    send_global_event(AndroidUserEvent::ProbeNetwork);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeApplyQuickSetting<'local>(
    mut env: jni::JNIEnv<'local>,
    _class: jni::objects::JClass<'local>,
    key: jni::objects::JString<'local>,
    value: jni::objects::JString<'local>,
) {
    let k: String = env.get_string(&key).map(|s| s.into()).unwrap_or_default();
    let v: String = env.get_string(&value).map(|s| s.into()).unwrap_or_default();
    send_global_event(AndroidUserEvent::QuickAction { key: k, value: v });
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeCommitText<'local>(
    mut env: jni::JNIEnv<'local>,
    _class: jni::objects::JClass<'local>,
    text: jni::objects::JString<'local>,
    press_enter: jni::sys::jboolean,
) {
    let s: String = env.get_string(&text).map(|v| v.into()).unwrap_or_default();
    send_global_event(AndroidUserEvent::CommitText {
        text: s,
        press_enter: press_enter != 0,
    });
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeImePreedit<'local>(
    mut env: jni::JNIEnv<'local>,
    _class: jni::objects::JClass<'local>,
    text: jni::objects::JString<'local>,
) {
    let s: String = env.get_string(&text).map(|v| v.into()).unwrap_or_default();
    send_global_event(AndroidUserEvent::ImePreedit(s));
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeKeyControl(
    _env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    code: jni::sys::jint,
) {
    send_global_event(AndroidUserEvent::KeyControl(code.clamp(0, 255) as u8));
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xingqi_aola_XingQiGameActivity_nativeGetStatusJson<'local>(
    env: jni::JNIEnv<'local>,
    _class: jni::objects::JClass<'local>,
) -> jni::sys::jstring {
    let snap = live_status_slot().lock().map(|s| s.clone()).unwrap_or_default();
    let json = serde_json::json!({
        "stage": snap.stage,
        "stage_msg": snap.stage_msg,
        "error_code": snap.error_code,
        "error_msg": snap.error_msg,
        "gfx_backend": snap.gfx_backend,
        "display_hz": (snap.display_hz * 10.0).round() / 10.0,
        "display_max_hz": (snap.display_max_hz * 10.0).round() / 10.0,
        "limit_reason": snap.limit_reason,
        "logic_fps": (snap.logic_fps * 10.0).round() / 10.0,
        "game_render_fps": (snap.game_render_fps * 10.0).round() / 10.0,
        "present_fps": (snap.present_fps * 10.0).round() / 10.0,
        "one_pct_low_fps": (snap.one_pct_low_fps * 10.0).round() / 10.0,
        "frame_p99_ms": (snap.frame_p99_ms * 100.0).round() / 100.0,
        "thermal_status": snap.thermal_status,
        "memory_pressure": snap.memory_pressure,
        "rss_mb": snap.rss_mb,
        "target_fps": snap.target_fps,
        "effective_fps": snap.effective_fps,
        "speed": snap.speed,
        "render_scale_pct": snap.render_scale_pct,
        "perf_mode": snap.perf_mode,
        "muted": snap.muted,
        "perf_hud": snap.perf_hud,
        "interp_mode": snap.interp_mode,
        "aspect_mode": snap.aspect_mode,
        "gpu_latency": snap.gpu_latency,
        "touch_mode": snap.touch_mode,
        "cursor_mode": prefs::cursor_mode(),
        "dyn_res_enabled": snap.dyn_res_enabled,
    })
    .to_string();
    env.new_string(json).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

#[cfg(target_os = "android")]
fn call_kotlin_open_login(app: &AndroidApp, clear_account: bool) {
    let vm_ptr = app.vm_as_ptr() as *mut jni::sys::JavaVM;
    if vm_ptr.is_null() { return; }
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(vm_ptr) }) else { return; };
    let Ok(mut env) = vm.attach_current_thread() else { return; };
    let activity_obj = unsafe { jni::objects::JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
    if let Ok(cls) = env.get_object_class(&activity_obj) {
        let _ = env.call_static_method(
            cls,
            "openLoginFromNative",
            "(Z)V",
            &[jni::objects::JValue::Bool(if clear_account { 1 } else { 0 })],
        );
    }
    std::mem::forget(activity_obj);
}

#[cfg(target_os = "android")]
fn call_kotlin_set_keyboard(app: &AndroidApp, show: bool) {
    let vm_ptr = app.vm_as_ptr() as *mut jni::sys::JavaVM;
    if vm_ptr.is_null() { return; }
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(vm_ptr) }) else { return; };
    let Ok(mut env) = vm.attach_current_thread() else { return; };
    let activity_obj = unsafe { jni::objects::JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
    if let Ok(cls) = env.get_object_class(&activity_obj) {
        let _ = env.call_static_method(
            cls,
            "setSoftKeyboardFromNative",
            "(Z)V",
            &[jni::objects::JValue::Bool(if show { 1 } else { 0 })],
        );
    }
    std::mem::forget(activity_obj);
}

#[cfg(target_os = "android")]
fn call_kotlin_copy_clipboard(app: &AndroidApp, text: &str) {
    let vm_ptr = app.vm_as_ptr() as *mut jni::sys::JavaVM;
    if vm_ptr.is_null() { return; }
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(vm_ptr) }) else { return; };
    let Ok(mut env) = vm.attach_current_thread() else { return; };
    let activity_obj = unsafe { jni::objects::JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
    if let Ok(cls) = env.get_object_class(&activity_obj)
        && let Ok(jtext) = env.new_string(text)
    {
        let _ = env.call_static_method(
            cls,
            "copyToClipboardFromNative",
            "(Ljava/lang/String;)V",
            &[jni::objects::JValue::Object(&jtext)],
        );
    }
    std::mem::forget(activity_obj);
}

#[cfg(target_os = "android")]
fn call_kotlin_request_refresh_rate(app: &AndroidApp, target_fps: u32) {
    let vm_ptr = app.vm_as_ptr() as *mut jni::sys::JavaVM;
    if vm_ptr.is_null() { return; }
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(vm_ptr) }) else { return; };
    let Ok(mut env) = vm.attach_current_thread() else { return; };
    let activity_obj = unsafe { jni::objects::JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
    let req_i32 = if target_fps == prefs::FPS_FOLLOW_DISPLAY { -1 } else { target_fps as i32 };
    if let Ok(cls) = env.get_object_class(&activity_obj) {
        let _ = env.call_static_method(
            cls,
            "requestRefreshRateFromNative",
            "(I)V",
            &[jni::objects::JValue::Int(req_i32)],
        );
    }
    std::mem::forget(activity_obj);
}

struct SurfaceState {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    egui_ctx: egui::Context,
    egui_state: egui_winit::State,
    egui_renderer: egui_wgpu::Renderer,
    blit: blit::DirectBlitPipeline,
    movie_tex_id: Option<egui::TextureId>,
    movie_tex_gen: u64,
}

fn sync_movie_texture_snapshot(
    descriptors: &Descriptors,
    surf: &mut SurfaceState,
    snap: &TextureSnapshot,
) {
    if surf.movie_tex_id.is_some() && surf.movie_tex_gen == snap.generation {
        return;
    }
    let view = snap
        .texture
        .create_view(&wgpu::TextureViewDescriptor::default());
    surf.blit
        .sync_source_texture(&descriptors.device, snap.generation, &view);
    if let Some(old_id) = surf.movie_tex_id {
        surf.egui_renderer.update_egui_texture_from_wgpu_texture(
            &descriptors.device,
            &view,
            wgpu::FilterMode::Linear,
            old_id,
        );
    } else {
        surf.movie_tex_id = Some(surf.egui_renderer.register_native_texture(
            &descriptors.device,
            &view,
            wgpu::FilterMode::Linear,
        ));
    }
    surf.movie_tex_gen = snap.generation;
}

#[derive(Clone)]
struct LaunchTarget {
    url: String,
    callback_href: String,
    cookie: Option<String>,
    referer: Option<String>,
    flashvars: Vec<(String, String)>,
}

struct AndroidRuffleApp {
    #[cfg(target_os = "android")]
    android_app: AndroidApp,
    proxy: EventLoopProxy<AndroidUserEvent>,
    _rt: tokio::runtime::Runtime,
    engine: EngineThread,
    font_db: Arc<fontdb::Database>,
    descriptors: Option<Arc<Descriptors>>,
    gfx_backend_name: String,
    surface: Option<SurfaceState>,
    login_session: Arc<RwLock<Option<AndroidLoginSession>>>,
    panel: AndroidPanelUi,
    active_session_id: i64,
    active_launch: Option<LaunchTarget>,
    resolve_rx: Option<std::sync::mpsc::Receiver<Result<LaunchTarget, entry::EntryError>>>,
    probe_rx: Option<std::sync::mpsc::Receiver<entry::NetworkProbeReport>>,
    disk_cache_rx: Option<std::sync::mpsc::Receiver<(usize, u64)>>,
    startup_stage: u8,
    startup_stage_msg: String,
    entry_error_code: Option<String>,
    entry_error: Option<String>,
    first_frame_seen: bool,
    scene_ready_traced: bool,
    display_info: DisplayRefreshInfo,
    pacer: FractionalPacer,
    dyn_res: DynamicResController,
    effective_scale_pct: u32,
    gesture: TouchGestureMachine,
    tap_ring: Option<([f32; 2], Instant)>,
    egui_kb_was_active: bool,
    egui_captured_touch_id: Option<u64>,
    last_battle_state_traced: bool,
    pending_egui_events: Vec<egui::Event>,
    force_blit: bool,
    mem_gov: mem_gov::AndroidMemoryGovernor,
    network_offline: bool,
    movie_rect_px: [f32; 4],
    render_target_px: (u32, u32),
    next_render_time: Instant,
    last_logic_tick_req: Instant,
    last_status_sync: Instant,
    redraw_pending: bool,
    movie_render_due: bool,
    suspended: bool,
    paused_by_host: bool,
    in_background: bool,
    overlay_occluded: bool,
    thermal_status: i32,
    last_memory_pressure: i32,
    present_samples: VecDeque<Instant>,
    game_render_samples: VecDeque<Instant>,
    frame_intervals_ms: VecDeque<f64>,
    last_present_instant: Option<Instant>,
    perf: PerfMetrics,
}

impl AndroidRuffleApp {
    fn new(
        #[cfg(target_os = "android")] android_app: AndroidApp,
        proxy: EventLoopProxy<AndroidUserEvent>,
    ) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .expect("Failed to create Tokio runtime");

        prefs::load();
        let _ = std::fs::remove_file(prefs::data_dir().join("launch_config.json"));
        let _ = std::fs::remove_file(prefs::data_dir().join("request_login.flag"));

        if let Ok(mut g) = global_proxy_slot().lock() {
            *g = Some(proxy.clone());
        }

        let font_db = backends::load_android_font_db();
        let now = Instant::now();
        let engine = EngineThread::spawn(rt.handle().clone(), proxy.clone());
        let mut gesture = TouchGestureMachine::default();
        gesture.cursor_uv = prefs::saved_cursor_uv();
        let base_scale = prefs::render_scale_pct();
        let mut dyn_res = DynamicResController::default();
        dyn_res.reset(base_scale);

        Self {
            #[cfg(target_os = "android")]
            android_app,
            proxy,
            _rt: rt,
            engine,
            font_db,
            descriptors: None,
            gfx_backend_name: "初始化中…".to_string(),
            surface: None,
            login_session: Arc::new(RwLock::new(None)),
            panel: AndroidPanelUi::default(),
            active_session_id: -1,
            active_launch: None,
            resolve_rx: None,
            probe_rx: None,
            disk_cache_rx: None,
            startup_stage: 6,
            startup_stage_msg: "准备解析游戏入口…".to_string(),
            entry_error_code: None,
            entry_error: None,
            first_frame_seen: false,
            scene_ready_traced: false,
            display_info: DisplayRefreshInfo::default(),
            pacer: FractionalPacer::default(),
            dyn_res,
            effective_scale_pct: base_scale,
            gesture,
            tap_ring: None,
            egui_kb_was_active: false,
            egui_captured_touch_id: None,
            last_battle_state_traced: false,
            pending_egui_events: Vec::new(),
            force_blit: true,
            mem_gov: mem_gov::AndroidMemoryGovernor::default(),
            network_offline: false,
            movie_rect_px: [0.0, 0.0, 1.0, 1.0],
            render_target_px: (960, 560),
            next_render_time: now,
            last_logic_tick_req: now,
            last_status_sync: now,
            redraw_pending: false,
            movie_render_due: false,
            suspended: false,
            paused_by_host: false,
            in_background: false,
            overlay_occluded: false,
            thermal_status: 0,
            last_memory_pressure: 0,
            present_samples: VecDeque::with_capacity(256),
            game_render_samples: VecDeque::with_capacity(256),
            frame_intervals_ms: VecDeque::with_capacity(180),
            last_present_instant: None,
            perf: PerfMetrics::default(),
        }
    }

    fn effective_fps_plan(&self) -> EffectiveFpsPlan {
        pacing::resolve_effective_fps(
            prefs::target_fps(),
            &self.display_info,
            prefs::vsync_enabled(),
            prefs::perf_mode(),
            self.thermal_status,
        )
    }

    fn reset_gesture_safely(&mut self) {
        let actions = self.gesture.reset_all();
        self.apply_gesture_actions(actions);
    }

    fn apply_gesture_actions(&mut self, actions: Vec<GestureAction>) {
        if actions.is_empty() {
            return;
        }
        let mut evs = Vec::with_capacity(actions.len());
        let mut query_ime = false;
        let mut redraw_overlay = false;
        let mut has_click_or_key = false;

        for act in actions {
            match act {
                GestureAction::MouseMove(x, y) => {
                    evs.push(PlayerEvent::MouseMove { x, y });
                }
                GestureAction::MouseDown(x, y) => {
                    evs.push(PlayerEvent::MouseDown {
                        x,
                        y,
                        button: RuffleMouseButton::Left,
                        index: None,
                    });
                    has_click_or_key = true;
                }
                GestureAction::MouseUp(x, y) => {
                    evs.push(PlayerEvent::MouseUp {
                        x,
                        y,
                        button: RuffleMouseButton::Left,
                    });
                    has_click_or_key = true;
                }
                GestureAction::MouseCancelDrag => {
                    // Move pointer off-stage BEFORE MouseUp so Flash NEVER fires a CLICK on the original button!
                    evs.push(PlayerEvent::MouseMove { x: -9999.0, y: -9999.0 });
                    evs.push(PlayerEvent::MouseUp {
                        x: -9999.0,
                        y: -9999.0,
                        button: RuffleMouseButton::Left,
                    });
                    has_click_or_key = true;
                }
                GestureAction::MouseWheel(dy) => {
                    evs.push(PlayerEvent::MouseWheel {
                        delta: MouseWheelDelta::Pixels(dy),
                    });
                }
                GestureAction::TapRipple(uv) => {
                    self.tap_ring = Some((uv, Instant::now()));
                    redraw_overlay = true;
                }
                GestureAction::QueryIme => {
                    query_ime = true;
                    has_click_or_key = true;
                }
                GestureAction::RedrawOverlay => {
                    redraw_overlay = true;
                }
                GestureAction::Toast(msg) => {
                    self.panel.status_toast = msg.to_string();
                }
            }
        }
        if prefs::touch_mode() == TouchMode::VirtualCursor {
            prefs::remember_cursor_uv(self.gesture.cursor_uv);
        }
        if !evs.is_empty() {
            self.engine.push_events_async(evs, query_ime, has_click_or_key);
        }
        if redraw_overlay {
            self.force_blit = true;
            if let Some(s) = &self.surface {
                s.window.request_redraw();
            }
        }
    }

    fn set_stage(&mut self, stage: u8, msg: impl Into<String>) {
        self.startup_stage = stage;
        self.startup_stage_msg = msg.into();
        self.entry_error_code = None;
        self.entry_error = None;
        self.sync_live_status();
    }

    fn set_stage_error(&mut self, stage: u8, code: impl Into<String>, msg: impl Into<String>) {
        self.startup_stage = stage;
        self.entry_error_code = Some(code.into());
        self.entry_error = Some(msg.into());
        self.sync_live_status();
    }

    fn sync_live_status(&mut self) {
        let snap = ruffle_core::aola_motion_interp::perf_snapshot();
        let plan = self.effective_fps_plan();
        self.perf.display_current_hz = plan.display_hz;
        self.perf.display_max_hz = plan.max_display_hz;
        self.perf.display_supports_144 = self.display_info.supports_144();
        self.perf.display_verified = self.display_info.verified_from_os;
        self.perf.target_fps_effective = plan.effective_fps;
        self.perf.limit_reason = plan.limit_reason;
        self.perf.logic_fps_measured = snap.measured_logic_fps;
        self.perf.swf_logic_fps = snap.swf_logic_fps;
        self.perf.last_logic_us = self.engine.shared.last_logic_us.load(Ordering::Relaxed);
        self.perf.last_render_us = self.engine.shared.last_render_us.load(Ordering::Relaxed);
        self.perf.last_input_queue_us = self.engine.shared.last_input_queue_us.load(Ordering::Relaxed);
        self.perf.render_width = self.render_target_px.0;
        self.perf.render_height = self.render_target_px.1;
        self.perf.effective_scale_pct = self.effective_scale_pct;
        self.perf.gfx_backend = self.gfx_backend_name.clone();
        self.perf.thermal_status = self.thermal_status;
        self.perf.last_memory_pressure = self.last_memory_pressure;
        self.perf.rss_mb = self.mem_gov.last_rss_mb;

        if let Ok(mut live) = live_status_slot().lock() {
            live.stage = self.startup_stage;
            live.stage_msg = self.startup_stage_msg.clone();
            live.error_code = self.entry_error_code.clone().unwrap_or_else(|| "NONE".into());
            live.error_msg = self.entry_error.clone().unwrap_or_default();
            live.gfx_backend = self.gfx_backend_name.clone();
            live.display_hz = plan.display_hz;
            live.display_max_hz = plan.max_display_hz;
            live.limit_reason = plan.limit_reason.label().to_string();
            live.logic_fps = snap.measured_logic_fps;
            live.game_render_fps = self.perf.game_render_fps;
            live.present_fps = self.perf.actual_present_fps;
            live.one_pct_low_fps = self.perf.one_pct_low_fps;
            live.frame_p99_ms = self.perf.frame_p99_ms;
            live.thermal_status = self.thermal_status;
            live.memory_pressure = self.last_memory_pressure;
            live.rss_mb = self.mem_gov.last_rss_mb;
            live.target_fps = prefs::target_fps();
            live.effective_fps = plan.effective_fps;
            live.speed = prefs::speed_multiplier();
            live.render_scale_pct = self.effective_scale_pct;
            live.perf_mode = prefs::perf_mode();
            live.muted = prefs::muted();
            live.perf_hud = prefs::perf_hud_visible();
            live.interp_mode = prefs::interp_mode();
            live.aspect_mode = prefs::aspect_mode();
            live.gpu_latency = prefs::gpu_latency_mode();
            live.touch_mode = prefs::touch_mode() as u8;
            live.dyn_res_enabled = prefs::dyn_res_enabled();
        }
    }

    fn build_sanitized_diagnostic_report(&self) -> String {
        let snap = ruffle_core::aola_motion_interp::perf_snapshot();
        let plan = self.effective_fps_plan();
        format!(
            "=== 星启 Android 引擎诊断报告（已脱敏） ===\n\
             版本: 0.8.0 (Android ARM64)\n\
             图形后端: {} | GPU队列延迟: {}\n\
             当前阶段: {}/10 ({})\n\
             错误代码: {}\n\
             错误说明: {}\n\
             屏幕刷新: {:.1}Hz (最高 {:.1}Hz, OS验证:{})\n\
             目标帧率: {} | 实际生效: {} ({})\n\
             逻辑帧率: {:.1} / {:.0} FPS | 游戏渲染: {:.1} FPS | 提交呈现: {:.1} FPS\n\
             帧时间: 均{:.2}ms / P95:{:.2}ms / P99:{:.2}ms / 1%Low:{:.1} FPS\n\
             耗时: 逻辑{:.2}ms / 等待{:.2}ms / 渲染{:.2}ms / 输入排队{:.2}ms\n\
             独立变速: {:.1}x | 分辨率: {}x{} ({}%)\n\
             性能模式: {} | 温控状态: {} | 内存: {} MB (压力:{}) | 操作模式: {}",
            self.gfx_backend_name,
            prefs::gpu_latency_label(prefs::gpu_latency_mode()),
            self.startup_stage,
            self.startup_stage_msg,
            self.entry_error_code.as_deref().unwrap_or("NONE"),
            self.entry_error.as_deref().unwrap_or("无"),
            plan.display_hz,
            plan.max_display_hz,
            if self.display_info.verified_from_os { "是" } else { "回退" },
            prefs::target_fps_label(prefs::target_fps()),
            if plan.effective_fps == 0 { "原生".to_string() } else { format!("{} FPS", plan.effective_fps) },
            plan.limit_reason.label(),
            snap.measured_logic_fps,
            snap.swf_logic_fps,
            self.perf.game_render_fps,
            self.perf.actual_present_fps,
            self.perf.frame_avg_ms,
            self.perf.frame_p95_ms,
            self.perf.frame_p99_ms,
            self.perf.one_pct_low_fps,
            self.perf.last_logic_us as f64 / 1000.0,
            self.perf.last_engine_wait_us as f64 / 1000.0,
            self.perf.last_render_us as f64 / 1000.0,
            self.perf.last_input_queue_us as f64 / 1000.0,
            prefs::speed_multiplier(),
            self.render_target_px.0,
            self.render_target_px.1,
            self.effective_scale_pct,
            prefs::perf_mode_label(prefs::perf_mode()),
            panel_ui::thermal_label(self.thermal_status),
            self.mem_gov.last_rss_mb,
            self.last_memory_pressure,
            prefs::touch_mode().label(),
        )
    }

    fn compute_movie_layout(&mut self, surf_w: u32, surf_h: u32) -> (u32, u32) {
        let sw = surf_w.max(1) as f32;
        let sh = surf_h.max(1) as f32;
        let (left, top, draw_w, draw_h) = if prefs::aspect_mode() == prefs::ASPECT_FILL {
            (0.0, 0.0, sw, sh)
        } else {
            let screen_aspect = sw / sh;
            if screen_aspect > AOLA_ASPECT {
                let h = sh;
                let w = h * AOLA_ASPECT;
                ((sw - w) * 0.5, 0.0, w, h)
            } else {
                let w = sw;
                let h = w / AOLA_ASPECT;
                (0.0, (sh - h) * 0.5, w, h)
            }
        };
        self.movie_rect_px = [left, top, draw_w.max(1.0), draw_h.max(1.0)];

        let scale_pct = if prefs::dyn_res_enabled() {
            self.effective_scale_pct
        } else {
            prefs::render_scale_pct()
        };
        self.effective_scale_pct = scale_pct;
        let scale = f32::from(scale_pct.clamp(50, 150) as u16) / 100.0;
        // On high-DPI 2.5K/3K phones, cap the 100% baseline at 960p height (1.71x native 560p
        // in each axis = ~3x native pixel count) so text stays razor-sharp without wasting
        // Adreno/Mali 4x MSAA tile bandwidth; explicit >100% scales go up to full panel res.
        let base_cap_h = 960.0_f32;
        let effective_h = if scale <= 1.0 {
            draw_h.min(base_cap_h) * scale
        } else {
            (draw_h.min(base_cap_h) * scale).min(draw_h)
        };
        let effective_w = effective_h * (draw_w / draw_h.max(1.0));
        let max_dim = self
            .descriptors
            .as_ref()
            .map(|d| d.adapter.limits().max_texture_dimension_2d.min(4096))
            .unwrap_or(2048);
        let tw = (effective_w.round() as u32).clamp(320, max_dim);
        let th = (effective_h.round() as u32).clamp(200, max_dim);
        self.render_target_px = (tw, th);
        (tw, th)
    }

    fn try_create_gpu(
        event_loop: &ActiveEventLoop,
        window: Arc<Window>,
        backends: wgpu::Backends,
    ) -> Result<(Arc<Descriptors>, wgpu::Surface<'static>, String), String> {
        // Use EventLoop's OwnedDisplayHandle instead of cloning Window so Window can drop
        // cleanly on Android suspended() without leaking ANativeWindow references.
        let mut instance_desc = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(
            event_loop.owned_display_handle(),
        ));
        instance_desc.backends = backends;
        let instance = wgpu::Instance::new(instance_desc);
        let surf = instance.create_surface(window).map_err(|e| format!("create_surface failed: {e}"))?;
        let adapter = futures::executor::block_on(instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surf),
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            },
        ))
        .map_err(|e| format!("request_adapter failed: {e}"))?;

        let info = adapter.get_info();
        let backend_label = format!("{:?} ({})", info.backend, info.name);

        let mut limits = wgpu::Limits::downlevel_webgl2_defaults()
            .using_resolution(adapter.limits())
            .using_alignment(adapter.limits());
        limits.max_uniform_buffer_binding_size = adapter.limits().max_uniform_buffer_binding_size;
        limits.max_inter_stage_shader_variables = adapter.limits().max_inter_stage_shader_variables;
        limits.max_color_attachments = 4;

        let optional_features = wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
            | wgpu::Features::TEXTURE_COMPRESSION_BC
            | wgpu::Features::FLOAT32_FILTERABLE
            | wgpu::Features::FLOAT32_BLENDABLE;
        let required_features = optional_features & adapter.features();

        let (device, queue) = futures::executor::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("xingqi-android-device"),
                required_features,
                required_limits: limits,
                // Match desktop Vulkan Aola config: MemoryUsage keeps Adreno Vulkan slabs compact
                // instead of ballooning to 2+ GB unified RAM on mobile.
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                ..Default::default()
            },
        ))
        .map_err(|e| format!("request_device failed: {e}"))?;

        let desc = Arc::new(Descriptors::new(instance, adapter, device, queue));
        Ok((desc, surf, backend_label))
    }

    fn recreate_surface(&mut self, event_loop: &ActiveEventLoop) {
        self.set_stage(8, "正在初始化移动图形引擎 (Vulkan/OpenGL ES)…");
        let attrs = WindowAttributes::default().with_title("星启 Android");
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                self.set_stage_error(8, "E_WINDOW", format!("创建原生窗口失败：{e}"));
                return;
            }
        };
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);

        let (descriptors, surface) = if let Some(desc) = self.descriptors.clone() {
            match desc.wgpu_instance.create_surface(window.clone()) {
                Ok(surf) => (desc, surf),
                Err(e) => {
                    tracing::warn!("Surface recreate failed ({e}); rebuilding GPU device");
                    self.descriptors = None;
                    match self.init_gpu_with_fallback(event_loop, window.clone()) {
                        Ok(pair) => pair,
                        Err(err) => {
                            self.set_stage_error(8, "E_GPU_REBUILD", err);
                            return;
                        }
                    }
                }
            }
        } else {
            match self.init_gpu_with_fallback(event_loop, window.clone()) {
                Ok(pair) => pair,
                Err(err) => {
                    self.set_stage_error(8, "E_GPU_INIT", err);
                    return;
                }
            }
        };

        let caps = surface.get_capabilities(&descriptors.adapter);
        if caps.formats.is_empty() || caps.alpha_modes.is_empty() {
            self.set_stage_error(8, "E_SURFACE_CAPS", "GPU Surface 不支持可用的像素格式");
            return;
        }
        let format = caps.formats.iter().copied().find(|f| f.is_srgb()).unwrap_or(caps.formats[0]);
        let present_mode = if (!prefs::vsync_enabled() || prefs::perf_mode() == prefs::PERF_HIGH)
            && caps.present_modes.contains(&wgpu::PresentMode::Mailbox)
        {
            wgpu::PresentMode::Mailbox
        } else if caps.present_modes.contains(&wgpu::PresentMode::FifoRelaxed) {
            wgpu::PresentMode::FifoRelaxed
        } else {
            wgpu::PresentMode::Fifo
        };
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width,
            height,
            present_mode,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: u32::from(prefs::gpu_latency_mode()),
        };
        surface.configure(&descriptors.device, &surface_config);

        let egui_ctx = egui::Context::default();
        backends::load_egui_cjk_fonts(&egui_ctx);
        // Mobile touchscreen ergonomics: generous tap slop (24pt vs desktop 6pt) so fingertip
        // micro-jitter never cancels clicks inside ScrollArea, plus larger button hit targets.
        egui_ctx.options_mut(|o| {
            o.input_options.max_click_dist = 24.0;
            o.input_options.max_click_duration = 1.0;
        });
        egui_ctx.all_styles_mut(|st| {
            st.spacing.interact_size = egui::vec2(44.0, 30.0);
            st.spacing.button_padding = egui::vec2(10.0, 6.0);
            st.spacing.item_spacing = egui::vec2(8.0, 7.0);
            st.interaction.interact_radius = 8.0;
        });
        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );
        let mut egui_renderer = egui_wgpu::Renderer::new(
            &descriptors.device,
            format,
            egui_wgpu::RendererOptions {
                msaa_samples: 1,
                depth_stencil_format: None,
                dithering: false,
                ..Default::default()
            },
        );

        let (tw, th) = self.compute_movie_layout(width, height);

        let mut blit = blit::DirectBlitPipeline::new(&descriptors.device, format);
        let mut movie_tex_id = None;
        let mut movie_tex_gen = 0u64;
        if self.engine.has_player()
            && let Some(snap) = self.engine.resize(tw, th).or_else(|| self.engine.cached_texture())
        {
            let view = snap.texture.create_view(&wgpu::TextureViewDescriptor::default());
            blit.sync_source_texture(&descriptors.device, snap.generation, &view);
            movie_tex_id = Some(egui_renderer.register_native_texture(
                &descriptors.device,
                &view,
                wgpu::FilterMode::Linear,
            ));
            movie_tex_gen = snap.generation;
        }

        self.surface = Some(SurfaceState {
            window,
            surface,
            surface_config,
            egui_ctx,
            egui_state,
            egui_renderer,
            blit,
            movie_tex_id,
            movie_tex_gen,
        });
        self.force_blit = true;
        self.sync_live_status();
    }

    fn init_gpu_with_fallback(
        &mut self,
        event_loop: &ActiveEventLoop,
        window: Arc<Window>,
    ) -> Result<(Arc<Descriptors>, wgpu::Surface<'static>), String> {
        let pref = prefs::gfx_backend_pref();
        let order: &[wgpu::Backends] = match pref {
            prefs::GFX_VULKAN => &[wgpu::Backends::VULKAN],
            prefs::GFX_GLES => &[wgpu::Backends::GL],
            _ => &[wgpu::Backends::VULKAN, wgpu::Backends::GL],
        };
        let mut last_err = String::new();
        for &b in order {
            match Self::try_create_gpu(event_loop, window.clone(), b) {
                Ok((desc, surf, label)) => {
                    append_engine_trace(&format!("gpu_ok={label}"));
                    self.gfx_backend_name = label;
                    self.descriptors = Some(desc.clone());
                    return Ok((desc, surf));
                }
                Err(err) => {
                    append_engine_trace(&format!("gpu_fail={b:?}:{err}"));
                    last_err = err;
                }
            }
        }
        Err(format!("无法初始化 Vulkan/OpenGL ES 图形引擎（{last_err}）。"))
    }

    fn consume_pending_session_if_new(&mut self) {
        let next = pending_session_slot().lock().ok().and_then(|s| s.clone());
        let Some(sess) = next else {
            if !self.engine.has_player() && self.resolve_rx.is_none() && self.entry_error.is_none() {
                let bench = prefs::data_dir().join("bench_motion.swf");
                if bench.exists()
                    && let Ok(u) = Url::from_file_path(&bench)
                {
                    self.start_player_with_target(LaunchTarget {
                        url: u.to_string(),
                        callback_href: String::new(),
                        cookie: None,
                        referer: None,
                        flashvars: Vec::new(),
                    });
                }
            }
            return;
        };

        if sess.session_id == self.active_session_id {
            return;
        }
        self.active_session_id = sess.session_id;
        self.entry_error = None;
        self.entry_error_code = None;
        self.resolve_rx = None;
        self.first_frame_seen = false;
        self.engine.stop_player();
        if let Ok(mut ls) = self.login_session.write() {
            *ls = None;
        }
        ruffle_core::aola_motion_interp::mark_scene_cut();

        if sess.mode == "bench" || sess.entry_url.starts_with("file://") {
            let url = if sess.entry_url.starts_with("file://") {
                sess.entry_url
            } else {
                Url::from_file_path(prefs::data_dir().join("bench_motion.swf"))
                    .map(|u| u.to_string())
                    .unwrap_or_default()
            };
            self.start_player_with_target(LaunchTarget {
                url,
                callback_href: String::new(),
                cookie: None,
                referer: None,
                flashvars: Vec::new(),
            });
            return;
        }

        self.set_stage(6, "正在解析官方 play.html 入口并校验主程序 SWF…");
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let raw_url = if sess.entry_url.is_empty() {
            entry::OFFICIAL_PLAY_PAGE.to_string()
        } else {
            sess.entry_url
        };
        let scoped_cookies = sess.scoped_cookies;
        let proxy = self.proxy.clone();
        std::thread::Builder::new()
            .name("xingqi-entry-resolve".into())
            .spawn(move || {
                let res = entry::resolve_and_verify_official_entry(
                    &raw_url,
                    scoped_cookies.as_deref(),
                )
                .map(|r| LaunchTarget {
                    url: r.swf_url,
                    callback_href: r.callback_href,
                    cookie: scoped_cookies,
                    referer: Some(r.referer),
                    flashvars: r.flashvars,
                });
                let _ = tx.send(res);
                let _ = proxy.send_event(AndroidUserEvent::PollTasks);
            })
            .ok();
        self.resolve_rx = Some(rx);
    }

    fn poll_async_workers(&mut self) {
        if !self.suspended && self.surface.is_some()
            && let Some(rx) = &self.resolve_rx
        {
            match rx.try_recv() {
                Ok(Ok(target)) => {
                    self.resolve_rx = None;
                    append_engine_trace(&format!("entry_resolve_ok swf={}", target.url));
                    self.set_stage(7, "主程序 SWF 校验通过，正在加载游戏资源…");
                    self.start_player_with_target(target);
                }
                Ok(Err(err)) => {
                    self.resolve_rx = None;
                    append_engine_trace(&format!("entry_resolve_err code={} stage={}", err.code, err.stage_index));
                    self.set_stage_error(err.stage_index, err.code, err.message);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.resolve_rx = None;
                    self.set_stage_error(6, "E_RESOLVE_PANIC", "官方入口解析线程意外退出，请点击重试或返回登录。");
                }
            }
        }
        if let Some(rx) = &self.probe_rx {
            match rx.try_recv() {
                Ok(report) => {
                    self.probe_rx = None;
                    self.panel.probe_running = false;
                    self.panel.status_toast = report.summary.clone();
                    self.panel.probe_report = Some(report);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.probe_rx = None;
                    self.panel.probe_running = false;
                }
            }
        }
        if let Some(rx) = &self.disk_cache_rx {
            match rx.try_recv() {
                Ok((files, bytes)) => {
                    self.disk_cache_rx = None;
                    self.panel.disk_cache_summary = format!(
                        "{files} 个文件 ({:.1} MB)",
                        bytes as f64 / (1024.0 * 1024.0)
                    );
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.disk_cache_rx = None;
                }
            }
        }
    }

    fn start_player_with_target(&mut self, target_cfg: LaunchTarget) {
        let Some(descriptors) = self.descriptors.clone() else { return; };
        let Some(surf) = self.surface.as_ref() else { return; };
        let Ok(url) = Url::parse(&target_cfg.url) else {
            self.set_stage_error(6, "E_BAD_URL", format!("无效的游戏入口地址：{}", target_cfg.url));
            return;
        };

        if !target_cfg.callback_href.is_empty() || target_cfg.cookie.is_some() {
            let sess = AndroidLoginSession::from_scoped(
                &target_cfg.callback_href,
                target_cfg.cookie.as_deref(),
            );
            let has_btst = sess.aola_cookies.iter().any(|(k, _)| k == "btst_f_sessionstr");
            let has_uuid = sess.aola_cookies.iter().any(|(k, _)| k == "btst_uuid");
            let has_sid = sess.aola_cookies.iter().any(|(k, _)| k == "game_auth_sid");
            let keys: Vec<&str> = sess
                .aola_cookies
                .iter()
                .take(10)
                .map(|(k, _)| k.as_str())
                .collect();
            append_engine_trace(&format!(
                "session_loaded count={} btst={} uuid={} sid={} keys=[{}]",
                sess.aola_cookies.len(),
                has_btst,
                has_uuid,
                has_sid,
                keys.join(",")
            ));
            if let Ok(mut guard) = self.login_session.write() {
                *guard = Some(sess);
            }
        }

        let surf_w = surf.surface_config.width.max(1);
        let surf_h = surf.surface_config.height.max(1);
        let (tw, th) = self.compute_movie_layout(surf_w, surf_h);
        let speed = prefs::speed_multiplier();

        let args = StartPlayerArgs {
            descriptors: descriptors.clone(),
            url,
            callback_href: target_cfg.callback_href.clone(),
            cookie: target_cfg.cookie.clone(),
            referer: target_cfg.referer.clone(),
            flashvars: target_cfg.flashvars.clone(),
            session_id: self.active_session_id,
            login_session: self.login_session.clone(),
            font_db: self.font_db.clone(),
            viewport: (tw, th),
            volume: prefs::effective_volume(),
            quality: prefs::stage_quality_enum(),
            speed,
        };
        match self.engine.start_player(args) {
            Ok(Some(snap)) => {
                if let Some(surf) = self.surface.as_mut() {
                    sync_movie_texture_snapshot(&descriptors, surf, &snap);
                }
            }
            Ok(None) => {}
            Err(err) => {
                self.set_stage_error(8, "E_RENDERER", err);
                return;
            }
        }

        self.first_frame_seen = false;
        ruffle_core::aola_motion_interp::mark_scene_cut();
        self.active_launch = Some(target_cfg);
        self.next_render_time = Instant::now();
        append_engine_trace("player_started");
        self.set_stage(9, "正在加载游戏资源与首帧画面…");
    }

    fn apply_render_target_resize(&mut self) {
        let Some((surf_w, surf_h)) = self.surface.as_ref().map(|s| (s.surface_config.width, s.surface_config.height)) else {
            return;
        };
        let (tw, th) = self.compute_movie_layout(surf_w, surf_h);
        if self.engine.has_player()
            && let Some(snap) = self.engine.resize(tw, th)
            && let (Some(descriptors), Some(surf)) = (self.descriptors.as_ref(), self.surface.as_mut())
        {
            sync_movie_texture_snapshot(descriptors, surf, &snap);
        }
    }

    fn resize(&mut self, new_size: PhysicalSize<u32>) {
        if new_size.width == 0 || new_size.height == 0 { return; }
        if let (Some(descriptors), Some(surf)) = (self.descriptors.as_ref(), self.surface.as_mut()) {
            surf.surface_config.width = new_size.width;
            surf.surface_config.height = new_size.height;
            surf.surface.configure(&descriptors.device, &surf.surface_config);
        }
        self.apply_render_target_resize();
    }

    fn record_present(&mut self, now: Instant, movie_rendered: bool) {
        let mut last_ms = 0.0;
        if let Some(prev) = self.last_present_instant {
            let dt_us = now.saturating_duration_since(prev).as_micros() as u64;
            ruffle_core::aola_telemetry::record_frame_interval_us(dt_us);
            let ms = dt_us as f64 / 1000.0;
            last_ms = ms;
            if self.frame_intervals_ms.len() >= 180 {
                self.frame_intervals_ms.pop_front();
            }
            self.frame_intervals_ms.push_back(ms);
            let mut sorted: Vec<f64> = self.frame_intervals_ms.iter().copied().collect();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            if !sorted.is_empty() {
                let sum: f64 = sorted.iter().sum();
                self.perf.frame_avg_ms = sum / sorted.len() as f64;
                let idx95 = ((sorted.len() as f64) * 0.95).floor() as usize;
                let idx99 = ((sorted.len() as f64) * 0.99).floor() as usize;
                self.perf.frame_p95_ms = sorted[idx95.min(sorted.len() - 1)];
                self.perf.frame_p99_ms = sorted[idx99.min(sorted.len() - 1)];
                self.perf.one_pct_low_fps = if self.perf.frame_p99_ms > 0.1 {
                    1000.0 / self.perf.frame_p99_ms
                } else {
                    0.0
                };
            }
        }
        self.last_present_instant = Some(now);
        self.present_samples.push_back(now);
        while let Some(&front) = self.present_samples.front() {
            if now.saturating_duration_since(front) > Duration::from_secs(1) {
                self.present_samples.pop_front();
            } else {
                break;
            }
        }
        self.perf.actual_present_fps = self.present_samples.len() as f64;

        if movie_rendered {
            self.game_render_samples.push_back(now);
        }
        while let Some(&front) = self.game_render_samples.front() {
            if now.saturating_duration_since(front) > Duration::from_secs(1) {
                self.game_render_samples.pop_front();
            } else {
                break;
            }
        }
        self.perf.game_render_fps = self.game_render_samples.len() as f64;

        // Optional (DEFAULT OFF) Dynamic Resolution hysteresis check
        if last_ms > 0.0 {
            let cfg = prefs::dyn_res_config();
            if let Some(new_scale) = self.dyn_res.update(now, last_ms, &cfg, prefs::render_scale_pct()) {
                self.effective_scale_pct = new_scale;
                self.apply_render_target_resize();
                self.force_blit = true;
            }
        }

        if now.saturating_duration_since(self.last_status_sync) >= Duration::from_millis(500) {
            self.last_status_sync = now;
            self.sync_live_status();
        }
    }

    fn handle_quick_action(&mut self, key: &str, value: &str) {
        match key {
            "panel" => {
                self.panel.panel_open = !self.panel.panel_open;
                self.force_blit = true;
                if let Some(s) = &self.surface { s.window.request_redraw(); }
            }
            "mod_ui" => {
                self.panel.mod_ui.open = !self.panel.mod_ui.open;
                self.force_blit = true;
                if let Some(s) = &self.surface { s.window.request_redraw(); }
            }
            "zoom_reset" => {
                self.gesture.view.reset();
                self.force_blit = true;
                if let Some(s) = &self.surface { s.window.request_redraw(); }
                self.panel.status_toast = "已还原画面缩放 (1.0x)".into();
            }
            "diagnostics" => {
                self.panel.panel_open = true;
                self.panel.tab = PanelTab::Diagnostics;
                self.force_blit = true;
                if let Some(s) = &self.surface { s.window.request_redraw(); }
            }
            "controls_tab" => {
                self.panel.panel_open = true;
                self.panel.tab = PanelTab::Controls;
                self.force_blit = true;
                if let Some(s) = &self.surface { s.window.request_redraw(); }
            }
            "fps" => if let Ok(fps) = value.parse::<u32>() {
                prefs::set_target_fps(fps);
                self.pacer.reset();
                ruffle_core::aola_motion_interp::mark_scene_cut();
                self.next_render_time = Instant::now();
                #[cfg(target_os = "android")]
                call_kotlin_request_refresh_rate(&self.android_app, fps);
            },
            "gpu_latency" => if let Ok(lat) = value.parse::<u8>() {
                prefs::set_gpu_latency_mode(lat);
                self.reconfigure_surface_present_mode();
                self.panel.status_toast = format!("GPU 队列延迟已设为 {}", prefs::gpu_latency_label(lat));
            },
            "toggle_vsync" => {
                let next = !prefs::vsync_enabled();
                prefs::set_vsync_enabled(next);
                self.reconfigure_surface_present_mode();
                self.panel.status_toast = if next { "已开启垂直同步".into() } else { "已关闭垂直同步（低延迟）".into() };
            }
            "cursor_sens" => if let Ok(pct) = value.parse::<u32>() {
                prefs::set_cursor_sensitivity_pct(pct);
                self.panel.status_toast = format!("虚拟鼠标灵敏度已设为 {:.2}x", f32::from(pct.clamp(50, 300) as u16) / 100.0);
            },
            "toggle_skip_anim" => {
                let mut opts = ruffle_core::battle_visuals::configured_options();
                let enable = !(opts.appear_movie && opts.skip_skill_movie && opts.effects);
                opts.appear_movie = enable;
                opts.shenling_movie = enable;
                opts.switch_effect = enable;
                opts.escape = enable;
                opts.passive_followup = enable;
                opts.contract_attack = enable;
                opts.skip_skill_movie = enable;
                opts.weapon_effect = enable;
                opts.item_movie = enable;
                opts.effects = enable;
                opts.die_movie = enable;
                opts.transform_effect = enable;
                ruffle_core::battle_visuals::set_options(opts);
                prefs::save_battle_visuals(opts);
                self.panel.status_toast = if enable { "已开启屏蔽行动动画".into() } else { "已关闭屏蔽行动动画".into() };
            }
            "toggle_big_bleed" => {
                let mut opts = ruffle_core::battle_visuals::configured_options();
                opts.fast_big_bleed = !opts.fast_big_bleed;
                ruffle_core::battle_visuals::set_options(opts);
                prefs::save_battle_visuals(opts);
                self.panel.status_toast = if opts.fast_big_bleed { "已开启大扣血优化".into() } else { "已关闭大扣血优化".into() };
            }
            "speed" => if let Ok(spd) = value.parse::<f64>() { prefs::set_speed_multiplier(spd); },
            "render_scale" => if let Ok(pct) = value.parse::<u32>() {
                prefs::set_render_scale_pct(pct);
                self.effective_scale_pct = pct;
                self.dyn_res.reset(pct);
                self.apply_render_target_resize();
            },
            "dyn_res" => {
                let on = value == "1" || value.eq_ignore_ascii_case("true");
                prefs::set_dyn_res_enabled(on);
                if !on {
                    self.effective_scale_pct = prefs::render_scale_pct();
                    self.dyn_res.reset(self.effective_scale_pct);
                    self.apply_render_target_resize();
                }
            }
            "perf_mode" => if let Ok(m) = value.parse::<u8>() {
                prefs::set_perf_mode(m);
                self.reconfigure_surface_present_mode();
                #[cfg(target_os = "android")]
                call_kotlin_request_refresh_rate(&self.android_app, prefs::target_fps());
            },
            "interp" => if let Ok(m) = value.parse::<u8>() { prefs::set_interp_mode(m); },
            "aspect" => if let Ok(m) = value.parse::<u8>() { prefs::set_aspect_mode(m); self.apply_render_target_resize(); },
            "mute" => {
                let m = value == "1" || value.eq_ignore_ascii_case("true");
                prefs::set_muted(m);
                self.engine.set_volume(prefs::effective_volume());
            }
            "perf_hud" => {
                prefs::set_perf_hud_visible(value == "1" || value.eq_ignore_ascii_case("true"));
                self.force_blit = true;
                if let Some(s) = &self.surface { s.window.request_redraw(); }
            }
            "clear_loading" => {
                ruffle_core::aola_packet_tap::request_clear_loading();
                self.panel.status_toast = "已清理加载转圈与残留提示".into();
            }
            "release_mem" => {
                let (evicted, freed_kb) = self.release_idle_memory(false);
                self.panel.status_toast = format!(
                    "已释放闲置缓存：回收 {evicted} 个冷资源（约 {freed_kb} KB）"
                );
            }
            "touch_mode" => {
                self.reset_gesture_safely();
                let next = if value == "cycle" {
                    match prefs::touch_mode() {
                        TouchMode::Direct => TouchMode::VirtualCursor,
                        TouchMode::VirtualCursor => TouchMode::SmartHybrid,
                        TouchMode::SmartHybrid => TouchMode::Direct,
                    }
                } else {
                    TouchMode::from_u8(value.parse::<u8>().unwrap_or(0))
                };
                prefs::set_touch_mode(next);
                self.force_blit = true;
                if let Some(s) = &self.surface { s.window.request_redraw(); }
                self.panel.status_toast = format!("已切换为{}", next.label());
            }
            "cursor_mode" => {
                self.reset_gesture_safely();
                let on = value == "1" || value.eq_ignore_ascii_case("true");
                prefs::set_cursor_mode(on);
                self.force_blit = true;
                if let Some(s) = &self.surface { s.window.request_redraw(); }
                self.panel.status_toast = if on {
                    "已切换为虚拟鼠标（单指移光标，轻触点击）".into()
                } else {
                    "已切换为直触模式".into()
                };
            }
            "lmb_click" => {
                let (cx, cy) = self.gesture.cursor_stage_px(self.render_target_px);
                self.tap_ring = Some((self.gesture.cursor_uv, Instant::now()));
                self.engine.push_events_async(
                    vec![
                        PlayerEvent::MouseMove { x: cx, y: cy },
                        PlayerEvent::MouseDown { x: cx, y: cy, button: RuffleMouseButton::Left, index: None },
                        PlayerEvent::MouseUp { x: cx, y: cy, button: RuffleMouseButton::Left },
                    ],
                    true,
                    true,
                );
                self.force_blit = true;
                if let Some(s) = &self.surface { s.window.request_redraw(); }
            }
            "lmb_hold" => {
                let hold = value == "1" || value.eq_ignore_ascii_case("true");
                let (cx, cy) = self.gesture.cursor_stage_px(self.render_target_px);
                if hold && !self.gesture.hold_lmb_external {
                    self.gesture.hold_lmb_external = true;
                    self.engine.push_events_async(
                        vec![
                            PlayerEvent::MouseMove { x: cx, y: cy },
                            PlayerEvent::MouseDown { x: cx, y: cy, button: RuffleMouseButton::Left, index: None },
                        ],
                        false,
                        true,
                    );
                } else if !hold && self.gesture.hold_lmb_external {
                    self.gesture.hold_lmb_external = false;
                    self.engine.push_events_async(
                        vec![
                            PlayerEvent::MouseMove { x: cx, y: cy },
                            PlayerEvent::MouseUp { x: cx, y: cy, button: RuffleMouseButton::Left },
                        ],
                        false,
                        true,
                    );
                }
            }
            "wheel_up" => {
                self.engine.push_events_async(
                    vec![PlayerEvent::MouseWheel { delta: MouseWheelDelta::Pixels(48.0) }],
                    false,
                    true,
                );
            }
            "wheel_down" => {
                self.engine.push_events_async(
                    vec![PlayerEvent::MouseWheel { delta: MouseWheelDelta::Pixels(-48.0) }],
                    false,
                    true,
                );
            }
            "key_esc" => {
                let desc = KeyDescriptor {
                    physical_key: RufflePhysicalKey::Escape,
                    logical_key: LogicalKey::Named(RuffleNamedKey::Escape),
                    key_location: ruffle_core::events::KeyLocation::Standard,
                };
                self.engine.push_events_async(
                    vec![PlayerEvent::KeyDown { key: desc }, PlayerEvent::KeyUp { key: desc }],
                    false,
                    true,
                );
            }
            "key_enter" => {
                let desc = KeyDescriptor {
                    physical_key: RufflePhysicalKey::Enter,
                    logical_key: LogicalKey::Named(RuffleNamedKey::Enter),
                    key_location: ruffle_core::events::KeyLocation::Standard,
                };
                self.engine.push_events_async(
                    vec![
                        PlayerEvent::KeyDown { key: desc },
                        PlayerEvent::TextInput { codepoint: '\r' },
                        PlayerEvent::KeyUp { key: desc },
                    ],
                    false,
                    true,
                );
            }
            "hover_toggle" => {
                let on = value == "1" || value.eq_ignore_ascii_case("true");
                self.gesture.set_manual_hover(on);
                self.panel.status_toast = if on { "悬停观察模式：点按任意技能/图标只查看说明不点击".into() } else { "已关闭悬停观察模式".into() };
            }
            "loupe_toggle" => {
                let on = value == "1" || value.eq_ignore_ascii_case("true");
                self.gesture.set_manual_loupe(on);
                self.force_blit = true;
                if let Some(s) = &self.surface { s.window.request_redraw(); }
                self.panel.status_toast = if on { "精准放大镜已就绪：按住屏幕拖动十字准星对准目标".into() } else { "已关闭精准放大镜".into() };
            }
            "keyboard" => {
                self.reset_gesture_safely();
                #[cfg(target_os = "android")]
                call_kotlin_set_keyboard(&self.android_app, true);
            }
            "copy_diag" => {
                let report = self.build_sanitized_diagnostic_report();
                #[cfg(target_os = "android")]
                call_kotlin_copy_clipboard(&self.android_app, &report);
                let _ = report;
            }
            _ => {}
        }
        self.sync_live_status();
    }

    fn reconfigure_surface_present_mode(&mut self) {
        if let (Some(descriptors), Some(surf)) = (self.descriptors.as_ref(), self.surface.as_mut()) {
            let caps = surf.surface.get_capabilities(&descriptors.adapter);
            surf.surface_config.present_mode = if (!prefs::vsync_enabled() || prefs::perf_mode() == prefs::PERF_HIGH)
                && caps.present_modes.contains(&wgpu::PresentMode::Mailbox)
            {
                wgpu::PresentMode::Mailbox
            } else if caps.present_modes.contains(&wgpu::PresentMode::FifoRelaxed) {
                wgpu::PresentMode::FifoRelaxed
            } else {
                wgpu::PresentMode::Fifo
            };
            surf.surface_config.desired_maximum_frame_latency = u32::from(prefs::gpu_latency_mode());
            surf.surface.configure(&descriptors.device, &surf.surface_config);
        }
        self.pacer.reset();
        ruffle_core::aola_motion_interp::mark_scene_cut();
        self.next_render_time = Instant::now();
        self.force_blit = true;
        #[cfg(target_os = "android")]
        call_kotlin_request_refresh_rate(&self.android_app, prefs::target_fps());
    }

    fn release_idle_memory(&mut self, aggressive: bool) -> (usize, usize) {
        let (evicted, freed_bytes) = ruffle_core::aola_spine::evict_idle_caches(aggressive);
        if aggressive {
            self.panel.mod_ui.clear_thumbs();
        }
        ruffle_core::aola_motion_interp::mark_scene_cut();
        // NEVER call request_clear_loading() here! Background memory trims must not
        // forcibly close in-game modals/panels that the player just opened.
        if let Some(desc) = &self.descriptors {
            desc.device.poll(wgpu::PollType::Poll).ok();
        }
        (evicted, freed_bytes / 1024)
    }

    fn spawn_network_probe(&mut self) {
        if self.probe_rx.is_some() { return; }
        self.panel.probe_running = true;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let proxy = self.proxy.clone();
        std::thread::Builder::new()
            .name("xingqi-net-probe".into())
            .spawn(move || {
                let report = entry::probe_network();
                let _ = tx.send(report);
                let _ = proxy.send_event(AndroidUserEvent::PollTasks);
            })
            .ok();
        self.probe_rx = Some(rx);
    }

    fn render_frame(&mut self) {
        self.render_frame_inner(true);
    }

    fn render_frame_inner(&mut self, run_logic: bool) {
        if self.suspended || self.in_background || self.overlay_occluded { return; }
        let mut movie_rendered = false;
        let plan = self.effective_fps_plan();
        let effective_fps = plan.effective_fps;
        self.perf.target_fps_effective = effective_fps;
        self.perf.limit_reason = plan.limit_reason;

        if run_logic {
            self.poll_async_workers();

            // Adaptive Android memory governor (battle-exit & RSS hysteresis, never stalls combat).
            match self.mem_gov.tick(self.in_background) {
                mem_gov::GovernorAction::None => {}
                mem_gov::GovernorAction::SoftEvict => {
                    let (_, freed_kb) = self.release_idle_memory(false);
                    self.mem_gov.record_reclaim_yield(freed_kb);
                }
                mem_gov::GovernorAction::AggressiveEvict => {
                    let (_, freed_kb) = self.release_idle_memory(true);
                    self.mem_gov.record_reclaim_yield(freed_kb);
                }
            }
            let in_battle_now = ruffle_core::aola_telemetry::is_in_battle();
            if in_battle_now != self.last_battle_state_traced {
                self.last_battle_state_traced = in_battle_now;
                append_engine_trace(if in_battle_now { "battle_state=enter" } else { "battle_state=exit" });
            }
            ruffle_render_wgpu::aola_sr::set_in_battle(in_battle_now);

            // Run logic advance + movie render atomically on the 8 MB engine pthread ONLY when
            // game content actually needs updating (never re-render Ruffle just for cursor/ripple/loupe!).
            let want_movie = std::mem::take(&mut self.movie_render_due) || self.engine.needs_render();
            if self.engine.has_player() && want_movie {
                let set_vol = if std::mem::take(&mut self.panel.volume_changed) {
                    Some(prefs::effective_volume())
                } else {
                    None
                };
                let set_qual = if std::mem::take(&mut self.panel.quality_changed) {
                    Some(prefs::stage_quality_enum())
                } else {
                    None
                };
                let step = self.engine.tick_and_render(
                    self.paused_by_host,
                    prefs::speed_multiplier(),
                    effective_fps,
                    prefs::interp_mode(),
                    true,
                    set_vol,
                    set_qual,
                );
                self.perf.last_logic_us = step.logic_us;
                self.perf.last_engine_wait_us = step.engine_wait_us;
                if !self.scene_ready_traced && step.scene_ready {
                    self.scene_ready_traced = true;
                    append_engine_trace("aola_scene_ready=true");
                }
                if step.rendered {
                    self.perf.last_render_us = step.render_us;
                    ruffle_core::aola_telemetry::record_render_us(step.render_us);
                    movie_rendered = true;
                    if let (Some(snap), Some(descriptors), Some(surf)) =
                        (step.texture.as_ref(), self.descriptors.as_ref(), self.surface.as_mut())
                    {
                        sync_movie_texture_snapshot(descriptors, surf, snap);
                    }
                    if !self.first_frame_seen {
                        self.first_frame_seen = true;
                        self.startup_stage = 10;
                        self.startup_stage_msg = "已进入游戏".to_string();
                        append_engine_trace("first_frame_rendered=true");
                    }
                }
            } else {
                if std::mem::take(&mut self.panel.volume_changed) {
                    self.engine.set_volume(prefs::effective_volume());
                }
                if std::mem::take(&mut self.panel.quality_changed) {
                    self.engine.set_quality(prefs::stage_quality_enum());
                }
            }
        } else {
            if std::mem::take(&mut self.panel.volume_changed) {
                self.engine.set_volume(prefs::effective_volume());
            }
            if std::mem::take(&mut self.panel.quality_changed) {
                self.engine.set_quality(prefs::stage_quality_enum());
            }
        }

        if std::mem::take(&mut self.panel.release_memory_requested) {
            let (evicted, freed_kb) = self.release_idle_memory(false);
            self.panel.status_toast = format!(
                "已释放闲置缓存：回收 {evicted} 个冷资源（约 {freed_kb} KB）"
            );
        }
        if std::mem::take(&mut self.panel.render_scale_changed) {
            self.effective_scale_pct = prefs::render_scale_pct();
            self.dyn_res.reset(self.effective_scale_pct);
            self.apply_render_target_resize();
            self.force_blit = true;
        }
        if std::mem::take(&mut self.panel.fps_or_vsync_changed) {
            self.reconfigure_surface_present_mode();
        }
        if std::mem::take(&mut self.panel.touch_mode_changed) {
            self.reset_gesture_safely();
            self.force_blit = true;
        }
        if std::mem::take(&mut self.panel.clear_disk_cache_requested) {
            let (files, bytes) = mem_gov::clear_disk_cache();
            self.panel.disk_cache_summary = "0 个文件 (0.0 MB)".into();
            self.panel.status_toast = format!(
                "已清理本地磁盘缓存：{files} 个文件（释放 {:.1} MB）",
                bytes as f64 / (1024.0 * 1024.0)
            );
        }
        // Scan disk cache asynchronously so file I/O never stalls the render thread!
        if self.panel.panel_open
            && self.panel.tab == PanelTab::Diagnostics
            && self.panel.disk_cache_summary.is_empty()
            && self.disk_cache_rx.is_none()
        {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let proxy = self.proxy.clone();
            if std::thread::Builder::new()
                .name("xingqi-cache-stat".into())
                .spawn(move || {
                    let _ = tx.send(mem_gov::disk_cache_stats());
                    let _ = proxy.send_event(AndroidUserEvent::PollTasks);
                })
                .is_ok()
            {
                self.disk_cache_rx = Some(rx);
            }
        }
        if std::mem::take(&mut self.panel.copy_diag_requested) {
            let report = self.build_sanitized_diagnostic_report();
            #[cfg(target_os = "android")]
            call_kotlin_copy_clipboard(&self.android_app, &report);
            let _ = report;
            self.panel.status_toast = "已复制脱敏诊断报告到剪贴板".into();
        }
        if std::mem::take(&mut self.panel.show_keyboard_requested) {
            self.reset_gesture_safely();
            #[cfg(target_os = "android")]
            call_kotlin_set_keyboard(&self.android_app, true);
        }

        let tap_ring_param = self.tap_ring.and_then(|(uv, t0)| {
            let elapsed = t0.elapsed().as_secs_f32();
            if elapsed < 0.18 {
                Some((uv, (1.0 - elapsed / 0.18).clamp(0.0, 1.0)))
            } else {
                None
            }
        });
        if tap_ring_param.is_none() {
            self.tap_ring = None;
        }
        let cursor_param = if prefs::touch_mode() == TouchMode::VirtualCursor {
            Some(CursorVisual {
                uv: self.gesture.cursor_uv,
                scale: prefs::cursor_size_pct() as f32 / 100.0,
                alpha: prefs::cursor_alpha_pct() as f32 / 100.0,
                rgb: prefs::cursor_color_rgb(),
            })
        } else {
            None
        };
        let loupe_param = if self.gesture.loupe.active {
            Some(LoupeVisual {
                target_uv: self.gesture.loupe.target_uv,
                finger_px: self.gesture.loupe.finger_px,
                zoom: self.gesture.loupe.zoom,
                size_px: self.gesture.loupe.size_px,
                circle: self.gesture.loupe.circle,
                observe_only: self.gesture.loupe.observe_only,
            })
        } else {
            None
        };

        let show_loading = !self.first_frame_seen && self.entry_error.is_none() && self.startup_stage < 10;
        let needs_egui_overlay = self.panel.panel_open
            || self.panel.mod_ui.open
            || show_loading
            || self.entry_error.is_some()
            || self.network_offline
            || prefs::perf_hud_visible();
        let force_blit = std::mem::take(&mut self.force_blit)
            || tap_ring_param.is_some()
            || loupe_param.is_some();

        if !movie_rendered && !needs_egui_overlay && !force_blit {
            return;
        }

        let src_uv = self.gesture.view.uv_rect();
        let Some(descriptors) = self.descriptors.as_ref() else { return; };
        let Some(surf) = self.surface.as_mut() else { return; };
        let frame = match surf.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                surf.surface.configure(&descriptors.device, &surf.surface_config);
                return;
            }
            _ => return,
        };
        let frame_view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());

        // LAYERED COMPOSITING: Always blit cached game texture + cursor + ripple + GPU magnifier
        // via zero-alloc DirectBlitPipeline first; only run transparent egui pass when overlays are open!
        let mut encoder = descriptors.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("xingqi-android-frame"),
        });
        let blitted = surf.blit.draw(
            &descriptors.queue,
            &mut encoder,
            &frame_view,
            (surf.surface_config.width, surf.surface_config.height),
            self.movie_rect_px,
            src_uv,
            cursor_param,
            tap_ring_param,
            loupe_param,
        );

        if !needs_egui_overlay {
            if blitted {
                descriptors.queue.submit(std::iter::once(encoder.finish()));
                descriptors.queue.present(frame);
                let done = Instant::now();
                self.record_present(done, movie_rendered);
                if effective_fps > 0 && movie_rendered {
                    let interval = Duration::from_secs_f64(1.0 / f64::from(effective_fps));
                    self.next_render_time = (self.next_render_time + interval).max(done);
                }
            }
            if self.egui_kb_was_active {
                self.egui_kb_was_active = false;
                #[cfg(target_os = "android")]
                call_kotlin_set_keyboard(&self.android_app, false);
            }
            return;
        }

        let mut raw_input = surf.egui_state.take_egui_input(&surf.window);
        raw_input.focused = true;
        if !self.pending_egui_events.is_empty() {
            raw_input.events.append(&mut self.pending_egui_events);
        }
        let proxy = self.proxy.clone();
        let perf = &self.perf;
        let panel = &mut self.panel;
        let entry_error = self.entry_error.clone();
        let entry_error_code = self.entry_error_code.clone();
        let stage = self.startup_stage;
        let stage_msg = self.startup_stage_msg.clone();
        let mut copy_diag_from_err = false;

        let mut full_output = surf.egui_ctx.run_ui(raw_input, |ui| {
            let ctx = ui.ctx().clone();

            if show_loading {
                egui::Window::new(format!("正在启动星启 [{stage}/10]"))
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(&ctx, |ui| {
                        ui.label(&stage_msg);
                        ui.add(egui::ProgressBar::new(f32::from(stage) / 10.0).show_percentage());
                    });
            }

            if let Some(err) = &entry_error {
                let code = entry_error_code.as_deref().unwrap_or("E_UNKNOWN");
                egui::Window::new(format!("启动异常 [{stage}/10 · {code}]"))
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(&ctx, |ui| {
                        ui.colored_label(egui::Color32::from_rgb(255, 110, 110), err);
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("重试").clicked() { let _ = proxy.send_event(AndroidUserEvent::ReloadCurrent); }
                            if ui.button("返回登录页").clicked() { let _ = proxy.send_event(AndroidUserEvent::OpenLogin); }
                            if ui.button("复制诊断报告").clicked() { copy_diag_from_err = true; }
                            if ui.button("离线 25FPS 测试").clicked()
                                && let Ok(u) = Url::from_file_path(prefs::data_dir().join("bench_motion.swf"))
                            {
                                let _ = proxy.send_event(AndroidUserEvent::LoadSwf {
                                    url: u.to_string(),
                                    callback_href: String::new(),
                                    cookie: None,
                                    referer: None,
                                    flashvars: Vec::new(),
                                });
                            }
                        });
                    });
            }

            if self.network_offline {
                egui::Area::new(egui::Id::new("xingqi_net_offline_banner"))
                    .anchor(egui::Align2::CENTER_TOP, [0.0, 10.0])
                    .order(egui::Order::Foreground)
                    .show(&ctx, |ui| {
                        egui::Frame::NONE
                            .fill(egui::Color32::from_rgba_unmultiplied(153, 27, 27, 235))
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(12, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.colored_label(
                                        egui::Color32::WHITE,
                                        "网络连接已断开，请检查 Wi-Fi 或移动数据",
                                    );
                                    if ui.button("刷新重连").clicked() {
                                        let _ = proxy.send_event(AndroidUserEvent::ReloadCurrent);
                                    }
                                });
                            });
                    });
            }

            panel.show(&ctx, &proxy, perf);
        });

        let egui_wants_kb = surf.egui_ctx.egui_wants_keyboard_input();
        surf.egui_state.handle_platform_output(&surf.window, full_output.platform_output);
        let tris = surf.egui_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
        for (id, deltas) in full_output.textures_delta.set.drain() {
            for delta in &deltas {
                surf.egui_renderer.update_texture(&descriptors.device, &descriptors.queue, id, delta);
            }
        }

        let screen_desc = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [surf.surface_config.width, surf.surface_config.height],
            pixels_per_point: full_output.pixels_per_point,
        };
        surf.egui_renderer.update_buffers(&descriptors.device, &descriptors.queue, &mut encoder, &tris, &screen_desc);
        {
            let rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("xingqi-android-egui-overlay"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &frame_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: if blitted {
                            wgpu::LoadOp::Load
                        } else {
                            wgpu::LoadOp::Clear(wgpu::Color::BLACK)
                        },
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            surf.egui_renderer.render(&mut rpass.forget_lifetime(), &tris, &screen_desc);
        }
        descriptors.queue.submit(std::iter::once(encoder.finish()));
        descriptors.queue.present(frame);

        for id in &full_output.textures_delta.free {
            surf.egui_renderer.free_texture(id);
        }

        if egui_wants_kb != self.egui_kb_was_active {
            self.egui_kb_was_active = egui_wants_kb;
            #[cfg(target_os = "android")]
            call_kotlin_set_keyboard(&self.android_app, egui_wants_kb);
        }

        if copy_diag_from_err {
            let report = self.build_sanitized_diagnostic_report();
            #[cfg(target_os = "android")]
            call_kotlin_copy_clipboard(&self.android_app, &report);
            let _ = report;
        }

        if run_logic {
            let done = Instant::now();
            self.record_present(done, movie_rendered);
            if effective_fps > 0 {
                let interval = Duration::from_secs_f64(1.0 / f64::from(effective_fps));
                self.next_render_time = (self.next_render_time + interval).max(done);
            }
        }
    }
}

impl ApplicationHandler<AndroidUserEvent> for AndroidRuffleApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.suspended = false;
        self.in_background = false;
        self.paused_by_host = false;
        self.reset_gesture_safely();
        self.egui_captured_touch_id = None;
        let now = Instant::now();
        self.next_render_time = now;
        self.last_logic_tick_req = now;
        self.pacer.reset();
        self.redraw_pending = false;
        self.engine.reset_clock();
        ruffle_core::aola_motion_interp::mark_scene_cut();

        self.recreate_surface(event_loop);
        self.consume_pending_session_if_new();

        self.engine.set_volume(prefs::effective_volume());
        self.engine.set_speed(prefs::speed_multiplier());
        #[cfg(target_os = "android")]
        call_kotlin_request_refresh_rate(&self.android_app, prefs::target_fps());
        if let Some(s) = &self.surface {
            s.window.request_redraw();
        }
    }

    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        self.suspended = true;
        self.in_background = true;
        self.redraw_pending = false;
        self.reset_gesture_safely();
        self.egui_captured_touch_id = None;
        self.surface = None;
        self.engine.set_volume(0.0);
        ruffle_core::aola_motion_interp::mark_scene_cut();
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: AndroidUserEvent) {
        match event {
            AndroidUserEvent::PollTasks => {
                self.engine.poll_tasks_async();
                self.poll_async_workers();
            }
            AndroidUserEvent::DisplayRefreshChanged { current_hz, max_hz, supported_csv } => {
                self.display_info = DisplayRefreshInfo::from_jni(current_hz, max_hz, &supported_csv);
                self.pacer.reset();
                append_engine_trace(&format!(
                    "display_refresh cur={:.1}Hz max={:.1}Hz modes=[{supported_csv}]",
                    self.display_info.current_hz, self.display_info.max_supported_hz
                ));
                self.sync_live_status();
            }
            AndroidUserEvent::VsyncTick(frame_time_nanos) => {
                #[cfg(target_os = "android")]
                VSYNC_WAKE_PENDING.store(false, Ordering::Release);
                if self.suspended || self.in_background || self.overlay_occluded { return; }

                // Tick gesture timers (long-press hover / magnifier & scroll inertia) on every VSync!
                let now = Instant::now();
                let sf = self.surface.as_ref().map(|s| s.window.scale_factor()).unwrap_or(2.5);
                let g_cfg = prefs::gesture_config();
                let g_actions = self.gesture.tick(now, &g_cfg, sf, self.movie_rect_px, self.render_target_px);
                self.apply_gesture_actions(g_actions);

                if self.redraw_pending { return; }

                let plan = self.effective_fps_plan();
                let effective_fps = plan.effective_fps;
                let pacer_due = self.pacer.on_vsync(frame_time_nanos, effective_fps, plan.display_hz);
                if !pacer_due {
                    // Even on skipped present ticks, let lightweight visual overlays (tap ring) keep animating if requested.
                    if (self.tap_ring.is_some() || self.gesture.loupe.active) && self.force_blit {
                        self.redraw_pending = true;
                        if let Some(s) = &self.surface { s.window.request_redraw(); }
                    }
                    return;
                }

                let needs_logic = self.engine.needs_render()
                    || self.entry_error.is_some()
                    || !self.first_frame_seen;
                let has_interp = ruffle_core::aola_motion_interp::has_active_motion_or_spine();
                let want_movie = needs_logic || (effective_fps > 0 && has_interp);
                let want_overlay_only = !want_movie
                    && (self.tap_ring.is_some() || self.gesture.loupe.active || self.force_blit);

                if want_movie {
                    self.movie_render_due = true;
                    self.redraw_pending = true;
                    if let Some(s) = &self.surface { s.window.request_redraw(); }
                } else if want_overlay_only {
                    // Reuse existing GPU game texture without re-running Ruffle!
                    self.force_blit = true;
                    self.redraw_pending = true;
                    if let Some(s) = &self.surface { s.window.request_redraw(); }
                }
            }
            AndroidUserEvent::LoadSwf { url, callback_href, cookie, referer, flashvars } => {
                self.entry_error = None;
                self.entry_error_code = None;
                self.start_player_with_target(LaunchTarget { url, callback_href, cookie, referer, flashvars });
            }
            AndroidUserEvent::NewSession => {
                if !self.suspended && self.surface.is_some() {
                    self.consume_pending_session_if_new();
                }
            }
            AndroidUserEvent::ReloadCurrent => {
                let has_new = pending_session_slot().lock().ok()
                    .and_then(|s| s.as_ref().map(|x| x.session_id))
                    .is_some_and(|sid| sid != self.active_session_id);
                if has_new {
                    self.consume_pending_session_if_new();
                } else if let Some(cfg) = self.active_launch.clone() {
                    self.start_player_with_target(cfg);
                } else {
                    self.active_session_id = -1;
                    self.consume_pending_session_if_new();
                }
            }
            AndroidUserEvent::GameLogin(id, target, flags) => {
                if id != self.active_session_id { return; }
                #[cfg(target_os = "android")]
                {
                    let app = &self.android_app;
                    let ptr = app.vm_as_ptr() as *mut jni::sys::JavaVM;
                    if ptr.is_null() { return; }
                    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(ptr) }) else { return; };
                    let Ok(mut env) = vm.attach_current_thread() else { return; };
                    let activity = unsafe { jni::objects::JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
                    let ok = env.with_local_frame(4, |env| -> jni::errors::Result<()> {
                        let text = env.new_string(target)?;
                        env.call_method(
                            &activity,
                            "onGameLoginRequest",
                            "(JLjava/lang/String;I)V",
                            &[
                                jni::objects::JValue::Long(id),
                                jni::objects::JValue::Object(&text),
                                jni::objects::JValue::Int(flags),
                            ],
                        )?;
                        Ok(())
                    }).is_ok();
                    std::mem::forget(activity);
                    if !ok {
                        let _ = env.exception_clear();
                        self.set_stage_error(9, "E_LOGIN_BRIDGE", "游戏请求登录，请从面板重新登录");
                    }
                }
            }
            AndroidUserEvent::OpenLogin => {
                #[cfg(target_os = "android")]
                call_kotlin_open_login(&self.android_app, false);
            }
            AndroidUserEvent::SwitchAccount => {
                #[cfg(target_os = "android")]
                call_kotlin_open_login(&self.android_app, true);
            }
            AndroidUserEvent::ShowSoftKeyboard(show) => {
                if show { self.reset_gesture_safely(); }
                #[cfg(target_os = "android")]
                call_kotlin_set_keyboard(&self.android_app, show);
                let _ = show;
            }
            AndroidUserEvent::CommitText { text, press_enter } => {
                if self.egui_kb_was_active {
                    if !text.is_empty() {
                        self.pending_egui_events.push(egui::Event::Text(text));
                    }
                    if press_enter {
                        self.pending_egui_events.push(egui::Event::Key {
                            key: egui::Key::Enter,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                    self.force_blit = true;
                    if let Some(s) = &self.surface { s.window.request_redraw(); }
                    return;
                }
                let mut evs = vec![PlayerEvent::Ime(ruffle_core::events::ImeEvent::Commit(text))];
                if press_enter {
                    let desc = KeyDescriptor {
                        physical_key: RufflePhysicalKey::Enter,
                        logical_key: LogicalKey::Named(RuffleNamedKey::Enter),
                        key_location: ruffle_core::events::KeyLocation::Standard,
                    };
                    evs.push(PlayerEvent::KeyDown { key: desc });
                    evs.push(PlayerEvent::TextInput { codepoint: '\r' });
                    evs.push(PlayerEvent::KeyUp { key: desc });
                }
                self.engine.push_events_async(evs, false, true);
            }
            AndroidUserEvent::ImePreedit(text) => {
                if self.egui_kb_was_active {
                    return;
                }
                let cursor = if text.is_empty() { None } else { Some((text.len(), text.len())) };
                self.engine.push_events_async(
                    vec![PlayerEvent::Ime(ruffle_core::events::ImeEvent::Preedit(text, cursor))],
                    false,
                    true,
                );
            }
            AndroidUserEvent::KeyControl(code) => {
                if self.egui_kb_was_active {
                    let key = match code {
                        0 => Some(egui::Key::Backspace),
                        1 => Some(egui::Key::Delete),
                        2 => Some(egui::Key::Enter),
                        _ => None,
                    };
                    if let Some(k) = key {
                        self.pending_egui_events.push(egui::Event::Key {
                            key: k,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                        self.force_blit = true;
                        if let Some(s) = &self.surface { s.window.request_redraw(); }
                    }
                    return;
                }
                let evs = match code {
                    0 => vec![PlayerEvent::TextControl { code: TextControlCode::Backspace }],
                    1 => vec![PlayerEvent::TextControl { code: TextControlCode::Delete }],
                    2 => {
                        let desc = KeyDescriptor {
                            physical_key: RufflePhysicalKey::Enter,
                            logical_key: LogicalKey::Named(RuffleNamedKey::Enter),
                            key_location: ruffle_core::events::KeyLocation::Standard,
                        };
                        vec![
                            PlayerEvent::KeyDown { key: desc },
                            PlayerEvent::TextInput { codepoint: '\r' },
                            PlayerEvent::KeyUp { key: desc },
                        ]
                    }
                    _ => Vec::new(),
                };
                self.engine.push_events_async(evs, false, true);
            }
            AndroidUserEvent::SetPaused(paused) => {
                self.paused_by_host = paused;
                if paused {
                    self.reset_gesture_safely();
                } else {
                    self.pacer.reset();
                    self.engine.reset_clock();
                }
            }
            AndroidUserEvent::SetBackground(bg) => {
                self.in_background = bg;
                if bg {
                    self.reset_gesture_safely();
                    self.engine.set_volume(0.0);
                    ruffle_core::aola_motion_interp::mark_scene_cut();
                } else {
                    let now = Instant::now();
                    self.next_render_time = now;
                    self.pacer.reset();
                    self.engine.reset_clock();
                    self.engine.set_volume(prefs::effective_volume());
                    #[cfg(target_os = "android")]
                    call_kotlin_request_refresh_rate(&self.android_app, prefs::target_fps());
                }
            }
            AndroidUserEvent::SetOverlayOccluded(occluded) => {
                self.overlay_occluded = occluded;
                if occluded {
                    self.reset_gesture_safely();
                }
            }
            AndroidUserEvent::MemoryPressure(level) => {
                self.last_memory_pressure = level;
                if level >= 15 {
                    self.release_idle_memory(true);
                } else if level >= 10 {
                    self.release_idle_memory(false);
                }
                self.sync_live_status();
            }
            AndroidUserEvent::NetworkChanged(available) => {
                let was_offline = self.network_offline;
                self.network_offline = !available;
                if !available {
                    self.panel.status_toast = "检测到网络断开，恢复后可点击「刷新重连」".into();
                } else if was_offline {
                    self.panel.status_toast = "网络已恢复连接".into();
                }
            }
            AndroidUserEvent::ThermalState(status) => {
                self.thermal_status = status;
                if status >= 3 {
                    self.panel.status_toast = format!(
                        "检测到设备{}，均衡模式已自动限制渲染帧率（游戏逻辑速度不变）",
                        panel_ui::thermal_label(status)
                    );
                }
                self.sync_live_status();
            }
            AndroidUserEvent::ProbeNetwork => self.spawn_network_probe(),
            AndroidUserEvent::QuickAction { key, value } => self.handle_quick_action(&key, &value),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _window_id: WindowId, event: WindowEvent) {
        let mut egui_handled_touch = false;
        let mut egui_flush_now = false;
        if let Some(surf) = &mut self.surface {
            let egui_overlay_active = self.panel.panel_open
                || self.panel.mod_ui.open
                || !self.first_frame_seen
                || self.entry_error.is_some()
                || self.network_offline;
            if egui_overlay_active
                || matches!(
                    event,
                    WindowEvent::Resized(_)
                        | WindowEvent::ScaleFactorChanged { .. }
                        | WindowEvent::Focused(_)
                )
            {
                let resp = surf.egui_state.on_window_event(&surf.window, &event);
                if resp.repaint && egui_overlay_active {
                    self.force_blit = true;
                    surf.window.request_redraw();
                }
                if let WindowEvent::Touch(touch) = &event
                    && egui_overlay_active
                {
                    let ppp = egui_winit::pixels_per_point(&surf.egui_ctx, &surf.window).max(1.0);
                    let pt = egui::pos2(
                        touch.location.x as f32 / ppp,
                        touch.location.y as f32 / ppp,
                    );
                    let over_egui_layer = surf.egui_ctx.layer_id_at(pt).is_some();
                    match touch.phase {
                        TouchPhase::Started => {
                            if over_egui_layer || resp.consumed || surf.egui_ctx.egui_wants_pointer_input() {
                                self.egui_captured_touch_id = Some(touch.id);
                                egui_handled_touch = true;
                                egui_flush_now = true;
                            }
                        }
                        TouchPhase::Moved => {
                            if self.egui_captured_touch_id == Some(touch.id) || resp.consumed {
                                egui_handled_touch = true;
                                self.force_blit = true;
                                surf.window.request_redraw();
                            }
                        }
                        TouchPhase::Ended | TouchPhase::Cancelled => {
                            if self.egui_captured_touch_id == Some(touch.id) || over_egui_layer || resp.consumed {
                                if self.egui_captured_touch_id == Some(touch.id) {
                                    self.egui_captured_touch_id = None;
                                }
                                egui_handled_touch = true;
                                egui_flush_now = true;
                            }
                        }
                    }
                } else if resp.consumed && !matches!(event, WindowEvent::RedrawRequested | WindowEvent::Resized(_)) {
                    return;
                }
            }
        }
        if egui_handled_touch {
            if egui_flush_now {
                // Immediately flush an egui-only frame on Touch Started & Ended so Android's
                // batched MotionEvents NEVER collapse Press+Release into a dropped click.
                self.force_blit = true;
                self.render_frame_inner(false);
            }
            return;
        }

        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Focused(false) => self.reset_gesture_safely(),
            WindowEvent::Resized(size) => self.resize(size),
            WindowEvent::RedrawRequested => { self.redraw_pending = false; self.render_frame(); }
            WindowEvent::Touch(touch) => {
                let phase = match touch.phase {
                    TouchPhase::Started => GesturePhase::Started,
                    TouchPhase::Moved => GesturePhase::Moved,
                    TouchPhase::Ended => GesturePhase::Ended,
                    TouchPhase::Cancelled => GesturePhase::Cancelled,
                };
                let scale_factor = self
                    .surface
                    .as_ref()
                    .map(|s| s.window.scale_factor())
                    .unwrap_or(2.5)
                    .max(1.0);
                let cfg = prefs::gesture_config();
                let actions = self.gesture.on_touch(
                    touch.id,
                    phase,
                    (touch.location.x, touch.location.y),
                    Instant::now(),
                    &cfg,
                    scale_factor,
                    self.movie_rect_px,
                    self.render_target_px,
                );
                self.apply_gesture_actions(actions);
            }
            WindowEvent::Ime(ime) => {
                let ev = match ime {
                    Ime::Preedit(text, cursor) => Some(PlayerEvent::Ime(ruffle_core::events::ImeEvent::Preedit(text, cursor))),
                    Ime::Commit(text) => Some(PlayerEvent::Ime(ruffle_core::events::ImeEvent::Commit(text))),
                    _ => None,
                };
                if let Some(ev) = ev {
                    self.engine.push_events_async(vec![ev], false, true);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let mut evs = Vec::new();
                match (&event.logical_key, event.state) {
                    (Key::Named(NamedKey::Backspace), ElementState::Pressed) => {
                        evs.push(PlayerEvent::TextControl { code: TextControlCode::Backspace });
                    }
                    (Key::Named(NamedKey::Delete), ElementState::Pressed) => {
                        evs.push(PlayerEvent::TextControl { code: TextControlCode::Delete });
                    }
                    (Key::Named(NamedKey::Enter), ElementState::Pressed) => {
                        let desc = KeyDescriptor { physical_key: RufflePhysicalKey::Enter, logical_key: LogicalKey::Named(RuffleNamedKey::Enter), key_location: ruffle_core::events::KeyLocation::Standard };
                        evs.push(PlayerEvent::KeyDown { key: desc });
                        evs.push(PlayerEvent::TextInput { codepoint: '\r' });
                    }
                    (Key::Named(NamedKey::Enter), ElementState::Released) => {
                        let desc = KeyDescriptor { physical_key: RufflePhysicalKey::Enter, logical_key: LogicalKey::Named(RuffleNamedKey::Enter), key_location: ruffle_core::events::KeyLocation::Standard };
                        evs.push(PlayerEvent::KeyUp { key: desc });
                    }
                    (_, ElementState::Pressed) => if let Some(text) = event.text {
                        for ch in text.chars() {
                            if !ch.is_control() { evs.push(PlayerEvent::TextInput { codepoint: ch }); }
                        }
                    },
                    _ => {}
                }
                self.engine.push_events_async(evs, false, true);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.engine.poll_tasks_async();
        self.poll_async_workers();

        if self.suspended || self.in_background || self.surface.is_none() {
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }
        let now = Instant::now();
        let next_wait = self.engine.next_frame_wait();
        if self.engine.has_player() && now.saturating_duration_since(self.last_logic_tick_req) >= next_wait {
            self.last_logic_tick_req = now;
            self.engine.advance_logic_async(self.paused_by_host, prefs::speed_multiplier());
        }

        // Choreographer VsyncTick is the primary mobile present clock; about_to_wait only keeps
        // a reliable fallback timer for logic ticks or when Choreographer is inactive.
        let fallback_next = now + next_wait.min(Duration::from_millis(25));
        let needs_logic_render = self.engine.needs_render()
            || self.entry_error.is_some()
            || !self.first_frame_seen;
        if needs_logic_render && !self.redraw_pending && now >= self.next_render_time {
            self.movie_render_due = true;
            self.redraw_pending = true;
            if let Some(s) = &self.surface { s.window.request_redraw(); }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(fallback_next));
    }
}

#[cfg(target_os = "android")]
fn init_android_tls_verifier(app: &AndroidApp) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let vm_ptr = app.vm_as_ptr() as *mut jni::sys::JavaVM;
    let act_ptr = app.activity_as_ptr() as jni::sys::jobject;
    if vm_ptr.is_null() || act_ptr.is_null() {
        append_engine_trace("tls_verifier_err=null_vm_or_activity");
        return;
    }
    let app_ctx_global = match unsafe { jni::JavaVM::from_raw(vm_ptr) } {
        Ok(vm21) => match vm21.attach_current_thread() {
            Ok(mut env21) => {
                let act = unsafe { jni::objects::JObject::from_raw(act_ptr) };
                let res = env21
                    .call_method(&act, "getApplicationContext", "()Landroid/content/Context;", &[])
                    .and_then(|v| v.l())
                    .and_then(|ctx| env21.new_global_ref(ctx));
                std::mem::forget(act);
                res
            }
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    };
    let app_ctx_global = match app_ctx_global {
        Ok(g) => g,
        Err(e) => {
            append_engine_trace(&format!("tls_verifier_ctx_err={e}"));
            return;
        }
    };

    let vm22 = unsafe { jni22::JavaVM::from_raw(vm_ptr as *mut jni22::sys::JavaVM) };
    let res: Result<(), jni22::errors::Error> = vm22.attach_current_thread(|env22| {
        let borrowed = unsafe {
            jni22::objects::JObject::from_raw(env22, app_ctx_global.as_raw() as jni22::sys::jobject)
        };
        let local_ctx = env22.new_local_ref(&borrowed);
        std::mem::forget(borrowed);
        let local_ctx = local_ctx?;
        rustls_platform_verifier::android::init_with_env(env22, local_ctx)
    });
    drop(app_ctx_global);
    match res {
        Ok(()) => append_engine_trace("tls_verifier_ok"),
        Err(e) => append_engine_trace(&format!("tls_verifier_err={e}")),
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("XingQiAndroid"),
    );

    if let Some(dir) = app.internal_data_path() {
        unsafe {
            std::env::set_var("AOLA_ANDROID_DATA_DIR", &dir);
            std::env::set_var("LOCALAPPDATA", &dir);
            // Match Windows memory governance flags for stable 2h+ mobile sessions.
            std::env::set_var("AOLA_GC_EARLIER", "1");
            std::env::set_var("AOLA_IDLE_TEXTURE_EXPIRY", "1");
            std::env::set_var("AOLA_DISPLAY_CACHE", "1");
        }
    }
    reset_engine_trace("android_main_start");
    crash_guard::install(&prefs::data_dir().join("last_engine_trace.txt"));
    std::panic::set_hook(Box::new(|info| {
        append_engine_trace(&format!("PANIC: {info}"));
    }));
    init_android_tls_verifier(&app);
    append_engine_trace("engine_pthread_8mb_ready");
    // Enforce 512 MB LRU disk cache quota asynchronously at startup (zero startup latency).
    let _ = std::thread::Builder::new()
        .name("xingqi-cache-lru".into())
        .spawn(|| {
            let _ = mem_gov::enforce_disk_cache_quota(mem_gov::MAX_DISK_CACHE_BYTES);
        });

    use winit::platform::android::EventLoopBuilderExtAndroid;
    let event_loop = EventLoop::<AndroidUserEvent>::with_user_event()
        .with_android_app(app.clone())
        .build()
        .expect("Failed to build Android winit EventLoop");
    let proxy = event_loop.create_proxy();
    let mut handler = AndroidRuffleApp::new(app, proxy);
    let _ = event_loop.run_app(&mut handler);
}
