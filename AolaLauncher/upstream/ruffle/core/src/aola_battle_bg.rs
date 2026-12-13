//! Custom battle background renderer (supports static PNG/JPG and animated GIF / PNG-sequence wallpapers).
//! Renders directly into `FightPanel`'s `backgroundLayer` (`960x560` logical stage) with aspect-fill cover.

use crate::context::RenderContext;
use crate::display_object::{DisplayObject, TDisplayObject};
use ruffle_render::bitmap::{Bitmap, BitmapFormat, BitmapHandle, PixelRegion, PixelSnapping};
use ruffle_render::commands::CommandHandler;
use ruffle_render::matrix::Matrix;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

struct DecodedFrame {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    delay: Duration,
}

struct BgState {
    enabled: bool,
    path: String,
    generation: u64,
    loading: bool,
    status: String,
    frames: Arc<Vec<DecodedFrame>>,
    total_duration: Duration,
    started_at: Instant,
}

impl Default for BgState {
    fn default() -> Self {
        Self {
            enabled: false,
            path: String::new(),
            generation: 0,
            loading: false,
            status: String::new(),
            frames: Arc::new(Vec::new()),
            total_duration: Duration::ZERO,
            started_at: Instant::now(),
        }
    }
}

static ENABLED_FAST: AtomicBool = AtomicBool::new(false);
static LOADED_CONFIG: AtomicBool = AtomicBool::new(false);
static GEN_COUNTER: AtomicU64 = AtomicU64::new(1);
static STATE: LazyLock<Mutex<BgState>> = LazyLock::new(|| Mutex::new(BgState::default()));

struct GpuBgCache {
    generation: u64,
    handles: Vec<Option<BitmapHandle>>,
    last_frame_idx: usize,
}

thread_local! {
    static GPU_CACHE: RefCell<GpuBgCache> = const {
        RefCell::new(GpuBgCache {
            generation: 0,
            handles: Vec::new(),
            last_frame_idx: usize::MAX,
        })
    };
}

fn config_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| PathBuf::from(root).join("AolaLauncherDev/BattleBg.json"))
}

fn cache_frames_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| PathBuf::from(root).join("AolaLauncherDev/battle-bg-frames"))
}

pub fn ensure_loaded() {
    if LOADED_CONFIG.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(path) = config_path() else {
        return;
    };
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return;
    };
    let enabled = val["enabled"].as_bool().unwrap_or(false);
    let img_path = val["path"].as_str().unwrap_or_default().to_owned();
    if !img_path.is_empty() && Path::new(&img_path).exists() {
        apply_config(enabled, img_path, false);
    } else if let Ok(mut st) = STATE.lock() {
        st.enabled = false;
        ENABLED_FAST.store(false, Ordering::Relaxed);
    }
}

fn save_config(enabled: bool, path: &str) {
    let Some(cfg) = config_path() else {
        return;
    };
    if let Some(parent) = cfg.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serde_json::json!({
        "enabled": enabled,
        "path": path,
    });
    let _ = std::fs::write(cfg, json.to_string());
}

pub fn is_enabled() -> bool {
    ensure_loaded();
    ENABLED_FAST.load(Ordering::Relaxed)
}

pub fn current_config() -> (bool, String, String) {
    ensure_loaded();
    if let Ok(st) = STATE.lock() {
        (st.enabled, st.path.clone(), st.status.clone())
    } else {
        (false, String::new(), String::new())
    }
}

pub fn set_enabled(enabled: bool) {
    ensure_loaded();
    let path = if let Ok(mut st) = STATE.lock() {
        st.enabled = enabled;
        ENABLED_FAST.store(enabled && !st.path.is_empty(), Ordering::Relaxed);
        st.path.clone()
    } else {
        String::new()
    };
    save_config(enabled, &path);
}

pub fn set_background_path(path: String) {
    ensure_loaded();
    apply_config(!path.is_empty(), path, true);
}

pub fn clear_background() {
    ensure_loaded();
    apply_config(false, String::new(), true);
}

fn apply_config(enabled: bool, path: String, persist: bool) {
    let generation = GEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut st) = STATE.lock() {
        st.enabled = enabled;
        st.path = path.clone();
        st.generation = generation;
        st.frames = Arc::new(Vec::new());
        st.total_duration = Duration::ZERO;
        st.started_at = Instant::now();
        if path.is_empty() {
            st.loading = false;
            st.status.clear();
            ENABLED_FAST.store(false, Ordering::Relaxed);
        } else {
            st.loading = true;
            st.status = "正在解码背景壁纸...".to_owned();
            ENABLED_FAST.store(enabled, Ordering::Relaxed);
        }
    }
    if persist {
        save_config(enabled, &path);
    }
    if path.is_empty() {
        return;
    }
    std::thread::Builder::new()
        .name("aola-battle-bg-decode".to_owned())
        .spawn(move || {
            let decoded = decode_background_frames(Path::new(&path));
            if let Ok(mut st) = STATE.lock()
                && st.generation == generation
            {
                st.loading = false;
                match decoded {
                    Ok(frames) if !frames.is_empty() => {
                        let count = frames.len();
                        let total: Duration = frames.iter().map(|f| f.delay).sum();
                        st.total_duration = total;
                        st.started_at = Instant::now();
                        st.frames = Arc::new(frames);
                        st.status = if count == 1 {
                            "已就绪（静态壁纸）".to_owned()
                        } else {
                            format!("已就绪（{count} 帧动态壁纸）")
                        };
                    }
                    Ok(_) => {
                        st.status = "解码失败：未找到有效图像帧".to_owned();
                    }
                    Err(err) => {
                        st.status = format!("解码失败：{err}");
                    }
                }
            }
        })
        .ok();
}

fn downscale_rgba(img: image::DynamicImage) -> (u32, u32, Vec<u8>) {
    let (w, h) = (img.width(), img.height());
    let resized = if w > 1280 || h > 720 {
        img.resize(1280, 720, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    (rgba.width(), rgba.height(), rgba.into_raw())
}

fn decode_background_frames(path: &Path) -> Result<Vec<DecodedFrame>, String> {
    if path.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(path)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg"))
            })
            .collect();
        files.sort();
        let mut out = Vec::new();
        for f in files.into_iter().take(180) {
            if let Ok(bytes) = std::fs::read(&f)
                && let Ok(img) = image::load_from_memory(&bytes)
            {
                let (w, h, rgba) = downscale_rgba(img);
                out.push(DecodedFrame {
                    width: w,
                    height: h,
                    rgba,
                    delay: Duration::from_millis(40),
                });
            }
        }
        return Ok(out);
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "gif" {
        return decode_gif_via_windows(path);
    }

    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let img = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
    let (w, h, rgba) = downscale_rgba(img);
    Ok(vec![DecodedFrame {
        width: w,
        height: h,
        rgba,
        delay: Duration::from_secs(1),
    }])
}

fn hash_path_and_len(path: &Path) -> u64 {
    let meta_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut h: u64 = 0xcbf29ce484222325;
    for b in path.to_string_lossy().as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h ^ meta_len
}

#[cfg(windows)]
fn decode_gif_via_windows(path: &Path) -> Result<Vec<DecodedFrame>, String> {
    use std::os::windows::process::CommandExt;
    let cache_dir = cache_frames_root()
        .ok_or_else(|| "缺少本地缓存目录".to_owned())?
        .join(format!("{:016x}", hash_path_and_len(path)));
    let delays_file = cache_dir.join("delays.txt");

    if !delays_file.exists() {
        let _ = std::fs::create_dir_all(&cache_dir);
        let gif_escaped = path.to_string_lossy().replace('\'', "''");
        let out_escaped = cache_dir.to_string_lossy().replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Drawing; \
             $img = [System.Drawing.Image]::FromFile('{gif_escaped}'); \
             $dim = New-Object System.Drawing.Imaging.FrameDimension($img.FrameDimensionsList[0]); \
             $cnt = [Math]::Min($img.GetFrameCount($dim), 120); \
             $delays = @(); \
             try {{ $prop = $img.GetPropertyItem(0x5100).Value }} catch {{ $prop = $null }}; \
             for ($i=0; $i -lt $cnt; $i++) {{ \
               $img.SelectActiveFrame($dim, $i) | Out-Null; \
               $ms = 50; \
               if ($prop -ne $null -and ($i*4 + 3) -lt $prop.Length) {{ \
                 $d = [BitConverter]::ToInt32($prop, $i*4) * 10; \
                 if ($d -ge 20) {{ $ms = $d }} \
               }}; \
               $delays += $ms; \
               $bmp = New-Object System.Drawing.Bitmap($img); \
               $bmp.Save((Join-Path '{out_escaped}' ('f_' + $i.ToString('D4') + '.png')), [System.Drawing.Imaging.ImageFormat]::Png); \
               $bmp.Dispose(); \
             }}; \
             $img.Dispose(); \
             Set-Content -Path (Join-Path '{out_escaped}' 'delays.txt') -Value ($delays -join ',') -Encoding ASCII"
        );
        let mut cmd = std::process::Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script]);
        cmd.creation_flags(0x0800_0000);
        let status = cmd.status().map_err(|e| e.to_string())?;
        if !status.success() {
            return Err("GIF 解码失败".to_owned());
        }
    }

    let delays_str = std::fs::read_to_string(&delays_file).map_err(|e| e.to_string())?;
    let delays: Vec<u64> = delays_str
        .trim()
        .split(',')
        .filter_map(|s| s.trim().parse::<u64>().ok())
        .collect();
    let mut frames = Vec::with_capacity(delays.len());
    for (i, ms) in delays.into_iter().enumerate() {
        let fpath = cache_dir.join(format!("f_{i:04}.png"));
        if let Ok(bytes) = std::fs::read(&fpath)
            && let Ok(img) = image::load_from_memory(&bytes)
        {
            let (w, h, rgba) = downscale_rgba(img);
            frames.push(DecodedFrame {
                width: w,
                height: h,
                rgba,
                delay: Duration::from_millis(ms.clamp(20, 2000)),
            });
        }
    }
    Ok(frames)
}

#[cfg(not(windows))]
fn decode_gif_via_windows(_path: &Path) -> Result<Vec<DecodedFrame>, String> {
    Err("仅支持 Windows GIF 动态壁纸".to_owned())
}

/// Called from `MovieClip::render_self` on `backgroundLayer` inside Aola Star battle.
/// Returns `true` if a custom background frame was drawn (caller should skip default background).
pub fn render_if_active<'gc>(
    clip: DisplayObject<'gc>,
    context: &mut RenderContext<'_, 'gc>,
) -> bool {
    if !ENABLED_FAST.load(Ordering::Relaxed) {
        return false;
    }
    let Some(name) = clip.name() else {
        return false;
    };
    if name != ruffle_wstr::WStr::from_units(b"backgroundLayer") {
        return false;
    }
    if !context
        .stage
        .root_clip()
        .is_some_and(|r| r.movie().url().starts_with("https://aola.100bt.com/play/"))
    {
        return false;
    }

    let (generation, frames, total_dur, started_at) = {
        let Ok(st) = STATE.lock() else {
            return false;
        };
        if !st.enabled || st.frames.is_empty() {
            return false;
        }
        (st.generation, Arc::clone(&st.frames), st.total_duration, st.started_at)
    };

    let frame_idx = if frames.len() == 1 || total_dur.is_zero() {
        0
    } else {
        let elapsed_ms = started_at.elapsed().as_millis() as u64 % (total_dur.as_millis().max(1) as u64);
        let mut acc = 0u64;
        let mut picked = 0usize;
        for (i, f) in frames.iter().enumerate() {
            acc += f.delay.as_millis().max(1) as u64;
            if elapsed_ms < acc {
                picked = i;
                break;
            }
        }
        picked
    };

    let frame = &frames[frame_idx];
    let (handle, advanced) = GPU_CACHE.with_borrow_mut(|cache| {
        if cache.generation != generation {
            cache.generation = generation;
            cache.handles = vec![None; frames.len()];
            cache.last_frame_idx = usize::MAX;
        }
        let advanced = frames.len() > 1 && cache.last_frame_idx != frame_idx;
        cache.last_frame_idx = frame_idx;
        if let Some(Some(existing)) = cache.handles.get(frame_idx) {
            return (Some(existing.clone()), advanced);
        }
        let bmp = Bitmap::new(
            frame.width,
            frame.height,
            BitmapFormat::Rgba,
            frame.rgba.clone(),
        );
        if let Ok(h) = context.renderer.register_bitmap(bmp) {
            if let Some(slot) = cache.handles.get_mut(frame_idx) {
                *slot = Some(h.clone());
            }
            (Some(h), advanced)
        } else {
            (None, advanced)
        }
    });

    let Some(handle) = handle else {
        return false;
    };
    if advanced {
        clip.invalidate_cached_bitmap();
    }

    // Cover-fit into the 960x560 logical Flash battle stage.
    let target_w = 960.0f32;
    let target_h = 560.0f32;
    let src_w = frame.width.max(1) as f32;
    let src_h = frame.height.max(1) as f32;
    let scale = (target_w / src_w).max(target_h / src_h);
    let draw_w = src_w * scale;
    let draw_h = src_h * scale;
    let dx = (target_w - draw_w) * 0.5;
    let dy = (target_h - draw_h) * 0.5;

    let mut tf = context.transform_stack.transform();
    tf.matrix *= Matrix {
        a: scale,
        b: 0.0,
        c: 0.0,
        d: scale,
        tx: swf::Twips::from_pixels(f64::from(dx)),
        ty: swf::Twips::from_pixels(f64::from(dy)),
    };
    context.commands.render_bitmap(
        handle,
        tf,
        true,
        PixelSnapping::Never,
        PixelRegion::for_whole_size(frame.width, frame.height),
    );
    true
}
