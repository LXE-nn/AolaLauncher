//! Dedicated 8 MB genuine OS pthread for Ruffle `Player` + `LocalTaskQueue` with
//! lock-free atomic state snapshots, bounded async input batching, PollTasks deduplication,
//! and reusable reply channels to minimize main/event thread blocking.

use crate::backends::{
    AndroidFutureSpawner, AndroidNavigatorInterface, AndroidUiBackend, AndroidUserEvent,
    LocalTaskQueue,
};
use crate::login_bridge::{AndroidExternalInterfaceProvider, AndroidLoginSession};
use ruffle_common::duration::FloatDuration;
use ruffle_core::backend::navigator::SocketMode;
use ruffle_core::backend::storage::MemoryStorageBackend;
use ruffle_core::events::PlayerEvent;
use ruffle_core::{Player, PlayerBuilder};
use ruffle_frontend_utils::backends::audio::CpalAudioBackend;
use ruffle_frontend_utils::backends::navigator::ExternalNavigatorBackend;
use ruffle_frontend_utils::content::{ContentDescriptor, PlayingContent};
use ruffle_render::backend::ViewportDimensions;
use ruffle_render::quality::StageQuality;
use ruffle_render_wgpu::backend::WgpuRenderBackend;
use ruffle_render_wgpu::descriptors::Descriptors;
use ruffle_render_wgpu::target::TextureTarget;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::time::{Duration, Instant};
use url::Url;
use winit::event_loop::EventLoopProxy;

const ENGINE_STACK_SIZE_BYTES: usize = 8 * 1024 * 1024;
const MAX_QUEUED_INPUT_EVENTS: usize = 256;

#[derive(Clone)]
pub struct TextureSnapshot {
    pub texture: wgpu::Texture,
    pub generation: u64,
}

/// Lock-free / ultra-lightweight state shared between the 8 MB engine pthread and `android_main`.
/// Eliminates per-frame blocking `sync_channel` roundtrips for `needs_render`, `get_texture`,
/// `poll_tasks` deduplication, and input queue diagnostics.
pub struct EngineSharedState {
    pub has_player: AtomicBool,
    pub needs_render: AtomicBool,
    pub scene_ready: AtomicBool,
    pub ime_active: AtomicBool,
    pub poll_queued: AtomicBool,
    pub last_logic_us: AtomicU64,
    pub last_render_us: AtomicU64,
    pub last_input_queue_us: AtomicU64,
    pub game_render_count: AtomicU64,
    pub next_frame_wait_us: AtomicU64,
    latest_texture: Mutex<Option<TextureSnapshot>>,
    input_queue: Mutex<VecDeque<(PlayerEvent, Instant, bool)>>,
}

impl Default for EngineSharedState {
    fn default() -> Self {
        Self {
            has_player: AtomicBool::new(false),
            needs_render: AtomicBool::new(false),
            scene_ready: AtomicBool::new(false),
            ime_active: AtomicBool::new(false),
            poll_queued: AtomicBool::new(false),
            last_logic_us: AtomicU64::new(0),
            last_render_us: AtomicU64::new(0),
            last_input_queue_us: AtomicU64::new(0),
            game_render_count: AtomicU64::new(0),
            next_frame_wait_us: AtomicU64::new(16_000),
            latest_texture: Mutex::new(None),
            input_queue: Mutex::new(VecDeque::with_capacity(64)),
        }
    }
}

pub struct StartPlayerArgs {
    pub descriptors: Arc<Descriptors>,
    pub url: Url,
    pub callback_href: String,
    pub cookie: Option<String>,
    pub referer: Option<String>,
    pub flashvars: Vec<(String, String)>,
    pub session_id: i64,
    pub login_session: Arc<RwLock<Option<AndroidLoginSession>>>,
    pub font_db: Arc<fontdb::Database>,
    pub viewport: (u32, u32),
    pub volume: f32,
    pub quality: StageQuality,
    pub speed: f64,
}

pub struct RenderStepResult {
    pub rendered: bool,
    pub logic_us: u64,
    pub render_us: u64,
    pub engine_wait_us: u64,
    pub texture: Option<TextureSnapshot>,
    pub scene_ready: bool,
    pub ime_query_hit: bool,
}

enum EngineCmd {
    StartPlayer(StartPlayerArgs, mpsc::SyncSender<Result<Option<TextureSnapshot>, String>>),
    StopPlayer(mpsc::SyncSender<()>),
    PollTasks,
    FlushInput,
    ResetClock,
    SetVolume(f32),
    SetQuality(StageQuality),
    SetSpeed(f64),
    Resize(u32, u32, mpsc::SyncSender<Option<TextureSnapshot>>),
    AdvanceLogicOnly {
        paused: bool,
        speed: f64,
    },
    TickAndRender {
        paused: bool,
        speed: f64,
        effective_fps: u32,
        interp_mode: u8,
        force_render: bool,
        set_volume: Option<f32>,
        set_quality: Option<StageQuality>,
    },
}

pub struct EngineThread {
    tx: mpsc::SyncSender<EngineCmd>,
    render_reply_rx: mpsc::Receiver<RenderStepResult>,
    pub shared: Arc<EngineSharedState>,
}

fn extract_texture_snapshot(player: &mut Player) -> Option<TextureSnapshot> {
    let wgpu_backend =
        <dyn std::any::Any>::downcast_ref::<WgpuRenderBackend<TextureTarget>>(player.renderer_mut())?;
    let target = wgpu_backend.target();
    Some(TextureSnapshot {
        texture: target.texture.clone(),
        generation: target.generation,
    })
}

fn drain_input_batch(
    shared: &EngineSharedState,
    player: &mut Player,
    proxy: &EventLoopProxy<AndroidUserEvent>,
) -> bool {
    let mut batch = Vec::with_capacity(16);
    if let Ok(mut q) = shared.input_queue.lock() {
        while let Some(item) = q.pop_front() {
            batch.push(item);
        }
    }
    if batch.is_empty() {
        return false;
    }
    let now = Instant::now();
    let mut max_queue_us = 0u64;
    let mut should_query_ime = false;
    for (ev, enqueued_at, query_ime) in batch {
        let q_us = now.saturating_duration_since(enqueued_at).as_micros() as u64;
        if q_us > max_queue_us {
            max_queue_us = q_us;
        }
        player.handle_event(ev);
        if query_ime {
            should_query_ime = true;
        }
    }
    shared.last_input_queue_us.store(max_queue_us, Ordering::Relaxed);
    if should_query_ime {
        let active = player.ime_cursor_area().is_some();
        shared.ime_active.store(active, Ordering::Relaxed);
        if active {
            let _ = proxy.send_event(AndroidUserEvent::ShowSoftKeyboard(true));
        }
        return active;
    }
    false
}

impl EngineThread {
    pub fn spawn(rt_handle: tokio::runtime::Handle, proxy: EventLoopProxy<AndroidUserEvent>) -> Self {
        // Bounded command channel prevents unbounded memory growth under extreme load.
        let (tx, rx) = mpsc::sync_channel::<EngineCmd>(128);
        // Reusable single-slot reply channel for TickAndRender (zero per-frame channel alloc!).
        let (render_reply_tx, render_reply_rx) = mpsc::sync_channel::<RenderStepResult>(1);
        let shared = Arc::new(EngineSharedState::default());
        let shared_bg = shared.clone();

        std::thread::Builder::new()
            .name("xingqi-engine-8m".into())
            .stack_size(ENGINE_STACK_SIZE_BYTES)
            .spawn(move || {
                crate::crash_guard::install_engine_thread_altstack();
                let _rt_guard = rt_handle.enter();
                let mut task_queue = LocalTaskQueue::new(proxy.clone());
                let mut player: Option<Arc<Mutex<Player>>> = None;
                let mut last_tick_time = Instant::now();
                let mut applied_speed_rate = 1.0_f64;

                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        EngineCmd::StartPlayer(args, reply) => {
                            player = None;
                            shared_bg.has_player.store(false, Ordering::Release);
                            shared_bg.needs_render.store(false, Ordering::Release);
                            shared_bg.scene_ready.store(false, Ordering::Release);
                            shared_bg.ime_active.store(false, Ordering::Release);
                            if let Ok(mut q) = shared_bg.input_queue.lock() {
                                q.clear();
                            }
                            if let Ok(mut lt) = shared_bg.latest_texture.lock() {
                                *lt = None;
                            }
                            task_queue = LocalTaskQueue::new(proxy.clone());

                            let content = PlayingContent::DirectFile(ContentDescriptor::new_remote(
                                args.url.clone(),
                            ));
                            let mut allowed = HashSet::new();
                            allowed.insert("aola.100bt.com".to_string());
                            allowed.insert("account.100bt.com".to_string());

                            let navigator = ExternalNavigatorBackend::new(
                                args.url.clone(),
                                args.referer.as_deref().and_then(|r| Url::parse(r).ok()),
                                args.cookie.clone(),
                                AndroidFutureSpawner::new(task_queue.clone()),
                                None,
                                true,
                                allowed,
                                SocketMode::Allow,
                                Rc::new(content),
                                AndroidNavigatorInterface,
                            );

                            let (tw, th) = args.viewport;
                            let target = match TextureTarget::new_gpu_only(&args.descriptors.device, (tw, th)) {
                                Ok(t) => t,
                                Err(err) => {
                                    let _ = reply.send(Err(format!("创建 GPU 渲染目标失败：{err}")));
                                    continue;
                                }
                            };
                            let renderer = match WgpuRenderBackend::new(args.descriptors.clone(), target) {
                                Ok(r) => r,
                                Err(err) => {
                                    let _ = reply.send(Err(format!("初始化渲染后端失败：{err}")));
                                    continue;
                                }
                            };

                            let spoof_url = Url::parse(&args.callback_href)
                                .ok()
                                .or_else(|| Some(args.url.clone()));
                            let ext_provider = AndroidExternalInterfaceProvider {
                                session_id: args.session_id,
                                lookup_flags: std::cell::Cell::new(0),
                                session: args.login_session,
                                proxy: proxy.clone(),
                                spoof_url,
                            };

                            let mut builder = PlayerBuilder::new()
                                .with_renderer(renderer)
                                .with_navigator(navigator)
                                .with_storage(Box::new(MemoryStorageBackend::new()))
                                .with_ui(AndroidUiBackend::new(proxy.clone(), args.font_db))
                                .with_external_interface(Box::new(ext_provider))
                                .with_video(ruffle_video_software::backend::SoftwareVideoBackend::new())
                                .with_viewport_dimensions(tw, th, 1.0)
                                .with_autoplay(true);

                            if let Ok(audio) = CpalAudioBackend::new(None) {
                                builder = builder.with_audio(audio);
                            }

                            let built = builder.build();
                            let snap = {
                                let mut p = built.lock().unwrap();
                                p.set_volume(args.volume);
                                p.set_quality(args.quality);
                                p.set_local_playback_rate(args.speed);
                                let tex = extract_texture_snapshot(&mut p);
                                p.fetch_root_movie(
                                    args.url.to_string(),
                                    args.flashvars,
                                    Box::new(|_| {}),
                                );
                                tex
                            };
                            if let Ok(mut lt) = shared_bg.latest_texture.lock() {
                                *lt = snap.clone();
                            }
                            applied_speed_rate = args.speed;
                            last_tick_time = Instant::now();
                            player = Some(built);
                            shared_bg.has_player.store(true, Ordering::Release);
                            shared_bg.needs_render.store(true, Ordering::Release);
                            let _ = reply.send(Ok(snap));
                        }
                        EngineCmd::StopPlayer(reply) => {
                            player = None;
                            shared_bg.has_player.store(false, Ordering::Release);
                            shared_bg.needs_render.store(false, Ordering::Release);
                            shared_bg.scene_ready.store(false, Ordering::Release);
                            shared_bg.ime_active.store(false, Ordering::Release);
                            if let Ok(mut q) = shared_bg.input_queue.lock() {
                                q.clear();
                            }
                            if let Ok(mut lt) = shared_bg.latest_texture.lock() {
                                *lt = None;
                            }
                            task_queue = LocalTaskQueue::new(proxy.clone());
                            let _ = reply.send(());
                        }
                        EngineCmd::PollTasks => {
                            shared_bg.poll_queued.store(false, Ordering::Release);
                            task_queue.poll_all();
                            if let Some(pl) = &player
                                && let Ok(p) = pl.lock()
                            {
                                shared_bg.needs_render.store(p.needs_render(), Ordering::Relaxed);
                            }
                        }
                        EngineCmd::FlushInput => {
                            if let Some(pl) = &player
                                && let Ok(mut p) = pl.lock()
                            {
                                let _ = drain_input_batch(&shared_bg, &mut p, &proxy);
                                shared_bg.needs_render.store(p.needs_render(), Ordering::Relaxed);
                            }
                        }
                        EngineCmd::ResetClock => {
                            last_tick_time = Instant::now();
                        }
                        EngineCmd::SetVolume(vol) => {
                            if let Some(pl) = &player
                                && let Ok(mut p) = pl.lock()
                            {
                                p.set_volume(vol);
                            }
                        }
                        EngineCmd::SetQuality(q) => {
                            if let Some(pl) = &player
                                && let Ok(mut p) = pl.lock()
                            {
                                p.set_quality(q);
                            }
                        }
                        EngineCmd::SetSpeed(spd) => {
                            if let Some(pl) = &player
                                && let Ok(mut p) = pl.lock()
                            {
                                p.set_local_playback_rate(spd);
                                applied_speed_rate = spd;
                            }
                        }
                        EngineCmd::Resize(w, h, reply) => {
                            let snap = if let Some(pl) = &player
                                && let Ok(mut p) = pl.lock()
                            {
                                p.set_viewport_dimensions(ViewportDimensions {
                                    width: w,
                                    height: h,
                                    scale_factor: 1.0,
                                });
                                let tex = extract_texture_snapshot(&mut p);
                                if let Ok(mut lt) = shared_bg.latest_texture.lock() {
                                    *lt = tex.clone();
                                }
                                tex
                            } else {
                                None
                            };
                            let _ = reply.send(snap);
                        }
                        EngineCmd::AdvanceLogicOnly { paused, speed } => {
                            // Poll any pending tasks opportunistically while we are already on the engine thread.
                            if shared_bg.poll_queued.swap(false, Ordering::AcqRel) {
                                task_queue.poll_all();
                            }
                            if let Some(pl) = &player
                                && let Ok(mut p) = pl.lock()
                            {
                                let _ = drain_input_batch(&shared_bg, &mut p, &proxy);
                                if paused {
                                    last_tick_time = Instant::now();
                                } else {
                                    let now = Instant::now();
                                    if (speed - applied_speed_rate).abs() > 1e-6 {
                                        p.set_local_playback_rate(speed);
                                        applied_speed_rate = speed;
                                    }
                                    let raw_dt = now
                                        .saturating_duration_since(last_tick_time)
                                        .min(Duration::from_millis(100));
                                    let dt = FloatDuration::from_std(raw_dt);
                                    if dt.as_millis() > 0.0 {
                                        last_tick_time = now;
                                        let t0 = Instant::now();
                                        let scaled_dt = FloatDuration::from_millis(dt.as_millis() * speed);
                                        p.tick(scaled_dt);
                                        shared_bg.last_logic_us.store(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
                                    }
                                }
                                let wait = p.time_til_next_frame();
                                let scaled_wait = if speed > 0.0 { wait.div_f64(speed) } else { wait };
                                shared_bg.next_frame_wait_us.store(
                                    scaled_wait.as_micros().min(100_000) as u64,
                                    Ordering::Relaxed,
                                );
                                shared_bg.needs_render.store(p.needs_render(), Ordering::Relaxed);
                                shared_bg.scene_ready.store(
                                    ruffle_core::aola_packet_tap::is_scene_manager_ready(),
                                    Ordering::Relaxed,
                                );
                            }
                        }
                        EngineCmd::TickAndRender {
                            paused,
                            speed,
                            effective_fps,
                            interp_mode,
                            force_render,
                            set_volume,
                            set_quality,
                        } => {
                            if shared_bg.poll_queued.swap(false, Ordering::AcqRel) {
                                task_queue.poll_all();
                            }
                            let mut out = RenderStepResult {
                                rendered: false,
                                logic_us: 0,
                                render_us: 0,
                                engine_wait_us: 0,
                                texture: None,
                                scene_ready: false,
                                ime_query_hit: false,
                            };
                            if let Some(pl) = &player
                                && let Ok(mut p) = pl.lock()
                            {
                                out.ime_query_hit = drain_input_batch(&shared_bg, &mut p, &proxy);
                                if !paused {
                                    let now = Instant::now();
                                    if (speed - applied_speed_rate).abs() > 1e-6 {
                                        p.set_local_playback_rate(speed);
                                        applied_speed_rate = speed;
                                    }
                                    let raw_dt = now
                                        .saturating_duration_since(last_tick_time)
                                        .min(Duration::from_millis(100));
                                    let dt = FloatDuration::from_std(raw_dt);
                                    if dt.as_millis() > 0.0 {
                                        last_tick_time = now;
                                        let t0 = Instant::now();
                                        let scaled_dt = FloatDuration::from_millis(dt.as_millis() * speed);
                                        p.tick(scaled_dt);
                                        out.logic_us = t0.elapsed().as_micros() as u64;
                                        shared_bg.last_logic_us.store(out.logic_us, Ordering::Relaxed);
                                    }
                                } else {
                                    last_tick_time = Instant::now();
                                }
                                let sr = ruffle_core::aola_packet_tap::is_scene_manager_ready();
                                out.scene_ready = sr;
                                shared_bg.scene_ready.store(sr, Ordering::Relaxed);

                                let should_render = force_render || p.needs_render();
                                if should_render {
                                    ruffle_core::aola_motion_interp::set_render_virtual_time_ms(
                                        p.virtual_time_ms(),
                                    );
                                    let alpha = if effective_fps == 0
                                        || interp_mode == 0
                                        || f64::from(effective_fps) <= p.logic_frame_rate() + 1.0
                                    {
                                        1.0
                                    } else {
                                        p.interpolation_alpha()
                                    };
                                    ruffle_core::aola_motion_interp::set_render_alpha(alpha);
                                    let t0 = Instant::now();
                                    p.render();
                                    out.render_us = t0.elapsed().as_micros() as u64;
                                    shared_bg.last_render_us.store(out.render_us, Ordering::Relaxed);
                                    shared_bg.game_render_count.fetch_add(1, Ordering::Relaxed);
                                    out.rendered = true;
                                    let tex = extract_texture_snapshot(&mut p);
                                    if let Ok(mut lt) = shared_bg.latest_texture.lock() {
                                        *lt = tex.clone();
                                    }
                                    out.texture = tex;
                                }
                                if let Some(v) = set_volume {
                                    p.set_volume(v);
                                }
                                if let Some(q) = set_quality {
                                    p.set_quality(q);
                                }
                                let wait = p.time_til_next_frame();
                                let scaled_wait = if speed > 0.0 { wait.div_f64(speed) } else { wait };
                                shared_bg.next_frame_wait_us.store(
                                    scaled_wait.as_micros().min(100_000) as u64,
                                    Ordering::Relaxed,
                                );
                                shared_bg.needs_render.store(p.needs_render(), Ordering::Relaxed);
                            }
                            let _ = render_reply_tx.send(out);
                        }
                    }
                }
            })
            .expect("Failed to spawn 8MB engine pthread");

        Self { tx, render_reply_rx, shared }
    }

    #[inline]
    pub fn has_player(&self) -> bool {
        self.shared.has_player.load(Ordering::Acquire)
    }

    /// Lock-free check (zero cross-thread blocking!).
    #[inline]
    pub fn needs_render(&self) -> bool {
        self.shared.has_player.load(Ordering::Relaxed)
            && self.shared.needs_render.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn next_frame_wait(&self) -> Duration {
        Duration::from_micros(self.shared.next_frame_wait_us.load(Ordering::Relaxed).clamp(1_000, 100_000))
    }

    /// Returns cached GPU texture snapshot without blocking the engine thread.
    pub fn cached_texture(&self) -> Option<TextureSnapshot> {
        self.shared.latest_texture.lock().ok().and_then(|g| g.clone())
    }

    pub fn start_player(&mut self, args: StartPlayerArgs) -> Result<Option<TextureSnapshot>, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(EngineCmd::StartPlayer(args, reply_tx))
            .map_err(|_| "引擎线程已退出".to_string())?;
        reply_rx.recv().map_err(|_| "引擎线程无响应".to_string())?
    }

    pub fn stop_player(&mut self) {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self.tx.send(EngineCmd::StopPlayer(reply_tx)).is_ok() {
            let _ = reply_rx.recv();
        }
    }

    /// Coalesced non-blocking task poll: multiple rapid wakes collapse into one engine poll.
    pub fn poll_tasks_async(&self) {
        if !self.shared.poll_queued.swap(true, Ordering::AcqRel) {
            let _ = self.tx.try_send(EngineCmd::PollTasks);
        }
    }

    pub fn reset_clock(&self) {
        let _ = self.tx.try_send(EngineCmd::ResetClock);
    }

    pub fn set_volume(&self, v: f32) {
        let _ = self.tx.try_send(EngineCmd::SetVolume(v));
    }

    pub fn set_quality(&self, q: StageQuality) {
        let _ = self.tx.try_send(EngineCmd::SetQuality(q));
    }

    pub fn set_speed(&self, spd: f64) {
        let _ = self.tx.try_send(EngineCmd::SetSpeed(spd));
    }

    pub fn resize(&self, w: u32, h: u32) -> Option<TextureSnapshot> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self.tx.send(EngineCmd::Resize(w, h, reply_tx)).is_ok() {
            reply_rx.recv().ok().flatten()
        } else {
            None
        }
    }

    /// Non-blocking ordered input queue with MouseMove coalescing and bounded backpressure.
    /// Strict FIFO order is preserved for MouseDown / MouseUp / Wheel / Key / IME events!
    pub fn push_events_async(&self, events: Vec<PlayerEvent>, query_ime: bool, flush_now: bool) {
        if !self.has_player() || events.is_empty() {
            return;
        }
        let now = Instant::now();
        let last_idx = events.len() - 1;
        if let Ok(mut q) = self.shared.input_queue.lock() {
            for (idx, ev) in events.into_iter().enumerate() {
                let qi = query_ime && idx == last_idx;
                // Coalesce ONLY consecutive MouseMove events at the tail (never reorder across click/key!).
                if matches!(ev, PlayerEvent::MouseMove { .. })
                    && let Some((PlayerEvent::MouseMove { .. }, _, false)) = q.back()
                {
                    q.pop_back();
                }
                if q.len() >= MAX_QUEUED_INPUT_EVENTS {
                    // Drop oldest redundant MouseMove if full; never drop MouseDown/MouseUp/Key!
                    if let Some(pos) = q.iter().position(|(e, _, _)| matches!(e, PlayerEvent::MouseMove { .. })) {
                        q.remove(pos);
                    } else {
                        break;
                    }
                }
                q.push_back((ev, now, qi));
            }
        }
        if flush_now {
            let _ = self.tx.try_send(EngineCmd::FlushInput);
        }
    }

    /// Non-blocking logic advance request for background / non-present ticks.
    pub fn advance_logic_async(&self, paused: bool, speed: f64) {
        if !self.has_player() {
            return;
        }
        let _ = self.tx.try_send(EngineCmd::AdvanceLogicOnly { paused, speed });
    }

    /// Reusable-channel atomic tick + game render; returns exact `engine_wait_us` and `render_us`.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_and_render(
        &self,
        paused: bool,
        speed: f64,
        effective_fps: u32,
        interp_mode: u8,
        force_render: bool,
        set_volume: Option<f32>,
        set_quality: Option<StageQuality>,
    ) -> RenderStepResult {
        if !self.has_player() {
            return RenderStepResult {
                rendered: false,
                logic_us: 0,
                render_us: 0,
                engine_wait_us: 0,
                texture: None,
                scene_ready: false,
                ime_query_hit: false,
            };
        }
        let t_wait = Instant::now();
        if self
            .tx
            .send(EngineCmd::TickAndRender {
                paused,
                speed,
                effective_fps,
                interp_mode,
                force_render,
                set_volume,
                set_quality,
            })
            .is_ok()
            && let Ok(mut r) = self.render_reply_rx.recv()
        {
            r.engine_wait_us = t_wait.elapsed().as_micros() as u64;
            return r;
        }
        RenderStepResult {
            rendered: false,
            logic_us: 0,
            render_us: 0,
            engine_wait_us: t_wait.elapsed().as_micros() as u64,
            texture: None,
            scene_ready: false,
            ime_query_hit: false,
        }
    }
}
