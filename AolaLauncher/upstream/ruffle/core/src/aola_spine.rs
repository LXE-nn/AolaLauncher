//! Native GPU Spine 3.7/3.8/4.x skeletal animation runtime for Aola Star H5 HD pet assets:
//! - Breathing portraits/posters: `https://aola.100bt.com/h5/peticon/newbreath/petmovie{id}/...`
//! - Battle models: `https://aola.100bt.com/h5/petfightassets/spine/pet{id}/...`
//!
//! Features:
//! - Multi-page texture atlases with LRU GPU texture cache & automatic rebuild from compressed PNGs
//! - Full Spine 3.7/3.8/4.x JSON & Atlas parsing (`skins` object/array, 3.8 curves, `linkedmesh`)
//! - Complex skeletal constraints in exact Spine `order`: 1/2-bone IK, Transform, and Path constraints
//! - `drawOrder` timelines, `deform` FFD, `clipping` polygon masks, and Normal/Add/Screen/Multiply blends

use ruffle_render::backend::RenderBackend;
use ruffle_render::bitmap::{Bitmap, BitmapFormat, BitmapHandle};
use ruffle_render::commands::{CommandHandler, CommandList, RenderBlendMode};
use ruffle_render::matrix::Matrix;
use ruffle_render::transform::Transform;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use swf::{BlendMode, ColorTransform, Fixed8, Rectangle, Twips};

#[derive(Clone, Debug)]
struct AtlasRegion {
    page: usize,
    u: f32,
    v: f32,
    u2: f32,
    v2: f32,
    rotate: bool,
    width: f32,
    height: f32,
    orig_w: f32,
    orig_h: f32,
    offset_x: f32,
    offset_y: f32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum TransformMode {
    Normal,
    OnlyTranslation,
    NoRotationOrReflection,
    NoScale,
    NoScaleOrReflection,
}

#[derive(Clone, Debug)]
struct BoneData {
    parent: Option<usize>,
    length: f32,
    x: f32,
    y: f32,
    rotation: f32,
    scale_x: f32,
    scale_y: f32,
    shear_x: f32,
    shear_y: f32,
    transform: TransformMode,
}

#[derive(Clone, Debug)]
struct SlotData {
    bone: usize,
    attachment: Option<String>,
    color: [f32; 4],
    blend: BlendMode,
}

#[derive(Clone, Debug)]
enum MeshVertices {
    Rigid(Vec<f32>), // [x0, y0, x1, y1, ...]
    Weighted(Vec<Vec<(usize, f32, f32, f32)>>), // per vertex: [(bone_idx, vx, vy, weight)]
}

#[derive(Clone, Debug)]
enum Attachment {
    Region {
        region: AtlasRegion,
        x: f32,
        y: f32,
        rotation: f32,
        scale_x: f32,
        scale_y: f32,
        width: f32,
        height: f32,
        color: [f32; 4],
    },
    Mesh {
        region: AtlasRegion,
        uvs: Vec<f32>,
        triangles: Vec<u32>,
        vertices: MeshVertices,
        color: [f32; 4],
    },
    Path {
        vertices: MeshVertices,
        vertex_count: usize,
        closed: bool,
        constant_speed: bool,
        lengths: Vec<f32>,
    },
    Clipping {
        vertices: MeshVertices,
        vertex_count: usize,
        end_slot: Option<usize>,
    },
}

#[derive(Clone, Debug)]
struct IkConstraintData {
    order: i32,
    bones: Vec<usize>,
    target: usize,
    mix: f32,
    bend_direction: f32,
    compress: bool,
    stretch: bool,
}

#[derive(Clone, Debug)]
struct TransformConstraintData {
    order: i32,
    bones: Vec<usize>,
    target: usize,
    rotate_mix: f32,
    translate_mix: f32,
    scale_mix: f32,
    shear_mix: f32,
    offset_rotation: f32,
    offset_x: f32,
    offset_y: f32,
    offset_scale_x: f32,
    offset_scale_y: f32,
    offset_shear_y: f32,
    relative: bool,
    local: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PositionMode {
    Fixed,
    Percent,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SpacingMode {
    Length,
    Fixed,
    Percent,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum RotateMode {
    Tangent,
    Chain,
    ChainScale,
}

#[derive(Clone, Debug)]
struct PathConstraintData {
    order: i32,
    bones: Vec<usize>,
    target_slot: usize,
    position_mode: PositionMode,
    spacing_mode: SpacingMode,
    rotate_mode: RotateMode,
    offset_rotation: f32,
    position: f32,
    spacing: f32,
    rotate_mix: f32,
    translate_mix: f32,
}

#[derive(Copy, Clone, Debug)]
enum ConstraintRef {
    Ik(usize),
    Transform(usize),
    Path(usize),
}

#[derive(Clone, Debug)]
enum Curve {
    Linear,
    Stepped,
    Bezier(f32, f32, f32, f32),
}

impl Curve {
    fn apply(&self, t: f32) -> f32 {
        match *self {
            Curve::Linear => t,
            Curve::Stepped => 0.0,
            Curve::Bezier(cx1, cy1, cx2, cy2) => {
                let mut u = t;
                for _ in 0..5 {
                    let inv = 1.0 - u;
                    let x = 3.0 * inv * inv * u * cx1 + 3.0 * inv * u * u * cx2 + u * u * u;
                    let dx = 3.0 * inv * inv * cx1
                        + 6.0 * inv * u * (cx2 - cx1)
                        + 3.0 * u * u * (1.0 - cx2);
                    if dx.abs() < 1e-5 {
                        break;
                    }
                    u = (u - (x - t) / dx).clamp(0.0, 1.0);
                }
                let inv = 1.0 - u;
                3.0 * inv * inv * u * cy1 + 3.0 * inv * u * u * cy2 + u * u * u
            }
        }
    }
}

#[derive(Clone, Debug)]
struct RotateKey {
    time: f32,
    angle: f32,
    curve: Curve,
}

#[derive(Clone, Debug)]
struct Vec2Key {
    time: f32,
    x: f32,
    y: f32,
    curve: Curve,
}

#[derive(Clone, Debug)]
struct ScalarKey {
    time: f32,
    value: f32,
    curve: Curve,
}

#[derive(Clone, Debug)]
struct BoneTimeline {
    bone: usize,
    rotate: Vec<RotateKey>,
    translate: Vec<Vec2Key>,
    scale: Vec<Vec2Key>,
    shear: Vec<Vec2Key>,
}

#[derive(Clone, Debug)]
struct SlotAttachKey {
    time: f32,
    name: Option<String>,
}

#[derive(Clone, Debug)]
struct SlotColorKey {
    time: f32,
    color: [f32; 4],
    curve: Curve,
}

#[derive(Clone, Debug)]
struct SlotTimeline {
    slot: usize,
    attachment: Vec<SlotAttachKey>,
    color: Vec<SlotColorKey>,
}

#[derive(Clone, Debug)]
struct DeformKey {
    time: f32,
    offset: usize,
    vertices: Vec<f32>,
    curve: Curve,
}

#[derive(Clone, Debug)]
struct DeformTimeline {
    slot: usize,
    attachment: String,
    keys: Vec<DeformKey>,
}

#[derive(Clone, Debug)]
struct IkTimeline {
    ik_index: usize,
    keys: Vec<(f32, f32, f32, Curve)>, // (time, mix, bend_direction, curve)
}

#[derive(Clone, Debug)]
struct PathTimeline {
    path_index: usize,
    position: Vec<ScalarKey>,
    spacing: Vec<ScalarKey>,
    mix: Vec<Vec2Key>, // (rotate_mix, translate_mix)
}

#[derive(Clone, Debug)]
struct DrawOrderKey {
    time: f32,
    order: Vec<usize>,
}

#[derive(Clone, Debug)]
struct Animation {
    duration: f32,
    bones: Vec<BoneTimeline>,
    slots: Vec<SlotTimeline>,
    deforms: Vec<DeformTimeline>,
    iks: Vec<IkTimeline>,
    paths: Vec<PathTimeline>,
    draw_order: Vec<DrawOrderKey>,
}

#[derive(Copy, Clone, Debug)]
struct LocalBone {
    x: f32,
    y: f32,
    rotation: f32,
    scale_x: f32,
    scale_y: f32,
    shear_x: f32,
    shear_y: f32,
}

#[derive(Copy, Clone, Debug)]
struct WorldBone {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    x: f32,
    y: f32,
}

struct AtlasPage {
    width: u32,
    height: u32,
    png_bytes: Vec<u8>,
    /// Pre-decoded premultiplied RGBA ready for instant (~3ms) GPU upload on main thread.
    /// Cleared immediately after upload to save CPU RAM; rebuilt asynchronously if evicted.
    ready_rgba: Mutex<Option<Vec<u8>>>,
    decoding: AtomicBool,
}

pub struct SpineAsset {
    bones: Vec<BoneData>,
    slots: Vec<SlotData>,
    attachments: Vec<HashMap<String, Attachment>>,
    iks: Vec<IkConstraintData>,
    transforms: Vec<TransformConstraintData>,
    paths: Vec<PathConstraintData>,
    constraint_order: Vec<ConstraintRef>,
    animations: HashMap<String, Animation>,
    anim_bounds: HashMap<String, (f32, f32, f32, f32)>,
    locked_target: Mutex<HashMap<(usize, String), (f32, f32, f32, f32)>>,
    /// Per-instance animation playback tracker: `(last_anim, anim_start, last_frame, frame_at)`
    /// so battle attack animations start at t=0 and stay 1:1 synced with Flash frame indices.
    anim_state: Mutex<HashMap<usize, (String, Instant, Option<u32>, Instant)>>,
    default_anim: String,
    setup_bounds: (f32, f32, f32, f32),
    pages: Vec<AtlasPage>,
    portrait_factor: f32,
    battle_factor: f32,
    start_instant: Instant,
}

fn parse_hex_color(s: &str) -> [f32; 4] {
    let bytes = s.as_bytes();
    let hex = |i: usize| -> f32 {
        if i + 2 <= bytes.len() {
            u8::from_str_radix(&s[i..i + 2], 16).unwrap_or(255) as f32 / 255.0
        } else {
            1.0
        }
    };
    [hex(0), hex(2), hex(4), hex(6)]
}

fn parse_curve(v: &Value) -> Curve {
    match v.get("curve") {
        Some(Value::String(s)) if s == "stepped" => Curve::Stepped,
        Some(Value::Array(arr)) if arr.len() >= 4 => Curve::Bezier(
            arr[0].as_f64().unwrap_or(0.0) as f32,
            arr[1].as_f64().unwrap_or(0.0) as f32,
            arr[2].as_f64().unwrap_or(1.0) as f32,
            arr[3].as_f64().unwrap_or(1.0) as f32,
        ),
        // Spine 3.8 numeric curve format: `curve: cx1, c2: cy1, c3: cx2, c4: cy2`
        Some(Value::Number(n)) => {
            let cx1 = n.as_f64().unwrap_or(0.0) as f32;
            let cy1 = v.get("c2").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32;
            let cx2 = v.get("c3").and_then(|x| x.as_f64()).unwrap_or(1.0) as f32;
            let cy2 = v.get("c4").and_then(|x| x.as_f64()).unwrap_or(1.0) as f32;
            Curve::Bezier(cx1, cy1, cx2, cy2)
        }
        _ => Curve::Linear,
    }
}

/// Extracts ALL atlas page PNG filenames from a Spine `.atlas` text file (supports multi-page atlases).
pub fn parse_atlas_page_filenames(atlas_text: &str) -> Vec<String> {
    let mut pages = Vec::new();
    for line in atlas_text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.contains(':') && trimmed.ends_with(".png") {
            pages.push(trimmed.to_string());
        }
    }
    pages
}

/// Backwards-compatible helper returning the primary atlas PNG filename.
pub fn parse_atlas_page_filename(atlas_text: &str) -> Option<String> {
    parse_atlas_page_filenames(atlas_text).into_iter().next()
}

fn parse_atlas(atlas_text: &str, page_dims: &[(u32, u32)]) -> HashMap<String, AtlasRegion> {
    let mut regions = HashMap::new();
    let mut current_page: usize = 0;
    let mut seen_any_page = false;
    let mut page_w = page_dims.first().map_or(1024.0, |(w, _)| (*w).max(1) as f32);
    let mut page_h = page_dims.first().map_or(1024.0, |(_, h)| (*h).max(1) as f32);

    let mut current_name: Option<String> = None;
    let mut rotate = false;
    let mut xy = (0.0f32, 0.0f32);
    let mut size = (0.0f32, 0.0f32);
    let mut orig = (0.0f32, 0.0f32);
    let mut offset = (0.0f32, 0.0f32);

    let flush = |regions: &mut HashMap<String, AtlasRegion>,
                 name: Option<String>,
                 page: usize,
                 rotate: bool,
                 xy: (f32, f32),
                 size: (f32, f32),
                 orig: (f32, f32),
                 offset: (f32, f32),
                 page_w: f32,
                 page_h: f32| {
        if let Some(n) = name {
            let (aw, ah) = if rotate {
                (size.1, size.0)
            } else {
                (size.0, size.1)
            };
            let u = xy.0 / page_w;
            let v = xy.1 / page_h;
            let u2 = (xy.0 + aw) / page_w;
            let v2 = (xy.1 + ah) / page_h;
            regions.insert(
                n,
                AtlasRegion {
                    page,
                    u,
                    v,
                    u2,
                    v2,
                    rotate,
                    width: size.0,
                    height: size.1,
                    orig_w: if orig.0 > 0.0 { orig.0 } else { size.0 },
                    orig_h: if orig.1 > 0.0 { orig.1 } else { size.1 },
                    offset_x: offset.0,
                    offset_y: offset.1,
                },
            );
        }
    };

    let mut in_page_header = false;
    for raw_line in atlas_text.lines() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() {
            flush(
                &mut regions,
                current_name.take(),
                current_page,
                rotate,
                xy,
                size,
                orig,
                offset,
                page_w,
                page_h,
            );
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            let trimmed = line.trim();
            if !trimmed.contains(':') && trimmed.ends_with(".png") {
                flush(
                    &mut regions,
                    current_name.take(),
                    current_page,
                    rotate,
                    xy,
                    size,
                    orig,
                    offset,
                    page_w,
                    page_h,
                );
                if seen_any_page {
                    current_page += 1;
                }
                seen_any_page = true;
                in_page_header = true;
                if let Some(&(dw, dh)) = page_dims.get(current_page) {
                    page_w = dw.max(1) as f32;
                    page_h = dh.max(1) as f32;
                }
                continue;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                if in_page_header && k.trim() == "size" {
                    let mut nums = v.split(',').filter_map(|s| s.trim().parse::<f32>().ok());
                    if let (Some(w), Some(h)) = (nums.next(), nums.next()) {
                        page_w = w.max(1.0);
                        page_h = h.max(1.0);
                    }
                }
                continue;
            }
            // New region name
            flush(
                &mut regions,
                current_name.take(),
                current_page,
                rotate,
                xy,
                size,
                orig,
                offset,
                page_w,
                page_h,
            );
            in_page_header = false;
            current_name = Some(trimmed.to_string());
            rotate = false;
            xy = (0.0, 0.0);
            size = (0.0, 0.0);
            orig = (0.0, 0.0);
            offset = (0.0, 0.0);
        } else if let Some((k, v)) = line.trim().split_once(':') {
            let val = v.trim();
            match k.trim() {
                "rotate" => rotate = val == "true" || val == "90",
                "xy" => {
                    let mut nums = val.split(',').filter_map(|s| s.trim().parse::<f32>().ok());
                    if let (Some(x), Some(y)) = (nums.next(), nums.next()) {
                        xy = (x, y);
                    }
                }
                "size" => {
                    let mut nums = val.split(',').filter_map(|s| s.trim().parse::<f32>().ok());
                    if let (Some(w), Some(h)) = (nums.next(), nums.next()) {
                        size = (w, h);
                    }
                }
                "orig" => {
                    let mut nums = val.split(',').filter_map(|s| s.trim().parse::<f32>().ok());
                    if let (Some(w), Some(h)) = (nums.next(), nums.next()) {
                        orig = (w, h);
                    }
                }
                "offset" => {
                    let mut nums = val.split(',').filter_map(|s| s.trim().parse::<f32>().ok());
                    if let (Some(x), Some(y)) = (nums.next(), nums.next()) {
                        offset = (x, y);
                    }
                }
                // Spine 4.x atlas format: `bounds: x, y, w, h` & `offsets: ox, oy, ow, oh`
                "bounds" => {
                    let mut nums = val.split(',').filter_map(|s| s.trim().parse::<f32>().ok());
                    if let (Some(x), Some(y), Some(w), Some(h)) =
                        (nums.next(), nums.next(), nums.next(), nums.next())
                    {
                        xy = (x, y);
                        size = (w, h);
                    }
                }
                "offsets" => {
                    let mut nums = val.split(',').filter_map(|s| s.trim().parse::<f32>().ok());
                    if let (Some(ox), Some(oy), Some(ow), Some(oh)) =
                        (nums.next(), nums.next(), nums.next(), nums.next())
                    {
                        offset = (ox, oy);
                        orig = (ow, oh);
                    }
                }
                _ => {}
            }
        }
    }
    flush(
        &mut regions,
        current_name.take(),
        current_page,
        rotate,
        xy,
        size,
        orig,
        offset,
        page_w,
        page_h,
    );
    regions
}

fn parse_mesh_vertices(raw_verts: &[f32], vertex_count: usize, bone_count: usize) -> MeshVertices {
    if raw_verts.len() == vertex_count * 2 {
        MeshVertices::Rigid(raw_verts.to_vec())
    } else {
        let mut weighted = Vec::with_capacity(vertex_count);
        let mut idx = 0usize;
        while idx < raw_verts.len() {
            let count = raw_verts[idx] as usize;
            idx += 1;
            let mut infl = Vec::with_capacity(count);
            for _ in 0..count {
                if idx + 3 >= raw_verts.len() {
                    break;
                }
                let b = (raw_verts[idx] as usize).min(bone_count.saturating_sub(1));
                let vx = raw_verts[idx + 1];
                let vy = raw_verts[idx + 2];
                let w = raw_verts[idx + 3];
                infl.push((b, vx, vy, w));
                idx += 4;
            }
            weighted.push(infl);
        }
        MeshVertices::Weighted(weighted)
    }
}

fn decode_png_premul(png_bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let mut premul = img.into_raw();
    for px in premul.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            px[0] = ((u32::from(px[0]) * a + 127) / 255) as u8;
            px[1] = ((u32::from(px[1]) * a + 127) / 255) as u8;
            px[2] = ((u32::from(px[2]) * a + 127) / 255) as u8;
        }
    }
    Some((w, h, premul))
}

impl SpineAsset {
    /// Parses a Spine 3.7/3.8/4.x asset with one or more atlas page PNGs.
    /// A visual-only fallback for official pets with a static H5 portrait and no Spine files.
    pub fn from_round_portrait(png: &[u8]) -> Option<Arc<Self>> {
        let (w, h) = crate::aola_h5_pet::parse_png_dimensions(png)?;
        if w > 2048 || h > 2048 { return None; }
        let source = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?;
        let mut square = source.resize_to_fill(192, 192, image::imageops::FilterType::Triangle).to_rgba8();
        for (x, y, pixel) in square.enumerate_pixels_mut() {
            let dx = x as f32 + 0.5 - 96.0;
            let dy = y as f32 + 0.5 - 96.0;
            let alpha = (94.0 - dx.hypot(dy)).clamp(0.0, 1.0);
            pixel[3] = (f32::from(pixel[3]) * alpha).round() as u8;
        }
        let mut data = std::io::Cursor::new(Vec::new());
        square.write_to(&mut data, image::ImageFormat::Png).ok()?;
        Self::from_static_portrait(data.into_inner())
    }

    pub fn from_static_portrait(png: Vec<u8>) -> Option<Arc<Self>> {
        let (width, height) = crate::aola_h5_pet::parse_png_dimensions(&png)?;
        if width == 0 || height == 0 || width > 2048 || height > 2048 {
            return None;
        }
        let atlas = format!(
            "portrait.png\nsize: {width},{height}\nformat: RGBA8888\nfilter: Linear,Linear\nrepeat: none\nportrait\n  rotate: false\n  xy: 0, 0\n  size: {width}, {height}\n  orig: {width}, {height}\n  offset: 0, 0\n  index: -1\n"
        );
        let skeleton = serde_json::json!({
            "bones": [{"name": "root"}],
            "slots": [{"name": "body", "bone": "root", "attachment": "portrait"}],
            "skins": {"default": {"body": {"portrait": {
                "width": width, "height": height, "y": height as f32 / 2.0
            }}}},
            "animations": {"0": {}}
        });
        Self::parse_pages(&serde_json::to_vec(&skeleton).ok()?, &atlas, vec![png])
    }

    pub fn parse_pages(
        json_bytes: &[u8],
        atlas_text: &str,
        page_pngs: Vec<Vec<u8>>,
    ) -> Option<Arc<Self>> {
        if page_pngs.is_empty() {
            return None;
        }
        let mut page_dims = Vec::with_capacity(page_pngs.len());
        let mut pages = Vec::with_capacity(page_pngs.len());
        for png_bytes in page_pngs {
            // Decode & premultiply right here on the background worker thread so the main
            // render thread NEVER stalls for 300-500ms decoding a 4096x4096 atlas (e.g. 祈).
            let (w, h, rgba) = decode_png_premul(&png_bytes)?;
            page_dims.push((w, h));
            pages.push(AtlasPage {
                width: w,
                height: h,
                png_bytes,
                ready_rgba: Mutex::new(Some(rgba)),
                decoding: AtomicBool::new(false),
            });
        }

        let regions = parse_atlas(atlas_text, &page_dims);
        let root: Value = serde_json::from_slice(json_bytes).ok()?;

        // 1. Parse bones
        let bones_json = root.get("bones")?.as_array()?;
        let mut bone_index = HashMap::with_capacity(bones_json.len());
        let mut bones = Vec::with_capacity(bones_json.len());
        for (i, b) in bones_json.iter().enumerate() {
            let name = b.get("name")?.as_str()?;
            bone_index.insert(name.to_string(), i);
            let parent = b
                .get("parent")
                .and_then(|v| v.as_str())
                .and_then(|p| bone_index.get(p).copied());
            let transform = match b.get("transform").and_then(|v| v.as_str()) {
                Some("onlyTranslation") => TransformMode::OnlyTranslation,
                Some("noRotationOrReflection") => TransformMode::NoRotationOrReflection,
                Some("noScale") => TransformMode::NoScale,
                Some("noScaleOrReflection") => TransformMode::NoScaleOrReflection,
                _ => TransformMode::Normal,
            };
            bones.push(BoneData {
                parent,
                length: b.get("length").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                x: b.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                y: b.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                rotation: b.get("rotation").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                scale_x: b.get("scaleX").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                scale_y: b.get("scaleY").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                shear_x: b.get("shearX").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                shear_y: b.get("shearY").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                transform,
            });
        }

        // 2. Parse slots
        let slots_json = root.get("slots")?.as_array()?;
        let mut slot_index = HashMap::with_capacity(slots_json.len());
        let mut slots = Vec::with_capacity(slots_json.len());
        for (i, s) in slots_json.iter().enumerate() {
            let name = s.get("name")?.as_str()?;
            let bone = s
                .get("bone")
                .and_then(|v| v.as_str())
                .and_then(|b| bone_index.get(b).copied())
                .unwrap_or(0);
            let attachment = s
                .get("attachment")
                .and_then(|v| v.as_str())
                .map(|a| a.to_string());
            let color = s
                .get("color")
                .and_then(|v| v.as_str())
                .map(parse_hex_color)
                .unwrap_or([1.0, 1.0, 1.0, 1.0]);
            let blend = match s.get("blend").and_then(|v| v.as_str()) {
                Some("additive") => BlendMode::Add,
                Some("screen") => BlendMode::Screen,
                Some("multiply") => BlendMode::Multiply,
                _ => BlendMode::Normal,
            };
            slot_index.insert(name.to_string(), i);
            slots.push(SlotData {
                bone,
                attachment,
                color,
                blend,
            });
        }

        // 3. Parse constraints (IK, Transform, Path) in Spine `order`
        let mut iks = Vec::new();
        let mut ik_index = HashMap::new();
        if let Some(arr) = root.get("ik").and_then(|v| v.as_array()) {
            for item in arr {
                let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let Some(target) = item
                    .get("target")
                    .and_then(|v| v.as_str())
                    .and_then(|b| bone_index.get(b).copied())
                else {
                    continue;
                };
                let cbones: Vec<usize> = item
                    .get("bones")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().and_then(|b| bone_index.get(b).copied()))
                            .collect()
                    })
                    .unwrap_or_default();
                if cbones.is_empty() {
                    continue;
                }
                let bend_positive = item
                    .get("bendPositive")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                ik_index.insert(name.to_string(), iks.len());
                iks.push(IkConstraintData {
                    order: item.get("order").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    bones: cbones,
                    target,
                    mix: item.get("mix").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                    bend_direction: if bend_positive { 1.0 } else { -1.0 },
                    compress: item.get("compress").and_then(|v| v.as_bool()).unwrap_or(false),
                    stretch: item.get("stretch").and_then(|v| v.as_bool()).unwrap_or(false),
                });
            }
        }

        let mut transforms = Vec::new();
        if let Some(arr) = root.get("transform").and_then(|v| v.as_array()) {
            for item in arr {
                let Some(target) = item
                    .get("target")
                    .and_then(|v| v.as_str())
                    .and_then(|b| bone_index.get(b).copied())
                else {
                    continue;
                };
                let cbones: Vec<usize> = item
                    .get("bones")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().and_then(|b| bone_index.get(b).copied()))
                            .collect()
                    })
                    .unwrap_or_default();
                if cbones.is_empty() {
                    continue;
                }
                transforms.push(TransformConstraintData {
                    order: item.get("order").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    bones: cbones,
                    target,
                    rotate_mix: item.get("rotateMix").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                    translate_mix: item
                        .get("translateMix")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(1.0) as f32,
                    scale_mix: item.get("scaleMix").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                    shear_mix: item.get("shearMix").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                    offset_rotation: item.get("rotation").and_then(|v| v.as_f64()).unwrap_or(0.0)
                        as f32,
                    offset_x: item.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                    offset_y: item.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                    offset_scale_x: item.get("scaleX").and_then(|v| v.as_f64()).unwrap_or(0.0)
                        as f32,
                    offset_scale_y: item.get("scaleY").and_then(|v| v.as_f64()).unwrap_or(0.0)
                        as f32,
                    offset_shear_y: item.get("shearY").and_then(|v| v.as_f64()).unwrap_or(0.0)
                        as f32,
                    relative: item.get("relative").and_then(|v| v.as_bool()).unwrap_or(false),
                    local: item.get("local").and_then(|v| v.as_bool()).unwrap_or(false),
                });
            }
        }

        let mut paths = Vec::new();
        let mut path_index = HashMap::new();
        if let Some(arr) = root.get("path").and_then(|v| v.as_array()) {
            for item in arr {
                let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let Some(target_slot) = item
                    .get("target")
                    .and_then(|v| v.as_str())
                    .and_then(|s| slot_index.get(s).copied())
                else {
                    continue;
                };
                let cbones: Vec<usize> = item
                    .get("bones")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().and_then(|b| bone_index.get(b).copied()))
                            .collect()
                    })
                    .unwrap_or_default();
                if cbones.is_empty() {
                    continue;
                }
                let position_mode = match item.get("positionMode").and_then(|v| v.as_str()) {
                    Some("fixed") => PositionMode::Fixed,
                    _ => PositionMode::Percent,
                };
                let spacing_mode = match item.get("spacingMode").and_then(|v| v.as_str()) {
                    Some("fixed") => SpacingMode::Fixed,
                    Some("percent") => SpacingMode::Percent,
                    _ => SpacingMode::Length,
                };
                let rotate_mode = match item.get("rotateMode").and_then(|v| v.as_str()) {
                    Some("chain") => RotateMode::Chain,
                    Some("chainScale") => RotateMode::ChainScale,
                    _ => RotateMode::Tangent,
                };
                path_index.insert(name.to_string(), paths.len());
                paths.push(PathConstraintData {
                    order: item.get("order").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    bones: cbones,
                    target_slot,
                    position_mode,
                    spacing_mode,
                    rotate_mode,
                    offset_rotation: item.get("rotation").and_then(|v| v.as_f64()).unwrap_or(0.0)
                        as f32,
                    position: item.get("position").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                    spacing: item.get("spacing").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                    rotate_mix: item.get("rotateMix").and_then(|v| v.as_f64()).unwrap_or(1.0)
                        as f32,
                    translate_mix: item
                        .get("translateMix")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(1.0) as f32,
                });
            }
        }

        let mut ordered: Vec<(i32, ConstraintRef)> = Vec::new();
        for (i, c) in iks.iter().enumerate() {
            ordered.push((c.order, ConstraintRef::Ik(i)));
        }
        for (i, c) in transforms.iter().enumerate() {
            ordered.push((c.order, ConstraintRef::Transform(i)));
        }
        for (i, c) in paths.iter().enumerate() {
            ordered.push((c.order, ConstraintRef::Path(i)));
        }
        ordered.sort_by_key(|(o, _)| *o);
        let constraint_order: Vec<ConstraintRef> = ordered.into_iter().map(|(_, r)| r).collect();

        // 4. Parse skins (supports BOTH Spine 3.7 object map AND Spine 3.8+ array format)
        let mut attachments: Vec<HashMap<String, Attachment>> = vec![HashMap::new(); slots.len()];
        let mut pending_linked: Vec<(usize, String, String, AtlasRegion, [f32; 4])> = Vec::new();

        let mut skin_maps: Vec<&serde_json::Map<String, Value>> = Vec::new();
        if let Some(skins_val) = root.get("skins") {
            if let Some(obj) = skins_val.as_object() {
                if let Some(def) = obj.get("default").and_then(|v| v.as_object()) {
                    skin_maps.push(def);
                } else if let Some(first) = obj.values().next().and_then(|v| v.as_object()) {
                    skin_maps.push(first);
                }
            } else if let Some(arr) = skins_val.as_array() {
                for skin in arr {
                    let is_default = skin
                        .get("name")
                        .and_then(|v| v.as_str())
                        .is_some_and(|n| n == "default");
                    if is_default
                        && let Some(att_map) = skin.get("attachments").and_then(|v| v.as_object())
                    {
                        skin_maps.push(att_map);
                    }
                }
                if skin_maps.is_empty()
                    && let Some(att_map) = arr
                        .first()
                        .and_then(|s| s.get("attachments"))
                        .and_then(|v| v.as_object())
                {
                    skin_maps.push(att_map);
                }
            }
        }

        for skin_map in skin_maps {
            for (slot_name, slot_atts) in skin_map {
                let Some(&si) = slot_index.get(slot_name) else {
                    continue;
                };
                let Some(atts_obj) = slot_atts.as_object() else {
                    continue;
                };
                for (att_name, att_val) in atts_obj {
                    let ty = att_val
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("region");
                    let color = att_val
                        .get("color")
                        .and_then(|v| v.as_str())
                        .map(parse_hex_color)
                        .unwrap_or([1.0, 1.0, 1.0, 1.0]);
                    match ty {
                        "path" => {
                            let vertex_count = att_val
                                .get("vertexCount")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0) as usize;
                            let raw_verts: Vec<f32> = att_val
                                .get("vertices")
                                .and_then(|v| v.as_array())
                                .map(|a| {
                                    a.iter()
                                        .map(|n| n.as_f64().unwrap_or(0.0) as f32)
                                        .collect()
                                })
                                .unwrap_or_default();
                            if vertex_count < 3 || raw_verts.is_empty() {
                                continue;
                            }
                            let lengths: Vec<f32> = att_val
                                .get("lengths")
                                .and_then(|v| v.as_array())
                                .map(|a| {
                                    a.iter()
                                        .map(|n| n.as_f64().unwrap_or(0.0) as f32)
                                        .collect()
                                })
                                .unwrap_or_default();
                            attachments[si].insert(
                                att_name.clone(),
                                Attachment::Path {
                                    vertices: parse_mesh_vertices(
                                        &raw_verts,
                                        vertex_count,
                                        bones.len(),
                                    ),
                                    vertex_count,
                                    closed: att_val
                                        .get("closed")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false),
                                    constant_speed: att_val
                                        .get("constantSpeed")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(true),
                                    lengths,
                                },
                            );
                        }
                        "clipping" => {
                            let vertex_count = att_val
                                .get("vertexCount")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0) as usize;
                            let raw_verts: Vec<f32> = att_val
                                .get("vertices")
                                .and_then(|v| v.as_array())
                                .map(|a| {
                                    a.iter()
                                        .map(|n| n.as_f64().unwrap_or(0.0) as f32)
                                        .collect()
                                })
                                .unwrap_or_default();
                            if vertex_count < 3 || raw_verts.is_empty() {
                                continue;
                            }
                            let end_slot = att_val
                                .get("end")
                                .and_then(|v| v.as_str())
                                .and_then(|s| slot_index.get(s).copied());
                            attachments[si].insert(
                                att_name.clone(),
                                Attachment::Clipping {
                                    vertices: parse_mesh_vertices(
                                        &raw_verts,
                                        vertex_count,
                                        bones.len(),
                                    ),
                                    vertex_count,
                                    end_slot,
                                },
                            );
                        }
                        "linkedmesh" => {
                            let reg_key = att_val
                                .get("path")
                                .or_else(|| att_val.get("name"))
                                .and_then(|v| v.as_str())
                                .unwrap_or(att_name.as_str());
                            let Some(region) = regions.get(reg_key).cloned() else {
                                continue;
                            };
                            let Some(parent_name) = att_val.get("parent").and_then(|v| v.as_str())
                            else {
                                continue;
                            };
                            pending_linked.push((
                                si,
                                att_name.clone(),
                                parent_name.to_string(),
                                region,
                                color,
                            ));
                        }
                        "region" => {
                            let reg_key = att_val
                                .get("path")
                                .or_else(|| att_val.get("name"))
                                .and_then(|v| v.as_str())
                                .unwrap_or(att_name.as_str());
                            let Some(region) = regions.get(reg_key).cloned() else {
                                continue;
                            };
                            attachments[si].insert(
                                att_name.clone(),
                                Attachment::Region {
                                    width: att_val
                                        .get("width")
                                        .and_then(|v| v.as_f64())
                                        .unwrap_or(f64::from(region.orig_w))
                                        as f32,
                                    height: att_val
                                        .get("height")
                                        .and_then(|v| v.as_f64())
                                        .unwrap_or(f64::from(region.orig_h))
                                        as f32,
                                    x: att_val.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0)
                                        as f32,
                                    y: att_val.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0)
                                        as f32,
                                    rotation: att_val
                                        .get("rotation")
                                        .and_then(|v| v.as_f64())
                                        .unwrap_or(0.0)
                                        as f32,
                                    scale_x: att_val
                                        .get("scaleX")
                                        .and_then(|v| v.as_f64())
                                        .unwrap_or(1.0)
                                        as f32,
                                    scale_y: att_val
                                        .get("scaleY")
                                        .and_then(|v| v.as_f64())
                                        .unwrap_or(1.0)
                                        as f32,
                                    region,
                                    color,
                                },
                            );
                        }
                        "mesh" => {
                            let reg_key = att_val
                                .get("path")
                                .or_else(|| att_val.get("name"))
                                .and_then(|v| v.as_str())
                                .unwrap_or(att_name.as_str());
                            let Some(region) = regions.get(reg_key).cloned() else {
                                continue;
                            };
                            let uvs: Vec<f32> = att_val
                                .get("uvs")
                                .and_then(|v| v.as_array())
                                .map(|a| {
                                    a.iter()
                                        .map(|n| n.as_f64().unwrap_or(0.0) as f32)
                                        .collect()
                                })
                                .unwrap_or_default();
                            let triangles: Vec<u32> = att_val
                                .get("triangles")
                                .and_then(|v| v.as_array())
                                .map(|a| {
                                    a.iter()
                                        .map(|n| n.as_u64().unwrap_or(0) as u32)
                                        .collect()
                                })
                                .unwrap_or_default();
                            let raw_verts: Vec<f32> = att_val
                                .get("vertices")
                                .and_then(|v| v.as_array())
                                .map(|a| {
                                    a.iter()
                                        .map(|n| n.as_f64().unwrap_or(0.0) as f32)
                                        .collect()
                                })
                                .unwrap_or_default();
                            if uvs.len() < 6 || triangles.len() < 3 || raw_verts.is_empty() {
                                continue;
                            }
                            let vertices =
                                parse_mesh_vertices(&raw_verts, uvs.len() / 2, bones.len());
                            attachments[si].insert(
                                att_name.clone(),
                                Attachment::Mesh {
                                    region,
                                    uvs,
                                    triangles,
                                    vertices,
                                    color,
                                },
                            );
                        }
                        _ => {}
                    }
                }
            }
        }

        // Resolve linked meshes against their parent mesh in the same slot
        for (si, att_name, parent_name, region, color) in pending_linked {
            if let Some(Attachment::Mesh {
                uvs,
                triangles,
                vertices,
                ..
            }) = attachments[si].get(&parent_name).cloned()
            {
                attachments[si].insert(
                    att_name,
                    Attachment::Mesh {
                        region,
                        uvs,
                        triangles,
                        vertices,
                        color,
                    },
                );
            }
        }

        // 5. Parse animations (bones, slots, deforms, ik, path, drawOrder)
        let mut animations = HashMap::new();
        if let Some(anims_obj) = root.get("animations").and_then(|v| v.as_object()) {
            for (anim_name, anim_val) in anims_obj {
                let mut duration = 0.0f32;
                let mut bone_tls = Vec::new();
                if let Some(bones_obj) = anim_val.get("bones").and_then(|v| v.as_object()) {
                    for (bname, btl) in bones_obj {
                        let Some(&bi) = bone_index.get(bname) else {
                            continue;
                        };
                        let mut rotate = Vec::new();
                        if let Some(arr) = btl.get("rotate").and_then(|v| v.as_array()) {
                            for k in arr {
                                let time =
                                    k.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                                duration = duration.max(time);
                                rotate.push(RotateKey {
                                    time,
                                    angle: k.get("angle").and_then(|v| v.as_f64()).unwrap_or(0.0)
                                        as f32,
                                    curve: parse_curve(k),
                                });
                            }
                        }
                        let mut translate = Vec::new();
                        if let Some(arr) = btl.get("translate").and_then(|v| v.as_array()) {
                            for k in arr {
                                let time =
                                    k.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                                duration = duration.max(time);
                                translate.push(Vec2Key {
                                    time,
                                    x: k.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                                    y: k.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                                    curve: parse_curve(k),
                                });
                            }
                        }
                        let mut scale = Vec::new();
                        if let Some(arr) = btl.get("scale").and_then(|v| v.as_array()) {
                            for k in arr {
                                let time =
                                    k.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                                duration = duration.max(time);
                                scale.push(Vec2Key {
                                    time,
                                    x: k.get("x").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                                    y: k.get("y").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                                    curve: parse_curve(k),
                                });
                            }
                        }
                        let mut shear = Vec::new();
                        if let Some(arr) = btl.get("shear").and_then(|v| v.as_array()) {
                            for k in arr {
                                let time =
                                    k.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                                duration = duration.max(time);
                                shear.push(Vec2Key {
                                    time,
                                    x: k.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                                    y: k.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                                    curve: parse_curve(k),
                                });
                            }
                        }
                        bone_tls.push(BoneTimeline {
                            bone: bi,
                            rotate,
                            translate,
                            scale,
                            shear,
                        });
                    }
                }

                let mut slot_tls = Vec::new();
                if let Some(slots_obj) = anim_val.get("slots").and_then(|v| v.as_object()) {
                    for (sname, stl) in slots_obj {
                        let Some(&si) = slot_index.get(sname) else {
                            continue;
                        };
                        let mut attachment = Vec::new();
                        if let Some(arr) = stl.get("attachment").and_then(|v| v.as_array()) {
                            for k in arr {
                                let time =
                                    k.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                                duration = duration.max(time);
                                attachment.push(SlotAttachKey {
                                    time,
                                    name: k
                                        .get("name")
                                        .and_then(|v| v.as_str())
                                        .map(|s| s.to_string()),
                                });
                            }
                        }
                        let mut color = Vec::new();
                        if let Some(arr) = stl.get("color").and_then(|v| v.as_array()) {
                            for k in arr {
                                let time =
                                    k.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                                duration = duration.max(time);
                                let col = k
                                    .get("color")
                                    .and_then(|v| v.as_str())
                                    .map(parse_hex_color)
                                    .unwrap_or([1.0, 1.0, 1.0, 1.0]);
                                color.push(SlotColorKey {
                                    time,
                                    color: col,
                                    curve: parse_curve(k),
                                });
                            }
                        }
                        slot_tls.push(SlotTimeline {
                            slot: si,
                            attachment,
                            color,
                        });
                    }
                }

                let mut deform_tls = Vec::new();
                if let Some(deforms_obj) = anim_val.get("deform").and_then(|v| v.as_object()) {
                    for skin_val in deforms_obj.values() {
                        let Some(skin_obj) = skin_val.as_object() else {
                            continue;
                        };
                        for (sname, slot_deforms) in skin_obj {
                            let Some(&si) = slot_index.get(sname) else {
                                continue;
                            };
                            let Some(att_deforms) = slot_deforms.as_object() else {
                                continue;
                            };
                            for (att_name, keys_val) in att_deforms {
                                let Some(arr) = keys_val.as_array() else {
                                    continue;
                                };
                                let mut keys = Vec::with_capacity(arr.len());
                                for k in arr {
                                    let time = k
                                        .get("time")
                                        .and_then(|v| v.as_f64())
                                        .unwrap_or(0.0)
                                        as f32;
                                    duration = duration.max(time);
                                    let offset = k
                                        .get("offset")
                                        .and_then(|v| v.as_u64())
                                        .unwrap_or(0)
                                        as usize;
                                    let vertices: Vec<f32> = k
                                        .get("vertices")
                                        .and_then(|v| v.as_array())
                                        .map(|a| {
                                            a.iter()
                                                .map(|n| n.as_f64().unwrap_or(0.0) as f32)
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    keys.push(DeformKey {
                                        time,
                                        offset,
                                        vertices,
                                        curve: parse_curve(k),
                                    });
                                }
                                if !keys.is_empty() {
                                    deform_tls.push(DeformTimeline {
                                        slot: si,
                                        attachment: att_name.clone(),
                                        keys,
                                    });
                                }
                            }
                        }
                    }
                }

                let mut ik_tls = Vec::new();
                if let Some(ik_obj) = anim_val.get("ik").and_then(|v| v.as_object()) {
                    for (name, arr_val) in ik_obj {
                        let Some(&ii) = ik_index.get(name) else {
                            continue;
                        };
                        let Some(arr) = arr_val.as_array() else {
                            continue;
                        };
                        let mut keys = Vec::with_capacity(arr.len());
                        for k in arr {
                            let time =
                                k.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                            duration = duration.max(time);
                            let mix = k.get("mix").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
                            let bend = if k
                                .get("bendPositive")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(true)
                            {
                                1.0
                            } else {
                                -1.0
                            };
                            keys.push((time, mix, bend, parse_curve(k)));
                        }
                        if !keys.is_empty() {
                            ik_tls.push(IkTimeline { ik_index: ii, keys });
                        }
                    }
                }

                let mut path_tls = Vec::new();
                if let Some(path_obj) = anim_val.get("paths").and_then(|v| v.as_object()) {
                    for (name, ptl) in path_obj {
                        let Some(&pi) = path_index.get(name) else {
                            continue;
                        };
                        let mut position = Vec::new();
                        if let Some(arr) = ptl.get("position").and_then(|v| v.as_array()) {
                            for k in arr {
                                let time =
                                    k.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                                duration = duration.max(time);
                                position.push(ScalarKey {
                                    time,
                                    value: k
                                        .get("position")
                                        .and_then(|v| v.as_f64())
                                        .unwrap_or(0.0)
                                        as f32,
                                    curve: parse_curve(k),
                                });
                            }
                        }
                        let mut spacing = Vec::new();
                        if let Some(arr) = ptl.get("spacing").and_then(|v| v.as_array()) {
                            for k in arr {
                                let time =
                                    k.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                                duration = duration.max(time);
                                spacing.push(ScalarKey {
                                    time,
                                    value: k
                                        .get("spacing")
                                        .and_then(|v| v.as_f64())
                                        .unwrap_or(0.0)
                                        as f32,
                                    curve: parse_curve(k),
                                });
                            }
                        }
                        let mut mix = Vec::new();
                        if let Some(arr) = ptl.get("mix").and_then(|v| v.as_array()) {
                            for k in arr {
                                let time =
                                    k.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                                duration = duration.max(time);
                                mix.push(Vec2Key {
                                    time,
                                    x: k.get("rotateMix").and_then(|v| v.as_f64()).unwrap_or(1.0)
                                        as f32,
                                    y: k
                                        .get("translateMix")
                                        .and_then(|v| v.as_f64())
                                        .unwrap_or(1.0)
                                        as f32,
                                    curve: parse_curve(k),
                                });
                            }
                        }
                        path_tls.push(PathTimeline {
                            path_index: pi,
                            position,
                            spacing,
                            mix,
                        });
                    }
                }

                let mut draw_order = Vec::new();
                if let Some(arr) = anim_val
                    .get("drawOrder")
                    .or_else(|| anim_val.get("draworder"))
                    .and_then(|v| v.as_array())
                {
                    let n = slots.len();
                    for k in arr {
                        let time = k.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                        duration = duration.max(time);
                        let mut order = vec![usize::MAX; n];
                        let mut unchanged = vec![0usize; n];
                        let mut orig_idx = 0usize;
                        let mut unch_idx = 0usize;
                        if let Some(offsets) = k.get("offsets").and_then(|v| v.as_array()) {
                            for off in offsets {
                                let Some(si) = off
                                    .get("slot")
                                    .and_then(|v| v.as_str())
                                    .and_then(|s| slot_index.get(s).copied())
                                else {
                                    continue;
                                };
                                let delta =
                                    off.get("offset").and_then(|v| v.as_i64()).unwrap_or(0)
                                        as isize;
                                while orig_idx < si && orig_idx < n {
                                    unchanged[unch_idx] = orig_idx;
                                    unch_idx += 1;
                                    orig_idx += 1;
                                }
                                let dst = (orig_idx as isize + delta).clamp(0, (n - 1) as isize)
                                    as usize;
                                order[dst] = orig_idx;
                                orig_idx += 1;
                            }
                        }
                        while orig_idx < n {
                            unchanged[unch_idx] = orig_idx;
                            unch_idx += 1;
                            orig_idx += 1;
                        }
                        let mut ui = unch_idx;
                        for i in (0..n).rev() {
                            if order[i] == usize::MAX && ui > 0 {
                                ui -= 1;
                                order[i] = unchanged[ui];
                            }
                        }
                        for (i, slot_ref) in order.iter_mut().enumerate() {
                            if *slot_ref == usize::MAX {
                                *slot_ref = i;
                            }
                        }
                        draw_order.push(DrawOrderKey { time, order });
                    }
                }

                animations.insert(
                    anim_name.clone(),
                    Animation {
                        duration: duration.max(0.001),
                        bones: bone_tls,
                        slots: slot_tls,
                        deforms: deform_tls,
                        iks: ik_tls,
                        paths: path_tls,
                        draw_order,
                    },
                );
            }
        }

        let default_anim = if animations.contains_key("0") {
            "0".to_string()
        } else if animations.contains_key("1_0") {
            "1_0".to_string()
        } else if animations.contains_key("idle") {
            "idle".to_string()
        } else {
            animations.keys().next().cloned().unwrap_or_default()
        };

        let mut asset = SpineAsset {
            bones,
            slots,
            attachments,
            iks,
            transforms,
            paths,
            constraint_order,
            animations,
            anim_bounds: HashMap::new(),
            locked_target: Mutex::new(HashMap::new()),
            anim_state: Mutex::new(HashMap::new()),
            default_anim,
            setup_bounds: (-200.0, -200.0, 200.0, 200.0),
            pages,
            portrait_factor: root["skeleton"]["portraitScale"].as_f64().unwrap_or(1.0).clamp(0.5, 1.6) as f32,
            battle_factor: root["skeleton"]["battleScale"].as_f64().unwrap_or(1.0).clamp(0.5, 1.6) as f32,
            start_instant: Instant::now(),
        };
        let anim_names: Vec<String> = asset.animations.keys().cloned().collect();
        for name in anim_names {
            let b = asset.compute_anim_bounds(Some(&name));
            asset.anim_bounds.insert(name, b);
        }
        asset.setup_bounds = asset
            .anim_bounds
            .get(&asset.default_anim)
            .copied()
            .unwrap_or_else(|| asset.compute_anim_bounds(None));
        Some(Arc::new(asset))
    }

    /// Backwards-compatible single-page parser.
    pub fn parse(json_bytes: &[u8], atlas_text: &str, png_bytes: &[u8]) -> Option<Arc<Self>> {
        Self::parse_pages(json_bytes, atlas_text, vec![png_bytes.to_vec()])
    }

    fn update_bone_world(
        &self,
        bi: usize,
        locals: &[LocalBone],
        world: &mut [WorldBone],
    ) {
        let b = &self.bones[bi];
        let l = locals[bi];
        let rot_x = (l.rotation + l.shear_x).to_radians();
        let rot_y = (l.rotation + 90.0 + l.shear_y).to_radians();
        let la = rot_x.cos() * l.scale_x;
        let lb = rot_y.cos() * l.scale_y;
        let lc = rot_x.sin() * l.scale_x;
        let ld = rot_y.sin() * l.scale_y;

        world[bi] = if let Some(pi) = b.parent {
            let pw = world[pi];
            let wx = pw.a * l.x + pw.b * l.y + pw.x;
            let wy = pw.c * l.x + pw.d * l.y + pw.y;
            match b.transform {
                TransformMode::Normal => WorldBone {
                    a: pw.a * la + pw.b * lc,
                    b: pw.a * lb + pw.b * ld,
                    c: pw.c * la + pw.d * lc,
                    d: pw.c * lb + pw.d * ld,
                    x: wx,
                    y: wy,
                },
                TransformMode::OnlyTranslation => WorldBone {
                    a: la,
                    b: lb,
                    c: lc,
                    d: ld,
                    x: wx,
                    y: wy,
                },
                TransformMode::NoRotationOrReflection => {
                    let mut pa = pw.a;
                    let mut pb = pw.b;
                    let mut pc = pw.c;
                    let mut pd = pw.d;
                    let s = pa * pa + pc * pc;
                    let prx = if s > 0.0001 {
                        let det = (pa * pd - pb * pc).abs() / s;
                        pb = pc * det;
                        pd = pa * det;
                        pc.atan2(pa)
                    } else {
                        pa = 0.0;
                        pc = 0.0;
                        std::f32::consts::FRAC_PI_2 - pd.atan2(pb)
                    };
                    let rx = (l.rotation + l.shear_x).to_radians() - prx;
                    let ry = (l.rotation + 90.0 + l.shear_y).to_radians() - prx;
                    let ca = rx.cos() * l.scale_x;
                    let cb = ry.cos() * l.scale_y;
                    let cc = rx.sin() * l.scale_x;
                    let cd = ry.sin() * l.scale_y;
                    WorldBone {
                        a: pa * ca - pb * cc,
                        b: pa * cb - pb * cd,
                        c: pc * ca + pd * cc,
                        d: pc * cb + pd * cd,
                        x: wx,
                        y: wy,
                    }
                }
                TransformMode::NoScale | TransformMode::NoScaleOrReflection => {
                    let cos = l.rotation.to_radians().cos();
                    let sin = l.rotation.to_radians().sin();
                    let mut za = pw.a * cos + pw.b * sin;
                    let mut zc = pw.c * cos + pw.d * sin;
                    let s = (za * za + zc * zc).sqrt();
                    if s > 0.00001 {
                        za /= s;
                        zc /= s;
                    }
                    let mut zb = -zc;
                    let mut zd = za;
                    if b.transform == TransformMode::NoScale
                        && (pw.a * pw.d - pw.b * pw.c) < 0.0
                    {
                        zb = -zb;
                        zd = -zd;
                    }
                    let sx_rad = l.shear_x.to_radians();
                    let sy_rad = (90.0 + l.shear_y).to_radians();
                    let sa = sx_rad.cos() * l.scale_x;
                    let sb = sy_rad.cos() * l.scale_y;
                    let sc = sx_rad.sin() * l.scale_x;
                    let sd = sy_rad.sin() * l.scale_y;
                    WorldBone {
                        a: za * sa + zb * sc,
                        b: za * sb + zb * sd,
                        c: zc * sa + zd * sc,
                        d: zc * sb + zd * sd,
                        x: wx,
                        y: wy,
                    }
                }
            }
        } else {
            WorldBone {
                a: la,
                b: lb,
                c: lc,
                d: ld,
                x: l.x,
                y: l.y,
            }
        };
    }

    fn update_descendants(&self, root_bone: usize, locals: &[LocalBone], world: &mut [WorldBone]) {
        for i in (root_bone + 1)..self.bones.len() {
            let mut p = self.bones[i].parent;
            let mut is_desc = false;
            while let Some(pi) = p {
                if pi == root_bone {
                    is_desc = true;
                    break;
                }
                p = self.bones[pi].parent;
            }
            if is_desc {
                self.update_bone_world(i, locals, world);
            }
        }
    }

    fn apply_ik(
        &self,
        ik: &IkConstraintData,
        mix: f32,
        bend_dir: f32,
        locals: &mut [LocalBone],
        world: &mut [WorldBone],
    ) {
        if mix <= 1e-4 {
            return;
        }
        let tx = world[ik.target].x;
        let ty = world[ik.target].y;

        if ik.bones.len() == 1 {
            let bi = ik.bones[0];
            let p_world = self.bones[bi].parent.map(|pi| world[pi]);
            let (pa, pb, pc, pd, _px, _py) = p_world.map_or((1.0, 0.0, 0.0, 1.0, 0.0, 0.0), |w| {
                (w.a, w.b, w.c, w.d, w.x, w.y)
            });
            let bx = world[bi].x;
            let by = world[bi].y;
            let dx = tx - bx;
            let dy = ty - by;
            let det = pa * pd - pb * pc;
            if det.abs() < 1e-5 {
                return;
            }
            // Inverse-transform world offset (dx, dy) into parent's local space so
            // non-uniform parent scale (from chained compress/stretch IK) and
            // reflection are handled accurately.
            let idet = 1.0 / det;
            let ldx = (pd * dx - pb * dy) * idet;
            let ldy = (-pc * dx + pa * dy) * idet;
            let target_local_rot = ldy.atan2(ldx).to_degrees();
            let mut diff = target_local_rot - locals[bi].rotation - locals[bi].shear_x;
            while diff > 180.0 {
                diff -= 360.0;
            }
            while diff < -180.0 {
                diff += 360.0;
            }
            locals[bi].rotation += diff * mix;
            if (ik.compress || ik.stretch) && self.bones[bi].length > 1e-4 {
                let local_dist = (ldx * ldx + ldy * ldy).sqrt();
                let base_len = (self.bones[bi].length * locals[bi].scale_x.abs()).max(1e-4);
                let s = local_dist / base_len;
                if (ik.compress && s < 1.0) || (ik.stretch && s > 1.0) {
                    let target_sx = locals[bi].scale_x * s;
                    locals[bi].scale_x += (target_sx - locals[bi].scale_x) * mix;
                }
            }
            self.update_bone_world(bi, locals, world);
            self.update_descendants(bi, locals, world);
            return;
        }

        // 2-bone analytic IK solver
        let b0 = ik.bones[0];
        let b1 = ik.bones[1];
        let p_world = self.bones[b0].parent.map(|pi| world[pi]);
        let (pa, pb, pc, pd, px, py) = p_world.map_or((1.0, 0.0, 0.0, 1.0, 0.0, 0.0), |w| {
            (w.a, w.b, w.c, w.d, w.x, w.y)
        });
        let det = pa * pd - pb * pc;
        if det.abs() < 1e-5 {
            return;
        }
        let idet = 1.0 / det;
        // Convert target to b0's parent local space
        let ltx = (pd * (tx - px) - pb * (ty - py)) * idet - locals[b0].x;
        let lty = (-pc * (tx - px) + pa * (ty - py)) * idet - locals[b0].y;

        let l1 = (locals[b1].x * locals[b1].x + locals[b1].y * locals[b1].y)
            .sqrt()
            .max(self.bones[b0].length.abs())
            .max(1e-4);
        let l2 = self.bones[b1].length.abs().max(1e-4);
        let dd = ltx * ltx + lty * lty;
        let dist = dd.sqrt().max(1e-4);

        let cos_a2 = ((dd - l1 * l1 - l2 * l2) / (2.0 * l1 * l2)).clamp(-1.0, 1.0);
        let a2 = cos_a2.acos() * bend_dir;
        let a1 = lty.atan2(ltx) - (l2 * a2.sin()).atan2(l1 + l2 * a2.cos());

        let mut d1 = a1.to_degrees() - locals[b0].rotation;
        while d1 > 180.0 {
            d1 -= 360.0;
        }
        while d1 < -180.0 {
            d1 += 360.0;
        }
        let mut d2 = a2.to_degrees() - locals[b1].rotation;
        while d2 > 180.0 {
            d2 -= 360.0;
        }
        while d2 < -180.0 {
            d2 += 360.0;
        }
        locals[b0].rotation += d1 * mix;
        locals[b1].rotation += d2 * mix;

        if ik.stretch && dist > l1 + l2 {
            let s = dist / (l1 + l2);
            locals[b0].scale_x += (locals[b0].scale_x * s - locals[b0].scale_x) * mix;
        }
        self.update_bone_world(b0, locals, world);
        self.update_bone_world(b1, locals, world);
        self.update_descendants(b1, locals, world);
    }

    fn apply_transform(
        &self,
        tc: &TransformConstraintData,
        locals: &mut [LocalBone],
        world: &mut [WorldBone],
    ) {
        let tw = world[tc.target];
        let t_rot = tw.c.atan2(tw.a).to_degrees();
        let t_sx = (tw.a * tw.a + tw.c * tw.c).sqrt();
        let t_sy = (tw.b * tw.b + tw.d * tw.d).sqrt();
        let t_shear_y = tw.d.atan2(tw.b).to_degrees() - t_rot - 90.0;

        for &bi in &tc.bones {
            if tc.local {
                let tl = locals[tc.target];
                if tc.rotate_mix > 0.0 {
                    let target_r = if tc.relative {
                        locals[bi].rotation + tl.rotation + tc.offset_rotation
                    } else {
                        tl.rotation + tc.offset_rotation
                    };
                    locals[bi].rotation += (target_r - locals[bi].rotation) * tc.rotate_mix;
                }
                if tc.translate_mix > 0.0 {
                    let tx = if tc.relative {
                        locals[bi].x + tl.x + tc.offset_x
                    } else {
                        tl.x + tc.offset_x
                    };
                    let ty = if tc.relative {
                        locals[bi].y + tl.y + tc.offset_y
                    } else {
                        tl.y + tc.offset_y
                    };
                    locals[bi].x += (tx - locals[bi].x) * tc.translate_mix;
                    locals[bi].y += (ty - locals[bi].y) * tc.translate_mix;
                }
                if tc.scale_mix > 0.0 {
                    locals[bi].scale_x +=
                        (tl.scale_x + tc.offset_scale_x - locals[bi].scale_x) * tc.scale_mix;
                    locals[bi].scale_y +=
                        (tl.scale_y + tc.offset_scale_y - locals[bi].scale_y) * tc.scale_mix;
                }
                if tc.shear_mix > 0.0 {
                    locals[bi].shear_y +=
                        (tl.shear_y + tc.offset_shear_y - locals[bi].shear_y) * tc.shear_mix;
                }
                self.update_bone_world(bi, locals, world);
                self.update_descendants(bi, locals, world);
            } else {
                let bw = &mut world[bi];
                if tc.translate_mix > 0.0 {
                    let tx = tw.a * tc.offset_x + tw.b * tc.offset_y + tw.x;
                    let ty = tw.c * tc.offset_x + tw.d * tc.offset_y + tw.y;
                    bw.x += (tx - bw.x) * tc.translate_mix;
                    bw.y += (ty - bw.y) * tc.translate_mix;
                }
                if tc.rotate_mix > 0.0 || tc.scale_mix > 0.0 || tc.shear_mix > 0.0 {
                    let cur_rot = bw.c.atan2(bw.a).to_degrees();
                    let cur_sx = (bw.a * bw.a + bw.c * bw.c).sqrt();
                    let cur_sy = (bw.b * bw.b + bw.d * bw.d).sqrt();
                    let cur_sy_ang = bw.d.atan2(bw.b).to_degrees() - cur_rot - 90.0;

                    let mut dr = (t_rot + tc.offset_rotation) - cur_rot;
                    while dr > 180.0 {
                        dr -= 360.0;
                    }
                    while dr < -180.0 {
                        dr += 360.0;
                    }
                    let new_rot = cur_rot + dr * tc.rotate_mix;
                    let new_sx = cur_sx + (t_sx + tc.offset_scale_x - cur_sx) * tc.scale_mix;
                    let new_sy = cur_sy + (t_sy + tc.offset_scale_y - cur_sy) * tc.scale_mix;
                    let new_shear = cur_sy_ang + (t_shear_y + tc.offset_shear_y - cur_sy_ang) * tc.shear_mix;

                    let rx = new_rot.to_radians();
                    let ry = (new_rot + 90.0 + new_shear).to_radians();
                    bw.a = rx.cos() * new_sx;
                    bw.c = rx.sin() * new_sx;
                    bw.b = ry.cos() * new_sy;
                    bw.d = ry.sin() * new_sy;
                }
                self.update_descendants(bi, locals, world);
            }
        }
    }

    fn apply_path(
        &self,
        pc: &PathConstraintData,
        position: f32,
        spacing: f32,
        rotate_mix: f32,
        translate_mix: f32,
        slot_att_override: &[Option<Option<&str>>],
        anim: Option<&Animation>,
        time: f32,
        locals: &[LocalBone],
        world: &mut [WorldBone],
    ) {
        if rotate_mix <= 1e-4 && translate_mix <= 1e-4 {
            return;
        }
        let slot = &self.slots[pc.target_slot];
        let att_name = match slot_att_override[pc.target_slot] {
            Some(opt) => opt,
            None => slot.attachment.as_deref(),
        };
        let Some(att_name) = att_name else {
            return;
        };
        let Some(Attachment::Path {
            vertices,
            vertex_count,
            closed,
            ..
        }) = self.attachments[pc.target_slot].get(att_name)
        else {
            return;
        };
        let deform_buf = anim.and_then(|a| {
            a.deforms
                .iter()
                .find(|d| d.slot == pc.target_slot && d.attachment == att_name)
                .map(|d| sample_deform(&d.keys, time))
        });
        let pts = eval_vertex_positions(
            vertices,
            *vertex_count,
            slot.bone,
            world,
            deform_buf.as_deref(),
        );
        if pts.len() < 3 {
            return;
        }
        // Build cubic Bezier segments from Spine path vertices:
        // Spine path vertices are [in0, anchor0, out0, in1, anchor1, out1, ...]
        let anchor_count = pts.len() / 3;
        if anchor_count < 2 {
            return;
        }
        let seg_count = if *closed { anchor_count } else { anchor_count - 1 };
        const SUBDIV: usize = 16;
        let mut poly_x: Vec<f32> = Vec::with_capacity(seg_count * SUBDIV + 1);
        let mut poly_y: Vec<f32> = Vec::with_capacity(seg_count * SUBDIV + 1);
        let mut poly_len: Vec<f32> = Vec::with_capacity(seg_count * SUBDIV + 1);
        let mut total_len = 0.0f32;

        for s in 0..seg_count {
            let a0 = s;
            let a1 = (s + 1) % anchor_count;
            let (p0x, p0y) = pts[a0 * 3 + 1];
            let (c0x, c0y) = pts[a0 * 3 + 2];
            let (c1x, c1y) = pts[a1 * 3];
            let (p1x, p1y) = pts[a1 * 3 + 1];
            let start_k = if s == 0 { 0 } else { 1 };
            for k in start_k..=SUBDIV {
                let t = k as f32 / SUBDIV as f32;
                let it = 1.0 - t;
                let it2 = it * it;
                let t2 = t * t;
                let x = it2 * it * p0x + 3.0 * it2 * t * c0x + 3.0 * it * t2 * c1x + t2 * t * p1x;
                let y = it2 * it * p0y + 3.0 * it2 * t * c0y + 3.0 * it * t2 * c1y + t2 * t * p1y;
                if let (Some(&lx), Some(&ly)) = (poly_x.last(), poly_y.last()) {
                    total_len += ((x - lx) * (x - lx) + (y - ly) * (y - ly)).sqrt();
                }
                poly_x.push(x);
                poly_y.push(y);
                poly_len.push(total_len);
            }
        }
        if total_len < 1e-4 {
            return;
        }

        let sample_path = |dist: f32| -> (f32, f32, f32) {
            let d = if *closed {
                dist.rem_euclid(total_len)
            } else {
                dist.clamp(0.0, total_len)
            };
            let idx = poly_len
                .partition_point(|&l| l < d)
                .clamp(1, poly_len.len() - 1);
            let l0 = poly_len[idx - 1];
            let l1 = poly_len[idx];
            let frac = ((d - l0) / (l1 - l0).max(1e-5)).clamp(0.0, 1.0);
            let x = poly_x[idx - 1] + (poly_x[idx] - poly_x[idx - 1]) * frac;
            let y = poly_y[idx - 1] + (poly_y[idx] - poly_y[idx - 1]) * frac;
            let angle = (poly_y[idx] - poly_y[idx - 1]).atan2(poly_x[idx] - poly_x[idx - 1]);
            (x, y, angle)
        };

        let mut cur_dist = match pc.position_mode {
            PositionMode::Percent => position * total_len,
            PositionMode::Fixed => position,
        };

        for (idx_in_chain, &bi) in pc.bones.iter().enumerate() {
            let bone_len = self.bones[bi].length.max(0.0);
            let bw_sx = (world[bi].a * world[bi].a + world[bi].c * world[bi].c).sqrt().max(1e-4);
            let step = match pc.spacing_mode {
                SpacingMode::Length => bone_len * bw_sx + spacing,
                SpacingMode::Fixed => spacing,
                SpacingMode::Percent => spacing * total_len,
            };
            let (px, py, tan_rad) = sample_path(cur_dist);
            let (nx, ny, _) = sample_path(cur_dist + step.max(1.0));
            let target_rad = match pc.rotate_mode {
                RotateMode::Tangent => tan_rad,
                RotateMode::Chain | RotateMode::ChainScale => (ny - py).atan2(nx - px),
            } + pc.offset_rotation.to_radians();

            let bw = &mut world[bi];
            bw.x += (px - bw.x) * translate_mix;
            bw.y += (py - bw.y) * translate_mix;

            if rotate_mix > 0.0 {
                let cur_rad = bw.c.atan2(bw.a);
                let mut diff = target_rad - cur_rad;
                while diff > std::f32::consts::PI {
                    diff -= std::f32::consts::TAU;
                }
                while diff < -std::f32::consts::PI {
                    diff += std::f32::consts::TAU;
                }
                let final_rad = cur_rad + diff * rotate_mix;
                let cos = (final_rad - cur_rad).cos();
                let sin = (final_rad - cur_rad).sin();
                let na = cos * bw.a - sin * bw.c;
                let nb = cos * bw.b - sin * bw.d;
                let nc = sin * bw.a + cos * bw.c;
                let nd = sin * bw.b + cos * bw.d;
                bw.a = na;
                bw.b = nb;
                bw.c = nc;
                bw.d = nd;
                if pc.rotate_mode == RotateMode::ChainScale && bone_len > 1e-4 {
                    let seg_dist = ((nx - px) * (nx - px) + (ny - py) * (ny - py)).sqrt();
                    let s = (seg_dist / (bone_len * bw_sx)).clamp(0.1, 4.0);
                    let final_s = 1.0 + (s - 1.0) * rotate_mix;
                    bw.a *= final_s;
                    bw.c *= final_s;
                }
            }
            if idx_in_chain + 1 == pc.bones.len() {
                self.update_descendants(bi, locals, world);
            }
            cur_dist += step;
        }
    }

    fn evaluate_skeleton(
        &self,
        anim: Option<&Animation>,
        time: f32,
        slot_att_override: &[Option<Option<&str>>],
    ) -> Vec<WorldBone> {
        let n = self.bones.len();
        let mut locals: Vec<LocalBone> = self
            .bones
            .iter()
            .map(|b| LocalBone {
                x: b.x,
                y: b.y,
                rotation: b.rotation,
                scale_x: b.scale_x,
                scale_y: b.scale_y,
                shear_x: b.shear_x,
                shear_y: b.shear_y,
            })
            .collect();

        if let Some(anim) = anim {
            for tl in &anim.bones {
                let b = &self.bones[tl.bone];
                let l = &mut locals[tl.bone];
                if !tl.rotate.is_empty() {
                    l.rotation = b.rotation + sample_rotate(&tl.rotate, time);
                }
                if !tl.translate.is_empty() {
                    let (tx, ty) = sample_vec2(&tl.translate, time);
                    l.x = b.x + tx;
                    l.y = b.y + ty;
                }
                if !tl.scale.is_empty() {
                    let (sx, sy) = sample_vec2(&tl.scale, time);
                    l.scale_x = b.scale_x * sx;
                    l.scale_y = b.scale_y * sy;
                }
                if !tl.shear.is_empty() {
                    let (shx, shy) = sample_vec2(&tl.shear, time);
                    l.shear_x = b.shear_x + shx;
                    l.shear_y = b.shear_y + shy;
                }
            }
        }

        let mut world = vec![
            WorldBone {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                x: 0.0,
                y: 0.0,
            };
            n
        ];
        for i in 0..n {
            self.update_bone_world(i, &locals, &mut world);
        }

        // Apply IK, Transform, and Path constraints in Spine's exact `order`
        for &cref in &self.constraint_order {
            match cref {
                ConstraintRef::Ik(ii) => {
                    let ik = &self.iks[ii];
                    let (mix, bend_dir) = anim
                        .and_then(|a| a.iks.iter().find(|t| t.ik_index == ii))
                        .map(|t| sample_ik(&t.keys, time))
                        .unwrap_or((ik.mix, ik.bend_direction));
                    self.apply_ik(ik, mix, bend_dir, &mut locals, &mut world);
                }
                ConstraintRef::Transform(ti) => {
                    self.apply_transform(&self.transforms[ti], &mut locals, &mut world);
                }
                ConstraintRef::Path(pi) => {
                    let pc = &self.paths[pi];
                    let ptl = anim.and_then(|a| a.paths.iter().find(|t| t.path_index == pi));
                    let pos = ptl
                        .filter(|t| !t.position.is_empty())
                        .map(|t| sample_scalar(&t.position, time))
                        .unwrap_or(pc.position);
                    let spc = ptl
                        .filter(|t| !t.spacing.is_empty())
                        .map(|t| sample_scalar(&t.spacing, time))
                        .unwrap_or(pc.spacing);
                    let (rmix, tmix) = ptl
                        .filter(|t| !t.mix.is_empty())
                        .map(|t| sample_vec2(&t.mix, time))
                        .unwrap_or((pc.rotate_mix, pc.translate_mix));
                    self.apply_path(
                        pc,
                        pos,
                        spc,
                        rmix,
                        tmix,
                        slot_att_override,
                        anim,
                        time,
                        &locals,
                        &mut world,
                    );
                }
            }
        }

        world
    }

    fn compute_anim_bounds(&self, anim_name: Option<&str>) -> (f32, f32, f32, f32) {
        let anim = anim_name.and_then(|n| self.animations.get(n));
        let mut slot_att_override: Vec<Option<Option<&str>>> = vec![None; self.slots.len()];
        let mut slot_col_override: Vec<Option<[f32; 4]>> = vec![None; self.slots.len()];
        if let Some(anim) = anim {
            for tl in &anim.slots {
                if !tl.attachment.is_empty() {
                    slot_att_override[tl.slot] = Some(sample_attachment(&tl.attachment, 0.0));
                }
                if !tl.color.is_empty() {
                    slot_col_override[tl.slot] = Some(sample_color(&tl.color, 0.0));
                }
            }
        }
        let world = self.evaluate_skeleton(anim, 0.0, &slot_att_override);
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut tmp_v = Vec::new();
        let mut tmp_i = Vec::new();
        for (si, slot) in self.slots.iter().enumerate() {
            let att_name = match slot_att_override[si] {
                Some(opt) => opt,
                None => slot.attachment.as_deref(),
            };
            let Some(att_name) = att_name else {
                continue;
            };
            let scol = slot_col_override[si].unwrap_or(slot.color);
            if scol[3] <= 0.05 {
                continue;
            }
            let Some(att) = self.attachments[si].get(att_name) else {
                continue;
            };
            tmp_v.clear();
            tmp_i.clear();
            append_attachment_geometry(att, slot.bone, &world, None, None, &mut tmp_v, &mut tmp_i);
            for &[x, y, _, _] in &tmp_v {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
        if min_x.is_finite() && max_x > min_x && max_y > min_y {
            (min_x, min_y, max_x, max_y)
        } else {
            (-200.0, -200.0, 200.0, 200.0)
        }
    }
}

struct SpineGpuEntry {
    last_used: Instant,
    bytes: u64,
    handle: BitmapHandle,
}

thread_local! {
    static SPINE_GPU_LAST_SWEEP: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    static SPINE_GPU_BITMAPS: std::cell::RefCell<HashMap<(String, usize), SpineGpuEntry>> =
        std::cell::RefCell::new(HashMap::new());
}

impl SpineAsset {
    /// Byte-budget + idle-expiry LRU GPU atlas page cache (192 MB active budget, 15s idle
    /// expiry) with zero-stall background PNG re-decode on eviction.
    fn ensure_gpu_bitmap(
        self: &Arc<Self>,
        key: &str,
        page: usize,
        renderer: &mut dyn RenderBackend,
    ) -> Option<BitmapHandle> {
        const MAX_GPU_BYTES: u64 = 256 * 1024 * 1024;
        const IDLE_EXPIRY: Duration = Duration::from_secs(30);
        let now = Instant::now();
        let should_sweep = SPINE_GPU_LAST_SWEEP.with(|cell| {
            if cell.get().is_none_or(|prev| now.duration_since(prev) >= Duration::from_secs(5)) {
                cell.set(Some(now));
                true
            } else {
                false
            }
        });
        if should_sweep {
            SPINE_GPU_BITMAPS.with_borrow_mut(|map| {
                map.retain(|_, e| now.duration_since(e.last_used) < IDLE_EXPIRY);
            });
        }

        let cache_key = (key.to_string(), page);
        if let Some(h) = SPINE_GPU_BITMAPS.with_borrow_mut(|map| {
            if let Some(entry) = map.get_mut(&cache_key) {
                entry.last_used = now;
                Some(entry.handle.clone())
            } else {
                None
            }
        }) {
            return Some(h);
        }

        let atlas_page = self.pages.get(page)?;
        // Take background-predecoded RGBA; if evicted earlier, trigger async background decode
        // and return None for 1-2 frames so the main thread NEVER freezes decoding a 4K PNG.
        let rgba = atlas_page.ready_rgba.lock().ok()?.take();
        let Some(rgba) = rgba else {
            const MAX_CONCURRENT_SPINE_DECODES: u64 = 4;
            static ACTIVE_DECODES: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(0);
            if ACTIVE_DECODES.load(Ordering::Relaxed) >= MAX_CONCURRENT_SPINE_DECODES {
                return None;
            }
            if !atlas_page.decoding.swap(true, Ordering::AcqRel) {
                ACTIVE_DECODES.fetch_add(1, Ordering::AcqRel);
                crate::aola_telemetry::inc_bg_decodes();
                let asset = Arc::clone(self);
                let spawned = std::thread::Builder::new()
                    .name("aola-spine-decode".to_string())
                    .spawn(move || {
                        if let Some(p) = asset.pages.get(page) {
                            if let Some((_, _, decoded)) = decode_png_premul(&p.png_bytes)
                                && let Ok(mut guard) = p.ready_rgba.lock()
                            {
                                *guard = Some(decoded);
                            }
                            p.decoding.store(false, Ordering::Release);
                        }
                        ACTIVE_DECODES.fetch_sub(1, Ordering::AcqRel);
                        crate::aola_telemetry::dec_bg_decodes();
                    });
                if spawned.is_err() {
                    atlas_page.decoding.store(false, Ordering::Release);
                    ACTIVE_DECODES.fetch_sub(1, Ordering::AcqRel);
                    crate::aola_telemetry::dec_bg_decodes();
                }
            }
            return None;
        };

        let bytes = u64::from(atlas_page.width) * u64::from(atlas_page.height) * 4;
        let bmp = Bitmap::new(atlas_page.width, atlas_page.height, BitmapFormat::Rgba, rgba);
        let handle = renderer.register_bitmap(bmp).ok()?;
        SPINE_GPU_BITMAPS.with_borrow_mut(|map| {
            let mut total: u64 = map.values().map(|e| e.bytes).sum();
            while total.saturating_add(bytes) > MAX_GPU_BYTES && !map.is_empty() {
                // Never evict a page used in the last 2 seconds so a multi-page pet
                // cannot evict its own active pages while uploading sibling pages.
                let Some(oldest_k) = map
                    .iter()
                    .filter(|(_, e)| now.duration_since(e.last_used) >= Duration::from_secs(2))
                    .min_by_key(|(_, e)| e.last_used)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                if let Some(removed) = map.remove(&oldest_k) {
                    total = total.saturating_sub(removed.bytes);
                }
            }
            map.insert(
                cache_key,
                SpineGpuEntry {
                    last_used: now,
                    bytes,
                    handle: handle.clone(),
                },
            );
        });
        Some(handle)
    }

    pub fn contains_animation(&self, name: &str) -> bool {
        self.animations.contains_key(name)
    }

    // Return the same ground-anchored rectangle used for local battle art.
    // Leave extra space around idle for scarf, breathing and the selection glow.
    pub(crate) fn battle_filter_rect(&self, key: &str, action: &str, instance: usize,
        raw: Rectangle<Twips>, parent: Matrix, stage: Matrix) -> Option<Rectangle<Twips>> {
        if let Some((k,a))=crate::aola_local_appearance::rear_asset(key,action){return a.battle_filter_rect(&k,action,instance,raw,parent,stage)}
        let (side, _) = action.split_once('_')?;
        let idle = format!("{side}_0");
        let name = crate::aola_local_appearance::action(key, &idle)?;
        let &(x0,y0,x1,y1) = self.anim_bounds.get(&name)?;
        let (x,y,w,h) = self.locked_target.lock().ok()?.get(&(instance,idle)).copied()
            .unwrap_or((raw.x_min.to_pixels() as f32,raw.y_min.to_pixels() as f32,
                raw.width().to_pixels() as f32,raw.height().to_pixels() as f32));
        let local = parent.c.hypot(parent.d);
        if local < 0.0001 || y1 <= y0 || w <= 0.0 || h <= 0.0 { return None; }
        let (factor,dx,dy)=crate::aola_local_appearance::layout(key,action,self.battle_factor);
        let unit=stage.c.hypot(stage.d)/local;
        let height=185.0*factor*unit;
        let s = height / (y1-y0).max(1.0);
        let ax = if x0 <= 0.0 && x1 >= 0.0 { 0.0 } else { (x0+x1)*0.5 };
        let cx = x + w*0.5 - ax*s + dx*unit;
        let floor = y+h+dy*unit;
        let pad = height*0.14;
        let px = |v: f32| Twips::from_pixels(f64::from(v));
        Some(parent * Rectangle { x_min:px(cx+x0*s-pad), x_max:px(cx+x1*s+pad),
            y_min:px(floor-height-pad), y_max:px(floor+pad) })
    }

    pub fn render(
        self: &Arc<Self>,
        key: &str,
        instance_id: usize,
        anim_name: &str,
        frame_idx: Option<u32>,
        target_bounds: Rectangle<Twips>,
        align_bottom: bool,
        stage_matrix: Matrix,
        base_transform: Transform,
        renderer: &mut dyn RenderBackend,
        commands: &mut impl CommandHandler,
    ) -> bool {
        let custom_action = key.starts_with("custom:") && align_bottom;
        if custom_action && let Some((k,a))=crate::aola_local_appearance::rear_asset(key,anim_name){
            return a.render(&k,instance_id,anim_name,frame_idx,target_bounds,align_bottom,stage_matrix,base_transform,renderer,commands);
        }
        let local_clip = crate::aola_local_appearance::action(key, anim_name);
        let clip_name = local_clip.as_deref().unwrap_or(anim_name);
        let anim = self.animations.get(clip_name).or_else(|| {
            if custom_action { None } else { self.animations.get(&self.default_anim) }
        });
        if custom_action && anim.is_none() {
            return false;
        }
        crate::aola_motion_interp::mark_spine_active();
        let now = Instant::now();
        let logic_fps = (crate::aola_motion_interp::logic_fps() as f32).clamp(12.0, 120.0);
        let speed = crate::aola_motion_interp::speed_multiplier() as f32;
        let high_fps = crate::aola_motion_interp::spine_high_fps();
        let quantize = |t: f32| -> f32 {
            if high_fps {
                t
            } else {
                (t * logic_fps).floor() / logic_fps
            }
        };
        let render_vsecs = crate::aola_motion_interp::render_virtual_time_secs() as f32;
        let time = if let Some(a) = anim {
            let dur = a.duration.max(0.001);
            if !align_bottom {
                // `petmovie` breathing posters are continuous loops; drive from the unified
                // present-time monotonic virtual clock so speed changes never jump and
                // presentation stays 1:1 locked to display refresh.
                quantize(render_vsecs) % dur
            } else if let Ok(mut states) = self.anim_state.lock() {
                if states.len() > 64 {
                    states.clear();
                }
                let entry = states
                    .entry(instance_id)
                    .or_insert_with(|| (anim_name.to_string(), now, frame_idx, now));
                if entry.0 != anim_name {
                    entry.0 = anim_name.to_string();
                    entry.1 = now;
                    entry.2 = frame_idx;
                    entry.3 = now;
                } else if entry.2 != frame_idx {
                    entry.2 = frame_idx;
                    entry.3 = now;
                }
                let is_modded = custom_action || key.matches(':').count() >= 2;
                if anim_name.ends_with("_0") || anim_name.ends_with("_1") {
                    // Battle standing idle (`*_0` or official H5 `1_1`/`2_1`) is a continuous loop:
                    // drive from a monotonic high-FPS clock so battle pets ALWAYS animate smoothly
                    // at full display refresh rate without being quantized by Flash stub frames.
                    quantize(now.duration_since(entry.1).as_secs_f32() * speed) % dur
                } else if is_modded {
                    // Modded battle pets must NOT sync to the source pet's mismatched Flash
                    // frame count, and must loop smoothly (never freeze on the last frame).
                    quantize(now.duration_since(entry.1).as_secs_f32() * speed) % dur
                } else if let Some(f) = frame_idx {
                    // Sync battle attack/hurt smoothly with actual SWF logic FPS
                    // + continuous sub-frame pose evaluation when Spine high-FPS is enabled.
                    let base_t = f.saturating_sub(1) as f32 / logic_fps;
                    let sub_t = if high_fps {
                        (now.duration_since(entry.3).as_secs_f32() * speed).min(1.0 / logic_fps)
                    } else {
                        0.0
                    };
                    (base_t + sub_t).min(dur)
                } else {
                    quantize(now.duration_since(entry.1).as_secs_f32() * speed) % dur
                }
            } else {
                quantize(self.start_instant.elapsed().as_secs_f32() * speed) % dur
            }
        } else {
            0.0
        };

        // Evaluate slot overrides from animation
        let mut slot_att_override: Vec<Option<Option<&str>>> = vec![None; self.slots.len()];
        let mut slot_col_override: Vec<Option<[f32; 4]>> = vec![None; self.slots.len()];
        if let Some(anim) = anim {
            for tl in &anim.slots {
                if !tl.attachment.is_empty() {
                    slot_att_override[tl.slot] = Some(sample_attachment(&tl.attachment, time));
                }
                if !tl.color.is_empty() {
                    slot_col_override[tl.slot] = Some(sample_color(&tl.color, time));
                }
            }
        }

        let world = self.evaluate_skeleton(anim, time, &slot_att_override);

        // For battle Spine (`align_bottom`), ALWAYS compute scale & foot anchor from the
        // standing idle pose (`{side}_0`) so attacking never shrinks or shifts the pet!
        let bounds_anim_key: String = if align_bottom
            && let Some((side, _)) = anim_name.split_once('_')
        {
            format!("{side}_0")
        } else {
            anim_name.to_string()
        };
        let (sx0, sy0, sx1, sy1) = self
            .anim_bounds
            .get(crate::aola_local_appearance::action(key, &bounds_anim_key).as_deref().unwrap_or(&bounds_anim_key))
            .or_else(|| self.anim_bounds.get(clip_name))
            .copied()
            .unwrap_or(self.setup_bounds);
        let sw = (sx1 - sx0).max(1.0);
        let sh = (sy1 - sy0).max(1.0);

        let raw_tx0 = target_bounds.x_min.to_pixels() as f32;
        let raw_ty0 = target_bounds.y_min.to_pixels() as f32;
        let raw_tw = (target_bounds.x_max - target_bounds.x_min).to_pixels() as f32;
        let raw_th = (target_bounds.y_max - target_bounds.y_min).to_pixels() as f32;
        let (tx0, ty0, tw, th) = if raw_tw > 8.0 && raw_th > 8.0 {
            if let Ok(mut map) = self.locked_target.lock() {
                if map.len() > 64 {
                    map.clear();
                }
                *map.entry((instance_id, bounds_anim_key))
                    .or_insert((raw_tx0, raw_ty0, raw_tw, raw_th))
            } else {
                (raw_tx0, raw_ty0, raw_tw, raw_th)
            }
        } else if let Ok(map) = self.locked_target.lock()
            && let Some(&locked) = map.get(&(instance_id, bounds_anim_key))
        {
            locked
        } else {
            (raw_tx0, raw_ty0, raw_tw, raw_th)
        };

        let (fit_scale, ox, oy) = if tw > 8.0 && th > 8.0 {
            let raw_scale = (tw / sw).min(th / sh);
            let scale = if align_bottom {
                // Keep battle scale close to Spine's canonical export scale so forward attack
                // lunges hit the exact target position instead of falling short.
                raw_scale.clamp(0.58, 1.25)
            } else {
                raw_scale.clamp(0.05, 1.50)
            };
            let cx = if align_bottom && key.starts_with("custom:") {
                // Anchor custom battle packs near Spine's ground origin x=0 when it lies inside bounds.
                let anchor_x = if sx0 <= 0.0 && sx1 >= 0.0 {
                    0.0
                } else {
                    sx0 + sw * 0.5
                };
                tx0 + tw * 0.5 - anchor_x * scale
            } else {
                // Official Baotian H5 Spine pets place their main bone around x=+300 (not x=0),
                // so wide bosses (e.g. 5627 真理之后) whose left edge crosses x=0 must still align
                // by their bounding-box center rather than snapping to x=0 (+174px shift).
                tx0 + tw * 0.5 - (sx0 + sw * 0.5) * scale
            };
            let cy = if align_bottom {
                (ty0 + th) - sy1 * scale
            } else {
                ty0 + th * 0.5 - (sy0 + sh * 0.5) * scale
            };
            (scale, cx, cy)
        } else {
            (0.65, -(sx0 + sw * 0.5) * 0.65, -(sy0 + sh * 0.5) * 0.65)
        };

        // Local full figures have a fixed height in stage units. Keep the source
        // registration point, including its movement, but not its species scale.
        let (fit_scale, ox, oy) = if key.starts_with("custom:")
            && (custom_action || key.contains(":petmovie:"))
            && tw > 8.0 && th > 8.0 {
            let m = base_transform.matrix;
            let stage = stage_matrix.c.hypot(stage_matrix.d);
            let local = m.c.hypot(m.d);
            let (factor,dx,dy)=crate::aola_local_appearance::layout(key,anim_name,if custom_action{self.battle_factor}else{self.portrait_factor});
            let height = if custom_action {185.0*factor}else{276.0*factor};
            let unit=if local>0.0001{stage/local}else{0.};
            let (tx0,ty0)=(tx0+dx*unit,ty0+dy*unit);
            let s = if local > 0.0001 && stage > 0.0 {
                height * stage / (local * sh)
            } else { fit_scale };
            let ax = if custom_action && sx0 <= 0.0 && sx1 >= 0.0 { 0.0 } else { sx0 + sw * 0.5 };
            (s, tx0 + tw * 0.5 - ax * s, if custom_action { ty0 + th - sy1 * s }
                else { ty0 + th * 0.5 - (sy0 + sh * 0.5) * s })
        } else { (fit_scale, ox, oy) };
        let (fit_scale, ox, oy) = if key.starts_with("custom:") && key.contains(":bagposter:") {
            let s = (raw_tw / sw).max(raw_th / sh);
            (s, (raw_tw-sw*s)*0.5-sx0*s, (raw_th-sh*s)*0.5-sy0*s)
        } else { (fit_scale, ox, oy) };
        let fit_matrix = Matrix {
            a: fit_scale,
            b: 0.0,
            c: 0.0,
            d: fit_scale,
            tx: Twips::from_pixels(f64::from(ox)),
            ty: Twips::from_pixels(f64::from(oy)),
        };
        let world_matrix = base_transform.matrix * fit_matrix;

        // Pre-resolve GPU handles for ALL pages; never hide Flash while any page is still decoding
        // (prevents multi-page skins like 「银河」 from vanishing briefly!).
        let mut page_handles: Vec<Option<BitmapHandle>> = Vec::with_capacity(self.pages.len());
        for pi in 0..self.pages.len() {
            page_handles.push(self.ensure_gpu_bitmap(key, pi, renderer));
        }
        if page_handles.is_empty() || page_handles.iter().any(|o| o.is_none()) {
            return false;
        }

        // Determine draw order for this frame
        let default_order: Vec<usize>;
        let draw_order: &[usize] = if let Some(order) = anim
            .filter(|a| !a.draw_order.is_empty())
            .map(|a| sample_draw_order(&a.draw_order, time))
        {
            order
        } else {
            default_order = (0..self.slots.len()).collect();
            &default_order
        };

        let mut batch_verts: Vec<[f32; 4]> = Vec::with_capacity(1024);
        let mut batch_indices: Vec<u32> = Vec::with_capacity(2048);
        let mut batch_page: usize = 0;
        let mut batch_blend = BlendMode::Normal;
        let mut batch_color = [255u8; 4];

        let mut emitted_any = false;
        let mut flush_batch = |verts: &mut Vec<[f32; 4]>,
                           indices: &mut Vec<u32>,
                           page: usize,
                           blend: BlendMode,
                           col: [u8; 4],
                           commands: &mut dyn CommandHandler| {
            if verts.is_empty() || indices.is_empty() {
                return;
            }
            emitted_any = true;
            let Some(bitmap) = page_handles.get(page).and_then(|o| o.as_ref()) else {
                verts.clear();
                indices.clear();
                return;
            };
            let mut ct = base_transform.color_transform;
            let slot_ct = ColorTransform {
                r_multiply: Fixed8::from_f32(f32::from(col[0]) / 255.0),
                g_multiply: Fixed8::from_f32(f32::from(col[1]) / 255.0),
                b_multiply: Fixed8::from_f32(f32::from(col[2]) / 255.0),
                a_multiply: Fixed8::from_f32(f32::from(col[3]) / 255.0),
                ..ColorTransform::IDENTITY
            };
            ct = ct * slot_ct;
            let tx = Transform {
                matrix: world_matrix,
                color_transform: ct,
                perspective_projection: base_transform.perspective_projection,
                tz: base_transform.tz,
            };
            if matches!(blend, BlendMode::Multiply) {
                let mut sub = CommandList::new();
                sub.render_textured_mesh(
                    bitmap.clone(),
                    std::mem::take(verts),
                    std::mem::take(indices),
                    tx,
                    BlendMode::Normal,
                );
                commands.blend(sub, RenderBlendMode::Builtin(BlendMode::Multiply));
            } else {
                commands.render_textured_mesh(
                    bitmap.clone(),
                    std::mem::take(verts),
                    std::mem::take(indices),
                    tx,
                    blend,
                );
            }
        };

        // Active clipping polygon (in Flash Y-down skeleton space) + end slot
        let mut active_clip: Option<(Vec<(f32, f32)>, Option<usize>)> = None;

        for &si in draw_order {
            let slot = &self.slots[si];
            let att_name = match slot_att_override[si] {
                Some(opt) => opt,
                None => slot.attachment.as_deref(),
            };
            if let Some(att_name) = att_name
                && let Some(att) = self.attachments[si].get(att_name)
            {
                match att {
                    Attachment::Clipping {
                        vertices,
                        vertex_count,
                        end_slot,
                    } => {
                        let deform_buf = anim.and_then(|a| {
                            a.deforms
                                .iter()
                                .find(|d| d.slot == si && d.attachment == att_name)
                                .map(|d| sample_deform(&d.keys, time))
                        });
                        let poly: Vec<(f32, f32)> = eval_vertex_positions(
                            vertices,
                            *vertex_count,
                            slot.bone,
                            &world,
                            deform_buf.as_deref(),
                        )
                        .into_iter()
                        .map(|(x, y)| (x, -y)) // Spine Y-up -> Flash Y-down
                        .collect();
                        if poly.len() >= 3 {
                            active_clip = Some((poly, *end_slot));
                        }
                    }
                    Attachment::Region { region, color, .. }
                    | Attachment::Mesh { region, color, .. } => {
                        let scol = slot_col_override[si].unwrap_or(slot.color);
                        let alpha = scol[3] * color[3];
                        if alpha > 0.004 {
                            let qcol = [
                                (scol[0] * color[0] * 255.0).round().clamp(0.0, 255.0) as u8,
                                (scol[1] * color[1] * 255.0).round().clamp(0.0, 255.0) as u8,
                                (scol[2] * color[2] * 255.0).round().clamp(0.0, 255.0) as u8,
                                (alpha * 255.0).round().clamp(0.0, 255.0) as u8,
                            ];
                            if !batch_verts.is_empty()
                                && (region.page != batch_page
                                    || slot.blend != batch_blend
                                    || qcol != batch_color)
                            {
                                flush_batch(
                                    &mut batch_verts,
                                    &mut batch_indices,
                                    batch_page,
                                    batch_blend,
                                    batch_color,
                                    commands,
                                );
                            }
                            batch_page = region.page;
                            batch_blend = slot.blend;
                            batch_color = qcol;
                            let deform_buf = anim.and_then(|a| {
                                a.deforms
                                    .iter()
                                    .find(|d| d.slot == si && d.attachment == att_name)
                                    .map(|d| sample_deform(&d.keys, time))
                            });
                            let clip_poly = active_clip.as_ref().map(|(p, _)| p.as_slice());
                            append_attachment_geometry(
                                att,
                                slot.bone,
                                &world,
                                deform_buf.as_deref(),
                                clip_poly,
                                &mut batch_verts,
                                &mut batch_indices,
                            );
                        }
                    }
                    Attachment::Path { .. } => {}
                }
            }
            if let Some((_, Some(end_si))) = active_clip
                && si == end_si
            {
                active_clip = None;
            }
        }
        flush_batch(
            &mut batch_verts,
            &mut batch_indices,
            batch_page,
            batch_blend,
            batch_color,
            commands,
        );
        emitted_any
    }
}

fn eval_vertex_positions(
    vertices: &MeshVertices,
    vertex_count: usize,
    bone_idx: usize,
    world: &[WorldBone],
    deform: Option<&[f32]>,
) -> Vec<(f32, f32)> {
    let mut out = Vec::with_capacity(vertex_count);
    match vertices {
        MeshVertices::Rigid(rv) => {
            let wb = world[bone_idx];
            for i in 0..vertex_count.min(rv.len() / 2) {
                let dx = deform.and_then(|d| d.get(i * 2).copied()).unwrap_or(0.0);
                let dy = deform.and_then(|d| d.get(i * 2 + 1).copied()).unwrap_or(0.0);
                let lx = rv[i * 2] + dx;
                let ly = rv[i * 2 + 1] + dy;
                let wx = wb.a * lx + wb.b * ly + wb.x;
                let wy = wb.c * lx + wb.d * ly + wb.y;
                out.push((wx, wy));
            }
        }
        MeshVertices::Weighted(wv) => {
            let mut d_idx = 0usize;
            for i in 0..vertex_count.min(wv.len()) {
                let mut wx = 0.0f32;
                let mut wy = 0.0f32;
                for &(bi, vx, vy, weight) in &wv[i] {
                    let dx = deform.and_then(|d| d.get(d_idx).copied()).unwrap_or(0.0);
                    let dy = deform.and_then(|d| d.get(d_idx + 1).copied()).unwrap_or(0.0);
                    d_idx += 2;
                    let wb = world[bi];
                    wx += (wb.a * (vx + dx) + wb.b * (vy + dy) + wb.x) * weight;
                    wy += (wb.c * (vx + dx) + wb.d * (vy + dy) + wb.y) * weight;
                }
                out.push((wx, wy));
            }
        }
    }
    out
}

/// Clips a triangle `[v0, v1, v2]` (each `[x, y, u, v]`) against a 2D polygon using
/// Sutherland-Hodgman (auto-detecting CW/CCW winding), emitting clipped fan triangles.
fn clip_triangle_to_polygon(
    tri: [[f32; 4]; 3],
    poly: &[(f32, f32)],
    out_verts: &mut Vec<[f32; 4]>,
    out_indices: &mut Vec<u32>,
) {
    if poly.len() < 3 {
        return;
    }
    // Verify convexity before Sutherland-Hodgman; if the clipping polygon is concave or
    // degenerate, emit the triangle unclipped rather than accidentally clipping out the whole pet.
    let mut area2 = 0.0f32;
    let mut has_pos = false;
    let mut has_neg = false;
    let n = poly.len();
    for i in 0..n {
        let (x0, y0) = poly[i];
        let (x1, y1) = poly[(i + 1) % n];
        let (x2, y2) = poly[(i + 2) % n];
        area2 += x0 * y1 - x1 * y0;
        let cross = (x1 - x0) * (y2 - y1) - (y1 - y0) * (x2 - x1);
        if cross > 1e-3 {
            has_pos = true;
        } else if cross < -1e-3 {
            has_neg = true;
        }
    }
    if area2.abs() < 1e-2 || (has_pos && has_neg) {
        let base = out_verts.len() as u32;
        out_verts.extend_from_slice(&tri);
        out_indices.extend_from_slice(&[base, base + 1, base + 2]);
        return;
    }
    let sign = if area2 >= 0.0 { 1.0 } else { -1.0 };

    let mut subject: Vec<[f32; 4]> = tri.to_vec();
    let mut next: Vec<[f32; 4]> = Vec::with_capacity(8);

    for i in 0..poly.len() {
        if subject.is_empty() {
            return;
        }
        let (ax, ay) = poly[i];
        let (bx, by) = poly[(i + 1) % poly.len()];
        let ex = bx - ax;
        let ey = by - ay;
        let inside = |p: [f32; 4]| -> bool { ((p[0] - ax) * ey - (p[1] - ay) * ex) * sign <= 0.0 };

        next.clear();
        let mut s = *subject.last().unwrap();
        let mut s_in = inside(s);
        for &e in &subject {
            let e_in = inside(e);
            if e_in {
                if !s_in {
                    let ds = (s[0] - ax) * ey - (s[1] - ay) * ex;
                    let de = (e[0] - ax) * ey - (e[1] - ay) * ex;
                    let t = (ds / (ds - de).max(1e-6).copysign(ds - de)).clamp(0.0, 1.0);
                    next.push([
                        s[0] + (e[0] - s[0]) * t,
                        s[1] + (e[1] - s[1]) * t,
                        s[2] + (e[2] - s[2]) * t,
                        s[3] + (e[3] - s[3]) * t,
                    ]);
                }
                next.push(e);
            } else if s_in {
                let ds = (s[0] - ax) * ey - (s[1] - ay) * ex;
                let de = (e[0] - ax) * ey - (e[1] - ay) * ex;
                let t = (ds / (ds - de).max(1e-6).copysign(ds - de)).clamp(0.0, 1.0);
                next.push([
                    s[0] + (e[0] - s[0]) * t,
                    s[1] + (e[1] - s[1]) * t,
                    s[2] + (e[2] - s[2]) * t,
                    s[3] + (e[3] - s[3]) * t,
                ]);
            }
            s = e;
            s_in = e_in;
        }
        std::mem::swap(&mut subject, &mut next);
    }

    if subject.len() < 3 {
        return;
    }
    let base = out_verts.len() as u32;
    out_verts.extend_from_slice(&subject);
    for i in 1..(subject.len() as u32 - 1) {
        out_indices.extend_from_slice(&[base, base + i, base + i + 1]);
    }
}

fn append_attachment_geometry(
    att: &Attachment,
    bone_idx: usize,
    world: &[WorldBone],
    deform: Option<&[f32]>,
    clip_poly: Option<&[(f32, f32)]>,
    out_verts: &mut Vec<[f32; 4]>,
    out_indices: &mut Vec<u32>,
) {
    let mut local_v: Vec<[f32; 4]> = Vec::new();
    let mut local_i: Vec<u32> = Vec::new();
    let (v_target, i_target, base_v) = if clip_poly.is_some() {
        (&mut local_v, &mut local_i, 0u32)
    } else {
        let bv = out_verts.len() as u32;
        (&mut *out_verts, &mut *out_indices, bv)
    };

    match att {
        Attachment::Region {
            region,
            x,
            y,
            rotation,
            scale_x,
            scale_y,
            width,
            height,
            ..
        } => {
            let wb = world[bone_idx];
            let sx = width / region.orig_w * scale_x;
            let sy = height / region.orig_h * scale_y;
            let local_x = -width * 0.5 * scale_x + region.offset_x * sx;
            let local_y = -height * 0.5 * scale_y + region.offset_y * sy;
            let local_x2 = local_x + region.width * sx;
            let local_y2 = local_y + region.height * sy;
            let rad = rotation.to_radians();
            let cos = rad.cos();
            let sin = rad.sin();
            let corners = [
                (local_x, local_y),
                (local_x, local_y2),
                (local_x2, local_y2),
                (local_x2, local_y),
            ];
            let uvs = if region.rotate {
                [
                    (region.u2, region.v2),
                    (region.u, region.v2),
                    (region.u, region.v),
                    (region.u2, region.v),
                ]
            } else {
                [
                    (region.u, region.v2),
                    (region.u, region.v),
                    (region.u2, region.v),
                    (region.u2, region.v2),
                ]
            };
            for i in 0..4 {
                let (cx, cy) = corners[i];
                let rx = cx * cos - cy * sin + x;
                let ry = cx * sin + cy * cos + y;
                let wx = wb.a * rx + wb.b * ry + wb.x;
                let wy = wb.c * rx + wb.d * ry + wb.y;
                v_target.push([wx, -wy, uvs[i].0, uvs[i].1]);
            }
            i_target.extend_from_slice(&[
                base_v,
                base_v + 1,
                base_v + 2,
                base_v,
                base_v + 2,
                base_v + 3,
            ]);
        }
        Attachment::Mesh {
            region,
            uvs,
            triangles,
            vertices,
            ..
        } => {
            let vcount = uvs.len() / 2;
            let du = region.u2 - region.u;
            let dv = region.v2 - region.v;
            let rw = region.width.max(1.0);
            let rh = region.height.max(1.0);
            let (uv_u, uv_v, uv_w, uv_h) = if region.rotate {
                let u = region.u - ((region.orig_h - region.offset_y - rh) / rh) * du;
                let v = region.v - ((region.orig_w - region.offset_x - rw) / rw) * dv;
                let w = (region.orig_h / rh) * du;
                let h = (region.orig_w / rw) * dv;
                (u, v, w, h)
            } else {
                let u = region.u - (region.offset_x / rw) * du;
                let v = region.v - ((region.orig_h - region.offset_y - rh) / rh) * dv;
                let w = (region.orig_w / rw) * du;
                let h = (region.orig_h / rh) * dv;
                (u, v, w, h)
            };
            let map_uv = |ru: f32, rv_uv: f32| -> (f32, f32) {
                if region.rotate {
                    (uv_u + rv_uv * uv_w, uv_v + uv_h - ru * uv_h)
                } else {
                    (uv_u + ru * uv_w, uv_v + rv_uv * uv_h)
                }
            };
            let pts = eval_vertex_positions(vertices, vcount, bone_idx, world, deform);
            for (i, &(wx, wy)) in pts.iter().enumerate() {
                let (au, av) = map_uv(uvs[i * 2], uvs[i * 2 + 1]);
                v_target.push([wx, -wy, au, av]);
            }
            for &tri in triangles {
                if (tri as usize) < pts.len() {
                    i_target.push(base_v + tri);
                }
            }
        }
        Attachment::Path { .. } | Attachment::Clipping { .. } => return,
    }

    if let Some(poly) = clip_poly {
        for tri in local_i.chunks_exact(3) {
            let v0 = local_v[tri[0] as usize];
            let v1 = local_v[tri[1] as usize];
            let v2 = local_v[tri[2] as usize];
            clip_triangle_to_polygon([v0, v1, v2], poly, out_verts, out_indices);
        }
    }
}

fn sample_rotate(keys: &[RotateKey], time: f32) -> f32 {
    if keys.len() == 1 || time <= keys[0].time {
        return keys[0].angle;
    }
    let last = keys.len() - 1;
    if time >= keys[last].time {
        return keys[last].angle;
    }
    let idx = keys.partition_point(|k| k.time <= time).saturating_sub(1);
    let k0 = &keys[idx];
    let k1 = &keys[idx + 1];
    let frac = ((time - k0.time) / (k1.time - k0.time).max(1e-5)).clamp(0.0, 1.0);
    let t = k0.curve.apply(frac);
    let mut diff = k1.angle - k0.angle;
    while diff > 180.0 {
        diff -= 360.0;
    }
    while diff < -180.0 {
        diff += 360.0;
    }
    k0.angle + diff * t
}

fn sample_scalar(keys: &[ScalarKey], time: f32) -> f32 {
    if keys.len() == 1 || time <= keys[0].time {
        return keys[0].value;
    }
    let last = keys.len() - 1;
    if time >= keys[last].time {
        return keys[last].value;
    }
    let idx = keys.partition_point(|k| k.time <= time).saturating_sub(1);
    let k0 = &keys[idx];
    let k1 = &keys[idx + 1];
    let frac = ((time - k0.time) / (k1.time - k0.time).max(1e-5)).clamp(0.0, 1.0);
    let t = k0.curve.apply(frac);
    k0.value + (k1.value - k0.value) * t
}

fn sample_vec2(keys: &[Vec2Key], time: f32) -> (f32, f32) {
    if keys.len() == 1 || time <= keys[0].time {
        return (keys[0].x, keys[0].y);
    }
    let last = keys.len() - 1;
    if time >= keys[last].time {
        return (keys[last].x, keys[last].y);
    }
    let idx = keys.partition_point(|k| k.time <= time).saturating_sub(1);
    let k0 = &keys[idx];
    let k1 = &keys[idx + 1];
    let frac = ((time - k0.time) / (k1.time - k0.time).max(1e-5)).clamp(0.0, 1.0);
    let t = k0.curve.apply(frac);
    (k0.x + (k1.x - k0.x) * t, k0.y + (k1.y - k0.y) * t)
}

fn sample_ik(keys: &[(f32, f32, f32, Curve)], time: f32) -> (f32, f32) {
    if keys.len() == 1 || time <= keys[0].0 {
        return (keys[0].1, keys[0].2);
    }
    let last = keys.len() - 1;
    if time >= keys[last].0 {
        return (keys[last].1, keys[last].2);
    }
    let idx = keys.partition_point(|k| k.0 <= time).saturating_sub(1);
    let k0 = &keys[idx];
    let k1 = &keys[idx + 1];
    let frac = ((time - k0.0) / (k1.0 - k0.0).max(1e-5)).clamp(0.0, 1.0);
    let t = k0.3.apply(frac);
    (k0.1 + (k1.1 - k0.1) * t, k0.2)
}

fn sample_attachment(keys: &[SlotAttachKey], time: f32) -> Option<&str> {
    if time < keys[0].time {
        return None;
    }
    let idx = keys.partition_point(|k| k.time <= time).saturating_sub(1);
    keys[idx].name.as_deref()
}

fn sample_color(keys: &[SlotColorKey], time: f32) -> [f32; 4] {
    if keys.len() == 1 || time <= keys[0].time {
        return keys[0].color;
    }
    let last = keys.len() - 1;
    if time >= keys[last].time {
        return keys[last].color;
    }
    let idx = keys.partition_point(|k| k.time <= time).saturating_sub(1);
    let k0 = &keys[idx];
    let k1 = &keys[idx + 1];
    let frac = ((time - k0.time) / (k1.time - k0.time).max(1e-5)).clamp(0.0, 1.0);
    let t = k0.curve.apply(frac);
    [
        k0.color[0] + (k1.color[0] - k0.color[0]) * t,
        k0.color[1] + (k1.color[1] - k0.color[1]) * t,
        k0.color[2] + (k1.color[2] - k0.color[2]) * t,
        k0.color[3] + (k1.color[3] - k0.color[3]) * t,
    ]
}

fn sample_draw_order(keys: &[DrawOrderKey], time: f32) -> &[usize] {
    if keys.len() == 1 || time <= keys[0].time {
        return &keys[0].order;
    }
    let idx = keys.partition_point(|k| k.time <= time).saturating_sub(1);
    &keys[idx].order
}

fn sample_deform(keys: &[DeformKey], time: f32) -> Vec<f32> {
    if keys.is_empty() {
        return Vec::new();
    }
    if keys.len() == 1 || time <= keys[0].time {
        let k = &keys[0];
        let mut out = vec![0.0f32; k.offset + k.vertices.len()];
        out[k.offset..].copy_from_slice(&k.vertices);
        return out;
    }
    let last = keys.len() - 1;
    if time >= keys[last].time {
        let k = &keys[last];
        let mut out = vec![0.0f32; k.offset + k.vertices.len()];
        out[k.offset..].copy_from_slice(&k.vertices);
        return out;
    }
    let idx = keys.partition_point(|k| k.time <= time).saturating_sub(1);
    let k0 = &keys[idx];
    let k1 = &keys[idx + 1];
    let frac = ((time - k0.time) / (k1.time - k0.time).max(1e-5)).clamp(0.0, 1.0);
    let t = k0.curve.apply(frac);
    let len = (k0.offset + k0.vertices.len()).max(k1.offset + k1.vertices.len());
    let mut out = vec![0.0f32; len];
    for (i, val) in out.iter_mut().enumerate() {
        let v0 = if i >= k0.offset && i < k0.offset + k0.vertices.len() {
            k0.vertices[i - k0.offset]
        } else {
            0.0
        };
        let v1 = if i >= k1.offset && i < k1.offset + k1.vertices.len() {
            k1.vertices[i - k1.offset]
        } else {
            0.0
        };
        *val = v0 + (v1 - v0) * t;
    }
    out
}

// === Global LRU Spine Registry ===

const MAX_REGISTRY_ENTRIES: usize = 64;
static REGISTRY_TICK: AtomicU64 = AtomicU64::new(0);
static REGISTRY: OnceLock<Mutex<HashMap<String, (u64, Arc<SpineAsset>)>>> = OnceLock::new();

static EVICTED_KEYS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn evicted_keys_queue() -> &'static Mutex<Vec<String>> {
    EVICTED_KEYS.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn take_evicted_keys() -> Vec<String> {
    evicted_keys_queue()
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}

impl SpineAsset {
    pub fn drop_unconsumed_rgba(&self) -> usize {
        let mut freed = 0usize;
        for p in &self.pages {
            if !p.decoding.load(Ordering::Acquire)
                && let Ok(mut guard) = p.ready_rgba.try_lock()
                && let Some(buf) = guard.take()
            {
                freed = freed.saturating_add(buf.len());
            }
        }
        freed
    }

    pub fn rgba_bytes(&self) -> usize {
        let mut total = 0usize;
        for p in &self.pages {
            if let Ok(guard) = p.ready_rgba.try_lock()
                && let Some(buf) = guard.as_ref()
            {
                total = total.saturating_add(buf.len());
            }
        }
        total
    }
}

/// Evicts idle Spine GPU atlas textures, unconsumed decoded RGBA buffers (both in
/// the standard Spine registry and in local custom `PACKS`), and (when `aggressive`)
/// trims the Spine asset registry to the 32 most recently used entries.
pub fn evict_idle_caches(aggressive: bool) -> (usize, usize) {
    let now = Instant::now();
    let gpu_expiry = if aggressive {
        Duration::from_secs(10)
    } else {
        Duration::from_secs(30)
    };
    let (evicted_gpu, remaining_gpu) = SPINE_GPU_BITMAPS.with_borrow_mut(|map| {
        let before = map.len();
        map.retain(|_, e| now.duration_since(e.last_used) < gpu_expiry);
        (before.saturating_sub(map.len()), map.len())
    });

    let mut evicted_assets = 0usize;
    let mut newly_evicted = Vec::new();
    let mut remaining_assets = 0usize;
    let mut remaining_rgba_bytes = 0usize;
    if let Ok(mut map) = registry().lock() {
        let cur_tick = REGISTRY_TICK.load(Ordering::Relaxed);
        // Drop any unconsumed decoded RGBA buffers on assets not used very recently.
        for (lu, asset) in map.values() {
            if aggressive || cur_tick.saturating_sub(*lu) > 24 {
                asset.drop_unconsumed_rgba();
            }
        }
        let target_cap = if aggressive { 32 } else { MAX_REGISTRY_ENTRIES };
        while map.len() > target_cap {
            let Some(oldest_k) = map
                .iter()
                .min_by_key(|(_, (lu, _))| *lu)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest_k);
            newly_evicted.push(oldest_k);
            evicted_assets += 1;
        }
        remaining_assets = map.len();
        for (_, asset) in map.values() {
            remaining_rgba_bytes = remaining_rgba_bytes.saturating_add(asset.rgba_bytes());
        }
    }
    if !newly_evicted.is_empty()
        && let Ok(mut q) = evicted_keys_queue().lock()
    {
        q.extend(newly_evicted);
    }
    crate::aola_telemetry::update_spine_stats(
        remaining_assets as u64,
        remaining_gpu as u64,
        remaining_rgba_bytes as u64,
    );
    crate::aola_local_appearance::evict_idle_rgba(aggressive);
    (evicted_gpu, evicted_assets)
}

fn registry() -> &'static Mutex<HashMap<String, (u64, Arc<SpineAsset>)>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn register_spine(key: String, asset: Arc<SpineAsset>) -> Option<String> {
    let tick = REGISTRY_TICK.fetch_add(1, Ordering::Relaxed);
    let mut evicted = None;
    if let Ok(mut map) = registry().lock() {
        if map.len() >= MAX_REGISTRY_ENTRIES
            && !map.contains_key(&key)
            && let Some(oldest_k) = map
                .iter()
                .min_by_key(|(_, (lu, _))| *lu)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_k);
            evicted = Some(oldest_k);
        }
        map.insert(key, (tick, asset));
    }
    evicted
}

fn effective_registry_key(key: &str) -> String {
    if let Some((family, source)) = key.split_once(':') {
        let target = crate::aola_h5_pet::resolve_pet_mod(source);
        if target != source {
            return format!("{family}:{source}:{target}");
        }
    }
    key.to_owned()
}

pub fn get_spine(key: &str) -> Option<(String, Arc<SpineAsset>)> {
    if let Some(appearance) = crate::aola_local_appearance::visual(key) {
        return Some(appearance);
    }
    let effective_key = effective_registry_key(key);
    let tick = REGISTRY_TICK.fetch_add(1, Ordering::Relaxed);
    let mut map = registry().lock().ok()?;
    let entry = map.get_mut(&effective_key)?;
    entry.0 = tick;
    Some((effective_key, entry.1.clone()))
}

pub(crate) fn draw_bag_poster<'gc>(
    panel: crate::display_object::DisplayObject<'gc>, id: u32,
    context: &mut crate::context::RenderContext<'_, 'gc>,
) -> bool {
    use crate::display_object::TDisplayObject;
    if context.commands.drawing_mask() { return false; }
    let Some((key, image)) = crate::aola_local_appearance::visual(&format!("bagposter:{id}")) else { return false; };
    let Some(inv) = panel.global_to_local_matrix() else { return false; };
    let (w,h) = context.stage.stage_size();
    if w == 0 || h == 0 { return false; }
    let mut transform = context.transform_stack.transform();
    transform.matrix *= inv;
    let bounds = Rectangle {
        x_min: Twips::ZERO, y_min: Twips::ZERO,
        x_max: Twips::from_pixels(w as f64), y_max: Twips::from_pixels(h as f64),
    };
    image.render(&key, panel.as_ptr() as usize, "0", None, bounds, false,
        context.stage.view_matrix(), transform, context.renderer, &mut context.commands)
}

pub(crate) fn is_local_art_child<'gc>(
    child: crate::display_object::DisplayObject<'gc>,
    slot: crate::aola_local_appearance::VisualSlot,
) -> bool {
    use crate::aola_local_appearance::VisualSlot;
    // The backpack portrait container also owns a separate equipment layer.
    slot != VisualSlot::BackpackPortrait || !child.as_movie_clip().and_then(|clip| clip.avm2_class())
        .is_some_and(|class| class.inner_class_definition().name().local_name()
            == ruffle_wstr::WStr::from_units(b"PetDressPanel"))
}

/// Draws into the stock child's bounds. The native load still drives
/// sizing, masks, input and completion callbacks.
pub(crate) fn render_local_bag_child<'gc>(
    child: crate::display_object::DisplayObject<'gc>,
    id: u32,
    slot: crate::aola_local_appearance::VisualSlot,
    context: &mut crate::context::RenderContext<'_, 'gc>,
) -> bool {
    use crate::aola_local_appearance::VisualSlot;
    use crate::display_object::{BoundsMode, TDisplayObject};
    if context.commands.drawing_mask() || !crate::aola_h5_pet::is_mod_enabled() {
        return false;
    }
    let bounds = if let VisualSlot::ListIcon(radius) = slot {
        let r = Twips::new(i32::from(radius));
        Rectangle { x_min: -r, y_min: -r, x_max: r, y_max: r }
    } else {
        child.local_bounds(BoundsMode::Engine)
    };
    if !bounds.is_valid() || bounds.width().get() <= 0 || bounds.height().get() <= 0 {
        return false;
    }
    let family = match slot {
        VisualSlot::BackpackPanel => return false,
        VisualSlot::BackpackPortrait => "petmovie",
        VisualSlot::BackpackIcon | VisualSlot::ListIcon(_) => "bagroundicon",
        VisualSlot::BattleIcon => "roundicon",
    };
    let selected = crate::aola_local_appearance::visual(&format!("{family}:{id}")).or_else(|| {
        if !matches!(slot, VisualSlot::BackpackIcon | VisualSlot::ListIcon(_)) { return None; }
        let key = format!("roundicon:{id}");
        (effective_registry_key(&key) != key).then(|| get_spine(&key)).flatten()
    });
    let Some((resource, visual)) = selected else {
        return false;
    };
    visual.render(
        &resource, child.as_ptr() as usize, "0", None, bounds, false,
        context.stage.view_matrix(), context.transform_stack.transform(), context.renderer, &mut context.commands,
    )
}

/// The Flash peticon library exports large, compact and round vector sprites.
pub(crate) fn render_mod_peticon<'gc>(
    clip: crate::display_object::MovieClip<'gc>,
    context: &mut crate::context::RenderContext<'_, 'gc>,
) -> bool {
    use crate::display_object::{BoundsMode, TDisplayObject};
    if !crate::aola_h5_pet::is_mod_enabled() || context.commands.drawing_mask() {
        return false;
    }
    let movie = clip.movie();
    let movie_url = movie.url();

    // Fast reject: only pet / peticon / petmovie / fightassets SWFs can carry pet portraits.
    if !movie_url.contains("/pet") && !movie_url.contains("/fightassets/") {
        return false;
    }

    let mut render_key = |key: &str| -> bool {
        let effective = effective_registry_key(key);
        if effective == key && crate::aola_local_appearance::visual(key).is_none() {
            return false;
        }
        let Some((resource, visual)) = get_spine(key) else {
            return false;
        };
        visual.render(
            &resource,
            clip.as_ptr() as usize,
            "0",
            None,
            clip.bounds(BoundsMode::Engine),
            false,
            context.stage.view_matrix(),
            context.transform_stack.transform(),
            context.renderer,
            &mut context.commands,
        )
    };

    // 1. Check exported AVM2 MovieClip class name (works for all peticon subdirectories,
    //    old-era vector `peticon{id}_L`, `PetMovie{id}`, and warehouse vector `pet{id}_1_0`/`1_1`).
    if let Some(class) = clip.avm2_class() {
        let qualified = class.inner_class_definition().name().local_name();
        let name = qualified.to_utf8_lossy();

        // 1a. `peticon{id}_{L|F|S|Half}` (e.g. from `/play/peticon/peticon*.swf`,
        //     `/play/peticon/large/peticon*.swf`, `/play/peticon/petfighticon/peticon*.swf`)
        if let Some((source, variant)) = name
            .strip_prefix("peticon")
            .or_else(|| name.strip_prefix("PetIcon"))
            .and_then(|s| s.split_once('_'))
        {
            if !source.is_empty() && source.bytes().all(|b| b.is_ascii_digit()) {
                let family = match variant {
                    "L" | "l" => Some("petmovie"),
                    "F" | "f" => Some("roundicon"),
                    "S" | "s" | "Half" => Some("icon"),
                    _ => None,
                };
                if let Some(family) = family {
                    return render_key(&format!("{family}:{source}"));
                }
            }
        }

        // 1b. `PetMovie{id}` or `PetMovie{id}_*` (vector petmovie symbol, root or child)
        if let Some(rest) = name
            .strip_prefix("PetMovie")
            .or_else(|| name.strip_prefix("petmovie"))
        {
            let digits_end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            let source = &rest[..digits_end];
            if !source.is_empty() {
                return render_key(&format!("petmovie:{source}"));
            }
        }

        // 1c. Old-era vector warehouse/bag portrait loaded from `/play/fightassets/pet{id}.swf`
        //     or `/play/pet/...` (`pet{id}_1_0`, `pet{id}_1_1`, `pet{id}_L`, `pet{id}`) outside battle.
        if !crate::aola_telemetry::is_in_battle()
            && let Some(rest) = name
                .strip_prefix("pet")
                .or_else(|| name.strip_prefix("Pet"))
        {
            let parts: Vec<&str> = rest.split('_').collect();
            if parts.len() == 3
                && !parts[0].is_empty()
                && parts[0].bytes().all(|b| b.is_ascii_digit())
                && matches!(parts[1], "1" | "2")
                && matches!(parts[2], "0" | "1")
            {
                return render_key(&format!("petmovie:{}", parts[0]));
            }
            if !parts[0].is_empty()
                && parts[0].bytes().all(|b| b.is_ascii_digit())
                && (parts.len() == 1 || (parts.len() == 2 && matches!(parts[1], "0" | "1" | "L" | "l")))
            {
                return render_key(&format!("petmovie:{}", parts[0]));
            }
        }
    }

    // 2. Root-clip URL fallback for `/petmovie{id}` or `/peticon/large/.../peticon{id}` SWFs
    //    whose root MovieClip is `MainTimeline` without a custom exported class name.
    if clip.is_root() {
        let url_source = movie_url
            .split_once("/petmovie")
            .map(|(_, r)| r)
            .or_else(|| {
                if movie_url.contains("/large/") || movie_url.contains("/newlarge/") {
                    movie_url.rsplit_once("/peticon").map(|(_, r)| r)
                } else {
                    None
                }
            });
        if let Some(rest) = url_source {
            let digits_end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            let source = &rest[..digits_end];
            if !source.is_empty() && render_key(&format!("petmovie:{source}")) {
                return true;
            }
        }

        // One-time diagnostic if a bound local-appearance pet's root SWF still fell through.
        if let Some(id_str) = movie_url
            .rsplit('/')
            .find_map(|seg| {
                ["petmovie", "peticon", "pet"]
                    .iter()
                    .find_map(|p| seg.strip_prefix(p))
            })
            .map(|r| {
                let end = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
                &r[..end]
            })
            && let Ok(id_num) = id_str.parse::<u32>()
            && crate::aola_local_appearance::is_bound(id_num)
        {
            static SEEN_UNMATCHED: std::sync::LazyLock<
                std::sync::Mutex<std::collections::HashSet<String>>,
            > = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));
            let cls = clip
                .avm2_class()
                .map(|c| c.inner_class_definition().name().local_name().to_utf8_lossy().into_owned())
                .unwrap_or_else(|| "None".to_string());
            let sig = format!("{movie_url}|{cls}");
            if SEEN_UNMATCHED.lock().is_ok_and(|mut s| s.insert(sig)) {
                tracing::info!(
                    target: "aola_battle",
                    pet_id = id_num,
                    url = %movie_url,
                    class = %cls,
                    "bound pet root MovieClip not replaced by render_mod_peticon"
                );
            }
        }
    }

    false
}

pub fn has_spine(key: &str) -> bool {
    registry().lock().ok().is_some_and(|m| m.contains_key(key))
}

pub fn remove_spine(key: &str) {
    if let Ok(mut map) = registry().lock() {
        map.remove(key);
    }
}

/// Identifies H5 Spine candidate URLs from Flash `petmovie` (any `type\d+`) or `fightassets/bitmap`.
/// Returns `(registry_key, base_h5_url, stem_name)`.
pub fn parse_spine_request(url: &str) -> Option<(String, String, String)> {
    if let Some(after) = url
        .strip_prefix("https://aola.100bt.com/play/peticon/movie/type")
        .or_else(|| url.strip_prefix("http://aola.100bt.com/play/peticon/movie/type"))
        && let Some((_, rest)) = after.split_once("/petmovie")
    {
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if end > 0 {
            let id = &rest[..end];
            crate::aola_h5_pet::record_known_pet(id, "");
            let target_id = crate::aola_h5_pet::resolve_pet_mod(id);
            return Some((
                effective_registry_key(&format!("petmovie:{id}")),
                format!("https://aola.100bt.com/h5/peticon/newbreath/petmovie{target_id}"),
                format!("petmovie{target_id}"),
            ));
        }
    }
    if let Some(rest) = url
        .strip_prefix("https://aola.100bt.com/play/fightassets/bitmap/pet")
        .or_else(|| url.strip_prefix("http://aola.100bt.com/play/fightassets/bitmap/pet"))
    {
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if end > 0 {
            let id = &rest[..end];
            crate::aola_h5_pet::record_known_pet(id, "");
            let target_id = crate::aola_h5_pet::resolve_pet_mod(id);
            return Some((
                effective_registry_key(&format!("fight:{id}")),
                format!("https://aola.100bt.com/h5/petfightassets/spine/pet{target_id}"),
                format!("pet{target_id}"),
            ));
        }
    }
    None
}

/// Maps an AVM2 MovieClip/BitmapData class name to `(registry_key, animation_name, align_bottom, frame_idx)`.
pub fn resolve_class_binding(class_name: &str) -> Option<(String, String, bool, Option<u32>)> {
    if let Some((source, variant)) = class_name
        .strip_prefix("peticon")
        .or_else(|| class_name.strip_prefix("PetIcon"))
        .and_then(|s| s.split_once('_'))
        && !source.is_empty()
        && source.bytes().all(|b| b.is_ascii_digit())
    {
        let family = match variant {
            "L" | "l" => Some("petmovie"),
            "F" | "f" => Some("roundicon"),
            "S" | "s" | "Half" => Some("icon"),
            _ => None,
        };
        if let Some(family) = family {
            return Some((format!("{family}:{source}"), "0".to_string(), false, None));
        }
    }
    if let Some(rest) = class_name.strip_prefix("PetMovie") {
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if end > 0 && rest[end..].starts_with('_') {
            let id = &rest[..end];
            return Some((format!("petmovie:{id}"), "0".to_string(), false, None));
        }
    }
    if let Some(rest) = class_name.strip_prefix("pet") {
        let parts: Vec<&str> = rest.split('_').collect();
        if parts.len() >= 3
            && !parts[0].is_empty()
            && parts[0].chars().all(|c| c.is_ascii_digit())
            && parts[1].chars().all(|c| c.is_ascii_digit())
            && parts[2].chars().all(|c| c.is_ascii_digit())
        {
            let frame_idx = parts.get(3).and_then(|s| s.parse::<u32>().ok());
            return Some((
                format!("fight:{}", parts[0]),
                format!("{}_{}", parts[1], parts[2]),
                true,
                frame_idx,
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visual_mod_builds_static_and_round_portraits() {
        let image = image::RgbaImage::from_pixel(64, 96, image::Rgba([210, 130, 55, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        let portrait = SpineAsset::from_static_portrait(png.clone()).unwrap();
        let round = SpineAsset::from_round_portrait(&png).unwrap();
        assert_eq!(portrait.pages.len(), 1);
        assert_eq!(round.pages.len(), 1);
        assert_eq!(portrait.setup_bounds.2 - portrait.setup_bounds.0, 64.0);
        assert_eq!(portrait.setup_bounds.3 - portrait.setup_bounds.1, 96.0);
        if let Some(path) = std::env::var_os("AOLA_TEST_PORTRAIT") {
            let official = std::fs::read(path).unwrap();
            assert!(SpineAsset::from_static_portrait(official.clone()).is_some());
            assert!(SpineAsset::from_round_portrait(&official).is_some());
        }
    }

    #[test]
    fn parses_spine_urls_and_class_bindings() {
        assert_eq!(
            parse_spine_request(
                "https://aola.100bt.com/play/peticon/movie/type0/petmovie5119/petmovie5119_0~1210.swf"
            ),
            Some((
                "petmovie:5119".to_string(),
                "https://aola.100bt.com/h5/peticon/newbreath/petmovie5119".to_string(),
                "petmovie5119".to_string(),
            ))
        );
        assert_eq!(
            parse_spine_request(
                "https://aola.100bt.com/play/peticon/movie/type1/petmovie4734/petmovie4734_0~1210.swf"
            ),
            Some((
                "petmovie:4734".to_string(),
                "https://aola.100bt.com/h5/peticon/newbreath/petmovie4734".to_string(),
                "petmovie4734".to_string(),
            ))
        );
        assert_eq!(
            parse_spine_request(
                "https://aola.100bt.com/play/fightassets/bitmap/pet5681_2~20210513.swf"
            ),
            Some((
                "fight:5681".to_string(),
                "https://aola.100bt.com/h5/petfightassets/spine/pet5681".to_string(),
                "pet5681".to_string(),
            ))
        );
        assert_eq!(
            resolve_class_binding("PetMovie5119_0"),
            Some(("petmovie:5119".to_string(), "0".to_string(), false, None))
        );
        assert_eq!(
            resolve_class_binding("pet5681_2_1_1"),
            Some(("fight:5681".to_string(), "2_1".to_string(), true, Some(1)))
        );
    }

    #[test]
    fn parses_atlas_header_and_regions() {
        let atlas = "\npetmovie4512.png\nsize: 1024,512\nformat: RGBA8888\nbody\n  rotate: false\n  xy: 10, 20\n  size: 100, 200\n  orig: 100, 200\n  offset: 0, 0\n\npetmovie45122.png\nsize: 512,512\nwing\n  rotate: true\n  xy: 0, 0\n  size: 64, 128\n";
        assert_eq!(
            parse_atlas_page_filenames(atlas),
            vec!["petmovie4512.png".to_string(), "petmovie45122.png".to_string()]
        );
        let regions = parse_atlas(atlas, &[(1024, 512), (512, 512)]);
        let r1 = regions.get("body").expect("body");
        assert_eq!(r1.page, 0);
        let r2 = regions.get("wing").expect("wing");
        assert_eq!(r2.page, 1);
        assert!(r2.rotate);
    }
}
