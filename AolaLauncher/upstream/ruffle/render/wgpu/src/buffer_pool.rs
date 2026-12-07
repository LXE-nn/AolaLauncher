use crate::descriptors::Descriptors;
use crate::globals::Globals;
use fnv::FnvHashMap;
use std::fmt::{Debug, Formatter};
use std::ops::Deref;
use std::sync::{Arc, Mutex, Weak};

type PoolInner<T> = Mutex<Vec<T>>;
type Constructor<Type, Description> = Box<dyn Fn(&Descriptors, &Description) -> Type>;

#[derive(Debug, Default)]
pub struct TexturePool {
    pools: FnvHashMap<TextureKey, BufferPool<(wgpu::Texture, wgpu::TextureView), AlwaysCompatible>>,
    globals_cache: FnvHashMap<GlobalsKey, Arc<Globals>>,
    idle_expiry: Option<TexturePoolExpiry>,
}

impl TexturePool {
    pub(crate) fn available_texture_stats(&self) -> (usize, u64) {
        let mut count = 0;
        let mut bytes = 0;
        for (key, pool) in &self.pools {
            if let Ok(items) = pool.available.lock() {
                count += items.len();
                let (block_width, block_height) = key.format.block_dimensions();
                let blocks = u64::from(key.size.width.div_ceil(block_width))
                    * u64::from(key.size.height.div_ceil(block_height));
                bytes += items.len() as u64 * blocks
                    * u64::from(key.size.depth_or_array_layers)
                    * u64::from(key.sample_count)
                    * u64::from(key.format.block_copy_size(None).unwrap_or(0));
            }
        }
        (count, bytes)
    }
    pub fn new() -> Self {
        Default::default()
    }

    pub(crate) fn expire_idle_textures_with_budget(
        &mut self,
        idle_frames: u64,
        check_interval: u64,
        idle_budget: u64,
        max_items_per_bucket: usize,
    ) {
        let expiry = self.idle_expiry.get_or_insert_with(TexturePoolExpiry::default);
        expiry.frame = expiry.frame.saturating_add(1);
        if expiry.frame < idle_frames || expiry.frame % check_interval != 0 {
            return;
        }
        let cutoff = expiry.frame - idle_frames;
        let before = self.pools.len();
        let mut trimmed_items = 0usize;
        self.pools.retain(|key, _| expiry.last_used.get(key).copied().unwrap_or(0) > cutoff);
        expiry.last_used.retain(|_, frame| *frame > cutoff);

        // Cap idle entries inside each surviving bucket so burst allocations shrink back.
        let mut available_bytes = 0u64;
        for (key, pool) in &self.pools {
            let single_bytes = key.single_item_bytes();
            let limit = if single_bytes >= 4 * 1024 * 1024 {
                1
            } else if single_bytes >= 1024 * 1024 {
                max_items_per_bucket.min(2)
            } else {
                max_items_per_bucket
            };
            if let Ok(mut items) = pool.available.lock() {
                if items.len() > limit {
                    trimmed_items += items.len() - limit;
                    items.truncate(limit);
                    items.shrink_to_fit();
                }
                available_bytes += (items.len() as u64) * single_bytes;
            }
        }

        if available_bytes > idle_budget {
            // Keep sizes used by the most recent check interval, even above the budget.
            let mut old_buckets: Vec<_> = expiry.last_used.iter()
                .filter(|(_, used)| expiry.frame.saturating_sub(**used) >= check_interval)
                .map(|(key, used)| (*used, *key))
                .collect();
            old_buckets.sort_unstable_by_key(|(used, _)| *used);
            for (_, key) in old_buckets {
                if available_bytes <= idle_budget {
                    break;
                }
                if let Some(pool) = self.pools.remove(&key) {
                    available_bytes = available_bytes.saturating_sub(key.available_bytes(&pool));
                    expiry.last_used.remove(&key);
                }
            }
        }

        // Prune globals uniform buffers for viewport sizes no longer present in the pool.
        self.globals_cache.retain(|gkey, _| {
            self.pools
                .keys()
                .any(|tkey| tkey.size.width == gkey.viewport_width && tkey.size.height == gkey.viewport_height)
        });

        let released_buckets = before - self.pools.len();
        if released_buckets > 0 || trimmed_items > 0 {
            tracing::info!(
                target: "aola_memory",
                kind = "pool_expiry",
                released_buckets,
                trimmed_items,
                "unused textures released"
            );
        }
    }

    pub fn get_texture(
        &mut self,
        descriptors: &Descriptors,
        size: wgpu::Extent3d,
        usage: wgpu::TextureUsages,
        format: wgpu::TextureFormat,
        sample_count: u32,
    ) -> PoolEntry<(wgpu::Texture, wgpu::TextureView), AlwaysCompatible> {
        let key = TextureKey {
            size,
            usage,
            format,
            sample_count,
        };
        if let Some(expiry) = &mut self.idle_expiry {
            expiry.last_used.insert(key, expiry.frame);
        }
        let pool = self.pools.entry(key).or_insert_with(|| {
            let label = if cfg!(feature = "render_debug_labels") {
                use std::sync::atomic::{AtomicU32, Ordering};
                static ID_COUNT: AtomicU32 = AtomicU32::new(0);
                let id = ID_COUNT.fetch_add(1, Ordering::Relaxed);
                create_debug_label!("Pooled texture {}", id)
            } else {
                None
            };
            BufferPool::new(Box::new(move |descriptors, _description| {
                let texture = descriptors.device.create_texture(&wgpu::TextureDescriptor {
                    label: label.as_deref(),
                    size,
                    mip_level_count: 1,
                    sample_count,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    view_formats: &[format],
                    usage,
                });
                let view = texture.create_view(&Default::default());
                (texture, view)
            }))
        });
        pool.take(descriptors, AlwaysCompatible)
    }

    pub fn get_globals(
        &mut self,
        descriptors: &Descriptors,
        viewport_width: u32,
        viewport_height: u32,
    ) -> Arc<Globals> {
        self.globals_cache
            .entry(GlobalsKey {
                viewport_width,
                viewport_height,
            })
            .or_insert_with(|| {
                Arc::new(Globals::new(
                    &descriptors.device,
                    &descriptors.bind_layouts.globals,
                    viewport_width,
                    viewport_height,
                ))
            })
            .clone()
    }
}

#[derive(Copy, Clone, Debug, Hash, Eq, PartialEq)]
struct TextureKey {
    size: wgpu::Extent3d,
    usage: wgpu::TextureUsages,
    format: wgpu::TextureFormat,
    sample_count: u32,
}

#[derive(Debug, Default)]
struct TexturePoolExpiry {
    frame: u64,
    last_used: FnvHashMap<TextureKey, u64>,
}

impl TextureKey {
    fn single_item_bytes(self) -> u64 {
        let (block_width, block_height) = self.format.block_dimensions();
        u64::from(self.size.width.div_ceil(block_width))
            * u64::from(self.size.height.div_ceil(block_height))
            * u64::from(self.size.depth_or_array_layers)
            * u64::from(self.sample_count)
            * u64::from(self.format.block_copy_size(None).unwrap_or(0))
    }

    fn available_bytes(
        self,
        pool: &BufferPool<(wgpu::Texture, wgpu::TextureView), AlwaysCompatible>,
    ) -> u64 {
        let Ok(items) = pool.available.lock() else { return 0 };
        (items.len() as u64) * self.single_item_bytes()
    }
}

#[derive(Copy, Clone, Debug, Hash, Eq, PartialEq)]
struct GlobalsKey {
    viewport_width: u32,
    viewport_height: u32,
}

pub trait BufferDescription: Clone + Debug {
    type Cost: Ord;

    /// If the potential buffer represented by this description (`self`)
    /// fits another existing buffer and its description (`other`),
    /// return the cost to use that buffer instead of making a new one.
    ///
    /// Cost is an arbitrary unit, but lower is better.
    /// None means that the other buffer cannot be used in place of this one.
    fn cost_to_use(&self, other: &Self) -> Option<Self::Cost>;
}

#[derive(Clone, Debug)]
pub struct AlwaysCompatible;

impl BufferDescription for AlwaysCompatible {
    type Cost = ();

    fn cost_to_use(&self, _other: &Self) -> Option<()> {
        Some(())
    }
}

pub struct BufferPool<Type, Description: BufferDescription> {
    available: Arc<PoolInner<(Type, Description)>>,
    constructor: Constructor<Type, Description>,
}

impl<Type, Description: BufferDescription> Debug for BufferPool<Type, Description> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BufferPool").finish()
    }
}

impl<Type, Description: BufferDescription> BufferPool<Type, Description> {
    pub fn new(constructor: Constructor<Type, Description>) -> Self {
        Self {
            available: Arc::new(Mutex::new(vec![])),
            constructor,
        }
    }

    pub fn take(
        &self,
        descriptors: &Descriptors,
        description: Description,
    ) -> PoolEntry<Type, Description> {
        let mut guard = self
            .available
            .lock()
            .expect("Should not be able to lock recursively");
        let mut best: Option<(Description::Cost, usize)> = None;
        for i in 0..guard.len() {
            if let Some(cost) = description.cost_to_use(&guard[i].1) {
                if let Some(best) = &mut best {
                    if best.0 > cost {
                        *best = (cost, i);
                    }
                } else if best.is_none() {
                    best = Some((cost, i));
                }
            }
        }

        let (item, used_description) = if let Some((_, best)) = best {
            guard.swap_remove(best)
        } else {
            let item = (self.constructor)(descriptors, &description);
            (item, description)
        };
        PoolEntry {
            item: Some(item),
            description: used_description,
            pool: Arc::downgrade(&self.available),
        }
    }
}

pub struct PoolEntry<Type, Description: BufferDescription> {
    item: Option<Type>,
    description: Description,
    pool: Weak<PoolInner<(Type, Description)>>,
}

impl<Type: PartialEq, Description: BufferDescription> PartialEq for PoolEntry<Type, Description> {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.pool, &other.pool) && self.item.eq(&other.item)
    }
}

impl<Type, Description: BufferDescription> Debug for PoolEntry<Type, Description>
where
    Type: Debug,
{
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PoolEntry").field(&self.item).finish()
    }
}

impl<Type, Description: BufferDescription> Drop for PoolEntry<Type, Description> {
    fn drop(&mut self) {
        if let Some(item) = self.item.take()
            && let Some(pool) = self.pool.upgrade()
        {
            pool.lock()
                .expect("Should not be able to lock recursively")
                .push((item, self.description.clone()))
        }
    }
}

impl<Type, Description: BufferDescription> Deref for PoolEntry<Type, Description> {
    type Target = Type;

    fn deref(&self) -> &Self::Target {
        self.item.as_ref().expect("Item should exist until dropped")
    }
}
