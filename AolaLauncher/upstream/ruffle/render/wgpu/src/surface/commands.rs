use crate::backend::RenderTargetMode;
use crate::blend::BlendType;
use crate::blend::TrivialBlend;
use crate::buffer_pool::TexturePool;
use crate::mesh::{DrawType, Mesh, as_mesh};
use crate::surface::Surface;
use crate::surface::buffers::{ChunkBufferBuilder, ChunkBuffers, DrawOffsets, DrawVertices};
use crate::surface::chunk::{Chunk, ChunkBlendMode, DrawCommand};
use crate::surface::mask::{MaskMode, MaskState};
use crate::surface::target::{CommandTarget, PoolOrArcTexture};
use crate::{Descriptors, PosUvVertex, as_texture};
use ruffle_render::backend::ShapeHandle;
use ruffle_render::bitmap::{BitmapHandle, PixelRegion, PixelSnapping};
use ruffle_render::commands::{Command, CommandHandler, CommandList, RenderBlendMode};
use ruffle_render::lines::{emulate_line, emulate_line_rect};
use ruffle_render::matrix::Matrix;
use ruffle_render::quality::StageQuality;
use ruffle_render::transform::Transform;
use std::mem;
use swf::{BlendMode, Color, ColorTransform, Twips};
use wgpu::Backend;
use wgpu::util::DeviceExt;
use wgpu_profiler::Scope;

#[derive(Copy, Clone)]
pub enum LayerRef<'a> {
    None,
    Current,
    Parent(&'a CommandTarget),
}

/// Replaces every blend with a RenderBitmap, with the subcommands rendered out to a temporary texture
/// Every complex blend will be its own item, but every other draw will be chunked together
#[expect(clippy::too_many_arguments)]
pub fn chunk_blends<'encoder, 'global: 'encoder>(
    commands: CommandList,
    descriptors: &'encoder Descriptors,
    staging_belt: &'encoder mut wgpu::util::StagingBelt,
    chunk_buffers: &'encoder mut ChunkBuffers,
    draw_encoder: &'encoder mut Scope<'global, wgpu::CommandEncoder>,
    meshes: &'encoder Vec<Mesh>,
    quality: StageQuality,
    width: u32,
    height: u32,
    nearest_layer: LayerRef,
    texture_pool: &'encoder mut TexturePool,
) -> Vec<Chunk> {
    WgpuCommandHandler::new(
        descriptors,
        staging_belt,
        chunk_buffers,
        draw_encoder,
        meshes,
        quality,
        width,
        height,
        nearest_layer,
        texture_pool,
    )
    .chunk_blends(commands)
}

struct WgpuCommandHandler<'encoder, 'global: 'encoder> {
    descriptors: &'encoder Descriptors,
    quality: StageQuality,
    width: u32,
    height: u32,
    nearest_layer: LayerRef<'encoder>,
    meshes: &'encoder Vec<Mesh>,
    staging_belt: &'encoder mut wgpu::util::StagingBelt,
    chunk_buffers: &'encoder mut ChunkBuffers,
    draw_encoder: &'encoder mut Scope<'global, wgpu::CommandEncoder>,
    texture_pool: &'encoder mut TexturePool,
    emulate_lines: bool,

    result: Vec<Chunk>,
    current: Vec<DrawCommand>,
    chunk_buffer_builder: ChunkBufferBuilder,
    needs_stencil: bool,
    mask_state: MaskState,
}

impl<'encoder, 'global: 'encoder> WgpuCommandHandler<'encoder, 'global> {
    #[expect(clippy::too_many_arguments)]
    fn new(
        descriptors: &'encoder Descriptors,
        staging_belt: &'encoder mut wgpu::util::StagingBelt,
        chunk_buffers: &'encoder mut ChunkBuffers,
        draw_encoder: &'encoder mut Scope<'global, wgpu::CommandEncoder>,
        meshes: &'encoder Vec<Mesh>,
        quality: StageQuality,
        width: u32,
        height: u32,
        nearest_layer: LayerRef<'encoder>,
        texture_pool: &'encoder mut TexturePool,
    ) -> Self {
        let chunk_buffer_builder = ChunkBufferBuilder::new(chunk_buffers, &descriptors.limits);

        // DirectX does support drawing lines, but it's very inconsistent.
        // With MSAA, lines have 1.4px thickness, which makes them too thick.
        // Without MSAA, lines have 1px thickness, but their placement is sometimes off.
        let emulate_lines = descriptors.backend == Backend::Dx12;

        Self {
            descriptors,
            quality,
            width,
            height,
            nearest_layer,
            meshes,
            staging_belt,
            chunk_buffers,
            draw_encoder,
            texture_pool,
            emulate_lines,

            result: vec![],
            current: vec![],
            chunk_buffer_builder,
            needs_stencil: false,
            mask_state: MaskState::empty(),
        }
    }

    /// Replaces every blend with a RenderBitmap, with the subcommands rendered out to a temporary texture
    /// Every complex blend will be its own item, but every other draw will be chunked together
    fn chunk_blends(&mut self, commands: CommandList) -> Vec<Chunk> {
        commands.execute(self);

        let current = mem::take(&mut self.current);
        let mut result = mem::take(&mut self.result);
        let needs_stencil = mem::take(&mut self.needs_stencil);
        let chunk_buffer_builder = mem::replace(
            &mut self.chunk_buffer_builder,
            ChunkBufferBuilder::new(self.chunk_buffers, &self.descriptors.limits),
        );

        if !current.is_empty() {
            result.push(Chunk::Draw {
                chunk: current,
                needs_stencil,
                chunk_buffer_builder,
            });
        }

        result
    }

    fn push_command(&mut self, command: DrawCommand) {
        if let Some(existing) = self.current.last_mut()
            && existing.try_merge(&command)
        {
            return;
        }
        self.current.push(command);
    }

    fn add_to_current(
        &mut self,
        transform: &Transform,
        instance: &mut Option<u32>,
        vertices: DrawVertices,
        command_builder: impl FnOnce(DrawOffsets) -> DrawCommand,
    ) {
        let result = match *instance {
            Some(existing) => Ok(existing),
            None => self.chunk_buffer_builder.add_transform(transform),
        };
        let result = match result {
            Ok(new_instance) => {
                *instance = Some(new_instance);
                self.chunk_buffer_builder
                    .add_draw(&self.descriptors.quad, new_instance, vertices)
            }
            Err(e) => Err((e, vertices)),
        };

        match result {
            Ok(offsets) => {
                self.push_command(command_builder(offsets));
            }
            Err((_, vertices)) => {
                self.result.push(Chunk::Draw {
                    chunk: mem::take(&mut self.current),
                    needs_stencil: self.needs_stencil,
                    chunk_buffer_builder: mem::replace(
                        &mut self.chunk_buffer_builder,
                        ChunkBufferBuilder::new(self.chunk_buffers, &self.descriptors.limits),
                    ),
                });
                // The transform may already have been written to the old builder, but it's not valid
                // in the new one - so we must write it again.
                let new_instance = self
                    .chunk_buffer_builder
                    .add_transform(transform)
                    .expect("Buffer must be able to fit a new transform, it was just emptied");
                *instance = Some(new_instance);
                let offsets = self
                    .chunk_buffer_builder
                    .add_draw(&self.descriptors.quad, new_instance, vertices)
                    .expect("Buffer must be able to fit a new thing, it was just emptied");
                self.push_command(command_builder(offsets));
            }
        }
    }
}

#[derive(Copy, Clone, Debug)]
struct PixelBounds {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

impl PixelBounds {
    fn union(&mut self, other: Self) {
        self.min_x = self.min_x.min(other.min_x);
        self.min_y = self.min_y.min(other.min_y);
        self.max_x = self.max_x.max(other.max_x);
        self.max_y = self.max_y.max(other.max_y);
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let min_x = self.min_x.max(other.min_x);
        let min_y = self.min_y.max(other.min_y);
        let max_x = self.max_x.min(other.max_x);
        let max_y = self.max_y.min(other.max_y);
        if min_x < max_x && min_y < max_y {
            Some(Self {
                min_x,
                min_y,
                max_x,
                max_y,
            })
        } else {
            None
        }
    }

    fn from_transformed_rect(
        matrix: &Matrix,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        pad: f32,
    ) -> Option<Self> {
        let tx = matrix.tx.to_pixels() as f32;
        let ty = matrix.ty.to_pixels() as f32;
        let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)];
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for (x, y) in corners {
            let px = matrix.a * x + matrix.c * y + tx;
            let py = matrix.b * x + matrix.d * y + ty;
            if !px.is_finite() || !py.is_finite() {
                return None;
            }
            min_x = min_x.min(px);
            min_y = min_y.min(py);
            max_x = max_x.max(px);
            max_y = max_y.max(py);
        }
        Some(Self {
            min_x: min_x - pad,
            min_y: min_y - pad,
            max_x: max_x + pad,
            max_y: max_y + pad,
        })
    }

    fn clamp_to_viewport(self, width: u32, height: u32) -> (u32, u32, u32, u32) {
        let x0 = (self.min_x.floor() as i64).clamp(0, i64::from(width)) as u32;
        let y0 = (self.min_y.floor() as i64).clamp(0, i64::from(height)) as u32;
        let x1 = (self.max_x.ceil() as i64).clamp(0, i64::from(width)) as u32;
        let y1 = (self.max_y.ceil() as i64).clamp(0, i64::from(height)) as u32;
        (x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
    }
}

#[derive(Copy, Clone, Debug)]
enum BoundsEstimate {
    Empty,
    Bounded(PixelBounds),
    Unbounded,
}

impl BoundsEstimate {
    fn merge_union(&mut self, next: Self) {
        match (*self, next) {
            (_, BoundsEstimate::Empty) => {}
            (BoundsEstimate::Empty, other) => *self = other,
            (BoundsEstimate::Unbounded, _) | (_, BoundsEstimate::Unbounded) => {
                *self = BoundsEstimate::Unbounded;
            }
            (BoundsEstimate::Bounded(mut a), BoundsEstimate::Bounded(b)) => {
                a.union(b);
                *self = BoundsEstimate::Bounded(a);
            }
        }
    }
}

fn offscreen_sample_count(quality: StageQuality) -> u32 {
    static OFFSCREEN_MSAA: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var_os("AOLA_OFFSCREEN_MSAA").is_some_and(|value| value == "1")
    });
    if *OFFSCREEN_MSAA {
        quality.sample_count()
    } else {
        1
    }
}

/// Quantize cropped offscreen blend/mask surface dimensions so animated sprites
/// reuse pooled render targets instead of exploding `TexturePool` with hundreds
/// of single-use `(w, h)` buckets.
fn quantize_offscreen_dim(dim: u32, max_dim: u32) -> u32 {
    if dim == 0 {
        return 0;
    }
    let step = if dim <= 128 {
        32
    } else if dim <= 512 {
        64
    } else {
        128
    };
    let quantized = dim.div_ceil(step).saturating_mul(step);
    quantized.min(max_dim.max(dim))
}

fn contains_alpha_or_erase(commands: &CommandList) -> bool {
    commands.commands.iter().any(|cmd| match cmd {
        Command::Blend(sub, mode) => {
            matches!(
                mode,
                RenderBlendMode::Builtin(BlendMode::Alpha | BlendMode::Erase)
            ) || contains_alpha_or_erase(sub)
        }
        Command::RenderAlphaMask {
            maskee_commands,
            mask_commands,
        } => contains_alpha_or_erase(maskee_commands) || contains_alpha_or_erase(mask_commands),
        _ => false,
    })
}

fn estimate_command_list_bounds(commands: &CommandList) -> BoundsEstimate {
    let mut acc = BoundsEstimate::Empty;
    for cmd in &commands.commands {
        let next = match cmd {
            Command::RenderBitmap {
                transform,
                pixel_snapping,
                region,
                ..
            } => {
                if transform.perspective_projection.is_some() {
                    BoundsEstimate::Unbounded
                } else {
                    let mut matrix = transform.matrix;
                    pixel_snapping.apply(&mut matrix);
                    match PixelBounds::from_transformed_rect(
                        &matrix,
                        0.0,
                        0.0,
                        region.width() as f32,
                        region.height() as f32,
                        1.0,
                    ) {
                        Some(bounds) => BoundsEstimate::Bounded(bounds),
                        None => BoundsEstimate::Unbounded,
                    }
                }
            }
            Command::RenderStage3D { bitmap, transform } => {
                if transform.perspective_projection.is_some() {
                    BoundsEstimate::Unbounded
                } else {
                    let tex = as_texture(bitmap);
                    match PixelBounds::from_transformed_rect(
                        &transform.matrix,
                        0.0,
                        0.0,
                        tex.texture.width() as f32,
                        tex.texture.height() as f32,
                        1.0,
                    ) {
                        Some(bounds) => BoundsEstimate::Bounded(bounds),
                        None => BoundsEstimate::Unbounded,
                    }
                }
            }
            Command::RenderShape { shape, transform } => {
                if transform.perspective_projection.is_some() {
                    BoundsEstimate::Unbounded
                } else {
                    let mesh = as_mesh(shape);
                    match mesh.bounds {
                        Some([x0, y0, x1, y1]) => {
                            match PixelBounds::from_transformed_rect(
                                &transform.matrix,
                                x0,
                                y0,
                                x1,
                                y1,
                                2.0,
                            ) {
                                Some(bounds) => BoundsEstimate::Bounded(bounds),
                                None => BoundsEstimate::Unbounded,
                            }
                        }
                        None => BoundsEstimate::Empty,
                    }
                }
            }
            Command::DrawRect { matrix, .. } | Command::DrawLineRect { matrix, .. } => {
                match PixelBounds::from_transformed_rect(matrix, 0.0, 0.0, 1.0, 1.0, 2.0) {
                    Some(bounds) => BoundsEstimate::Bounded(bounds),
                    None => BoundsEstimate::Unbounded,
                }
            }
            Command::DrawLine { matrix, .. } => {
                match PixelBounds::from_transformed_rect(matrix, 0.0, 0.0, 1.0, 0.0, 2.0) {
                    Some(bounds) => BoundsEstimate::Bounded(bounds),
                    None => BoundsEstimate::Unbounded,
                }
            }
            Command::RenderTexturedMesh { .. } => BoundsEstimate::Unbounded,
            Command::PushMask | Command::ActivateMask | Command::DeactivateMask | Command::PopMask => {
                BoundsEstimate::Empty
            }
            Command::Blend(sub, _) => estimate_command_list_bounds(sub),
            Command::RenderAlphaMask {
                maskee_commands,
                mask_commands,
            } => {
                match (
                    estimate_command_list_bounds(maskee_commands),
                    estimate_command_list_bounds(mask_commands),
                ) {
                    (BoundsEstimate::Empty, _) | (_, BoundsEstimate::Empty) => {
                        BoundsEstimate::Empty
                    }
                    (BoundsEstimate::Bounded(a), BoundsEstimate::Bounded(b)) => {
                        match a.intersect(b) {
                            Some(rect) => BoundsEstimate::Bounded(rect),
                            None => BoundsEstimate::Empty,
                        }
                    }
                    (BoundsEstimate::Bounded(b), BoundsEstimate::Unbounded)
                    | (BoundsEstimate::Unbounded, BoundsEstimate::Bounded(b)) => {
                        BoundsEstimate::Bounded(b)
                    }
                    (BoundsEstimate::Unbounded, BoundsEstimate::Unbounded) => {
                        BoundsEstimate::Unbounded
                    }
                }
            }
        };
        acc.merge_union(next);
        if matches!(acc, BoundsEstimate::Unbounded) {
            return BoundsEstimate::Unbounded;
        }
    }
    acc
}

fn translate_command_list(commands: &mut CommandList, dx: Twips, dy: Twips) {
    if dx == Twips::ZERO && dy == Twips::ZERO {
        return;
    }
    for cmd in &mut commands.commands {
        match cmd {
            Command::RenderBitmap { transform, .. }
            | Command::RenderStage3D { transform, .. }
            | Command::RenderShape { transform, .. }
            | Command::RenderTexturedMesh { transform, .. } => {
                transform.matrix.tx += dx;
                transform.matrix.ty += dy;
            }
            Command::DrawRect { matrix, .. }
            | Command::DrawLine { matrix, .. }
            | Command::DrawLineRect { matrix, .. } => {
                matrix.tx += dx;
                matrix.ty += dy;
            }
            Command::Blend(sub, _) => translate_command_list(sub, dx, dy),
            Command::RenderAlphaMask {
                maskee_commands,
                mask_commands,
            } => {
                translate_command_list(maskee_commands, dx, dy);
                translate_command_list(mask_commands, dx, dy);
            }
            Command::PushMask
            | Command::ActivateMask
            | Command::DeactivateMask
            | Command::PopMask => {}
        }
    }
}

impl CommandHandler for WgpuCommandHandler<'_, '_> {
    fn blend(&mut self, mut commands: CommandList, blend_mode: RenderBlendMode) {
        let blend_type = BlendType::from(blend_mode.clone());
        let is_layer = matches!(blend_mode, RenderBlendMode::Builtin(BlendMode::Layer));
        let can_crop = matches!(blend_type, BlendType::Trivial(_))
            && (is_layer || !contains_alpha_or_erase(&commands));
        let (crop_x, crop_y, surf_w, surf_h) = if can_crop {
            match estimate_command_list_bounds(&commands) {
                BoundsEstimate::Empty => return,
                BoundsEstimate::Bounded(bounds) => {
                    let (x, y, w, h) = bounds.clamp_to_viewport(self.width, self.height);
                    if w == 0 || h == 0 {
                        return;
                    }
                    translate_command_list(
                        &mut commands,
                        -Twips::from_pixels_i32(x as i32),
                        -Twips::from_pixels_i32(y as i32),
                    );
                    (
                        x,
                        y,
                        quantize_offscreen_dim(w, self.width),
                        quantize_offscreen_dim(h, self.height),
                    )
                }
                BoundsEstimate::Unbounded => (0, 0, self.width, self.height),
            }
        } else {
            (0, 0, self.width, self.height)
        };

        let surface = Surface::new_with_sample_count(
            self.descriptors,
            self.quality,
            surf_w,
            surf_h,
            wgpu::TextureFormat::Rgba8Unorm,
            offscreen_sample_count(self.quality),
        );
        let target_layer = if is_layer {
            LayerRef::Current
        } else {
            self.nearest_layer
        };
        let clear_color = blend_type.default_color();
        let target = surface.draw_commands(
            RenderTargetMode::FreshWithColor(clear_color),
            self.descriptors,
            self.meshes,
            commands,
            self.staging_belt,
            self.chunk_buffers,
            self.draw_encoder,
            target_layer,
            self.texture_pool,
        );
        target.ensure_cleared(self.draw_encoder);

        // We currently do not support shader blends in masks. In order not to
        // break other parts of the scene, we just fall back to a normal blend.
        //
        // TODO Add support for shader blends in masks.
        let is_shader_blend_in_mask =
            self.mask_state.count > 0 && matches!(blend_type, BlendType::Shader(_));
        let blend_type = if is_shader_blend_in_mask {
            BlendType::Trivial(TrivialBlend::Normal)
        } else {
            blend_type
        };

        match blend_type {
            BlendType::Trivial(blend_mode) => {
                let transform = Transform {
                    matrix: Matrix {
                        a: target.width() as f32,
                        d: target.height() as f32,
                        tx: Twips::from_pixels_i32(crop_x as i32),
                        ty: Twips::from_pixels_i32(crop_y as i32),
                        ..Default::default()
                    },
                    tz: 0.0,
                    color_transform: Default::default(),
                    perspective_projection: None,
                };
                let texture = target.take_color_texture();
                let bind_group =
                    self.descriptors
                        .device
                        .create_bind_group(&wgpu::BindGroupDescriptor {
                            layout: &self.descriptors.bind_layouts.bitmap,
                            entries: &[
                                wgpu::BindGroupEntry {
                                    binding: 0,
                                    resource: wgpu::BindingResource::TextureView(texture.view()),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 1,
                                    resource: wgpu::BindingResource::Sampler(
                                        self.descriptors.bitmap_samplers.get_sampler(false, false),
                                    ),
                                },
                            ],
                            label: None,
                        });
                self.add_to_current(
                    &transform,
                    &mut None,
                    DrawVertices::PosUvQuad,
                    |draw_offsets| DrawCommand::RenderTexture {
                        _texture: Some(texture),
                        binds: bind_group,
                        draw_offsets,
                        blend_mode,
                        render_stage3d: false,
                    },
                );
            }
            blend_type => {
                if !self.current.is_empty() {
                    self.result.push(Chunk::Draw {
                        chunk: mem::take(&mut self.current),
                        needs_stencil: self.needs_stencil,
                        chunk_buffer_builder: mem::replace(
                            &mut self.chunk_buffer_builder,
                            ChunkBufferBuilder::new(self.chunk_buffers, &self.descriptors.limits),
                        ),
                    });
                }
                let chunk_blend_mode = match blend_type {
                    BlendType::Complex(complex) => ChunkBlendMode::Complex(complex),
                    BlendType::Shader(shader) => ChunkBlendMode::Shader(shader),
                    _ => unreachable!(),
                };
                self.result.push(Chunk::Blend {
                    texture: target.take_color_texture(),
                    blend_mode: chunk_blend_mode,
                    needs_stencil: self.mask_state.count > 0,
                });
                self.needs_stencil = self.mask_state.count > 0;
            }
        }
    }

    fn render_bitmap(
        &mut self,
        bitmap: BitmapHandle,
        mut transform: Transform,
        smoothing: bool,
        pixel_snapping: PixelSnapping,
        region: PixelRegion,
    ) {
        let texture = as_texture(&bitmap);

        pixel_snapping.apply(&mut transform.matrix);
        transform.matrix *= Matrix::scale(region.width() as f32, region.height() as f32);

        let binds = texture.bind_group(
            false,
            smoothing,
            &self.descriptors.device,
            &self.descriptors.bind_layouts.bitmap,
            bitmap.clone(),
            &self.descriptors.bitmap_samplers,
        );

        let command_builder = |draw_offsets| DrawCommand::RenderTexture {
            _texture: Some(PoolOrArcTexture::Manual((
                texture.texture.clone(),
                texture.view.clone(),
            ))),
            binds: binds.bind_group.clone(),
            draw_offsets,
            blend_mode: TrivialBlend::Normal,
            render_stage3d: false,
        };

        let texture_width = texture.texture.width();
        let texture_height = texture.texture.height();

        if region.x_min == 0
            && region.y_min == 0
            && region.width() == texture_width
            && region.height() == texture_height
        {
            // Special case "full texture" so that we can merge subsequent draw calls
            self.add_to_current(
                &transform,
                &mut None,
                DrawVertices::PosUvQuad,
                command_builder,
            );
        } else {
            let (u0, u1, v0, v1) = (
                region.x_min as f32 / texture_width as f32,
                region.x_max as f32 / texture_width as f32,
                region.y_min as f32 / texture_height as f32,
                region.y_max as f32 / texture_height as f32,
            );
            let vertices = &[
                PosUvVertex::new(0.0, 0.0, u0, v0, 1.0),
                PosUvVertex::new(1.0, 0.0, u1, v0, 1.0),
                PosUvVertex::new(1.0, 1.0, u1, v1, 1.0),
                PosUvVertex::new(0.0, 1.0, u0, v1, 1.0),
            ];
            self.add_to_current(
                &transform,
                &mut None,
                DrawVertices::CustomPosUvQuad(bytemuck::cast_slice(vertices)),
                command_builder,
            );
        };
    }

    fn render_textured_mesh(
        &mut self,
        bitmap: BitmapHandle,
        vertices: Vec<[f32; 4]>,
        indices: Vec<u32>,
        transform: Transform,
        blend_mode: BlendMode,
    ) {
        if vertices.is_empty() || indices.is_empty() {
            return;
        }
        let texture = as_texture(&bitmap);
        let binds = texture.bind_group(
            false,
            true,
            &self.descriptors.device,
            &self.descriptors.bind_layouts.bitmap,
            bitmap.clone(),
            &self.descriptors.bitmap_samplers,
        );
        let pos_uv: Vec<PosUvVertex> = vertices
            .into_iter()
            .map(|[x, y, u, v]| PosUvVertex::new(x, y, u, v, 1.0))
            .collect();
        let vbytes: &[u8] = bytemuck::cast_slice(&pos_uv);
        let ibytes: &[u8] = bytemuck::cast_slice(&indices);
        let vertex_buffer =
            self.descriptors
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Aola Spine Mesh Vertices"),
                    contents: vbytes,
                    usage: wgpu::BufferUsages::VERTEX,
                });
        let index_buffer =
            self.descriptors
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Aola Spine Mesh Indices"),
                    contents: ibytes,
                    usage: wgpu::BufferUsages::INDEX,
                });
        let blend = match blend_mode {
            BlendMode::Add => TrivialBlend::Add,
            BlendMode::Screen => TrivialBlend::Screen,
            _ => TrivialBlend::Normal,
        };
        let command_builder = |draw_offsets| DrawCommand::RenderTexture {
            _texture: Some(PoolOrArcTexture::Manual((
                texture.texture.clone(),
                texture.view.clone(),
            ))),
            binds: binds.bind_group.clone(),
            draw_offsets,
            blend_mode: blend,
            render_stage3d: false,
        };
        self.add_to_current(
            &transform,
            &mut None,
            DrawVertices::CustomBuffers {
                vertex_buffer,
                vertex_range: 0..(vbytes.len() as u64),
                index_buffer,
                indices: 0..(indices.len() as u32),
            },
            command_builder,
        );
    }

    fn render_stage3d(&mut self, bitmap: BitmapHandle, mut transform: Transform) {
        {
            let texture = as_texture(&bitmap);
            transform.matrix *= Matrix::scale(
                texture.texture.width() as f32,
                texture.texture.height() as f32,
            );
        }
        let texture = as_texture(&bitmap);

        let binds = texture.bind_group(
            false,
            false,
            &self.descriptors.device,
            &self.descriptors.bind_layouts.bitmap,
            bitmap.clone(),
            &self.descriptors.bitmap_samplers,
        );
        self.add_to_current(
            &transform,
            &mut None,
            DrawVertices::PosUvQuad,
            |draw_offsets| DrawCommand::RenderTexture {
                _texture: Some(PoolOrArcTexture::Manual((
                    texture.texture.clone(),
                    texture.view.clone(),
                ))),
                draw_offsets,
                blend_mode: TrivialBlend::Normal,
                render_stage3d: true,
                binds: binds.bind_group.clone(),
            },
        );
    }

    fn render_shape(&mut self, shape: ShapeHandle, transform: Transform) {
        let mesh = as_mesh(&shape);
        let mut instance = None;
        for draw in &mesh.draws {
            let indices = if self.mask_state.mode != MaskMode::DrawMaskStencil
                && self.mask_state.mode != MaskMode::ClearMaskStencil
            {
                draw.indices.clone()
            } else {
                // Omit strokes when drawing a mask stencil.
                draw.mask_indices.clone()
            };
            if indices.is_empty() {
                continue;
            }

            let vertices = DrawVertices::CustomBuffers {
                vertex_buffer: mesh.vertex_buffer.clone(),
                vertex_range: draw.vertices.clone(),
                index_buffer: mesh.index_buffer.clone(),
                indices,
            };
            match &draw.draw_type {
                DrawType::Color => {
                    self.add_to_current(&transform, &mut instance, vertices, |draw_offsets| {
                        DrawCommand::DrawColor { draw_offsets }
                    });
                }
                DrawType::Gradient { bind_group } => {
                    self.add_to_current(&transform, &mut instance, vertices, |draw_offsets| {
                        DrawCommand::RenderGradient {
                            bind_group: bind_group.clone(),
                            draw_offsets,
                        }
                    });
                }
                DrawType::Bitmap { binds } => {
                    self.add_to_current(&transform, &mut instance, vertices, |draw_offsets| {
                        DrawCommand::RenderTexture {
                            _texture: None,
                            binds: binds.bind_group.clone(),
                            blend_mode: TrivialBlend::Normal,
                            render_stage3d: false,
                            draw_offsets,
                        }
                    });
                }
            }
        }
    }

    fn draw_rect(&mut self, color: Color, matrix: Matrix) {
        self.add_to_current(
            &Transform {
                matrix,
                tz: 0.0,
                color_transform: ColorTransform::multiply_from(color),
                perspective_projection: None,
            },
            &mut None,
            DrawVertices::PosColorQuad,
            |draw_offsets| DrawCommand::DrawColor { draw_offsets },
        );
    }

    fn draw_line(&mut self, color: Color, mut matrix: Matrix) {
        if self.emulate_lines {
            let mut cl = CommandList::new();
            emulate_line(&mut cl, color, matrix);
            cl.execute(self);
        } else {
            matrix.tx += Twips::HALF_PX;
            matrix.ty += Twips::HALF_PX;
            self.add_to_current(
                &Transform {
                    matrix,
                    tz: 0.0,
                    color_transform: ColorTransform::multiply_from(color),
                    perspective_projection: None,
                },
                &mut None,
                DrawVertices::Line,
                |draw_offsets| DrawCommand::DrawLine { draw_offsets },
            );
        }
    }

    fn draw_line_rect(&mut self, color: Color, mut matrix: Matrix) {
        if self.emulate_lines {
            let mut cl = CommandList::new();
            emulate_line_rect(&mut cl, color, matrix);
            cl.execute(self);
        } else {
            matrix.tx += Twips::HALF_PX;
            matrix.ty += Twips::HALF_PX;
            self.add_to_current(
                &Transform {
                    matrix,
                    tz: 0.0,
                    color_transform: ColorTransform::multiply_from(color),
                    perspective_projection: None,
                },
                &mut None,
                DrawVertices::RectLine,
                |draw_offsets| DrawCommand::DrawLine { draw_offsets },
            );
        }
    }

    fn push_mask(&mut self) {
        self.needs_stencil = true;
        self.mask_state.push_mask();
        self.push_command(DrawCommand::SetMask(self.mask_state));
    }

    fn activate_mask(&mut self) {
        self.needs_stencil = true;
        self.mask_state.activate_mask();
        self.push_command(DrawCommand::SetMask(self.mask_state));
    }

    fn deactivate_mask(&mut self) {
        self.needs_stencil = true;
        self.mask_state.deactivate_mask();
        self.push_command(DrawCommand::SetMask(self.mask_state));
    }

    fn pop_mask(&mut self) {
        self.needs_stencil = true;
        self.mask_state.pop_mask();
        self.push_command(DrawCommand::SetMask(self.mask_state));
    }

    fn render_alpha_mask(
        &mut self,
        mut maskee_commands: CommandList,
        mut mask_commands: CommandList,
    ) {
        let mask_rect = match (
            estimate_command_list_bounds(&maskee_commands),
            estimate_command_list_bounds(&mask_commands),
        ) {
            (BoundsEstimate::Empty, _) | (_, BoundsEstimate::Empty) => return,
            (BoundsEstimate::Bounded(a), BoundsEstimate::Bounded(b)) => {
                let Some(intersect) = a.intersect(b) else {
                    return;
                };
                BoundsEstimate::Bounded(intersect)
            }
            (BoundsEstimate::Bounded(b), BoundsEstimate::Unbounded)
            | (BoundsEstimate::Unbounded, BoundsEstimate::Bounded(b)) => {
                BoundsEstimate::Bounded(b)
            }
            (BoundsEstimate::Unbounded, BoundsEstimate::Unbounded) => BoundsEstimate::Unbounded,
        };
        let (crop_x, crop_y, surf_w, surf_h) = match mask_rect {
            BoundsEstimate::Empty => return,
            BoundsEstimate::Bounded(bounds) => {
                let (x, y, w, h) = bounds.clamp_to_viewport(self.width, self.height);
                if w == 0 || h == 0 {
                    return;
                }
                let dx = -Twips::from_pixels_i32(x as i32);
                let dy = -Twips::from_pixels_i32(y as i32);
                translate_command_list(&mut maskee_commands, dx, dy);
                translate_command_list(&mut mask_commands, dx, dy);
                (
                    x,
                    y,
                    quantize_offscreen_dim(w, self.width),
                    quantize_offscreen_dim(h, self.height),
                )
            }
            BoundsEstimate::Unbounded => (0, 0, self.width, self.height),
        };

        let surface = Surface::new_with_sample_count(
            self.descriptors,
            self.quality,
            surf_w,
            surf_h,
            wgpu::TextureFormat::Rgba8Unorm,
            offscreen_sample_count(self.quality),
        );

        let maskee = surface.draw_commands(
            RenderTargetMode::FreshWithColor(wgpu::Color::TRANSPARENT),
            self.descriptors,
            self.meshes,
            maskee_commands,
            self.staging_belt,
            self.chunk_buffers,
            self.draw_encoder,
            LayerRef::None,
            self.texture_pool,
        );
        maskee.ensure_cleared(self.draw_encoder);
        let matrix = Matrix {
            a: maskee.width() as f32,
            d: maskee.height() as f32,
            tx: Twips::from_pixels_i32(crop_x as i32),
            ty: Twips::from_pixels_i32(crop_y as i32),
            ..Default::default()
        };
        let maskee = maskee.take_color_texture();

        let mask = surface.draw_commands(
            RenderTargetMode::FreshWithColor(wgpu::Color::TRANSPARENT),
            self.descriptors,
            self.meshes,
            mask_commands,
            self.staging_belt,
            self.chunk_buffers,
            self.draw_encoder,
            LayerRef::None,
            self.texture_pool,
        );
        mask.ensure_cleared(self.draw_encoder);
        let mask = mask.take_color_texture();

        let binds = self
            .descriptors
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                layout: &self.descriptors.bind_layouts.alpha_mask,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(maskee.view()),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(mask.view()),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(
                            self.descriptors.bitmap_samplers.get_sampler(false, false),
                        ),
                    },
                ],
                label: None,
            });

        self.add_to_current(
            &Transform {
                matrix,
                tz: 0.0,
                color_transform: Default::default(),
                perspective_projection: None,
            },
            &mut None,
            DrawVertices::PosQuad,
            |draw_offsets| DrawCommand::RenderAlphaMask {
                maskee,
                mask,
                binds,
                draw_offsets,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruffle_render::bitmap::{BitmapHandle, BitmapHandleImpl, PixelRegion, PixelSnapping};

    #[derive(Debug)]
    struct DummyBitmap;
    impl BitmapHandleImpl for DummyBitmap {}

    fn rect_matrix(x: i32, y: i32, w: f32, h: f32) -> Matrix {
        Matrix {
            a: w,
            d: h,
            tx: Twips::from_pixels_i32(x),
            ty: Twips::from_pixels_i32(y),
            ..Default::default()
        }
    }

    #[test]
    fn cropped_offscreen_bounds_clamps_and_shifts() {
        let mut list = CommandList::new();
        list.draw_rect(Color::WHITE, rect_matrix(100, 50, 40.0, 30.0));
        let BoundsEstimate::Bounded(bounds) = estimate_command_list_bounds(&list) else {
            panic!("expected bounded command list");
        };
        let (x, y, w, h) = bounds.clamp_to_viewport(1920, 1080);
        assert_eq!((x, y, w, h), (98, 48, 44, 34));

        translate_command_list(
            &mut list,
            -Twips::from_pixels_i32(x as i32),
            -Twips::from_pixels_i32(y as i32),
        );
        match &list.commands[0] {
            Command::DrawRect { matrix, .. } => {
                assert_eq!(matrix.tx, Twips::from_pixels_i32(2));
                assert_eq!(matrix.ty, Twips::from_pixels_i32(2));
            }
            _ => panic!("unexpected command"),
        }
    }

    #[test]
    fn alpha_mask_bounds_intersect_disjoint_returns_empty() {
        let mut maskee = CommandList::new();
        maskee.draw_rect(Color::RED, rect_matrix(10, 10, 20.0, 20.0));
        let mut mask = CommandList::new();
        mask.render_bitmap(
            BitmapHandle(std::sync::Arc::new(DummyBitmap)),
            Transform {
                matrix: rect_matrix(500, 500, 1.0, 1.0),
                ..Default::default()
            },
            false,
            PixelSnapping::Never,
            PixelRegion::for_whole_size(16, 16),
        );
        let mut wrapper = CommandList::new();
        wrapper.render_alpha_mask(maskee, mask);
        assert!(matches!(
            estimate_command_list_bounds(&wrapper),
            BoundsEstimate::Empty
        ));
    }
}
