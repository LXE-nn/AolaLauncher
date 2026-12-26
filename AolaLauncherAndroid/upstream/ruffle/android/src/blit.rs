//! Zero-allocation direct GPU blit pipeline for Android gameplay frames.
//!
//! Renders Ruffle's `TextureTarget` directly to the swapchain with:
//! - exact letterbox framing & content-anchored pinch-zoom UV cropping
//! - exact sRGB color fidelity
//! - GPU-rendered virtual mouse pointer (customizable size, color, opacity)
//! - subtle 180ms tap feedback ring (blit-only, never re-runs Ruffle!)
//! - zero-copy GPU Magnifier Loupe sampling directly from the game texture (circle or rounded rect,
//!   high-contrast rim, center crosshair, auto edge/finger avoidance, zero CPU readback!)

use bytemuck::{Pod, Zeroable};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorVisual {
    pub uv: [f32; 2],
    pub scale: f32,
    pub alpha: f32,
    pub rgb: [f32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoupeVisual {
    pub target_uv: [f32; 2],
    pub finger_px: [f32; 2],
    pub zoom: f32,
    pub size_px: f32,
    pub circle: bool,
    pub observe_only: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, PartialEq)]
struct BlitUniforms {
    /// Target movie rectangle in normalized screen UV [left, top, width, height] in [0..1].
    dst_rect: [f32; 4],
    /// Source texture UV crop [u_min, v_min, u_max, v_max] for pinch-zoom & pan.
    src_uv: [f32; 4],
    /// x = is_srgb, y = movie_aspect (draw_w/draw_h), z = cursor_scale (0 = hidden), w = tap_alpha
    flags: [f32; 4],
    /// xy = cursor UV in movie [0..1], zw = tap UV in movie [0..1]
    pointer: [f32; 4],
    /// rgb = cursor color, a = cursor alpha
    cursor_rgba: [f32; 4],
    /// xy = loupe center in screen UV [0..1], z = loupe radius in screen-height units (0 = off), w = screen_aspect
    loupe_geom: [f32; 4],
    /// xy = loupe target movie UV [0..1], z = loupe zoom (1.5..3.0), w = shape_flags (>0 circle, <0 rrect; |w|>=2 observe)
    loupe_sample: [f32; 4],
}

const BLIT_WGSL: &str = r#"
struct Uniforms {
    dst_rect: vec4<f32>,
    src_uv: vec4<f32>,
    flags: vec4<f32>,
    pointer: vec4<f32>,
    cursor_rgba: vec4<f32>,
    loupe_geom: vec4<f32>,
    loupe_sample: vec4<f32>,
};

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;
@group(0) @binding(2) var<uniform> u: Uniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) screen_uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    let x = f32(i32(idx & 1u) * 2);
    let y = f32(i32((idx >> 1u) & 1u) * 2);
    var out: VsOut;
    out.screen_uv = vec2<f32>(x, y);
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    return out;
}

fn linear_from_srgb(srgb: vec3<f32>) -> vec3<f32> {
    let cutoff = srgb < vec3<f32>(0.04045);
    let lower = srgb / vec3<f32>(12.92);
    let higher = pow((srgb + vec3<f32>(0.055)) / vec3<f32>(1.055), vec3<f32>(2.4));
    return select(higher, lower, cutoff);
}

// Signed distance to classic arrow pointer whose tip is at (0, 0), scaled by `scale`.
fn arrow_cursor_color(delta: vec2<f32>, scale: f32, rgb: vec3<f32>, alpha: f32) -> vec4<f32> {
    let d = delta / max(scale, 0.4);
    let x = d.x;
    let y = d.y;
    if (x < -0.006 || x > 0.036 || y < -0.006 || y > 0.048) {
        return vec4<f32>(0.0);
    }
    let in_outer = (x >= -0.0022) && (y >= -0.0022) && (y <= 0.041)
        && (x <= y * 0.78 + 0.0032)
        && ((y <= 0.0315) || (x <= (0.041 - y) * 1.15 + 0.002));
    let in_inner = (x >= 0.0012) && (y >= 0.0032) && (y <= 0.0355)
        && (x <= y * 0.72 - 0.0006)
        && ((y <= 0.0275) || (x <= (0.036 - y) * 1.08));
    if (in_inner) {
        return vec4<f32>(rgb, alpha);
    }
    if (in_outer) {
        return vec4<f32>(0.06, 0.09, 0.16, alpha);
    }
    return vec4<f32>(0.0);
}

// Signed distance for a rounded box centered at origin with half-extents b and corner radius r.
fn sd_rounded_box(p: vec2<f32>, b: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - b + vec2<f32>(r, r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let rel = (in.screen_uv - u.dst_rect.xy) / max(u.dst_rect.zw, vec2<f32>(1e-5, 1e-5));
    var color_srgb = vec3<f32>(0.0, 0.0, 0.0);
    let inside_movie = (rel.x >= 0.0 && rel.y >= 0.0 && rel.x <= 1.0 && rel.y <= 1.0);
    if (inside_movie) {
        let tex_uv = mix(u.src_uv.xy, u.src_uv.zw, rel);
        color_srgb = textureSample(src_tex, src_sampler, tex_uv).rgb;

        let aspect = max(u.flags.y, 0.5);
        let uv_span = max(u.src_uv.zw - u.src_uv.xy, vec2<f32>(1e-4, 1e-4));

        // Subtle tap feedback ring
        let tap_alpha = u.flags.w;
        if (tap_alpha > 0.01) {
            let tap_rel = (u.pointer.zw - u.src_uv.xy) / uv_span;
            let d = (rel - tap_rel) * vec2<f32>(aspect, 1.0);
            let r = length(d);
            let ring_r = 0.012 + (1.0 - tap_alpha) * 0.024;
            let ring = smoothstep(0.0045, 0.001, abs(r - ring_r)) * tap_alpha * 0.72;
            color_srgb = mix(color_srgb, vec3<f32>(0.55, 0.85, 1.0), ring);
        }

        // Virtual cursor arrow overlay (zero CPU overhead)
        if (u.flags.z > 0.05) {
            let cur_rel = (u.pointer.xy - u.src_uv.xy) / uv_span;
            let delta = (rel - cur_rel) * vec2<f32>(aspect, 1.0);
            let c = arrow_cursor_color(delta, u.flags.z, u.cursor_rgba.rgb, u.cursor_rgba.a);
            if (c.a > 0.01) {
                color_srgb = mix(color_srgb, c.rgb, c.a);
            }
        }
    }

    // Zero-copy GPU Magnifier Loupe (samples directly from existing game texture!)
    let loupe_r = u.loupe_geom.z;
    if (loupe_r > 0.005) {
        let scr_aspect = max(u.loupe_geom.w, 0.5);
        let dp = (in.screen_uv - u.loupe_geom.xy) * vec2<f32>(scr_aspect, 1.0);
        let is_circle = u.loupe_sample.w >= 0.0;
        let is_observe = abs(u.loupe_sample.w) >= 1.5;
        var sd = 0.0;
        if (is_circle) {
            sd = length(dp) - loupe_r;
        } else {
            sd = sd_rounded_box(dp, vec2<f32>(loupe_r * 1.15, loupe_r * 0.92), loupe_r * 0.22);
        }

        if (sd <= 0.008) {
            let uv_span = max(u.src_uv.zw - u.src_uv.xy, vec2<f32>(1e-4, 1e-4));
            let zoom = max(u.loupe_sample.z, 1.2);
            // Convert loupe offset back into movie texture UV delta scaled by 1/zoom
            let movie_uv_per_scr_h = vec2<f32>(
                uv_span.x / max(u.dst_rect.z * scr_aspect, 1e-4),
                uv_span.y / max(u.dst_rect.w, 1e-4),
            );
            let sample_uv = clamp(
                u.loupe_sample.xy + (dp * movie_uv_per_scr_h) / zoom,
                vec2<f32>(0.0),
                vec2<f32>(1.0),
            );
            var mag_col = textureSample(src_tex, src_sampler, sample_uv).rgb;

            // High-contrast center crosshair
            let cross_arm = loupe_r * 0.22;
            let cross_thick = 0.0022;
            let on_h = abs(dp.y) < cross_thick && abs(dp.x) < cross_arm && abs(dp.x) > 0.003;
            let on_v = abs(dp.x) < cross_thick && abs(dp.y) < cross_arm && abs(dp.y) > 0.003;
            let on_dot = length(dp) < 0.0032;
            let cross_col = select(vec3<f32>(0.25, 0.88, 1.0), vec3<f32>(1.0, 0.84, 0.25), is_observe);
            if (on_h || on_v || on_dot) {
                mag_col = mix(mag_col, cross_col, 0.92);
            }

            // Crisp dual-tone high-contrast border
            if (sd > -0.0055 && sd <= 0.001) {
                let rim_col = select(vec3<f32>(0.95, 0.98, 1.0), vec3<f32>(1.0, 0.85, 0.30), is_observe);
                color_srgb = rim_col;
            } else if (sd > 0.001) {
                let shadow = smoothstep(0.008, 0.001, sd) * 0.65;
                color_srgb = mix(color_srgb, vec3<f32>(0.04, 0.06, 0.10), shadow);
            } else {
                color_srgb = mag_col;
            }
        }
    }

    if (u.flags.x > 0.5) {
        return vec4<f32>(linear_from_srgb(color_srgb), 1.0);
    }
    return vec4<f32>(color_srgb, 1.0);
}
"#;

pub struct DirectBlitPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buffer: wgpu::Buffer,
    last_uniforms: Option<BlitUniforms>,
    cached_bind_group: Option<(u64, wgpu::BindGroup)>,
    is_srgb_target: bool,
}

impl DirectBlitPipeline {
    pub fn new(device: &wgpu::Device, surface_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("xingqi-android-blit-shader"),
            source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("xingqi-android-blit-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("xingqi-android-blit-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("xingqi-android-blit-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("xingqi-android-blit-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("xingqi-android-blit-uniform"),
            size: std::mem::size_of::<BlitUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            pipeline,
            bind_group_layout,
            sampler,
            uniform_buffer,
            last_uniforms: None,
            cached_bind_group: None,
            is_srgb_target: surface_format.is_srgb(),
        }
    }

    pub fn sync_source_texture(
        &mut self,
        device: &wgpu::Device,
        generation: u64,
        view: &wgpu::TextureView,
    ) {
        if self
            .cached_bind_group
            .as_ref()
            .is_some_and(|(cached_gen, _)| *cached_gen == generation)
        {
            return;
        }
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("xingqi-android-blit-bg"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.uniform_buffer.as_entire_binding(),
                },
            ],
        });
        self.cached_bind_group = Some((generation, bg));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        surf_size: (u32, u32),
        movie_rect_px: [f32; 4],
        src_uv: [f32; 4],
        cursor: Option<CursorVisual>,
        tap_ring: Option<([f32; 2], f32)>,
        loupe: Option<LoupeVisual>,
    ) -> bool {
        let Some((_, ref bg)) = self.cached_bind_group else {
            return false;
        };
        let sw = (surf_size.0.max(1)) as f32;
        let sh = (surf_size.1.max(1)) as f32;
        let scr_aspect = sw / sh;
        let aspect = movie_rect_px[2] / movie_rect_px[3].max(1.0);

        let (cur_u, cur_v, cur_scale, cur_rgba) = match cursor {
            Some(c) => (
                c.uv[0],
                c.uv[1],
                c.scale.clamp(0.5, 2.2),
                [c.rgb[0], c.rgb[1], c.rgb[2], c.alpha.clamp(0.2, 1.0)],
            ),
            None => (0.5, 0.5, 0.0, [1.0, 1.0, 1.0, 0.0]),
        };
        let (tap_u, tap_v, tap_alpha) = match tap_ring {
            Some(([u, v], a)) => (u, v, a.clamp(0.0, 1.0)),
            None => (0.5, 0.5, 0.0),
        };

        // Auto-place GPU magnifier above finger (or shifted aside if near top edge) and clamp inside screen.
        let (loupe_geom, loupe_sample) = match loupe {
            Some(l) => {
                let r_px = (l.size_px * 0.5).clamp(40.0, sh * 0.34);
                let margin = r_px + 14.0;
                let mut cx = l.finger_px[0];
                let mut cy = l.finger_px[1] - r_px * 1.48;
                if cy < margin {
                    // Near top edge: shift beside finger (away from screen edge) so finger never blocks it.
                    cy = (l.finger_px[1] + r_px * 0.35).clamp(margin, (sh - margin).max(margin));
                    cx = if l.finger_px[0] > sw * 0.5 {
                        l.finger_px[0] - r_px * 1.65
                    } else {
                        l.finger_px[0] + r_px * 1.65
                    };
                }
                cx = cx.clamp(margin, (sw - margin).max(margin));
                cy = cy.clamp(margin, (sh - margin).max(margin));
                let shape_code = match (l.circle, l.observe_only) {
                    (true, false) => 1.0,
                    (true, true) => 2.0,
                    (false, false) => -1.0,
                    (false, true) => -2.0,
                };
                (
                    [cx / sw, cy / sh, r_px / sh, scr_aspect],
                    [l.target_uv[0], l.target_uv[1], l.zoom.clamp(1.5, 3.0), shape_code],
                )
            }
            None => ([0.5, 0.5, 0.0, scr_aspect], [0.5, 0.5, 2.0, 1.0]),
        };

        let uniforms = BlitUniforms {
            dst_rect: [
                movie_rect_px[0] / sw,
                movie_rect_px[1] / sh,
                movie_rect_px[2] / sw,
                movie_rect_px[3] / sh,
            ],
            src_uv,
            flags: [
                if self.is_srgb_target { 1.0 } else { 0.0 },
                aspect,
                cur_scale,
                tap_alpha,
            ],
            pointer: [cur_u, cur_v, tap_u, tap_v],
            cursor_rgba: cur_rgba,
            loupe_geom,
            loupe_sample,
        };
        if self.last_uniforms != Some(uniforms) {
            queue.write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
            self.last_uniforms = Some(uniforms);
        }

        let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("xingqi-android-direct-blit"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        rpass.set_pipeline(&self.pipeline);
        rpass.set_bind_group(0, bg, &[]);
        rpass.draw(0..3, 0..1);
        true
    }
}
