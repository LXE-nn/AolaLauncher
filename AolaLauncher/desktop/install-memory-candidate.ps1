$builderAnchor = '        let mut player_lock = player.lock().unwrap();'
$pacing = @'
        if std::env::var_os("AOLA_GC_EARLIER").is_some_and(|value| value == "1") {
            // Start each incremental cycle after about 15% heap growth instead of 50%.
            // Use the default work factors so the per-allocation work stays the same.
            player_lock.gc_arena.borrow().metrics().set_pacing(gc_arena::metrics::Pacing {
                sleep_factor: 0.15,
                ..gc_arena::metrics::Pacing::DEFAULT
            });
            tracing::info!(target: "aola_memory", kind = "gc_pacing", sleep_factor = 0.15, "early incremental collection");
        }
'@
if (![IO.File]::ReadAllText((Join-Path $upstream 'core/src/player.rs')).Contains('AOLA_GC_EARLIER')) {
    Add-Integration 'core/src/player.rs' $builderAnchor ($builderAnchor + "`n" + $pacing.Replace("`r`n", "`n"))
}

$pool = 'render/wgpu/src/buffer_pool.rs'
$poolFields = '    globals_cache: FnvHashMap<GlobalsKey, Arc<Globals>>,'
Add-Integration $pool $poolFields ($poolFields + "`n" + '    idle_expiry: Option<TexturePoolExpiry>,')
$take = '        let pool = self.pools.entry(key).or_insert_with(|| {'
Add-Integration $pool $take (@'
        if let Some(expiry) = &mut self.idle_expiry {
            expiry.last_used.insert(key, expiry.frame);
        }
'@.Replace("`r`n", "`n") + "`n" + $take)

$typeAnchor = 'struct GlobalsKey {'
$expiryType = @'
#[derive(Debug, Default)]
struct TexturePoolExpiry {
    frame: u64,
    last_used: FnvHashMap<TextureKey, u64>,
}

'@
$globalsKey = "#[derive(Copy, Clone, Debug, Hash, Eq, PartialEq)]`n$typeAnchor"
if (![IO.File]::ReadAllText((Join-Path $upstream $pool)).Contains('struct TexturePoolExpiry')) {
    Add-Integration $pool $globalsKey ($expiryType.Replace("`r`n", "`n") + "`n" + $globalsKey)
}

$getAnchor = '    pub fn get_texture('
$prune = @'
    pub(crate) fn expire_idle_textures(&mut self) {
        const IDLE_FRAMES: u64 = 180;
        const CHECK_INTERVAL: u64 = 60;
        let expiry = self.idle_expiry.get_or_insert_with(TexturePoolExpiry::default);
        expiry.frame = expiry.frame.saturating_add(1);
        if expiry.frame < IDLE_FRAMES || expiry.frame % CHECK_INTERVAL != 0 {
            return;
        }
        let cutoff = expiry.frame - IDLE_FRAMES;
        let before = self.pools.len();
        self.pools.retain(|key, _| expiry.last_used.get(key).copied().unwrap_or(0) > cutoff);
        expiry.last_used.retain(|_, frame| *frame > cutoff);
        let released_buckets = before - self.pools.len();
        if released_buckets > 0 {
            tracing::info!(target: "aola_memory", kind = "pool_expiry", released_buckets, "unused textures released");
        }
    }

'@
if (![IO.File]::ReadAllText((Join-Path $upstream $pool)).Contains('expire_idle_textures')) {
    Add-Integration $pool $getAnchor ($prune.Replace("`r`n", "`n") + "`n" + $getAnchor)
}

$frameAnchor = '            .submit_for_target(&self.descriptors, &self.target, frame_output);'
$expire = @'
        static EXPIRE_IDLE_TEXTURES: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
            std::env::var_os("AOLA_IDLE_TEXTURE_EXPIRY").is_some_and(|value| value == "1")
        });
        if *EXPIRE_IDLE_TEXTURES {
            self.texture_pool.expire_idle_textures();
        }
'@
if (![IO.File]::ReadAllText((Join-Path $upstream 'render/wgpu/src/backend.rs')).Contains('expire_idle_textures_with_budget')) {
    Add-Integration 'render/wgpu/src/backend.rs' $frameAnchor ($frameAnchor + "`n" + $expire.Replace("`r`n", "`n"))
}

$submit = '        let Some(frame_output) = self.target.get_next_texture() else {'
$timing = @'
        if tracing::enabled!(target: "aola_memory", tracing::Level::INFO) {
            thread_local! {
                static FRAME_TIMES: std::cell::RefCell<(Option<std::time::Instant>, Vec<u64>)> =
                    const { std::cell::RefCell::new((None, Vec::new())) };
            }
            FRAME_TIMES.with_borrow_mut(|(previous, samples)| {
                let now = std::time::Instant::now();
                if let Some(previous) = previous.replace(now) {
                    samples.push(now.duration_since(previous).as_micros() as u64);
                }
                if samples.len() == 120 {
                    samples.sort_unstable();
                    tracing::info!(
                        target: "aola_memory", kind = "frame_intervals",
                        p50_us = samples[59], p95_us = samples[113], p99_us = samples[118],
                        max_us = samples[119], "frame intervals"
                    );
                    samples.clear();
                }
            });
        }
'@
Add-Integration 'render/wgpu/src/backend.rs' $submit ($timing.Replace("`r`n", "`n") + "`n" + $submit)

$hintAnchor = '            memory_hints: Default::default(),'
$oldMemoryHint = @'
            memory_hints: if std::env::var_os("AOLA_COMPACT_GPU_MEMORY").is_some_and(|value| value == "1") {
                wgpu::MemoryHints::MemoryUsage
            } else {
                wgpu::MemoryHints::Performance
            },
'@
$memoryHint = @'
            memory_hints: if adapter.get_info().backend == wgpu::Backend::Vulkan
                && std::env::var_os("AOLA_COMPACT_GPU_MEMORY").map_or_else(
                    || std::env::var_os("AOLA_START_URL").is_some()
                        || std::env::var_os("AOLA_LOCAL_UI").is_some(),
                    |value| value == "1",
                )
            {
                wgpu::MemoryHints::MemoryUsage
            } else {
                wgpu::MemoryHints::Performance
            },
'@
$rendererPath = 'render/wgpu/src/backend.rs'
$previousHint = $oldMemoryHint.Replace("`r`n", "`n")
if (![IO.File]::ReadAllText((Join-Path $upstream $rendererPath)).Contains('AOLA_COMPACT_GPU_MEMORY')) {
    if ([IO.File]::ReadAllText((Join-Path $upstream $rendererPath)).Replace("`r`n", "`n").Contains($previousHint)) {
        $hintAnchor = $previousHint
    }
    Add-Integration $rendererPath $hintAnchor $memoryHint.Replace("`r`n", "`n")
}

if (![IO.File]::ReadAllText((Join-Path $upstream $pool)).Contains('expire_idle_textures_with_budget')) {
    $idleFrames = '        const IDLE_FRAMES: u64 = 180;'
    Add-Integration $pool ($idleFrames + "`n" + '        const CHECK_INTERVAL: u64 = 60;') ('        const IDLE_FRAMES: u64 = 60;' + "`n" + '        const CHECK_INTERVAL: u64 = 10;' + "`n" + '        const IDLE_BUDGET: u64 = 320 * 1024 * 1024;')
    $released = '        let released_buckets = before - self.pools.len();'
    $budget = @'
        let mut available_bytes = self.pools.iter().map(|(key, pool)| key.available_bytes(pool)).sum::<u64>();
        if available_bytes > IDLE_BUDGET {
            // Keep sizes used by the last ten frames, even above the budget.
            let mut old_buckets: Vec<_> = expiry.last_used.iter()
                .filter(|(_, used)| expiry.frame.saturating_sub(**used) >= CHECK_INTERVAL)
                .map(|(key, used)| (*used, *key))
                .collect();
            old_buckets.sort_unstable_by_key(|(used, _)| *used);
            for (_, key) in old_buckets {
                if available_bytes <= IDLE_BUDGET {
                    break;
                }
                if let Some(pool) = self.pools.remove(&key) {
                    available_bytes = available_bytes.saturating_sub(key.available_bytes(&pool));
                    expiry.last_used.remove(&key);
                }
            }
        }
'@
    Add-Integration $pool $released ($budget.Replace("`r`n", "`n") + "`n" + $released)
}
$keyStats = @'
impl TextureKey {
    fn available_bytes(
        self,
        pool: &BufferPool<(wgpu::Texture, wgpu::TextureView), AlwaysCompatible>,
    ) -> u64 {
        let Ok(items) = pool.available.lock() else { return 0 };
        let (block_width, block_height) = self.format.block_dimensions();
        (items.len() as u64)
            * u64::from(self.size.width.div_ceil(block_width))
            * u64::from(self.size.height.div_ceil(block_height))
            * u64::from(self.size.depth_or_array_layers)
            * u64::from(self.sample_count)
            * u64::from(self.format.block_copy_size(None).unwrap_or(0))
    }
}

'@
if (![IO.File]::ReadAllText((Join-Path $upstream $pool)).Contains('impl TextureKey')) {
    Add-Integration $pool $globalsKey ($keyStats.Replace("`r`n", "`n") + "`n" + $globalsKey)
}
