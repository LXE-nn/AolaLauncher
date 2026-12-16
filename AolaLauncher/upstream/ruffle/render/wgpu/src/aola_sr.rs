//! In-process pure-f32 wgpu Render-Pass 2x super-resolution for small static Flash icons.
//!
//! Runs directly on Ruffle's own `wgpu::Device` & `wgpu::Queue` inside `register_bitmap`
//! using a standard fullscreen-triangle fragment pass (`RENDER_ATTACHMENT`, requires zero
//! compute storage textures so it works under Ruffle's downlevel wgpu limits on every GPU).
//! Produces a 2x HD `wgpu::Texture` baked once at upload time using:
//! 1. Alpha-safe Catmull-Rom bicubic reconstruction
//! 2. 3x3 source neighborhood Anime4K-style dark-line tightening + clamped RCAS micro-contrast

use crate::BitmapBinds;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

const MIN_DIM: u32 = 24;
const MAX_DIM: u32 = 128;

static AI_SR_ENABLED: AtomicBool = AtomicBool::new(true);
static IN_BATTLE: AtomicBool = AtomicBool::new(false);

pub fn is_enabled() -> bool {
    if std::env::var_os("AOLA_NO_AI_SR").is_some_and(|v| v == "1") {
        return false;
    }
    AI_SR_ENABLED.load(Ordering::Relaxed)
}

pub fn set_enabled(enabled: bool) {
    AI_SR_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn set_in_battle(in_battle: bool) {
    IN_BATTLE.store(in_battle, Ordering::Relaxed);
}

#[inline]
pub fn is_in_battle() -> bool {
    IN_BATTLE.load(Ordering::Relaxed)
}

pub fn is_eligible(width: u32, height: u32) -> bool {
    width >= MIN_DIM && height >= MIN_DIM && width <= MAX_DIM && height <= MAX_DIM
}

const SR_RENDER_WGSL: &str = r#"
@group(0) @binding(0) var src_tex: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vi & 2u) * 2.0 - 1.0;
    return vec4<f32>(x, -y, 0.0, 1.0);
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.299, 0.587, 0.114));
}

fn unpremul(c: vec4<f32>) -> vec3<f32> {
    return select(vec3<f32>(0.0), clamp(c.rgb / max(c.a, 1.0e-4), vec3<f32>(0.0), vec3<f32>(1.0)), c.a > 1.0e-4);
}

fn cr_weights(t: f32) -> vec4<f32> {
    let t2 = t * t;
    let t3 = t2 * t;
    return vec4<f32>(
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    );
}

fn load_clamped(p: vec2<i32>, max_c: vec2<i32>) -> vec4<f32> {
    return textureLoad(src_tex, clamp(p, vec2<i32>(0), max_c), 0);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let src_dims_i = vec2<i32>(textureDimensions(src_tex));
    let max_c = src_dims_i - vec2<i32>(1);
    let src_dims = vec2<f32>(src_dims_i);
    let dst_dims = src_dims * 2.0;

    let uv = pos.xy / dst_dims;
    let sp = uv * src_dims - vec2<f32>(0.5);
    let base = vec2<i32>(floor(sp));
    let f = fract(sp);

    let wx = cr_weights(f.x);
    let wy = cr_weights(f.y);

    var accum = vec4<f32>(0.0);
    var darkest = vec4<f32>(1.0);
    var brightest = vec4<f32>(0.0);

    for (var y = 0; y < 4; y++) {
        let cy = clamp(base.y + y - 1, 0, max_c.y);
        var row = vec4<f32>(0.0);
        for (var x = 0; x < 4; x++) {
            let cx = clamp(base.x + x - 1, 0, max_c.x);
            let s = textureLoad(src_tex, vec2<i32>(cx, cy), 0);
            row += s * wx[x];
            if (x >= 1 && x <= 2 && y >= 1 && y <= 2) {
                darkest = min(darkest, s);
                brightest = max(brightest, s);
            }
        }
        accum += row * wy[y];
    }

    let clamped = clamp(accum, darkest, brightest);
    let a = clamp(clamped.a, 0.0, 1.0);
    if (a <= 1.0e-4) {
        return vec4<f32>(0.0);
    }

    let bicubic_rgb = clamp(clamped.rgb / a, vec3<f32>(0.0), vec3<f32>(1.0));

    let c_pos = clamp(vec2<i32>(round(sp)), vec2<i32>(0), max_c);
    let s_n = load_clamped(c_pos + vec2<i32>(0, -1), max_c);
    let s_s = load_clamped(c_pos + vec2<i32>(0, 1), max_c);
    let s_w = load_clamped(c_pos + vec2<i32>(-1, 0), max_c);
    let s_e = load_clamped(c_pos + vec2<i32>(1, 0), max_c);

    let w_sum = s_n.a + s_s.a + s_w.a + s_e.a;
    if (w_sum <= 0.25) {
        return vec4<f32>(bicubic_rgb * a, a);
    }

    let n_rgb = unpremul(s_n);
    let s_rgb = unpremul(s_s);
    let w_rgb = unpremul(s_w);
    let e_rgb = unpremul(s_e);
    let avg4 = (n_rgb * s_n.a + s_rgb * s_s.a + w_rgb * s_w.a + e_rgb * s_e.a) / w_sum;

    var mn = bicubic_rgb;
    var mx = bicubic_rgb;
    if (s_n.a > 0.2) { mn = min(mn, n_rgb); mx = max(mx, n_rgb); }
    if (s_s.a > 0.2) { mn = min(mn, s_rgb); mx = max(mx, s_rgb); }
    if (s_w.a > 0.2) { mn = min(mn, w_rgb); mx = max(mx, w_rgb); }
    if (s_e.a > 0.2) { mn = min(mn, e_rgb); mx = max(mx, e_rgb); }

    let local_range = mx - mn;
    let edge_gate = smoothstep(0.03, 0.14, luma(local_range));

    let detail = bicubic_rgb - avg4;
    let dark_boost = select(0.0, 0.28, luma(bicubic_rgb) < luma(avg4));
    let gain = (0.65 + dark_boost) * edge_gate;
    let out_rgb = clamp(
        bicubic_rgb + detail * gain,
        max(vec3<f32>(0.0), mn - local_range * 0.08),
        min(vec3<f32>(1.0), mx + local_range * 0.08),
    );

    return vec4<f32>(out_rgb * a, a);
}
"#;

struct SrRenderPipeline {
    bind_group_layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

static PIPELINE: OnceLock<SrRenderPipeline> = OnceLock::new();

fn get_pipeline(device: &wgpu::Device) -> &'static SrRenderPipeline {
    PIPELINE.get_or_init(|| {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Aola In-Process SR 2x Render Shader"),
            source: wgpu::ShaderSource::Wgsl(SR_RENDER_WGSL.into()),
        });
        let bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Aola SR 2x BindGroupLayout"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                }],
            });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Aola SR 2x PipelineLayout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Aola SR 2x RenderPipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        SrRenderPipeline {
            bind_group_layout,
            pipeline,
        }
    })
}

/// Runs an in-process pure-f32 wgpu Render Pass to bake a 2x HD texture on the GPU.
/// Requires zero storage textures, zero subprocesses, zero CPU readback.
pub(crate) fn try_upscale_2x(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    src_texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Option<wgpu::Texture> {
    if !is_enabled() || !is_eligible(width, height) {
        return None;
    }
    let dst_w = width * 2;
    let dst_h = height * 2;
    let dst_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Aola SR 2x Bitmap"),
        size: wgpu::Extent3d {
            width: dst_w,
            height: dst_h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
    });

    let pipe = get_pipeline(device);
    let src_view = src_texture.create_view(&Default::default());
    let dst_view = dst_texture.create_view(&Default::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Aola SR 2x BindGroup"),
        layout: &pipe.bind_group_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&src_view),
        }],
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("Aola SR 2x Render Encoder"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Aola SR 2x Render Pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &dst_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipe.pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
    queue.submit([encoder.finish()]);
    Some(dst_texture)
}

#[derive(Debug)]
pub(crate) struct SrTexture {
    _texture: wgpu::Texture,
    pub(crate) view: wgpu::TextureView,
    pub(crate) repeating_linear: std::cell::OnceCell<BitmapBinds>,
    pub(crate) repeating_nearest: std::cell::OnceCell<BitmapBinds>,
    pub(crate) clamped_linear: std::cell::OnceCell<BitmapBinds>,
    pub(crate) clamped_nearest: std::cell::OnceCell<BitmapBinds>,
}

impl SrTexture {
    pub(crate) fn new(texture: wgpu::Texture) -> Self {
        let view = texture.create_view(&Default::default());
        Self {
            _texture: texture,
            view,
            repeating_linear: Default::default(),
            repeating_nearest: Default::default(),
            clamped_linear: Default::default(),
            clamped_nearest: Default::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eligibility_matches_small_static_icons() {
        assert!(!is_eligible(16, 16));
        assert!(is_eligible(32, 32));
        assert!(is_eligible(60, 60));
        assert!(is_eligible(128, 128));
        assert!(!is_eligible(256, 256));
        assert!(!is_eligible(960, 560));
    }
}
