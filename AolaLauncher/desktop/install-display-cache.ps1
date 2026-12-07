$module = 'mod display_object;'
Add-Integration 'core/src/lib.rs' $module ($module + "`n" + 'mod aola_display_cache;')
Add-Integration 'core/src/lib.rs' 'mod aola_display_cache;' ("mod aola_display_cache;`npub mod aola_h5_pet;")
Add-Integration 'core/src/lib.rs' 'pub mod aola_h5_pet;' ("pub mod aola_h5_pet;`npub mod aola_spine;")
Copy-Item -LiteralPath "$PSScriptRoot/aola_display_cache.rs" -Destination "$upstream/core/src/aola_display_cache.rs"
Copy-Item -LiteralPath "$PSScriptRoot/aola_h5_pet.rs" -Destination "$upstream/core/src/aola_h5_pet.rs"
Copy-Item -LiteralPath "$PSScriptRoot/aola_spine.rs" -Destination "$upstream/core/src/aola_spine.rs"
Copy-Item -LiteralPath "$PSScriptRoot/aola_sr.rs" -Destination "$upstream/render/wgpu/src/aola_sr.rs"
$display = 'core/src/display_object.rs'
Add-Integration $display '    bitmap: Option<BitmapInfo>,' '    bitmap: Option<crate::aola_display_cache::CachedImage>,'
Add-Integration $display '            || self.bitmap.is_none()' '            || self.bitmap.as_ref().is_none_or(|bitmap| !bitmap.is_available())'
if (-not ((Get-Content -LiteralPath (Join-Path $upstream $display) -Raw) -match 'quantize_dim')) {
Add-Integration $display @'
        if let Some(current) = &mut self.bitmap
            && current.width == actual_width
            && current.height == actual_height
'@.Replace("`r`n", "`n") @'
        if let Some(current) = &self.bitmap
            && current.matches_dimensions(actual_width, actual_height)
'@.Replace("`r`n", "`n")
$oldImage = @'
            self.bitmap = handle.ok().map(|handle| BitmapInfo {
                width: actual_width.get(),
                height: actual_height.get(),
                handle,
            });
'@
$newImage = @'
            self.bitmap = handle.ok().map(|handle| crate::aola_display_cache::CachedImage::new(BitmapInfo {
                width: actual_width.get(),
                height: actual_height.get(),
                handle,
            }));
'@
Add-Integration $display $oldImage.Replace("`r`n", "`n") $newImage.Replace("`r`n", "`n")
}
Add-Integration $display '        self.bitmap.clone()' '        self.bitmap.as_ref().and_then(crate::aola_display_cache::CachedImage::get)'
$render = '    fn render_impl<const DRAW_FRAME: bool>(&mut self) {'
Add-Integration 'core/src/player.rs' $render ($render + "`n" + '        let _cache_frame = crate::aola_display_cache::Frame::start(DRAW_FRAME);')

$data = 'core/src/bitmap/bitmap_data.rs'
Add-Integration $data '    bitmap_handle: Option<BitmapHandle>,' '    bitmap_handle: Option<crate::aola_display_cache::CachedImage>,'
Add-Integration $data @'
        if let Some(ref handle) = self.bitmap_handle {
            return Ok(handle.clone());
        }
'@.Replace("`r`n", "`n") @'
        if let Some(image) = self.bitmap_handle.as_ref().and_then(crate::aola_display_cache::CachedImage::get) {
            return Ok(image.handle);
        }
'@.Replace("`r`n", "`n")
Add-Integration $data '            self.bitmap_handle = Some(handle.clone());' @'
            self.bitmap_handle = Some(crate::aola_display_cache::CachedImage::new_cpu_backed(
                ruffle_render::bitmap::BitmapInfo { handle: handle.clone(), width: self.width(), height: self.height() },
            ));
'@.Replace("`r`n", "`n")
$setDirty = '        self.dirty_state = DirtyState::GpuModified(sync_handle, region);'
$pin = @'
        if let Some(image) = &self.bitmap_handle {
            image.set_gpu_authoritative(true);
        }
'@
Add-Integration $data $setDirty ($pin.Replace("`r`n", "`n") + "`n" + $setDirty)
$resolved = '                        .expect("Failed to sync BitmapData");'
$unpin = @'
                    if let Some(image) = &write.bitmap_handle {
                        image.set_gpu_authoritative(false);
                    }
'@
Add-Integration $data ($resolved + "`n" + '                    write.dirty_state = DirtyState::Clean;') ($resolved + "`n" + '                    write.dirty_state = DirtyState::Clean;' + "`n" + $unpin.Replace("`r`n", "`n"))
$overwrite = "                    write.dirty_state = DirtyState::Clean;`n                    Some(rect)"
Add-Integration $data $overwrite ('                    write.dirty_state = DirtyState::Clean;' + "`n" + $unpin.Replace("`r`n", "`n") + "`n" + '                    Some(rect)')
