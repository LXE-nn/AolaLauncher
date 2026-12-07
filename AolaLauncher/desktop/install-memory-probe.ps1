$tick = '    pub fn tick(&mut self, dt: FloatDuration) {'
$flashProbe = @'
        if tracing::enabled!(target: "aola_memory", tracing::Level::INFO) {
            thread_local! {
                static LAST_MEMORY_SAMPLE: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
            }
            let now = std::time::Instant::now();
            LAST_MEMORY_SAMPLE.with(|last| {
                if last.get().is_some_and(|previous| now.duration_since(previous).as_secs() < 1) {
                    return;
                }
                last.set(Some(now));
                let (films, swf_bytes) = self.enter_arena(|_, root, _| {
                    root.library.known_movies().fold((0usize, 0usize), |(count, bytes), movie| {
                        (count + 1, bytes.saturating_add(movie.data().len()))
                    })
                });
                let arena = self.gc_arena.borrow();
                tracing::info!(
                    target: "aola_memory", kind = "flash",
                    movies = films, retained_swf_bytes = swf_bytes,
                    gc_objects = arena.metrics().total_gc_count(),
                    gc_debt = arena.metrics().allocation_debt(),
                    gc_phase = ?arena.collection_phase(),
                    "memory sample"
                );
            });
        }
'@
if (![IO.File]::ReadAllText((Join-Path $upstream 'core/src/player.rs')).Contains('root.library.known_movies(mc)')) {
    Add-Integration 'core/src/player.rs' $tick ($tick + "`n" + $flashProbe.Replace("`r`n", "`n"))
}

$poolStart = 'impl TexturePool {'
$poolMethod = @'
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
'@
Add-Integration 'render/wgpu/src/buffer_pool.rs' $poolStart ($poolStart + "`n" + $poolMethod.Replace("`r`n", "`n"))

$gpuAnchor = '        self.offscreen_texture_pool = TexturePool::new();'
$gpuProbe = @'
        if tracing::enabled!(target: "aola_memory", tracing::Level::INFO) {
            thread_local! {
                static LAST_GPU_SAMPLE: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
            }
            let now = std::time::Instant::now();
            LAST_GPU_SAMPLE.with(|last| {
                if last.get().is_some_and(|previous| now.duration_since(previous).as_secs() < 2) {
                    return;
                }
                last.set(Some(now));
                let report = self.descriptors.device.generate_allocator_report();
                let (pooled_textures, pooled_texture_bytes) = self.texture_pool.available_texture_stats();
                let (offscreen_textures, offscreen_texture_bytes) = self.offscreen_texture_pool.available_texture_stats();
                tracing::info!(
                    target: "aola_memory", kind = "render",
                    api = ?self.descriptors.backend,
                    width = self.target.width(), height = self.target.height(),
                    meshes = self.meshes.len(),
                    pooled_textures, pooled_texture_bytes, offscreen_textures, offscreen_texture_bytes,
                    allocator_report = report.is_some(),
                    gpu_alloc_bytes = report.as_ref().map_or(0, |r| r.total_allocated_bytes),
                    gpu_reserved_bytes = report.as_ref().map_or(0, |r| r.total_reserved_bytes),
                    "memory sample"
                );
            });
        }
'@
$gpuAnchor = '        if !*EXPIRE_IDLE_TEXTURES {'
if (![IO.File]::ReadAllText((Join-Path $upstream 'render/wgpu/src/backend.rs')).Contains('static LAST_GPU_SAMPLE')) {
    Add-Integration 'render/wgpu/src/backend.rs' $gpuAnchor ($gpuProbe.Replace("`r`n", "`n") + "`n" + $gpuAnchor)
}

$loadAnchor = '        let handle = self.0.insert(loader);'
Add-Integration 'core/src/loader.rs' $loadAnchor ($loadAnchor + "`n" + '        tracing::debug!(target: "aola_memory", kind = "load_begin", pending = self.0.len(), "loader event");')
$finishAnchor = '        self.0.remove(handle);'
Add-Integration 'core/src/loader.rs' $finishAnchor ($finishAnchor + "`n" + '        tracing::debug!(target: "aola_memory", kind = "load_end", pending = self.0.len(), "loader event");')
$unloadAnchor = "    loader_info.unload(activation.context);`n`n    Ok(Value::Undefined)`n}`n`npub fn unload_and_stop"
Add-Integration 'core/src/avm2/globals/flash/display/loader.rs' $unloadAnchor ('    tracing::debug!(target: "aola_memory", kind = "unload", "loader event");' + "`n" + $unloadAnchor)

$windowAnchor = '    pub fn window_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {'
$mark = @'
        if tracing::enabled!(target: "aola_memory", tracing::Level::INFO)
            && matches!(&event, WindowEvent::KeyboardInput {
                event: KeyEvent { logical_key: Key::Named(NamedKey::F8),
                    state: ElementState::Pressed, repeat: false, .. },
                is_synthetic: false, ..
            })
        {
            static MARKER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let step = MARKER.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            tracing::info!(target: "aola_memory", kind = "marker", step, "manual marker");
            return;
        }
'@
Add-Integration 'desktop/src/app.rs' $windowAnchor ($windowAnchor + "`n" + $mark.Replace("`r`n", "`n"))

$playerProbe = @'
    /// Compare the arena before and after a fresh, complete collection.
    pub fn aola_compare_gc(&self) {
        let start = std::time::Instant::now();
        let mut arena = self.gc_arena.borrow_mut();
        let before = arena.metrics().total_gc_count();
        let phase = arena.collection_phase();
        tracing::info!(target: "aola_memory", kind = "gc_begin", gc_objects = before, ?phase, "manual gc");
        if !matches!(phase, gc_arena::arena::CollectionPhase::Sleeping) {
            arena.finish_cycle();
        }
        let after_pending_cycle = arena.metrics().total_gc_count();
        arena.finish_cycle();
        let after = arena.metrics().total_gc_count();
        drop(arena);
        let movies = self.enter_arena(|_, root, _| root.library.known_movies().count());
        tracing::info!(
            target: "aola_memory", kind = "gc_end",
            before, after_pending_cycle, after, movies, elapsed_ms = start.elapsed().as_millis() as u64,
            "manual gc"
        );
    }

'@
if (![IO.File]::ReadAllText((Join-Path $upstream 'core/src/player.rs')).Contains('pub fn aola_compare_gc(')) {
    Add-Integration 'core/src/player.rs' $tick ($playerProbe.Replace("`r`n", "`n") + "`n" + $tick)
}

$redrawAnchor = '        if matches!(event, WindowEvent::RedrawRequested) {'
$manualGc = @'
        if tracing::enabled!(target: "aola_memory", tracing::Level::INFO)
            && matches!(&event, WindowEvent::KeyboardInput {
                event: KeyEvent { logical_key: Key::Named(NamedKey::F9),
                    state: ElementState::Pressed, repeat: false, .. },
                is_synthetic: false, ..
            })
        {
            if let Some(player) = self.player.get() {
                player.aola_compare_gc();
            }
            return;
        }
'@
Add-Integration 'desktop/src/app.rs' $redrawAnchor ($manualGc.Replace("`r`n", "`n") + "`n" + $redrawAnchor)

$libraryInsert = '            .or_insert_with(|| MovieLibrary::new(movie))'
$trackedInsert = @'
            .or_insert_with(|| {
                if tracing::enabled!(target: "aola_memory", tracing::Level::DEBUG) {
                    tracing::debug!(target: "aola_memory", kind = "movie_register",
                        movie_id = std::hash::BuildHasher::hash_one(&std::hash::BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default(), movie),
                        bytes = movie.data().len(), "registered movie");
                }
                MovieLibrary::new(movie)
            })
'@
if (![IO.File]::ReadAllText((Join-Path $upstream 'core/src/library.rs')).Contains('struct MovieLibraryEntry')) {
    Add-Integration 'core/src/library.rs' $libraryInsert $trackedInsert.Replace("`r`n", "`n")
}

$unloadContent = '        let content = loader.child_by_index(0);'
$trackedUnload = @'
        if tracing::enabled!(target: "aola_memory", tracing::Level::DEBUG)
            && let Some(child) = content
        {
            let movie = child.movie();
            tracing::debug!(target: "aola_memory", kind = "movie_detach",
                movie_id = std::hash::BuildHasher::hash_one(&std::hash::BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default(), movie),
                bytes = movie.data().len(), in_library = context.library.library_for_movie(movie, context.gc()).is_some(),
                "detaching movie");
        }
'@
if (![IO.File]::ReadAllText((Join-Path $upstream 'core/src/avm2/object/loaderinfo_object.rs')).Contains('kind = "movie_detach"')) {
    Add-Integration 'core/src/avm2/object/loaderinfo_object.rs' $unloadContent ($unloadContent + "`n" + $trackedUnload.Replace("`r`n", "`n"))
}
