// Remove this when we decide on how to handle multithreaded rendering (especially on wasm)
#![allow(clippy::arc_with_non_send_sync)]

use crate::backend::ActiveFrame;
use crate::bitmaps::BitmapSamplers;
use crate::buffer_pool::{AlwaysCompatible, BufferPool, PoolEntry};
use crate::mesh::BitmapBinds;
use crate::pipelines::Pipelines;
use crate::target::{RenderTarget, SwapChainTarget};
use crate::utils::{BufferDimensions, capture_image, format_list, get_backend_names};
use bytemuck::{Pod, Zeroable};
use descriptors::Descriptors;
use ruffle_render::backend::RawTexture;
use ruffle_render::bitmap::{BitmapHandle, BitmapHandleImpl, PixelRegion, SyncHandle};
use ruffle_render::shape_utils::GradientType;
use ruffle_render::tessellator::{Gradient as TessGradient, Vertex as TessVertex};
use std::any::Any;
use std::cell::{Cell, OnceCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use swf::GradientSpread;
pub use wgpu;
pub use wgpu_profiler;

type Error = Box<dyn std::error::Error>;

#[macro_use]
pub mod utils;

pub mod aola_sr;
mod bitmaps;
mod context3d;
mod globals;
mod pipelines;
mod pixel_bender;
pub mod target;

pub mod backend;
mod blend;
mod buffer_builder;
mod buffer_pool;
#[cfg(feature = "clap")]
pub mod clap;
pub mod descriptors;
mod filters;
mod layouts;
mod mesh;
mod shaders;
mod surface;

impl BitmapHandleImpl for Texture {}

pub fn as_texture(handle: &BitmapHandle) -> &Texture {
    <dyn Any>::downcast_ref(&*handle.0).unwrap()
}

pub fn raw_texture_as_texture(handle: &dyn RawTexture) -> &wgpu::Texture {
    <dyn Any>::downcast_ref(handle).unwrap()
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct Transforms {
    world_matrix: [[f32; 4]; 4],
    mult_color: [f32; 4],
    add_color: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct PosVertex {
    position: [f32; 2],
}

impl From<TessVertex> for PosVertex {
    fn from(vertex: TessVertex) -> Self {
        Self {
            position: [vertex.x, vertex.y],
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct PosUvVertex {
    position: [f32; 2],
    uv: [f32; 3],
}

impl PosUvVertex {
    pub fn new(x: f32, y: f32, u: f32, v: f32, t: f32) -> Self {
        let position = [x, y];
        let uv = [u, v, t];
        Self { position, uv }
    }

    pub fn from_tessellator(vertex: TessVertex, texture_matrix: &[[f32; 3]; 3]) -> Self {
        let position = [vertex.x, vertex.y];
        let uv = Self::transform_uv(texture_matrix, vertex.x, vertex.y);
        Self { position, uv }
    }

    fn transform_uv(matrix: &[[f32; 3]; 3], x: f32, y: f32) -> [f32; 3] {
        [
            matrix[0][0] * x + matrix[1][0] * y + matrix[2][0],
            matrix[0][1] * x + matrix[1][1] * y + matrix[2][1],
            1.0,
        ]
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct PosColorVertex {
    position: [f32; 2],
    color: [f32; 4],
}

impl From<TessVertex> for PosColorVertex {
    fn from(vertex: TessVertex) -> Self {
        Self {
            position: [vertex.x, vertex.y],
            color: [
                f32::from(vertex.color.r) / 255.0,
                f32::from(vertex.color.g) / 255.0,
                f32::from(vertex.color.b) / 255.0,
                f32::from(vertex.color.a) / 255.0,
            ],
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct GradientUniforms {
    focal_point: f32,
    interpolation: i32,
    shape: i32,
    repeat: i32,
}

impl From<TessGradient> for GradientUniforms {
    fn from(gradient: TessGradient) -> Self {
        Self {
            focal_point: gradient.focal_point.to_f32().clamp(-0.98, 0.98),
            interpolation: (gradient.interpolation == swf::GradientInterpolation::LinearRgb) as i32,
            shape: match gradient.gradient_type {
                GradientType::Linear => 1,
                GradientType::Radial => 2,
                GradientType::Focal => 3,
            },
            repeat: match gradient.repeat_mode {
                GradientSpread::Pad => 1,
                GradientSpread::Reflect => 2,
                GradientSpread::Repeat => 3,
            },
        }
    }
}

#[derive(Debug)]
pub enum QueueSyncHandle {
    AlreadyCopied {
        index: Option<wgpu::SubmissionIndex>,
        buffer: PoolEntry<wgpu::Buffer, BufferDimensions>,
        copy_dimensions: BufferDimensions,
        descriptors: Arc<Descriptors>,
    },
    NotCopied {
        handle: BitmapHandle,
        copy_area: PixelRegion,
        descriptors: Arc<Descriptors>,
        pool: Arc<BufferPool<wgpu::Buffer, BufferDimensions>>,
    },
}

impl SyncHandle for QueueSyncHandle {}

impl QueueSyncHandle {
    pub fn capture<R, F: FnOnce(&[u8], u32) -> R>(
        self,
        with_rgba: F,
        frame: &mut ActiveFrame,
    ) -> R {
        match self {
            QueueSyncHandle::AlreadyCopied {
                index,
                buffer,
                copy_dimensions,
                descriptors,
            } => capture_image(
                &descriptors.device,
                &buffer,
                &copy_dimensions,
                index,
                with_rgba,
            ),
            QueueSyncHandle::NotCopied {
                handle,
                copy_area,
                descriptors,
                pool,
            } => {
                let texture = as_texture(&handle);

                let buffer_dimensions = BufferDimensions::new(
                    copy_area.width() as usize,
                    copy_area.height() as usize,
                    texture.texture.format(),
                );

                let buffer = pool.take(&descriptors, buffer_dimensions.clone());
                frame.command_encoder.copy_texture_to_buffer(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d {
                            x: copy_area.x_min,
                            y: copy_area.y_min,
                            z: 0,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyBufferInfo {
                        buffer: &buffer,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(buffer_dimensions.padded_bytes_per_row),
                            rows_per_image: None,
                        },
                    },
                    wgpu::Extent3d {
                        width: copy_area.width(),
                        height: copy_area.height(),
                        depth_or_array_layers: 1,
                    },
                );
                let index = frame.submit_direct(&descriptors);

                let image = capture_image(
                    &descriptors.device,
                    &buffer,
                    &buffer_dimensions,
                    Some(index),
                    with_rgba,
                );

                // After we've read pixels from a texture enough times, we'll store this buffer so that
                // future reads will be faster (it'll copy as part of the draw process instead)
                texture
                    .copy_count
                    .set(texture.copy_count.get().saturating_add(1));

                image
            }
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub(crate) enum TextureKind {
    Bitmap,
    Empty,
    Other,
}

#[derive(Default)]
pub(crate) struct GpuResourceStats {
    pub bitmap_count: AtomicUsize,
    pub bitmap_bytes: AtomicU64,
    pub empty_count: AtomicUsize,
    pub empty_bytes: AtomicU64,
    pub mesh_count: AtomicUsize,
    pub mesh_buf_bytes: AtomicU64,
    pub gradient_count: AtomicUsize,
}

pub(crate) static GPU_STATS: GpuResourceStats = GpuResourceStats {
    bitmap_count: AtomicUsize::new(0),
    bitmap_bytes: AtomicU64::new(0),
    empty_count: AtomicUsize::new(0),
    empty_bytes: AtomicU64::new(0),
    mesh_count: AtomicUsize::new(0),
    mesh_buf_bytes: AtomicU64::new(0),
    gradient_count: AtomicUsize::new(0),
};

#[derive(Debug)]
pub struct Texture {
    pub(crate) texture: wgpu::Texture,
    view: wgpu::TextureView,
    repeating_linear: OnceCell<BitmapBinds>,
    repeating_nearest: OnceCell<BitmapBinds>,
    clamped_linear: OnceCell<BitmapBinds>,
    clamped_nearest: OnceCell<BitmapBinds>,
    copy_count: Cell<u8>,
    kind: TextureKind,
    estimated_bytes: u64,
    _pool_entry: Option<PoolEntry<(wgpu::Texture, wgpu::TextureView), AlwaysCompatible>>,
    sr_override: OnceCell<crate::aola_sr::SrTexture>,
    sr_invalidated: Cell<bool>,
}

impl Texture {
    pub(crate) fn with_kind(texture: wgpu::Texture, kind: TextureKind) -> Self {
        let size = texture.size();
        let bytes = u64::from(size.width) * u64::from(size.height) * u64::from(size.depth_or_array_layers) * 4;
        match kind {
            TextureKind::Bitmap => {
                GPU_STATS.bitmap_count.fetch_add(1, Ordering::Relaxed);
                GPU_STATS.bitmap_bytes.fetch_add(bytes, Ordering::Relaxed);
            }
            TextureKind::Empty => {
                GPU_STATS.empty_count.fetch_add(1, Ordering::Relaxed);
                GPU_STATS.empty_bytes.fetch_add(bytes, Ordering::Relaxed);
            }
            TextureKind::Other => {}
        }
        let view = texture.create_view(&Default::default());
        Self {
            texture,
            view,
            repeating_linear: Default::default(),
            repeating_nearest: Default::default(),
            clamped_linear: Default::default(),
            clamped_nearest: Default::default(),
            copy_count: Cell::new(0),
            kind,
            estimated_bytes: bytes,
            _pool_entry: None,
            sr_override: OnceCell::new(),
            sr_invalidated: Cell::new(false),
        }
    }

    pub(crate) fn with_pooled(
        entry: PoolEntry<(wgpu::Texture, wgpu::TextureView), AlwaysCompatible>,
        kind: TextureKind,
    ) -> Self {
        let texture = entry.0.clone();
        let view = entry.1.clone();
        let size = texture.size();
        let bytes = u64::from(size.width) * u64::from(size.height) * u64::from(size.depth_or_array_layers) * 4;
        match kind {
            TextureKind::Bitmap => {
                GPU_STATS.bitmap_count.fetch_add(1, Ordering::Relaxed);
                GPU_STATS.bitmap_bytes.fetch_add(bytes, Ordering::Relaxed);
            }
            TextureKind::Empty => {
                GPU_STATS.empty_count.fetch_add(1, Ordering::Relaxed);
                GPU_STATS.empty_bytes.fetch_add(bytes, Ordering::Relaxed);
            }
            TextureKind::Other => {}
        }
        Self {
            texture,
            view,
            repeating_linear: Default::default(),
            repeating_nearest: Default::default(),
            clamped_linear: Default::default(),
            clamped_nearest: Default::default(),
            copy_count: Cell::new(0),
            kind,
            estimated_bytes: bytes,
            _pool_entry: Some(entry),
            sr_override: OnceCell::new(),
            sr_invalidated: Cell::new(false),
        }
    }

    pub(crate) fn install_sr_texture(&self, texture: wgpu::Texture) {
        if !self.sr_invalidated.get() {
            let _ = self.sr_override.set(crate::aola_sr::SrTexture::new(texture));
        }
    }

    pub(crate) fn invalidate_sr(&self) {
        self.sr_invalidated.set(true);
    }

    pub fn bind_group(
        &self,
        repeating: bool,
        smoothed: bool,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        handle: BitmapHandle,
        samplers: &BitmapSamplers,
    ) -> &BitmapBinds {
        if !self.sr_invalidated.get()
            && let Some(sr) = self.sr_override.get()
        {
            let bind = match (repeating, smoothed) {
                (true, true) => &sr.repeating_linear,
                (true, false) => &sr.repeating_nearest,
                (false, true) => &sr.clamped_linear,
                (false, false) => &sr.clamped_nearest,
            };
            return bind.get_or_init(|| {
                BitmapBinds::new(
                    device,
                    layout,
                    // Always use linear sampling on 2x AI-upscaled textures for smooth HD output
                    samplers.get_sampler(repeating, true),
                    sr.view.clone(),
                    create_debug_label!("Bitmap {:?} SR 2x bind group", handle.0),
                )
            });
        }
        let bind = match (repeating, smoothed) {
            (true, true) => &self.repeating_linear,
            (true, false) => &self.repeating_nearest,
            (false, true) => &self.clamped_linear,
            (false, false) => &self.clamped_nearest,
        };
        bind.get_or_init(|| {
            BitmapBinds::new(
                device,
                layout,
                samplers.get_sampler(repeating, smoothed),
                self.view.clone(),
                create_debug_label!("Bitmap {:?} bind group (smoothed: {})", handle.0, smoothed),
            )
        })
    }
}

impl Drop for Texture {
    fn drop(&mut self) {
        match self.kind {
            TextureKind::Bitmap => {
                GPU_STATS.bitmap_count.fetch_sub(1, Ordering::Relaxed);
                GPU_STATS.bitmap_bytes.fetch_sub(self.estimated_bytes, Ordering::Relaxed);
            }
            TextureKind::Empty => {
                GPU_STATS.empty_count.fetch_sub(1, Ordering::Relaxed);
                GPU_STATS.empty_bytes.fetch_sub(self.estimated_bytes, Ordering::Relaxed);
            }
            TextureKind::Other => {}
        }
    }
}
