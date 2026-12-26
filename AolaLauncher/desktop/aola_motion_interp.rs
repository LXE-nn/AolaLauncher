//! Engine-level motion interpolation for decoupling Flash logic FPS from display render FPS.
//!
//! Design invariants:
//! - NEVER mutates any DisplayObject's logical transform or properties (AS3, hit-testing,
//!   collision, pathfinding, and network sync always observe the exact logical state).
//! - NEVER retains `Gc<'gc, _>` handles (keyed by raw pointer address + parent pointer +
//!   display-object kind tag + scene epoch, with bounded capacity and periodic pruning).
//! - Operates in local coordinates via 2D affine decomposition (translation, rotation with
//!   shortest-path wrap, signed scale, shear) so mirrored/rotated objects never distort.

use crate::context::RenderContext;
use crate::display_object::{DisplayObject, TDisplayObject};
use ruffle_render::matrix::Matrix;
use ruffle_render::transform::Transform;
use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use swf::{Fixed8, Twips};

/// Interpolation mode:
/// - `0`: Off (native logical transforms, zero interpolation)
/// - `1`: Standard (safe position/rotation/scale interpolation for moving sprites)
/// - `2`: Enhanced (wider teleport threshold + alpha fade interpolation + filtered objects)
pub const INTERP_OFF: u8 = 0;
pub const INTERP_STANDARD: u8 = 1;
pub const INTERP_ENHANCED: u8 = 2;

/// Script time advances even when an ActionScript callback polls getTimer
/// without returning to the outer player loop. Rate changes only affect future time.
#[derive(Clone, Copy)]
pub struct ScriptClock {
    anchor: web_time::Instant,
    base_ms: f64,
    rate: f64,
}

impl ScriptClock {
    pub fn new(anchor: web_time::Instant) -> Self {
        Self { anchor, base_ms: 0.0, rate: speed_multiplier() }
    }

    fn at(self, now: web_time::Instant) -> f64 {
        self.base_ms + now.saturating_duration_since(self.anchor).as_secs_f64() * 1000.0 * self.rate
    }

    pub fn set_rate(&mut self, now: web_time::Instant, rate: f64) {
        if self.rate != rate && rate.is_finite() && rate > 0.0 {
            self.base_ms = self.at(now);
            self.anchor = now;
            self.rate = rate;
        }
    }

    pub fn millis(self) -> u32 {
        self.at(web_time::Instant::now()) as u64 as u32
    }
}

fn prune_due(count: usize, elapsed: u64) -> bool {
    elapsed >= if count > PRUNE_THRESHOLD { 12 } else { 60 }
}

const MAX_CACHE_ENTRIES: usize = 4096;
const PRUNE_THRESHOLD: usize = 3072;
const STALE_LOGIC_FRAMES: u64 = 12;

static INTERP_MODE: AtomicU8 = AtomicU8::new(INTERP_STANDARD);
static SPINE_HIGH_FPS: AtomicBool = AtomicBool::new(true);

static RENDER_ALPHA_BITS: AtomicU64 = AtomicU64::new(1.0_f64.to_bits());
static LOGIC_FRAME_SEQ: AtomicU64 = AtomicU64::new(0);
static LOGIC_FPS_BITS: AtomicU64 = AtomicU64::new(25.0_f64.to_bits());
static SPEED_MULT_BITS: AtomicU64 = AtomicU64::new(1.0_f64.to_bits());
static SCENE_EPOCH: AtomicU64 = AtomicU64::new(1);

// Lock-free runtime telemetry counters
static ACTIVE_INTERP_COUNT: AtomicU64 = AtomicU64::new(0);
static HAS_ACTIVE_MOTION: AtomicBool = AtomicBool::new(false);
static HAS_ACTIVE_SPINE: AtomicBool = AtomicBool::new(false);
static CACHE_ENTRIES: AtomicU64 = AtomicU64::new(0);
static CACHE_BYTES: AtomicU64 = AtomicU64::new(0);
static LAST_LOGIC_US: AtomicU64 = AtomicU64::new(0);
static MEASURED_LOGIC_FPS_X100: AtomicU64 = AtomicU64::new(0);
static VIRTUAL_TIME_MS_BITS: AtomicU64 = AtomicU64::new(0.0_f64.to_bits());
static RENDER_VIRTUAL_TIME_MS_BITS: AtomicU64 = AtomicU64::new(0.0_f64.to_bits());

#[inline]
pub fn set_virtual_time_ms(ms: f64) {
    VIRTUAL_TIME_MS_BITS.store(ms.to_bits(), Ordering::Relaxed);
    RENDER_VIRTUAL_TIME_MS_BITS.store(ms.to_bits(), Ordering::Relaxed);
}

#[inline]
pub fn set_render_virtual_time_ms(ms: f64) {
    RENDER_VIRTUAL_TIME_MS_BITS.store(ms.to_bits(), Ordering::Relaxed);
}

#[inline]
pub fn virtual_time_secs() -> f64 {
    f64::from_bits(VIRTUAL_TIME_MS_BITS.load(Ordering::Relaxed)) / 1000.0
}

#[inline]
pub fn render_virtual_time_secs() -> f64 {
    f64::from_bits(RENDER_VIRTUAL_TIME_MS_BITS.load(Ordering::Relaxed)) / 1000.0
}

#[inline]
pub fn interp_mode() -> u8 {
    INTERP_MODE.load(Ordering::Relaxed)
}

#[inline]
pub fn set_interp_mode(mode: u8) {
    let clamped = mode.min(INTERP_ENHANCED);
    if INTERP_MODE.swap(clamped, Ordering::Relaxed) != clamped {
        mark_scene_cut();
    }
    if clamped == INTERP_OFF {
        RENDER_ALPHA_BITS.store(1.0_f64.to_bits(), Ordering::Relaxed);
        ACTIVE_INTERP_COUNT.store(0, Ordering::Relaxed);
        HAS_ACTIVE_MOTION.store(false, Ordering::Relaxed);
    }
}

#[inline]
pub fn spine_high_fps() -> bool {
    SPINE_HIGH_FPS.load(Ordering::Relaxed)
}

#[inline]
pub fn set_spine_high_fps(enabled: bool) {
    SPINE_HIGH_FPS.store(enabled, Ordering::Relaxed);
}

#[inline]
pub fn render_alpha() -> f64 {
    f64::from_bits(RENDER_ALPHA_BITS.load(Ordering::Relaxed)).clamp(0.0, 1.0)
}

static LAST_ALPHA_LOGIC_SEQ: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn set_render_alpha(alpha: f64) {
    let clamped = alpha.clamp(0.0, 1.0);
    let seq = LOGIC_FRAME_SEQ.load(Ordering::Relaxed);
    let prev_seq = LAST_ALPHA_LOGIC_SEQ.swap(seq, Ordering::Relaxed);
    let final_alpha = if seq == prev_seq && clamped < 0.999 {
        // Strictly monotonic within the same logic frame: never rewind backward
        // even if audio_skew nudges frame_accumulator slightly negative.
        let prev = f64::from_bits(RENDER_ALPHA_BITS.load(Ordering::Relaxed));
        if prev < 0.999 {
            clamped.max(prev)
        } else {
            // Previous render on this same logic_seq already reached 1.0 (curr);
            // stay at 1.0 until the next logic_seq arrives!
            1.0
        }
    } else {
        clamped
    };
    RENDER_ALPHA_BITS.store(final_alpha.to_bits(), Ordering::Relaxed);
}

#[inline]
pub fn logic_frame_seq() -> u64 {
    LOGIC_FRAME_SEQ.load(Ordering::Relaxed)
}

#[inline]
pub fn logic_fps() -> f64 {
    f64::from_bits(LOGIC_FPS_BITS.load(Ordering::Relaxed)).clamp(1.0, 240.0)
}

#[inline]
pub fn speed_multiplier() -> f64 {
    f64::from_bits(SPEED_MULT_BITS.load(Ordering::Relaxed)).clamp(0.1, 16.0)
}

#[inline]
pub fn set_speed_multiplier(mult: f64) {
    SPEED_MULT_BITS.store(mult.clamp(0.1, 16.0).to_bits(), Ordering::Relaxed);
}

/// Called once per Flash logic frame (`Player::run_frame`).
pub fn on_logic_frame(swf_fps: f64, logic_us: u64) {
    LOGIC_FRAME_SEQ.fetch_add(1, Ordering::Relaxed);
    if swf_fps.is_finite() && swf_fps >= 1.0 {
        LOGIC_FPS_BITS.store(swf_fps.clamp(1.0, 240.0).to_bits(), Ordering::Relaxed);
    }
    LAST_LOGIC_US.store(logic_us, Ordering::Relaxed);

    // Measure actual logic FPS over a rolling 500ms window (zero allocations).
    thread_local! {
        static WINDOW_START: RefCell<Option<web_time::Instant>> = const { RefCell::new(None) };
        static WINDOW_FRAMES: RefCell<u32> = const { RefCell::new(0) };
    }
    let now = web_time::Instant::now();
    WINDOW_START.with(|ws| {
        WINDOW_FRAMES.with(|wf| {
            let mut start = ws.borrow_mut();
            let mut frames = wf.borrow_mut();
            *frames += 1;
            match *start {
                None => {
                    *start = Some(now);
                    *frames = 0;
                }
                Some(t0) => {
                    let elapsed = now.saturating_duration_since(t0).as_secs_f64();
                    if elapsed >= 0.5 {
                        let fps = (*frames as f64 / elapsed).clamp(0.0, 999.0);
                        MEASURED_LOGIC_FPS_X100.store((fps * 100.0).round() as u64, Ordering::Relaxed);
                        *start = Some(now);
                        *frames = 0;
                    }
                }
            }
        });
    });
}

/// Invalidates all cached motion history immediately (e.g., map switch, battle end, reload).
#[inline]
pub fn mark_scene_cut() {
    SCENE_EPOCH.fetch_add(1, Ordering::Relaxed);
    HAS_ACTIVE_MOTION.store(false, Ordering::Relaxed);
    ACTIVE_INTERP_COUNT.store(0, Ordering::Relaxed);
}

/// Called by `aola_spine` whenever a Spine animation renders during this frame.
#[inline]
pub fn mark_spine_active() {
    HAS_ACTIVE_SPINE.store(true, Ordering::Relaxed);
}

/// Begin a new render pass. Resets per-render counters.
pub fn begin_render_frame() {
    HAS_ACTIVE_SPINE.store(false, Ordering::Relaxed);
    CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let epoch = SCENE_EPOCH.load(Ordering::Relaxed);
        if cache.scene_epoch != epoch {
            cache.entries.clear();
            cache.scene_epoch = epoch;
            CACHE_ENTRIES.store(0, Ordering::Relaxed);
            CACHE_BYTES.store(0, Ordering::Relaxed);
        }
        cache.interpolated_this_render = 0;
        cache.moving_this_render = false;
    });
}

/// Finish a render pass and publish lock-free telemetry + periodic cache pruning.
pub fn end_render_frame() {
    let logic_seq = LOGIC_FRAME_SEQ.load(Ordering::Relaxed);
    CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        ACTIVE_INTERP_COUNT.store(cache.interpolated_this_render, Ordering::Relaxed);
        HAS_ACTIVE_MOTION.store(cache.moving_this_render, Ordering::Relaxed);

        if prune_due(cache.entries.len(), logic_seq.saturating_sub(cache.last_prune_seq)) {
            let epoch = cache.scene_epoch;
            cache.entries.retain(|_, e| {
                e.scene_epoch == epoch
                    && logic_seq.saturating_sub(e.last_logic_seq) <= STALE_LOGIC_FRAMES
            });
            cache.last_prune_seq = logic_seq;
        }
        let len = cache.entries.len() as u64;
        CACHE_ENTRIES.store(len, Ordering::Relaxed);
        CACHE_BYTES.store(
            len * (std::mem::size_of::<usize>() + std::mem::size_of::<MotionEntry>()) as u64,
            Ordering::Relaxed,
        );
    });
}

#[inline]
pub fn has_active_motion_or_spine() -> bool {
    (interp_mode() != INTERP_OFF && HAS_ACTIVE_MOTION.load(Ordering::Relaxed))
        || (spine_high_fps() && HAS_ACTIVE_SPINE.load(Ordering::Relaxed))
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MotionPerfSnapshot {
    pub swf_logic_fps: f64,
    pub measured_logic_fps: f64,
    pub last_logic_us: u64,
    pub active_interp_objects: u64,
    pub cache_entries: u64,
    pub cache_bytes: u64,
    pub spine_active: bool,
}

pub fn perf_snapshot() -> MotionPerfSnapshot {
    MotionPerfSnapshot {
        swf_logic_fps: logic_fps(),
        measured_logic_fps: MEASURED_LOGIC_FPS_X100.load(Ordering::Relaxed) as f64 / 100.0,
        last_logic_us: LAST_LOGIC_US.load(Ordering::Relaxed),
        active_interp_objects: ACTIVE_INTERP_COUNT.load(Ordering::Relaxed),
        cache_entries: CACHE_ENTRIES.load(Ordering::Relaxed),
        cache_bytes: CACHE_BYTES.load(Ordering::Relaxed),
        spine_active: HAS_ACTIVE_SPINE.load(Ordering::Relaxed),
    }
}

#[derive(Clone, Copy, Debug)]
struct LocalPose {
    tx: f32,
    ty: f32,
    sx: f32,
    sy: f32,
    rot: f32,
    skew_x: f32,
    alpha: f32,
    decomposable: bool,
}

impl LocalPose {
    fn from_transform(t: &Transform) -> Self {
        let m = &t.matrix;
        let tx = m.tx.to_pixels() as f32;
        let ty = m.ty.to_pixels() as f32;
        let alpha = t.color_transform.a_multiply.to_f32();

        let det = m.a * m.d - m.b * m.c;
        let sx = m.a.hypot(m.b);
        if !det.is_finite() || det.abs() < 1e-6 || !sx.is_finite() || sx < 1e-5 {
            return Self {
                tx,
                ty,
                sx: 1.0,
                sy: 1.0,
                rot: 0.0,
                skew_x: 0.0,
                alpha,
                decomposable: false,
            };
        }

        let rot = m.b.atan2(m.a);
        let cos_r = m.a / sx;
        let sin_r = m.b / sx;
        let skew_x = (cos_r * m.c + sin_r * m.d) / sx;
        let sy = -sin_r * m.c + cos_r * m.d;
        let decomposable = sy.is_finite() && skew_x.is_finite() && sy.abs() >= 1e-5;

        Self {
            tx,
            ty,
            sx,
            sy,
            rot,
            skew_x,
            alpha,
            decomposable,
        }
    }

    fn is_close(&self, other: &Self) -> bool {
        (self.tx - other.tx).abs() < 0.15
            && (self.ty - other.ty).abs() < 0.15
            && (self.sx - other.sx).abs() < 0.002
            && (self.sy - other.sy).abs() < 0.002
            && wrap_angle_delta(self.rot, other.rot).abs() < 0.002
            && (self.skew_x - other.skew_x).abs() < 0.002
            && (self.alpha - other.alpha).abs() < 0.005
    }

    fn interpolate(&self, next: &Self, t: f32, max_dist: f32, max_scale_ratio: f32) -> Option<(Matrix, f32)> {
        if !self.decomposable || !next.decomposable {
            return None;
        }
        // Mirror / sign flip -> snap cleanly instead of squashing through zero.
        if self.sy.signum() != next.sy.signum() {
            return None;
        }
        // Teleport guard.
        let dx = next.tx - self.tx;
        let dy = next.ty - self.ty;
        if dx * dx + dy * dy > max_dist * max_dist {
            return None;
        }
        // Sudden scale jump guard.
        let sx_ratio = (next.sx / self.sx).max(self.sx / next.sx);
        let sy_ratio = (next.sy.abs() / self.sy.abs()).max(self.sy.abs() / next.sy.abs());
        if sx_ratio > max_scale_ratio || sy_ratio > max_scale_ratio {
            return None;
        }
        // Shortest-path rotation with sudden-snap guard (~103 deg in a single logic frame).
        let d_rot = wrap_angle_delta(self.rot, next.rot);
        if d_rot.abs() > 1.8 {
            return None;
        }

        let tx = self.tx + dx * t;
        let ty = self.ty + dy * t;
        let sx = self.sx + (next.sx - self.sx) * t;
        let sy = self.sy + (next.sy - self.sy) * t;
        let rot = self.rot + d_rot * t;
        let skew = self.skew_x + (next.skew_x - self.skew_x) * t;
        let (s, c) = rot.sin_cos();

        let mat = Matrix {
            a: c * sx,
            b: s * sx,
            c: c * skew * sx - s * sy,
            d: s * skew * sx + c * sy,
            tx: Twips::from_pixels(f64::from(tx)),
            ty: Twips::from_pixels(f64::from(ty)),
        };
        let alpha = if (next.alpha - self.alpha).abs() < 0.65 {
            (self.alpha + (next.alpha - self.alpha) * t).clamp(0.0, 1.0)
        } else {
            next.alpha
        };
        Some((mat, alpha))
    }
}

#[inline]
fn wrap_angle_delta(from: f32, to: f32) -> f32 {
    let mut d = to - from;
    while d > PI {
        d -= TAU;
    }
    while d < -PI {
        d += TAU;
    }
    d
}

struct MotionEntry {
    parent_ptr: usize,
    kind_tag: u8,
    scene_epoch: u64,
    content_sig: u64,
    prev_tx: f32,
    prev_ty: f32,
    curr_tx: f32,
    curr_ty: f32,
    last_vx: f32,
    last_vy: f32,
    curr_abcd: [f32; 4],
    prev_pose: Option<LocalPose>,
    curr_pose: Option<LocalPose>,
    last_logic_seq: u64,
    moving: bool,
}

struct MotionCache {
    entries: HashMap<usize, MotionEntry>,
    scene_epoch: u64,
    last_prune_seq: u64,
    interpolated_this_render: u64,
    moving_this_render: bool,
}

impl MotionCache {
    fn new() -> Self {
        Self {
            entries: HashMap::with_capacity(512),
            scene_epoch: 1,
            last_prune_seq: 0,
            interpolated_this_render: 0,
            moving_this_render: false,
        }
    }
}

thread_local! {
    static CACHE: RefCell<MotionCache> = RefCell::new(MotionCache::new());
}

#[inline]
fn display_object_kind_tag<'gc>(this: DisplayObject<'gc>) -> u8 {
    match this {
        DisplayObject::MovieClip(mc) if !mc.forced_button_mode() => 1,
        DisplayObject::Bitmap(_) => 2,
        DisplayObject::Graphic(_) => 3,
        DisplayObject::MorphShape(_) => 4,
        DisplayObject::Avm1Button(_) | DisplayObject::Avm2Button(_) => 0,
        DisplayObject::LoaderDisplay(_) => 6,
        _ => 0,
    }
}

/// Returns a cheap O(1) content identity signature for detecting sprite-sheet / frame-swap
/// registration offsets vs genuine spatial movement.
#[inline]
fn display_object_content_sig<'gc>(this: DisplayObject<'gc>) -> u64 {
    match this {
        DisplayObject::Bitmap(b) => b.bitmap_data().content_signature(),
        DisplayObject::Graphic(g) => u64::from(g.id()),
        DisplayObject::MorphShape(m) => u64::from(m.id()),
        DisplayObject::MovieClip(mc) => {
            // Timeline-driven frame-by-frame MovieClips often shift registration offsets per frame.
            // For 1-frame Sprites, `current_frame()` is constant (never changes); for AS3-driven
            // MovieClips (`transformed_by_script() == true`, e.g. walking players/pets), we return 0
            // so smooth walking stays interpolated even while the walk cycle advances frames.
            if !this.transformed_by_script() {
                u64::from(mc.current_frame())
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// Checks whether `(dx, dy)` is velocity-continuous with `(last_vx, last_vy)`.
/// Rejects single-frame registration jumps / snap-backs (e.g. trimmed sprite-sheet offsets on
/// wrapper Sprites) while permitting smooth walking, scrolling, dashes, and sine-wave floating.
#[inline]
fn is_continuous_velocity(last_vx: f32, last_vy: f32, dx: f32, dy: f32) -> bool {
    let prev_sq = last_vx * last_vx + last_vy * last_vy;
    let curr_sq = dx * dx + dy * dy;
    // Sudden large impulse from rest (> 6px in 1 logic frame): snap on the 1st frame,
    // then interpolate C0-continuously from frame 2 onward if motion continues smoothly.
    if prev_sq < 0.25 && curr_sq > 36.0 {
        return false;
    }
    // Sudden reversal / snap-back: direction flipped AND velocity jumped by > 3px.
    // Smooth sine-wave turnarounds have tiny `dv_sq` (< 1px^2) and pass cleanly.
    let dot = last_vx * dx + last_vy * dy;
    let dvx = dx - last_vx;
    let dvy = dy - last_vy;
    let dv_sq = dvx * dvx + dvy * dvy;
    if dot < 0.0 && dv_sq > 9.0 {
        return false;
    }
    // Sudden speed spike (> 4x previous speed + 6px).
    if prev_sq >= 0.25 {
        let max_next = 4.0 * prev_sq.sqrt() + 6.0;
        if curr_sq > max_next * max_next {
            return false;
        }
    }
    true
}

/// Resolves the render-only local `Transform` for a `DisplayObject` during `render_base`.
/// Always returns the untouched `transform` when interpolation is off, ineligible, or stationary.
#[inline]
pub fn resolve_render_transform<'gc>(
    this: DisplayObject<'gc>,
    apply_matrix: bool,
    context: &RenderContext<'_, 'gc>,
    transform: Transform,
) -> Transform {
    let mode = INTERP_MODE.load(Ordering::Relaxed);
    if mode == INTERP_OFF || !apply_matrix || context.is_offscreen {
        return transform;
    }
    // Skip masks, text, input fields, video, root stage, and 3D perspective transforms.
    if transform.perspective_projection.is_some()
        || this.maskee().is_some()
        || this.masker().is_some()
    {
        return transform;
    }
    let kind_tag = display_object_kind_tag(this);
    if kind_tag == 0 {
        return transform;
    }
    // In Standard mode, skip filtered or bitmap-cached objects to prevent sub-pixel re-raster jitter.
    if mode == INTERP_STANDARD && (!this.filters().is_empty() || this.is_bitmap_cached()) {
        return transform;
    }

    let obj_ptr = this.as_ptr() as usize;
    let parent_ptr = this.parent().map_or(0, |p| p.as_ptr() as usize);
    let content_sig = display_object_content_sig(this);
    let logic_seq = LOGIC_FRAME_SEQ.load(Ordering::Relaxed);
    let epoch = SCENE_EPOCH.load(Ordering::Relaxed);
    let alpha = render_alpha() as f32;
    let cur_tx = transform.matrix.tx.to_pixels() as f32;
    let cur_ty = transform.matrix.ty.to_pixels() as f32;
    let cur_abcd = [
        transform.matrix.a,
        transform.matrix.b,
        transform.matrix.c,
        transform.matrix.d,
    ];

    let (max_dist, max_scale_ratio) = if mode == INTERP_ENHANCED {
        (320.0_f32, 2.5_f32)
    } else {
        (180.0_f32, 2.0_f32)
    };

    CACHE.with(|c| {
        let mut cache = c.borrow_mut();

        if let Some(entry) = cache.entries.get_mut(&obj_ptr) {
            let valid_identity = entry.scene_epoch == epoch
                && entry.parent_ptr == parent_ptr
                && entry.kind_tag == kind_tag;

            // Only re-seed on identity/scene change or long visibility gap (>4 logic frames).
            // Never reset mid-motion on a 2-frame gap, otherwise toggling between `curr`
            // and `lerp(prev, curr)` causes a visible 1-frame backward teleport!
            if !valid_identity || logic_seq > entry.last_logic_seq.saturating_add(4) {
                entry.parent_ptr = parent_ptr;
                entry.kind_tag = kind_tag;
                entry.scene_epoch = epoch;
                entry.content_sig = content_sig;
                entry.prev_tx = cur_tx;
                entry.prev_ty = cur_ty;
                entry.curr_tx = cur_tx;
                entry.curr_ty = cur_ty;
                entry.last_vx = 0.0;
                entry.last_vy = 0.0;
                entry.curr_abcd = cur_abcd;
                if mode == INTERP_ENHANCED {
                    let p = LocalPose::from_transform(&transform);
                    entry.prev_pose = Some(p);
                    entry.curr_pose = Some(p);
                } else {
                    entry.prev_pose = None;
                    entry.curr_pose = None;
                }
                entry.last_logic_seq = logic_seq;
                entry.moving = false;
                return transform;
            }

            if mode == INTERP_STANDARD {
                // Continuous C0 pure-translation interpolation with content-identity & velocity guards.
                // 1. If content_sig changed (BitmapData swapped/redrawn, Graphic/timeline frame stepped),
                //    any (tx, ty) change is a trimmed-bbox registration offset -> hard snap!
                // 2. If (a, b, c, d) changed (rotating/scaling limb around off-center pivot),
                //    never decouple (tx, ty) from (a, b, c, d) -> hard snap!
                // 3. If velocity has a sudden impulse or snap-back reversal -> hard snap!
                if logic_seq > entry.last_logic_seq {
                    let content_same = content_sig == entry.content_sig;
                    let abcd_same = (cur_abcd[0] - entry.curr_abcd[0]).abs() < 1e-4
                        && (cur_abcd[1] - entry.curr_abcd[1]).abs() < 1e-4
                        && (cur_abcd[2] - entry.curr_abcd[2]).abs() < 1e-4
                        && (cur_abcd[3] - entry.curr_abcd[3]).abs() < 1e-4;
                    let prev_tx = entry.curr_tx;
                    let prev_ty = entry.curr_ty;
                    let dx = cur_tx - prev_tx;
                    let dy = cur_ty - prev_ty;
                    let dist_sq = dx * dx + dy * dy;
                    let smooth = content_same
                        && abcd_same
                        && dist_sq >= 0.01
                        && dist_sq <= max_dist * max_dist
                        && is_continuous_velocity(entry.last_vx, entry.last_vy, dx, dy);

                    entry.content_sig = content_sig;
                    entry.curr_tx = cur_tx;
                    entry.curr_ty = cur_ty;
                    entry.curr_abcd = cur_abcd;
                    entry.last_logic_seq = logic_seq;

                    if smooth {
                        entry.prev_tx = prev_tx;
                        entry.prev_ty = prev_ty;
                        entry.last_vx = dx;
                        entry.last_vy = dy;
                        entry.moving = true;
                    } else {
                        entry.prev_tx = cur_tx;
                        entry.prev_ty = cur_ty;
                        entry.last_vx = if content_same && abcd_same { dx } else { 0.0 };
                        entry.last_vy = if content_same && abcd_same { dy } else { 0.0 };
                        entry.moving = false;
                    }
                } else if content_sig != entry.content_sig
                    || (cur_tx - entry.curr_tx).abs() >= 0.15
                    || (cur_ty - entry.curr_ty).abs() >= 0.15
                    || (cur_abcd[0] - entry.curr_abcd[0]).abs() >= 1e-4
                    || (cur_abcd[1] - entry.curr_abcd[1]).abs() >= 1e-4
                    || (cur_abcd[2] - entry.curr_abcd[2]).abs() >= 1e-4
                    || (cur_abcd[3] - entry.curr_abcd[3]).abs() >= 1e-4
                {
                    entry.content_sig = content_sig;
                    entry.prev_tx = cur_tx;
                    entry.prev_ty = cur_ty;
                    entry.curr_tx = cur_tx;
                    entry.curr_ty = cur_ty;
                    entry.last_vx = 0.0;
                    entry.last_vy = 0.0;
                    entry.curr_abcd = cur_abcd;
                    entry.moving = false;
                    return transform;
                }

                if !entry.moving {
                    return transform;
                }

                let (ptx, pty, ctx, cty) =
                    (entry.prev_tx, entry.prev_ty, entry.curr_tx, entry.curr_ty);
                cache.moving_this_render = true;
                if alpha < 0.999 {
                    let dx = ctx - ptx;
                    let dy = cty - pty;
                    cache.interpolated_this_render += 1;
                    let mut out = transform;
                    out.matrix.tx = Twips::from_pixels(f64::from(ptx + dx * alpha));
                    out.matrix.ty = Twips::from_pixels(f64::from(pty + dy * alpha));
                    return out;
                }
                return transform;
            }

            // Enhanced mode: full 2D affine decomposition (translation + rotation + scale + alpha)
            // protected by the same content-identity and velocity-continuity guards.
            let current_pose = LocalPose::from_transform(&transform);
            if logic_seq > entry.last_logic_seq {
                let content_same = content_sig == entry.content_sig;
                let prev = entry.curr_pose.unwrap_or(current_pose);
                let dx = cur_tx - prev.tx;
                let dy = cur_ty - prev.ty;
                let smooth_vel = is_continuous_velocity(entry.last_vx, entry.last_vy, dx, dy);
                entry.content_sig = content_sig;
                entry.curr_tx = cur_tx;
                entry.curr_ty = cur_ty;
                entry.curr_abcd = cur_abcd;
                entry.last_logic_seq = logic_seq;
                if content_same && smooth_vel && !prev.is_close(&current_pose) {
                    entry.prev_pose = Some(prev);
                    entry.curr_pose = Some(current_pose);
                    entry.prev_tx = prev.tx;
                    entry.prev_ty = prev.ty;
                    entry.last_vx = dx;
                    entry.last_vy = dy;
                    entry.moving = true;
                } else {
                    entry.prev_pose = Some(current_pose);
                    entry.curr_pose = Some(current_pose);
                    entry.prev_tx = cur_tx;
                    entry.prev_ty = cur_ty;
                    entry.last_vx = if content_same { dx } else { 0.0 };
                    entry.last_vy = if content_same { dy } else { 0.0 };
                    entry.moving = false;
                }
            } else if content_sig != entry.content_sig
                || entry
                    .curr_pose
                    .is_none_or(|cp| !cp.is_close(&current_pose))
            {
                entry.content_sig = content_sig;
                entry.prev_pose = Some(current_pose);
                entry.curr_pose = Some(current_pose);
                entry.last_vx = 0.0;
                entry.last_vy = 0.0;
                entry.moving = false;
                return transform;
            }

            if !entry.moving {
                return transform;
            }

            let interp_result = if alpha >= 0.999 {
                None
            } else if let (Some(prev), Some(curr)) = (entry.prev_pose, entry.curr_pose) {
                prev.interpolate(&curr, alpha, max_dist, max_scale_ratio)
            } else {
                None
            };

            cache.moving_this_render = true;

            if let Some((interp_matrix, interp_alpha)) = interp_result {
                cache.interpolated_this_render += 1;
                let mut out = transform;
                out.matrix = interp_matrix;
                out.color_transform.a_multiply = Fixed8::from_f32(interp_alpha);
                return out;
            }
            transform
        } else {
            if cache.entries.len() < MAX_CACHE_ENTRIES {
                let pose = if mode == INTERP_ENHANCED {
                    Some(LocalPose::from_transform(&transform))
                } else {
                    None
                };
                cache.entries.insert(
                    obj_ptr,
                    MotionEntry {
                        parent_ptr,
                        kind_tag,
                        scene_epoch: epoch,
                        content_sig,
                        prev_tx: cur_tx,
                        prev_ty: cur_ty,
                        curr_tx: cur_tx,
                        curr_ty: cur_ty,
                        last_vx: 0.0,
                        last_vy: 0.0,
                        curr_abcd: cur_abcd,
                        prev_pose: pose,
                        curr_pose: pose,
                        last_logic_seq: logic_seq,
                        moving: false,
                    },
                );
            }
            transform
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_transform(tx: f64, ty: f64, sx: f32, sy: f32, rot_deg: f32) -> Transform {
        let (s, c) = rot_deg.to_radians().sin_cos();
        Transform {
            matrix: Matrix {
                a: c * sx,
                b: s * sx,
                c: -s * sy,
                d: c * sy,
                tx: Twips::from_pixels(tx),
                ty: Twips::from_pixels(ty),
            },
            ..Default::default()
        }
    }

    #[test]
    fn script_clock_preserves_history() {
        let start = web_time::Instant::now();
        let mut clock = ScriptClock { anchor: start, base_ms: 0.0, rate: 1.0 };
        let at = |ms| start + std::time::Duration::from_millis(ms);
        assert!(clock.at(at(11)) > clock.at(at(10)));
        clock.set_rate(at(10000), 2.0);
        assert_eq!(clock.at(at(10000)), 10000.0);
        clock.set_rate(at(11000), 0.5);
        assert_eq!(clock.at(at(12000)), 12500.0);
    }

    #[test]
    fn prune_at_most_once_per_interval() {
        assert!(!prune_due(MAX_CACHE_ENTRIES, 0));
        assert!(!prune_due(MAX_CACHE_ENTRIES, 11));
        assert!(prune_due(MAX_CACHE_ENTRIES, 12));
        assert!(!prune_due(100, 59));
        assert!(prune_due(100, 60));
    }

    #[test]
    fn test_shortest_path_rotation_wrap() {
        let p0 = LocalPose::from_transform(&make_transform(0.0, 0.0, 1.0, 1.0, 355.0));
        let p1 = LocalPose::from_transform(&make_transform(10.0, 0.0, 1.0, 1.0, 5.0));
        let (m, _) = p0.interpolate(&p1, 0.5, 180.0, 2.0).expect("should interpolate");
        assert!((m.tx.to_pixels() - 5.0).abs() < 0.1);
        let mid_rot = m.b.atan2(m.a).to_degrees();
        assert!(mid_rot.abs() < 1.0, "expected ~0 deg across 355->5 wrap, got {mid_rot}");
    }

    #[test]
    fn test_teleport_snaps_without_interpolation() {
        let p0 = LocalPose::from_transform(&make_transform(10.0, 20.0, 1.0, 1.0, 0.0));
        let p1 = LocalPose::from_transform(&make_transform(400.0, 20.0, 1.0, 1.0, 0.0));
        assert!(p0.interpolate(&p1, 0.5, 180.0, 2.0).is_none());
    }

    #[test]
    fn test_mirror_flip_snaps_cleanly() {
        let p0 = LocalPose::from_transform(&make_transform(100.0, 100.0, 1.0, 1.0, 0.0));
        let p1 = LocalPose::from_transform(&make_transform(100.0, 100.0, 1.0, -1.0, 0.0));
        assert!(p0.interpolate(&p1, 0.5, 180.0, 2.0).is_none());
    }

    #[test]
    fn test_singular_matrix_skips_safely() {
        let mut t = Transform::default();
        t.matrix = Matrix {
            a: 0.0,
            b: 0.0,
            c: 0.0,
            d: 0.0,
            tx: Twips::ZERO,
            ty: Twips::ZERO,
        };
        let p = LocalPose::from_transform(&t);
        assert!(!p.decomposable);
    }

    #[test]
    fn test_velocity_continuity_guards() {
        // Sudden 30px registration jump from rest -> reject
        assert!(!is_continuous_velocity(0.0, 0.0, -30.0, -10.0));
        // Sudden reversal / snap-back -> reject
        assert!(!is_continuous_velocity(-20.0, 0.0, 20.0, 0.0));
        // Smooth walking from rest (3px/frame) -> allow immediately
        assert!(is_continuous_velocity(0.0, 0.0, 3.0, 1.0));
        assert!(is_continuous_velocity(3.0, 1.0, 3.0, 1.0));
        // Smooth sine-wave floating turnaround -> allow
        assert!(is_continuous_velocity(0.0, 0.4, 0.0, -0.4));
    }
}
