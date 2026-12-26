//! Unified mobile touch gesture state machine for XingQi Android.
//!
//! Pure, deterministic, host-testable state machine supporting:
//! - Three independent modes: Direct Touch, Virtual Cursor (Trackpad), and Smart Hybrid
//! - Zero accidental clicks during two-finger pinch/scroll/pan (PendingTap defers MouseDown;
//!   already-started drags cancel off-stage before MouseUp so Flash never triggers CLICK)
//! - Content-anchored pinch zoom (1.0x..4.0x) and DPI-normalized two-finger scroll with inertia
//! - Single-finger long-press Hover (skill/buff tooltips without firing skills)
//! - GPU Magnifier Loupe state (pure observe mode or release-to-confirm)
//! - Multi-touch safety (3rd finger, out-of-order lifts, cancel/background/mode-switch cleanup)

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchMode {
    Direct = 0,
    VirtualCursor = 1,
    SmartHybrid = 2,
}

impl TouchMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::VirtualCursor,
            2 => Self::SmartHybrid,
            _ => Self::Direct,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Direct => "直触模式",
            Self::VirtualCursor => "虚拟鼠标",
            Self::SmartHybrid => "智能混合",
        }
    }

    #[allow(dead_code)]
    pub fn short_pill(self) -> &'static str {
        match self {
            Self::Direct => "直触",
            Self::VirtualCursor => "鼠标",
            Self::SmartHybrid => "混合",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GesturePhase {
    Started,
    Moved,
    Ended,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GestureState {
    Idle,
    PendingTap,
    DirectDrag,
    LongPressHover,
    Magnifier,
    CursorMove,
    CursorDrag,
    TwoFingerPending,
    TwoFingerScroll,
    PinchZoom,
    ViewPan,
    Cancelled,
}

#[derive(Clone, Debug)]
pub struct GestureConfig {
    pub mode: TouchMode,
    pub tap_slop_dp: f32,
    pub hover_enabled: bool,
    pub hover_delay_ms: u32,
    pub hover_sticky: bool,
    pub magnifier_enabled: bool,
    pub magnifier_zoom: f32,
    pub magnifier_size_dp: f32,
    pub magnifier_circle: bool,
    pub magnifier_observe_only: bool,
    pub cursor_sensitivity: f32,
    pub cursor_accel_enabled: bool,
    pub cursor_accel_strength: f32,
    pub cursor_auto_pan: bool,
    pub max_zoom: f32,
    pub scroll_sensitivity: f32,
    pub scroll_invert: bool,
    pub scroll_inertia: bool,
}

impl Default for GestureConfig {
    fn default() -> Self {
        Self {
            mode: TouchMode::Direct,
            tap_slop_dp: 14.0,
            hover_enabled: true,
            hover_delay_ms: 350,
            hover_sticky: false,
            magnifier_enabled: true,
            magnifier_zoom: 2.0,
            magnifier_size_dp: 132.0,
            magnifier_circle: true,
            magnifier_observe_only: false,
            cursor_sensitivity: 1.35,
            cursor_accel_enabled: true,
            cursor_accel_strength: 0.45,
            cursor_auto_pan: true,
            max_zoom: 3.0,
            scroll_sensitivity: 1.2,
            scroll_invert: false,
            scroll_inertia: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewTransform {
    pub zoom: f32,
    pub center_uv: [f32; 2],
}

impl Default for ViewTransform {
    fn default() -> Self {
        Self { zoom: 1.0, center_uv: [0.5, 0.5] }
    }
}

impl ViewTransform {
    pub fn reset(&mut self) {
        self.zoom = 1.0;
        self.center_uv = [0.5, 0.5];
    }

    pub fn clamp(&mut self, max_zoom: f32) {
        let z = self.zoom.clamp(1.0, max_zoom.clamp(1.5, 4.0));
        self.zoom = z;
        if z <= 1.01 {
            self.zoom = 1.0;
            self.center_uv = [0.5, 0.5];
            return;
        }
        let half = 0.5 / z;
        self.center_uv[0] = self.center_uv[0].clamp(half, 1.0 - half);
        self.center_uv[1] = self.center_uv[1].clamp(half, 1.0 - half);
    }

    pub fn uv_rect(&self) -> [f32; 4] {
        let z = self.zoom.clamp(1.0, 4.0);
        let half = 0.5 / z;
        let cx = self.center_uv[0].clamp(half, 1.0 - half);
        let cy = self.center_uv[1].clamp(half, 1.0 - half);
        [cx - half, cy - half, cx + half, cy + half]
    }

    /// Maps screen physical pixel `(sx, sy)` into normalized movie texture UV `[0..1, 0..1]`.
    pub fn screen_to_movie_uv(&self, sx: f64, sy: f64, movie_rect_px: [f32; 4]) -> Option<[f32; 2]> {
        let [left, top, draw_w, draw_h] = movie_rect_px;
        let rx = sx as f32 - left;
        let ry = sy as f32 - top;
        if rx < 0.0 || ry < 0.0 || rx > draw_w || ry > draw_h {
            return None;
        }
        let [u0, v0, u1, v1] = self.uv_rect();
        let u = u0 + (rx / draw_w.max(1.0)) * (u1 - u0);
        let v = v0 + (ry / draw_h.max(1.0)) * (v1 - v0);
        Some([u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)])
    }

    /// Maps screen physical pixel `(sx, sy)` into Flash stage coordinates `(x, y)` in `[0..tw, 0..th]`.
    pub fn screen_to_movie_px(
        &self,
        sx: f64,
        sy: f64,
        movie_rect_px: [f32; 4],
        render_target_px: (u32, u32),
    ) -> Option<(f64, f64)> {
        let [u, v] = self.screen_to_movie_uv(sx, sy, movie_rect_px)?;
        Some((
            f64::from(u) * f64::from(render_target_px.0.max(1)),
            f64::from(v) * f64::from(render_target_px.1.max(1)),
        ))
    }

    /// Zooms to `new_zoom` while keeping `anchor_movie_uv` fixed at screen relative `(rel_x, rel_y)`.
    pub fn zoom_around_anchor(
        &mut self,
        anchor_movie_uv: [f32; 2],
        anchor_screen_px: (f64, f64),
        movie_rect_px: [f32; 4],
        new_zoom: f32,
        max_zoom: f32,
    ) {
        let [left, top, draw_w, draw_h] = movie_rect_px;
        let rel_x = ((anchor_screen_px.0 as f32 - left) / draw_w.max(1.0)).clamp(0.0, 1.0);
        let rel_y = ((anchor_screen_px.1 as f32 - top) / draw_h.max(1.0)).clamp(0.0, 1.0);
        let z = new_zoom.clamp(1.0, max_zoom.clamp(1.5, 4.0));
        self.zoom = z;
        let span = 1.0 / z;
        let new_u0 = anchor_movie_uv[0] - rel_x * span;
        let new_v0 = anchor_movie_uv[1] - rel_y * span;
        self.center_uv = [new_u0 + span * 0.5, new_v0 + span * 0.5];
        self.clamp(max_zoom);
    }

    pub fn pan_by_screen_delta(&mut self, dx_px: f64, dy_px: f64, movie_rect_px: [f32; 4], max_zoom: f32) {
        if self.zoom <= 1.01 {
            return;
        }
        let [_, _, draw_w, draw_h] = movie_rect_px;
        let du = (dx_px as f32) / (draw_w.max(1.0) * self.zoom);
        let dv = (dy_px as f32) / (draw_h.max(1.0) * self.zoom);
        self.center_uv[0] -= du;
        self.center_uv[1] -= dv;
        self.clamp(max_zoom);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoupeState {
    pub active: bool,
    pub target_uv: [f32; 2],
    pub finger_px: [f32; 2],
    pub zoom: f32,
    pub size_px: f32,
    pub circle: bool,
    pub observe_only: bool,
}

impl Default for LoupeState {
    fn default() -> Self {
        Self {
            active: false,
            target_uv: [0.5, 0.5],
            finger_px: [0.0, 0.0],
            zoom: 2.0,
            size_px: 320.0,
            circle: true,
            observe_only: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum GestureAction {
    MouseMove(f64, f64),
    MouseDown(f64, f64),
    MouseUp(f64, f64),
    /// Moves pointer off-stage (-9999, -9999) then releases LMB so Flash NEVER triggers CLICK.
    MouseCancelDrag,
    MouseWheel(f64),
    TapRipple([f32; 2]),
    QueryIme,
    RedrawOverlay,
    Toast(&'static str),
}

#[derive(Clone, Copy, Debug)]
struct PointerRec {
    start_px: (f64, f64),
    cur_px: (f64, f64),
    prev_px: (f64, f64),
    last_time: Instant,
}

pub struct TouchGestureMachine {
    pub state: GestureState,
    pub view: ViewTransform,
    pub cursor_uv: [f32; 2],
    pub loupe: LoupeState,
    pub hover_active: bool,
    pub hold_lmb_external: bool,

    pointers: BTreeMap<u64, PointerRec>,
    primary_id: Option<u64>,
    down_time: Option<Instant>,
    down_uv: Option<[f32; 2]>,
    mouse_down_sent: bool,

    // Cursor double-tap-to-drag tracking
    cursor_last_tap: Option<Instant>,

    // Two-finger disambiguation & anchor zoom
    two_finger_start_time: Option<Instant>,
    two_finger_start_dist: f64,
    two_finger_start_mid: (f64, f64),
    two_finger_prev_mid: (f64, f64),
    two_finger_anchor_uv: [f32; 2],
    two_finger_start_zoom: f32,
    two_finger_moved: bool,
    two_finger_tap_candidate: bool,
    last_two_finger_tap: Option<Instant>,

    // Smooth scroll inertia
    scroll_velocity: f64,
    last_inertia_tick: Option<Instant>,

    // Sticky hover / one-shot manual loupe overrides from Quick Action Buttons
    manual_hover_mode: bool,
    manual_loupe_mode: bool,
}

impl Default for TouchGestureMachine {
    fn default() -> Self {
        Self {
            state: GestureState::Idle,
            view: ViewTransform::default(),
            cursor_uv: [0.5, 0.5],
            loupe: LoupeState::default(),
            hover_active: false,
            hold_lmb_external: false,
            pointers: BTreeMap::new(),
            primary_id: None,
            down_time: None,
            down_uv: None,
            mouse_down_sent: false,
            cursor_last_tap: None,
            two_finger_start_time: None,
            two_finger_start_dist: 1.0,
            two_finger_start_mid: (0.0, 0.0),
            two_finger_prev_mid: (0.0, 0.0),
            two_finger_anchor_uv: [0.5, 0.5],
            two_finger_start_zoom: 1.0,
            two_finger_moved: false,
            two_finger_tap_candidate: false,
            last_two_finger_tap: None,
            scroll_velocity: 0.0,
            last_inertia_tick: None,
            manual_hover_mode: false,
            manual_loupe_mode: false,
        }
    }
}

impl TouchGestureMachine {
    #[allow(dead_code)]
    pub fn has_active_mouse_down(&self) -> bool {
        self.mouse_down_sent || self.hold_lmb_external
    }

    pub fn set_manual_hover(&mut self, on: bool) {
        self.manual_hover_mode = on;
        if !on {
            self.hover_active = false;
        }
    }

    pub fn set_manual_loupe(&mut self, on: bool) {
        self.manual_loupe_mode = on;
        if !on {
            self.loupe.active = false;
        }
    }

    pub fn cursor_stage_px(&self, render_target_px: (u32, u32)) -> (f64, f64) {
        (
            f64::from(self.cursor_uv[0]) * f64::from(render_target_px.0.max(1)),
            f64::from(self.cursor_uv[1]) * f64::from(render_target_px.1.max(1)),
        )
    }

    /// Safely aborts any in-flight gesture (on background, focus loss, keyboard popup, mode switch).
    pub fn reset_all(&mut self) -> Vec<GestureAction> {
        let mut out = Vec::new();
        if self.mouse_down_sent || self.hold_lmb_external {
            self.mouse_down_sent = false;
            self.hold_lmb_external = false;
            out.push(GestureAction::MouseCancelDrag);
        }
        self.pointers.clear();
        self.primary_id = None;
        self.down_time = None;
        self.down_uv = None;
        self.two_finger_start_time = None;
        self.two_finger_tap_candidate = false;
        self.scroll_velocity = 0.0;
        self.last_inertia_tick = None;
        self.hover_active = false;
        if self.loupe.active {
            self.loupe.active = false;
            out.push(GestureAction::RedrawOverlay);
        }
        self.state = GestureState::Idle;
        out
    }

    /// Periodic tick (called from frame loop / VSync) to handle:
    /// 1) Single-finger long-press -> Hover / Magnifier transition
    /// 2) Two-finger scroll inertia decay
    pub fn tick(
        &mut self,
        now: Instant,
        cfg: &GestureConfig,
        scale_factor: f64,
        movie_rect_px: [f32; 4],
        render_target_px: (u32, u32),
    ) -> Vec<GestureAction> {
        let mut out = Vec::new();

        // 1) Long-press hover / magnifier timer
        if self.state == GestureState::PendingTap
            && let (Some(down_t), Some(pid)) = (self.down_time, self.primary_id)
            && let Some(rec) = self.pointers.get(&pid)
        {
            let delay = Duration::from_millis(u64::from(cfg.hover_delay_ms.clamp(180, 900)));
            if now.saturating_duration_since(down_t) >= delay {
                let want_loupe = self.manual_loupe_mode
                    || (cfg.magnifier_enabled && cfg.mode == TouchMode::SmartHybrid);
                let want_hover = self.manual_hover_mode || cfg.hover_enabled;

                if want_loupe {
                    if let Some(uv) = self.view.screen_to_movie_uv(rec.cur_px.0, rec.cur_px.1, movie_rect_px) {
                        self.state = GestureState::Magnifier;
                        self.hover_active = true;
                        self.loupe = LoupeState {
                            active: true,
                            target_uv: uv,
                            finger_px: [rec.cur_px.0 as f32, rec.cur_px.1 as f32],
                            zoom: cfg.magnifier_zoom.clamp(1.5, 3.0),
                            size_px: cfg.magnifier_size_dp.clamp(90.0, 200.0) * scale_factor.max(1.0) as f32,
                            circle: cfg.magnifier_circle,
                            observe_only: cfg.magnifier_observe_only || self.manual_hover_mode,
                        };
                        let (mx, my) = (
                            f64::from(uv[0]) * f64::from(render_target_px.0.max(1)),
                            f64::from(uv[1]) * f64::from(render_target_px.1.max(1)),
                        );
                        out.push(GestureAction::MouseMove(mx, my));
                        out.push(GestureAction::RedrawOverlay);
                    }
                } else if want_hover {
                    if let Some((mx, my)) =
                        self.view.screen_to_movie_px(rec.cur_px.0, rec.cur_px.1, movie_rect_px, render_target_px)
                    {
                        self.state = GestureState::LongPressHover;
                        self.hover_active = true;
                        out.push(GestureAction::MouseMove(mx, my));
                        out.push(GestureAction::RedrawOverlay);
                    }
                }
            }
        }

        // 2) Smooth two-finger scroll inertia (only when idle & no pointers down)
        if cfg.scroll_inertia && self.pointers.is_empty() && self.scroll_velocity.abs() > 0.35 {
            let dt = self
                .last_inertia_tick
                .map(|t| now.saturating_duration_since(t).as_secs_f64().clamp(0.001, 0.05))
                .unwrap_or(0.016);
            self.last_inertia_tick = Some(now);
            let step = self.scroll_velocity * dt * 60.0;
            if step.abs() >= 0.4 {
                out.push(GestureAction::MouseWheel(step));
            }
            // Exponential damping (~0.88 per 16ms frame)
            let decay = 0.88_f64.powf(dt / 0.016);
            self.scroll_velocity *= decay;
            if self.scroll_velocity.abs() <= 0.35 {
                self.scroll_velocity = 0.0;
                self.last_inertia_tick = None;
            }
        }

        out
    }

    /// Main entry point for every Android touch pointer event.
    #[allow(clippy::too_many_arguments)]
    pub fn on_touch(
        &mut self,
        id: u64,
        phase: GesturePhase,
        px: (f64, f64),
        now: Instant,
        cfg: &GestureConfig,
        scale_factor: f64,
        movie_rect_px: [f32; 4],
        render_target_px: (u32, u32),
    ) -> Vec<GestureAction> {
        let mut out = Vec::new();
        let sf = scale_factor.max(1.0);
        let slop_px = f64::from(cfg.tap_slop_dp.clamp(6.0, 28.0)) * sf;

        match phase {
            GesturePhase::Started => {
                // Any new finger stops scroll inertia immediately.
                self.scroll_velocity = 0.0;
                self.last_inertia_tick = None;

                self.pointers.insert(
                    id,
                    PointerRec { start_px: px, cur_px: px, prev_px: px, last_time: now },
                );

                match self.pointers.len() {
                    1 => {
                        self.primary_id = Some(id);
                        self.down_time = Some(now);
                        self.down_uv = self.view.screen_to_movie_uv(px.0, px.1, movie_rect_px);

                        if cfg.mode == TouchMode::VirtualCursor {
                            let is_double_tap = self
                                .cursor_last_tap
                                .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(280));
                            if is_double_tap {
                                self.state = GestureState::CursorDrag;
                                let (cx, cy) = self.cursor_stage_px(render_target_px);
                                self.mouse_down_sent = true;
                                out.push(GestureAction::MouseMove(cx, cy));
                                out.push(GestureAction::MouseDown(cx, cy));
                            } else {
                                self.state = GestureState::CursorMove;
                            }
                        } else if self.manual_loupe_mode {
                            if let Some(uv) = self.down_uv {
                                self.state = GestureState::Magnifier;
                                self.loupe = LoupeState {
                                    active: true,
                                    target_uv: uv,
                                    finger_px: [px.0 as f32, px.1 as f32],
                                    zoom: cfg.magnifier_zoom.clamp(1.5, 3.0),
                                    size_px: cfg.magnifier_size_dp.clamp(90.0, 200.0) * sf as f32,
                                    circle: cfg.magnifier_circle,
                                    observe_only: cfg.magnifier_observe_only,
                                };
                                let (mx, my) = (
                                    f64::from(uv[0]) * f64::from(render_target_px.0.max(1)),
                                    f64::from(uv[1]) * f64::from(render_target_px.1.max(1)),
                                );
                                out.push(GestureAction::MouseMove(mx, my));
                                out.push(GestureAction::RedrawOverlay);
                            } else {
                                self.state = GestureState::PendingTap;
                            }
                        } else if self.manual_hover_mode {
                            self.state = GestureState::LongPressHover;
                            self.hover_active = true;
                            if let Some((mx, my)) =
                                self.view.screen_to_movie_px(px.0, px.1, movie_rect_px, render_target_px)
                            {
                                out.push(GestureAction::MouseMove(mx, my));
                            }
                            out.push(GestureAction::RedrawOverlay);
                        } else {
                            // Direct & SmartHybrid: enter PendingTap WITHOUT sending MouseDown yet!
                            // This completely prevents accidental clicks when a 2nd finger joins for zoom/scroll.
                            self.state = GestureState::PendingTap;
                        }
                    }
                    2 => {
                        // A second finger joined: cancel any single-finger drag cleanly off-stage!
                        if self.mouse_down_sent {
                            self.mouse_down_sent = false;
                            out.push(GestureAction::MouseCancelDrag);
                        }
                        if self.loupe.active {
                            self.loupe.active = false;
                            out.push(GestureAction::RedrawOverlay);
                        }
                        self.hover_active = false;
                        self.enter_two_finger(now, movie_rect_px);
                    }
                    _ => {
                        // 3rd+ finger: safely enter Cancelled lockout until all fingers lift.
                        if self.mouse_down_sent {
                            self.mouse_down_sent = false;
                            out.push(GestureAction::MouseCancelDrag);
                        }
                        if self.loupe.active {
                            self.loupe.active = false;
                            out.push(GestureAction::RedrawOverlay);
                        }
                        self.state = GestureState::Cancelled;
                    }
                }
            }

            GesturePhase::Moved => {
                let (prev_px, start_px, dt_s) = {
                    let Some(rec) = self.pointers.get_mut(&id) else {
                        return out;
                    };
                    let prev = rec.cur_px;
                    let start = rec.start_px;
                    let dt = now
                        .saturating_duration_since(rec.last_time)
                        .as_secs_f64()
                        .clamp(0.001, 0.1);
                    rec.prev_px = prev;
                    rec.cur_px = px;
                    rec.last_time = now;
                    (prev, start, dt)
                };

                match self.state {
                    GestureState::PendingTap => {
                        if self.primary_id == Some(id) {
                            let dist = (px.0 - start_px.0).hypot(px.1 - start_px.1);
                            if dist > slop_px {
                                // Transition cleanly into DirectDrag: press at original down point, then move.
                                self.state = GestureState::DirectDrag;
                                if let Some(duv) = self.down_uv {
                                    let dx = f64::from(duv[0]) * f64::from(render_target_px.0.max(1));
                                    let dy = f64::from(duv[1]) * f64::from(render_target_px.1.max(1));
                                    self.mouse_down_sent = true;
                                    out.push(GestureAction::MouseMove(dx, dy));
                                    out.push(GestureAction::MouseDown(dx, dy));
                                }
                                if let Some((mx, my)) =
                                    self.view.screen_to_movie_px(px.0, px.1, movie_rect_px, render_target_px)
                                {
                                    out.push(GestureAction::MouseMove(mx, my));
                                }
                            }
                        }
                    }

                    GestureState::DirectDrag => {
                        if self.primary_id == Some(id)
                            && let Some((mx, my)) =
                                self.view.screen_to_movie_px(px.0, px.1, movie_rect_px, render_target_px)
                        {
                            out.push(GestureAction::MouseMove(mx, my));
                        }
                    }

                    GestureState::LongPressHover => {
                        if self.primary_id == Some(id) {
                            let dist = (px.0 - start_px.0).hypot(px.1 - start_px.1);
                            // In SmartHybrid or when magnifier is enabled, slight move after long press opens loupe.
                            if cfg.magnifier_enabled && !self.manual_hover_mode && dist > 6.0 * sf {
                                if let Some(uv) = self.view.screen_to_movie_uv(px.0, px.1, movie_rect_px) {
                                    self.state = GestureState::Magnifier;
                                    self.loupe = LoupeState {
                                        active: true,
                                        target_uv: uv,
                                        finger_px: [px.0 as f32, px.1 as f32],
                                        zoom: cfg.magnifier_zoom.clamp(1.5, 3.0),
                                        size_px: cfg.magnifier_size_dp.clamp(90.0, 200.0) * sf as f32,
                                        circle: cfg.magnifier_circle,
                                        observe_only: cfg.magnifier_observe_only,
                                    };
                                    let (mx, my) = (
                                        f64::from(uv[0]) * f64::from(render_target_px.0.max(1)),
                                        f64::from(uv[1]) * f64::from(render_target_px.1.max(1)),
                                    );
                                    out.push(GestureAction::MouseMove(mx, my));
                                    out.push(GestureAction::RedrawOverlay);
                                }
                            } else if let Some((mx, my)) =
                                self.view.screen_to_movie_px(px.0, px.1, movie_rect_px, render_target_px)
                            {
                                out.push(GestureAction::MouseMove(mx, my));
                            }
                        }
                    }

                    GestureState::Magnifier => {
                        if self.primary_id == Some(id)
                            && let Some(uv) = self.view.screen_to_movie_uv(px.0, px.1, movie_rect_px)
                        {
                            self.loupe.target_uv = uv;
                            self.loupe.finger_px = [px.0 as f32, px.1 as f32];
                            let (mx, my) = (
                                f64::from(uv[0]) * f64::from(render_target_px.0.max(1)),
                                f64::from(uv[1]) * f64::from(render_target_px.1.max(1)),
                            );
                            out.push(GestureAction::MouseMove(mx, my));
                            out.push(GestureAction::RedrawOverlay);
                        }
                    }

                    GestureState::CursorMove | GestureState::CursorDrag => {
                        if self.primary_id == Some(id) {
                            let dx_px = px.0 - prev_px.0;
                            let dy_px = px.1 - prev_px.1;
                            let speed_dp_s = (dx_px.hypot(dy_px) / sf) / dt_s;
                            let gain = if cfg.cursor_accel_enabled {
                                // Smooth precision curve: low speed stays 0.72x..1.0x for tiny buttons;
                                // fast flick scales smoothly up to (1.0 + strength * 1.4).
                                let s = f64::from(cfg.cursor_accel_strength.clamp(0.0, 1.2));
                                if speed_dp_s < 120.0 {
                                    0.78 + 0.22 * (speed_dp_s / 120.0)
                                } else {
                                    let extra = ((speed_dp_s - 120.0) / 450.0).min(1.4);
                                    1.0 + extra * s
                                }
                            } else {
                                1.0
                            };
                            let [_, _, draw_w, draw_h] = movie_rect_px;
                            let sens = f64::from(cfg.cursor_sensitivity.clamp(0.5, 3.0))
                                * gain
                                / f64::from(self.view.zoom.max(1.0));
                            let du = (dx_px / f64::from(draw_w.max(1.0))) * sens;
                            let dv = (dy_px / f64::from(draw_h.max(1.0))) * sens;
                            self.cursor_uv[0] = (self.cursor_uv[0] + du as f32).clamp(0.0, 1.0);
                            self.cursor_uv[1] = (self.cursor_uv[1] + dv as f32).clamp(0.0, 1.0);

                            // Auto-pan zoomed viewport when cursor approaches edges of visible UV box.
                            if cfg.cursor_auto_pan && self.view.zoom > 1.02 {
                                let [u0, v0, u1, v1] = self.view.uv_rect();
                                let span_u = (u1 - u0).max(0.01);
                                let span_v = (v1 - v0).max(0.01);
                                let margin_u = span_u * 0.08;
                                let margin_v = span_v * 0.08;
                                if self.cursor_uv[0] < u0 + margin_u {
                                    self.view.center_uv[0] -= (u0 + margin_u - self.cursor_uv[0]) * 0.6;
                                } else if self.cursor_uv[0] > u1 - margin_u {
                                    self.view.center_uv[0] += (self.cursor_uv[0] - (u1 - margin_u)) * 0.6;
                                }
                                if self.cursor_uv[1] < v0 + margin_v {
                                    self.view.center_uv[1] -= (v0 + margin_v - self.cursor_uv[1]) * 0.6;
                                } else if self.cursor_uv[1] > v1 - margin_v {
                                    self.view.center_uv[1] += (self.cursor_uv[1] - (v1 - margin_v)) * 0.6;
                                }
                                self.view.clamp(cfg.max_zoom);
                            }

                            let (cx, cy) = self.cursor_stage_px(render_target_px);
                            out.push(GestureAction::MouseMove(cx, cy));
                            out.push(GestureAction::RedrawOverlay);
                        }
                    }

                    GestureState::TwoFingerPending
                    | GestureState::TwoFingerScroll
                    | GestureState::PinchZoom
                    | GestureState::ViewPan => {
                        if self.pointers.len() == 2 {
                            let mut it = self.pointers.values();
                            if let (Some(a), Some(b)) = (it.next(), it.next()) {
                                let dist = (b.cur_px.0 - a.cur_px.0).hypot(b.cur_px.1 - a.cur_px.1).max(1.0);
                                let mid = ((a.cur_px.0 + b.cur_px.0) * 0.5, (a.cur_px.1 + b.cur_px.1) * 0.5);
                                let d_dist_dp = (dist - self.two_finger_start_dist).abs() / sf;
                                let d_mid_dp = (mid.0 - self.two_finger_start_mid.0)
                                    .hypot(mid.1 - self.two_finger_start_mid.1)
                                    / sf;

                                if d_dist_dp > 6.0 || d_mid_dp > 6.0 {
                                    self.two_finger_moved = true;
                                    self.two_finger_tap_candidate = false;
                                }

                                if self.state == GestureState::TwoFingerPending {
                                    let held_ms = self
                                        .two_finger_start_time
                                        .map(|t| now.saturating_duration_since(t).as_millis())
                                        .unwrap_or(0);
                                    let va = ((a.cur_px.0 - a.start_px.0) / sf, (a.cur_px.1 - a.start_px.1) / sf);
                                    let vb = ((b.cur_px.0 - b.start_px.0) / sf, (b.cur_px.1 - b.start_px.1) / sf);
                                    let len_a = va.0.hypot(va.1);
                                    let len_b = vb.0.hypot(vb.1);
                                    // Wait for both fingers to have reported movement before locking,
                                    // unless spread/slide is already huge (> 24dp). This prevents winit's
                                    // sequential per-pointer Move loop from mistaking a fast parallel swipe for a pinch!
                                    let both_moved = len_a >= 3.0 && len_b >= 3.0;
                                    let dot = va.0 * vb.0 + va.1 * vb.1;
                                    let parallel_same_dir = both_moved && dot > 0.45 * len_a * len_b;

                                    if both_moved && !parallel_same_dir && d_dist_dp >= 12.0 && d_dist_dp >= d_mid_dp * 0.65 {
                                        self.state = GestureState::PinchZoom;
                                    } else if (both_moved || d_mid_dp >= 24.0) && d_mid_dp >= 10.0 && (parallel_same_dir || d_dist_dp < 12.0) {
                                        if self.view.zoom > 1.02 && held_ms >= 220 && d_dist_dp < 10.0 {
                                            self.state = GestureState::ViewPan;
                                        } else {
                                            self.state = GestureState::TwoFingerScroll;
                                        }
                                    }
                                }

                                match self.state {
                                    GestureState::PinchZoom => {
                                        let ratio = (dist / self.two_finger_start_dist.max(1.0)) as f32;
                                        let target_zoom = self.two_finger_start_zoom * ratio;
                                        self.view.zoom_around_anchor(
                                            self.two_finger_anchor_uv,
                                            mid,
                                            movie_rect_px,
                                            target_zoom,
                                            cfg.max_zoom,
                                        );
                                        out.push(GestureAction::RedrawOverlay);
                                    }
                                    GestureState::ViewPan => {
                                        let dx = mid.0 - self.two_finger_prev_mid.0;
                                        let dy = mid.1 - self.two_finger_prev_mid.1;
                                        self.view.pan_by_screen_delta(dx, dy, movie_rect_px, cfg.max_zoom);
                                        out.push(GestureAction::RedrawOverlay);
                                    }
                                    GestureState::TwoFingerScroll => {
                                        let dy_dp = (mid.1 - self.two_finger_prev_mid.1) / sf;
                                        if dy_dp.abs() >= 0.4 {
                                            let sign = if cfg.scroll_invert { -1.0 } else { 1.0 };
                                            let wheel_px = dy_dp * 2.4 * f64::from(cfg.scroll_sensitivity.clamp(0.4, 3.0)) * sign;
                                            out.push(GestureAction::MouseWheel(wheel_px));
                                            self.scroll_velocity = wheel_px;
                                            self.last_inertia_tick = Some(now);
                                        }
                                    }
                                    _ => {}
                                }
                                self.two_finger_prev_mid = mid;
                            }
                        }
                    }

                    GestureState::Idle | GestureState::Cancelled => {}
                }
            }

            GesturePhase::Ended => {
                let removed = self.pointers.remove(&id);

                match self.state {
                    GestureState::PendingTap if self.primary_id == Some(id) => {
                        // Instant crisp tap with ZERO double-tap wait delay!
                        let tap_uv = self
                            .down_uv
                            .or_else(|| self.view.screen_to_movie_uv(px.0, px.1, movie_rect_px));
                        if let Some(uv) = tap_uv {
                            let mx = f64::from(uv[0]) * f64::from(render_target_px.0.max(1));
                            let my = f64::from(uv[1]) * f64::from(render_target_px.1.max(1));
                            out.push(GestureAction::TapRipple(uv));
                            out.push(GestureAction::MouseMove(mx, my));
                            out.push(GestureAction::MouseDown(mx, my));
                            out.push(GestureAction::MouseUp(mx, my));
                            out.push(GestureAction::QueryIme);
                            out.push(GestureAction::RedrawOverlay);
                        }
                        self.state = GestureState::Idle;
                        self.primary_id = None;
                        self.down_time = None;
                        self.down_uv = None;
                    }

                    GestureState::DirectDrag if self.primary_id == Some(id) => {
                        if self.mouse_down_sent {
                            self.mouse_down_sent = false;
                            let release_pt = self
                                .view
                                .screen_to_movie_px(px.0, px.1, movie_rect_px, render_target_px)
                                .or_else(|| {
                                    self.down_uv.map(|uv| {
                                        (
                                            f64::from(uv[0]) * f64::from(render_target_px.0.max(1)),
                                            f64::from(uv[1]) * f64::from(render_target_px.1.max(1)),
                                        )
                                    })
                                });
                            if let Some((mx, my)) = release_pt {
                                out.push(GestureAction::MouseMove(mx, my));
                                out.push(GestureAction::MouseUp(mx, my));
                                out.push(GestureAction::QueryIme);
                            } else {
                                out.push(GestureAction::MouseCancelDrag);
                            }
                        }
                        self.state = GestureState::Idle;
                        self.primary_id = None;
                        self.down_time = None;
                        self.down_uv = None;
                    }

                    GestureState::LongPressHover if self.primary_id == Some(id) => {
                        // NEVER click when releasing from hover (reading skill tooltips must not cast skills!)
                        if !cfg.hover_sticky && !self.manual_hover_mode {
                            self.hover_active = false;
                            out.push(GestureAction::MouseMove(-9999.0, -9999.0));
                        }
                        self.state = GestureState::Idle;
                        self.primary_id = None;
                        self.down_time = None;
                        self.down_uv = None;
                        out.push(GestureAction::RedrawOverlay);
                    }

                    GestureState::Magnifier if self.primary_id == Some(id) => {
                        let uv = self.loupe.target_uv;
                        let observe = self.loupe.observe_only;
                        self.loupe.active = false;
                        self.hover_active = false;
                        self.manual_loupe_mode = false;
                        if !observe {
                            let mx = f64::from(uv[0]) * f64::from(render_target_px.0.max(1));
                            let my = f64::from(uv[1]) * f64::from(render_target_px.1.max(1));
                            out.push(GestureAction::TapRipple(uv));
                            out.push(GestureAction::MouseMove(mx, my));
                            out.push(GestureAction::MouseDown(mx, my));
                            out.push(GestureAction::MouseUp(mx, my));
                            out.push(GestureAction::QueryIme);
                        } else if !cfg.hover_sticky {
                            out.push(GestureAction::MouseMove(-9999.0, -9999.0));
                        }
                        self.state = GestureState::Idle;
                        self.primary_id = None;
                        self.down_time = None;
                        self.down_uv = None;
                        out.push(GestureAction::RedrawOverlay);
                    }

                    GestureState::CursorDrag if self.primary_id == Some(id) => {
                        if self.mouse_down_sent {
                            self.mouse_down_sent = false;
                            let (cx, cy) = self.cursor_stage_px(render_target_px);
                            out.push(GestureAction::MouseMove(cx, cy));
                            out.push(GestureAction::MouseUp(cx, cy));
                        }
                        self.state = GestureState::Idle;
                        self.primary_id = None;
                        self.down_time = None;
                    }

                    GestureState::CursorMove if self.primary_id == Some(id) => {
                        let quick_tap = removed.is_some_and(|r| {
                            (px.0 - r.start_px.0).hypot(px.1 - r.start_px.1) <= slop_px
                        }) && self
                            .down_time
                            .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(260));
                        if quick_tap {
                            self.cursor_last_tap = Some(now);
                            let (cx, cy) = self.cursor_stage_px(render_target_px);
                            out.push(GestureAction::TapRipple(self.cursor_uv));
                            out.push(GestureAction::MouseMove(cx, cy));
                            out.push(GestureAction::MouseDown(cx, cy));
                            out.push(GestureAction::MouseUp(cx, cy));
                            out.push(GestureAction::QueryIme);
                            out.push(GestureAction::RedrawOverlay);
                        }
                        self.state = GestureState::Idle;
                        self.primary_id = None;
                        self.down_time = None;
                    }

                    GestureState::TwoFingerPending => {
                        if self.pointers.is_empty() {
                            if self.two_finger_tap_candidate && !self.two_finger_moved {
                                self.handle_two_finger_tap_complete(now, &mut out);
                            }
                            self.two_finger_tap_candidate = false;
                            self.state = GestureState::Idle;
                            self.primary_id = None;
                        } else {
                            // Keep locked in Cancelled until remaining finger lifts so it NEVER clicks,
                            // while preserving `two_finger_tap_candidate` so double-tap reset works!
                            self.state = GestureState::Cancelled;
                        }
                    }

                    GestureState::TwoFingerScroll | GestureState::PinchZoom | GestureState::ViewPan => {
                        self.two_finger_tap_candidate = false;
                        if self.pointers.is_empty() {
                            self.state = GestureState::Idle;
                            self.primary_id = None;
                        } else {
                            // Remaining finger lifting next must NEVER produce a single-finger click!
                            self.state = GestureState::Cancelled;
                        }
                    }

                    GestureState::Cancelled | GestureState::Idle => {
                        if self.pointers.is_empty() {
                            if self.two_finger_tap_candidate && !self.two_finger_moved {
                                self.handle_two_finger_tap_complete(now, &mut out);
                            }
                            self.two_finger_tap_candidate = false;
                            self.state = GestureState::Idle;
                            self.primary_id = None;
                        }
                    }

                    _ => {
                        if self.pointers.is_empty() {
                            self.state = GestureState::Idle;
                            self.primary_id = None;
                        }
                    }
                }
            }

            GesturePhase::Cancelled => {
                self.pointers.remove(&id);
                if self.mouse_down_sent {
                    self.mouse_down_sent = false;
                    out.push(GestureAction::MouseCancelDrag);
                }
                if self.loupe.active {
                    self.loupe.active = false;
                    out.push(GestureAction::RedrawOverlay);
                }
                self.hover_active = false;
                self.scroll_velocity = 0.0;
                if self.pointers.is_empty() {
                    self.state = GestureState::Idle;
                    self.primary_id = None;
                    self.down_time = None;
                    self.down_uv = None;
                } else {
                    self.state = GestureState::Cancelled;
                }
            }
        }

        out
    }

    fn handle_two_finger_tap_complete(&mut self, now: Instant, out: &mut Vec<GestureAction>) {
        let is_dt = self
            .last_two_finger_tap
            .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(320));
        if is_dt {
            self.last_two_finger_tap = None;
            self.view.reset();
            out.push(GestureAction::RedrawOverlay);
            out.push(GestureAction::Toast("双指双击：已还原视野 (1.0x)"));
        } else {
            self.last_two_finger_tap = Some(now);
        }
    }

    fn enter_two_finger(&mut self, now: Instant, movie_rect_px: [f32; 4]) {
        let mut it = self.pointers.values();
        if let (Some(a), Some(b)) = (it.next(), it.next()) {
            let dist = (b.cur_px.0 - a.cur_px.0).hypot(b.cur_px.1 - a.cur_px.1).max(1.0);
            let mid = ((a.cur_px.0 + b.cur_px.0) * 0.5, (a.cur_px.1 + b.cur_px.1) * 0.5);
            self.two_finger_start_time = Some(now);
            self.two_finger_start_dist = dist;
            self.two_finger_start_mid = mid;
            self.two_finger_prev_mid = mid;
            self.two_finger_anchor_uv = self
                .view
                .screen_to_movie_uv(mid.0, mid.1, movie_rect_px)
                .unwrap_or(self.view.center_uv);
            self.two_finger_start_zoom = self.view.zoom;
            self.two_finger_moved = false;
            self.two_finger_tap_candidate = true;
            self.state = GestureState::TwoFingerPending;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECT: [f32; 4] = [0.0, 0.0, 1920.0, 1080.0];
    const TARGET: (u32, u32) = (960, 560);
    const SF: f64 = 2.0;

    fn has_click(actions: &[GestureAction]) -> bool {
        actions.iter().any(|a| matches!(a, GestureAction::MouseDown(..)))
    }

    #[test]
    fn quick_tap_clicks_immediately_without_delay() {
        let mut gm = TouchGestureMachine::default();
        let cfg = GestureConfig::default();
        let t0 = Instant::now();
        let a1 = gm.on_touch(1, GesturePhase::Started, (960.0, 540.0), t0, &cfg, SF, RECT, TARGET);
        assert!(!has_click(&a1), "PendingTap must defer MouseDown");
        let a2 = gm.on_touch(1, GesturePhase::Ended, (965.0, 542.0), t0 + Duration::from_millis(40), &cfg, SF, RECT, TARGET);
        assert!(a2.iter().any(|a| matches!(a, GestureAction::MouseDown(..))));
        assert!(a2.iter().any(|a| matches!(a, GestureAction::MouseUp(..))));
        assert_eq!(gm.state, GestureState::Idle);
    }

    #[test]
    fn pinch_zoom_never_triggers_accidental_click() {
        let mut gm = TouchGestureMachine::default();
        let cfg = GestureConfig::default();
        let t0 = Instant::now();
        let a1 = gm.on_touch(1, GesturePhase::Started, (800.0, 540.0), t0, &cfg, SF, RECT, TARGET);
        let a2 = gm.on_touch(2, GesturePhase::Started, (1120.0, 540.0), t0 + Duration::from_millis(20), &cfg, SF, RECT, TARGET);
        let a3 = gm.on_touch(1, GesturePhase::Moved, (700.0, 540.0), t0 + Duration::from_millis(50), &cfg, SF, RECT, TARGET);
        let a4 = gm.on_touch(2, GesturePhase::Moved, (1220.0, 540.0), t0 + Duration::from_millis(50), &cfg, SF, RECT, TARGET);
        // Alternating lift: finger 2 up, then finger 1 up
        let a5 = gm.on_touch(2, GesturePhase::Ended, (1220.0, 540.0), t0 + Duration::from_millis(90), &cfg, SF, RECT, TARGET);
        let a6 = gm.on_touch(1, GesturePhase::Ended, (700.0, 540.0), t0 + Duration::from_millis(120), &cfg, SF, RECT, TARGET);

        for batch in [&a1, &a2, &a3, &a4, &a5, &a6] {
            assert!(!has_click(batch), "pinch must NEVER emit MouseDown: {batch:?}");
            assert!(!batch.iter().any(|a| matches!(a, GestureAction::MouseUp(..))));
        }
        assert!(gm.view.zoom > 1.3, "expected zoom > 1.3, got {}", gm.view.zoom);
        assert_eq!(gm.state, GestureState::Idle);
    }

    #[test]
    fn two_finger_scroll_works_even_when_zoomed_and_never_clicks() {
        let mut gm = TouchGestureMachine::default();
        let cfg = GestureConfig::default();
        gm.view.zoom = 1.8;
        let t0 = Instant::now();
        let _ = gm.on_touch(1, GesturePhase::Started, (800.0, 500.0), t0, &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(2, GesturePhase::Started, (1000.0, 500.0), t0 + Duration::from_millis(15), &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(1, GesturePhase::Moved, (800.0, 620.0), t0 + Duration::from_millis(45), &cfg, SF, RECT, TARGET);
        let a = gm.on_touch(2, GesturePhase::Moved, (1000.0, 620.0), t0 + Duration::from_millis(45), &cfg, SF, RECT, TARGET);
        assert_eq!(gm.state, GestureState::TwoFingerScroll);
        assert!(a.iter().any(|x| matches!(x, GestureAction::MouseWheel(..))));
        let a_end1 = gm.on_touch(1, GesturePhase::Ended, (800.0, 620.0), t0 + Duration::from_millis(80), &cfg, SF, RECT, TARGET);
        let a_end2 = gm.on_touch(2, GesturePhase::Ended, (1000.0, 620.0), t0 + Duration::from_millis(95), &cfg, SF, RECT, TARGET);
        assert!(!has_click(&a_end1) && !has_click(&a_end2));
        assert_eq!(gm.state, GestureState::Idle);
    }

    #[test]
    fn drag_cancelled_by_second_finger_or_system_cancel_sends_offstage_cancel() {
        let mut gm = TouchGestureMachine::default();
        let cfg = GestureConfig::default();
        let t0 = Instant::now();
        let _ = gm.on_touch(1, GesturePhase::Started, (500.0, 500.0), t0, &cfg, SF, RECT, TARGET);
        let a_drag = gm.on_touch(1, GesturePhase::Moved, (620.0, 500.0), t0 + Duration::from_millis(30), &cfg, SF, RECT, TARGET);
        assert!(has_click(&a_drag));
        assert_eq!(gm.state, GestureState::DirectDrag);

        let a_cancel = gm.on_touch(1, GesturePhase::Cancelled, (620.0, 500.0), t0 + Duration::from_millis(60), &cfg, SF, RECT, TARGET);
        assert!(a_cancel.iter().any(|x| matches!(x, GestureAction::MouseCancelDrag)));
        assert!(!gm.has_active_mouse_down());
        assert_eq!(gm.state, GestureState::Idle);
    }

    #[test]
    fn long_press_hover_never_fires_click() {
        let mut gm = TouchGestureMachine::default();
        let mut cfg = GestureConfig::default();
        cfg.mode = TouchMode::Direct;
        cfg.hover_enabled = true;
        cfg.hover_delay_ms = 300;
        let t0 = Instant::now();
        let _ = gm.on_touch(1, GesturePhase::Started, (960.0, 540.0), t0, &cfg, SF, RECT, TARGET);
        let a_tick = gm.tick(t0 + Duration::from_millis(350), &cfg, SF, RECT, TARGET);
        assert_eq!(gm.state, GestureState::LongPressHover);
        assert!(a_tick.iter().any(|x| matches!(x, GestureAction::MouseMove(..))));
        assert!(!has_click(&a_tick));
        let a_up = gm.on_touch(1, GesturePhase::Ended, (960.0, 540.0), t0 + Duration::from_millis(600), &cfg, SF, RECT, TARGET);
        assert!(!has_click(&a_up));
        assert_eq!(gm.state, GestureState::Idle);
    }

    #[test]
    fn magnifier_observe_only_never_clicks_and_confirm_mode_clicks() {
        let mut gm = TouchGestureMachine::default();
        let mut cfg = GestureConfig::default();
        cfg.mode = TouchMode::SmartHybrid;
        cfg.magnifier_enabled = true;
        cfg.magnifier_observe_only = true;
        let t0 = Instant::now();
        let _ = gm.on_touch(1, GesturePhase::Started, (960.0, 540.0), t0, &cfg, SF, RECT, TARGET);
        let _ = gm.tick(t0 + Duration::from_millis(400), &cfg, SF, RECT, TARGET);
        assert_eq!(gm.state, GestureState::Magnifier);
        assert!(gm.loupe.active);
        let a_obs = gm.on_touch(1, GesturePhase::Ended, (970.0, 545.0), t0 + Duration::from_millis(550), &cfg, SF, RECT, TARGET);
        assert!(!has_click(&a_obs));
        assert!(!gm.loupe.active);

        // Confirm mode clicks on release
        cfg.magnifier_observe_only = false;
        let t1 = t0 + Duration::from_secs(1);
        let _ = gm.on_touch(2, GesturePhase::Started, (960.0, 540.0), t1, &cfg, SF, RECT, TARGET);
        let _ = gm.tick(t1 + Duration::from_millis(400), &cfg, SF, RECT, TARGET);
        let a_conf = gm.on_touch(2, GesturePhase::Ended, (960.0, 540.0), t1 + Duration::from_millis(550), &cfg, SF, RECT, TARGET);
        assert!(has_click(&a_conf));
        assert!(!gm.loupe.active);
    }

    #[test]
    fn third_finger_and_reset_never_stall() {
        let mut gm = TouchGestureMachine::default();
        let cfg = GestureConfig::default();
        let t0 = Instant::now();
        let _ = gm.on_touch(1, GesturePhase::Started, (400.0, 400.0), t0, &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(2, GesturePhase::Started, (600.0, 400.0), t0 + Duration::from_millis(10), &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(3, GesturePhase::Started, (800.0, 400.0), t0 + Duration::from_millis(20), &cfg, SF, RECT, TARGET);
        assert_eq!(gm.state, GestureState::Cancelled);
        let _ = gm.on_touch(2, GesturePhase::Ended, (600.0, 400.0), t0 + Duration::from_millis(30), &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(1, GesturePhase::Ended, (400.0, 400.0), t0 + Duration::from_millis(40), &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(3, GesturePhase::Ended, (800.0, 400.0), t0 + Duration::from_millis(50), &cfg, SF, RECT, TARGET);
        assert_eq!(gm.state, GestureState::Idle);
    }

    #[test]
    fn zoom_anchor_preserves_content_uv_under_midpoint() {
        let mut vt = ViewTransform::default();
        let anchor_screen = (1440.0, 270.0); // rel (0.75, 0.25)
        let anchor_uv = vt.screen_to_movie_uv(anchor_screen.0, anchor_screen.1, RECT).unwrap();
        vt.zoom_around_anchor(anchor_uv, anchor_screen, RECT, 2.0, 3.0);
        let after_uv = vt.screen_to_movie_uv(anchor_screen.0, anchor_screen.1, RECT).unwrap();
        assert!((after_uv[0] - anchor_uv[0]).abs() < 1e-4);
        assert!((after_uv[1] - anchor_uv[1]).abs() < 1e-4);
    }

    #[test]
    fn virtual_cursor_accel_and_click() {
        let mut gm = TouchGestureMachine::default();
        let mut cfg = GestureConfig::default();
        cfg.mode = TouchMode::VirtualCursor;
        let t0 = Instant::now();
        let _ = gm.on_touch(1, GesturePhase::Started, (500.0, 500.0), t0, &cfg, SF, RECT, TARGET);
        let a_mv = gm.on_touch(1, GesturePhase::Moved, (620.0, 500.0), t0 + Duration::from_millis(16), &cfg, SF, RECT, TARGET);
        assert!(a_mv.iter().any(|x| matches!(x, GestureAction::MouseMove(..))));
        assert!(gm.cursor_uv[0] > 0.5);
        let _ = gm.on_touch(1, GesturePhase::Ended, (620.0, 500.0), t0 + Duration::from_millis(40), &cfg, SF, RECT, TARGET);

        // Quick tap clicks at cursor position
        let t1 = t0 + Duration::from_millis(120);
        let _ = gm.on_touch(2, GesturePhase::Started, (620.0, 500.0), t1, &cfg, SF, RECT, TARGET);
        let a_tap = gm.on_touch(2, GesturePhase::Ended, (622.0, 501.0), t1 + Duration::from_millis(30), &cfg, SF, RECT, TARGET);
        assert!(has_click(&a_tap));
    }

    #[test]
    fn slow_pinch_and_two_finger_double_tap_reset() {
        let mut gm = TouchGestureMachine::default();
        let cfg = GestureConfig::default();
        let t0 = Instant::now();
        // Slow pinch in small increments (2px per step)
        let _ = gm.on_touch(1, GesturePhase::Started, (860.0, 540.0), t0, &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(2, GesturePhase::Started, (1060.0, 540.0), t0 + Duration::from_millis(15), &cfg, SF, RECT, TARGET);
        for step in 1..=25 {
            let dt = Duration::from_millis(20 + step * 16);
            let a1 = gm.on_touch(1, GesturePhase::Moved, (860.0 - (step as f64) * 3.0, 540.0), t0 + dt, &cfg, SF, RECT, TARGET);
            let a2 = gm.on_touch(2, GesturePhase::Moved, (1060.0 + (step as f64) * 3.0, 540.0), t0 + dt, &cfg, SF, RECT, TARGET);
            assert!(!has_click(&a1) && !has_click(&a2));
        }
        assert_eq!(gm.state, GestureState::PinchZoom);
        assert!(gm.view.zoom > 1.5);
        // Release finger 1 first, then finger 2 (opposite order from earlier test)
        let _ = gm.on_touch(1, GesturePhase::Ended, (785.0, 540.0), t0 + Duration::from_millis(500), &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(2, GesturePhase::Ended, (1135.0, 540.0), t0 + Duration::from_millis(520), &cfg, SF, RECT, TARGET);
        assert_eq!(gm.state, GestureState::Idle);

        // Two-finger double-tap resets zoom to 1.0x
        let t1 = t0 + Duration::from_millis(700);
        for rep in 0..2 {
            let base = t1 + Duration::from_millis(rep * 140);
            let _ = gm.on_touch(10, GesturePhase::Started, (800.0, 500.0), base, &cfg, SF, RECT, TARGET);
            let _ = gm.on_touch(11, GesturePhase::Started, (1000.0, 500.0), base + Duration::from_millis(10), &cfg, SF, RECT, TARGET);
            let _ = gm.on_touch(10, GesturePhase::Ended, (800.0, 500.0), base + Duration::from_millis(40), &cfg, SF, RECT, TARGET);
            let _ = gm.on_touch(11, GesturePhase::Ended, (1000.0, 500.0), base + Duration::from_millis(50), &cfg, SF, RECT, TARGET);
        }
        assert!((gm.view.zoom - 1.0).abs() < 1e-4);
    }

    #[test]
    fn stress_100x_drag_cancel_zoom_and_50x_mode_switch_clean_state() {
        let mut gm = TouchGestureMachine::default();
        let mut cfg = GestureConfig::default();
        let mut t = Instant::now();

        for i in 0..100u64 {
            cfg.mode = TouchMode::from_u8((i % 3) as u8);
            let _ = gm.on_touch(1, GesturePhase::Started, (500.0, 500.0), t, &cfg, SF, RECT, TARGET);
            t += Duration::from_millis(16);
            let _ = gm.on_touch(1, GesturePhase::Moved, (640.0, 520.0), t, &cfg, SF, RECT, TARGET);
            t += Duration::from_millis(16);
            // Mid-drag background / mode-switch reset
            let reset_actions = gm.reset_all();
            if cfg.mode != TouchMode::VirtualCursor {
                assert!(reset_actions.iter().any(|a| matches!(a, GestureAction::MouseCancelDrag)));
            }
            assert!(!gm.has_active_mouse_down());
            assert_eq!(gm.state, GestureState::Idle);
        }

        // 100x anchor zoom + reset never produces NaN or out-of-bounds UV
        for i in 0..100 {
            let z = 1.0 + ((i % 6) as f32) * 0.5;
            gm.view.zoom_around_anchor([0.72, 0.31], (1300.0, 320.0), RECT, z, 4.0);
            let [u0, v0, u1, v1] = gm.view.uv_rect();
            assert!(u0 >= 0.0 && v0 >= 0.0 && u1 <= 1.0 && v1 <= 1.0 && u1 > u0 && v1 > v0);
            gm.view.reset();
        }
    }

    #[test]
    fn virtual_cursor_edge_auto_pan_and_scroll_inertia() {
        let mut gm = TouchGestureMachine::default();
        let mut cfg = GestureConfig::default();
        cfg.mode = TouchMode::VirtualCursor;
        cfg.cursor_auto_pan = true;
        gm.view.zoom = 2.0;
        gm.view.center_uv = [0.5, 0.5];
        gm.cursor_uv = [0.73, 0.5]; // near right edge of [0.25..0.75]
        let t0 = Instant::now();
        let _ = gm.on_touch(1, GesturePhase::Started, (900.0, 540.0), t0, &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(1, GesturePhase::Moved, (1050.0, 540.0), t0 + Duration::from_millis(16), &cfg, SF, RECT, TARGET);
        assert!(gm.view.center_uv[0] > 0.5, "cursor near zoomed right edge should auto-pan right");
        let _ = gm.on_touch(1, GesturePhase::Ended, (1050.0, 540.0), t0 + Duration::from_millis(32), &cfg, SF, RECT, TARGET);

        // Scroll inertia decays smoothly after two-finger flick
        cfg.mode = TouchMode::SmartHybrid;
        let t1 = t0 + Duration::from_millis(100);
        let _ = gm.on_touch(1, GesturePhase::Started, (800.0, 400.0), t1, &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(2, GesturePhase::Started, (1000.0, 400.0), t1 + Duration::from_millis(10), &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(1, GesturePhase::Moved, (800.0, 560.0), t1 + Duration::from_millis(30), &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(2, GesturePhase::Moved, (1000.0, 560.0), t1 + Duration::from_millis(30), &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(1, GesturePhase::Ended, (800.0, 560.0), t1 + Duration::from_millis(45), &cfg, SF, RECT, TARGET);
        let _ = gm.on_touch(2, GesturePhase::Ended, (1000.0, 560.0), t1 + Duration::from_millis(50), &cfg, SF, RECT, TARGET);
        let inertia = gm.tick(t1 + Duration::from_millis(66), &cfg, SF, RECT, TARGET);
        assert!(inertia.iter().any(|a| matches!(a, GestureAction::MouseWheel(..))));
    }
}
