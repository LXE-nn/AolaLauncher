$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$upstream = Join-Path $root 'upstream/ruffle'
function Add-Integration($Relative, $Before, $After) {
    $file = Join-Path $upstream $Relative
    $content = [IO.File]::ReadAllText($file).Replace("`r`n","`n")
    if ($content.Contains($After)) { return }
    $index = $content.IndexOf($Before, [StringComparison]::Ordinal)
    if ($index -lt 0 -or $index -ne $content.LastIndexOf($Before,[StringComparison]::Ordinal)) {
        throw "无法唯一定位接入点 $Relative"
    }
    [IO.File]::WriteAllText($file,$content.Replace($Before,$After))
}
Add-Integration 'desktop/src/backends/ui.rs' '        let canonical = self.font_database.faces().find_map(|face| {' @'
        let latin_with_chinese_text = std::env::var_os("AOLA_START_URL").is_some()
            && matches!(lowercase_name, "times new roman" | "timesnewromanpsmt" | "arial" | "arialmt" | "verdana" | "tahoma" | "elephant");
        let preferred = if cfg!(windows) && latin_with_chinese_text {
            ["Microsoft YaHei", "SimSun"].into_iter().find(|name| {
                self.font_database.query(&fontdb::Query {
                    families: &[Family::Name(name)],
                    weight,
                    style,
                    ..Default::default()
                }).is_some()
            }).map(str::to_owned)
        } else {
            None
        };
        let canonical = preferred.or_else(|| self.font_database.faces().find_map(|face| {
'@
Add-Integration 'desktop/src/backends/ui.rs' "                .map(|(fam, _)| fam.clone())`n        });" "                .map(|(fam, _)| fam.clone())`n        }));"
Add-Integration 'desktop/src/backends/ui.rs' "                face,`n                self.device_font_renderer," "                face,`n                is_bold,`n                is_italic,`n                self.device_font_renderer,"
Add-Integration 'desktop/src/backends/ui.rs' "    face: &FaceInfo,`n    device_font_renderer: DeviceFontRenderer," "    face: &FaceInfo,`n    is_bold: bool,`n    is_italic: bool,`n    device_font_renderer: DeviceFontRenderer,"
$faceStyle = "    let is_bold = face.weight > fontdb::Weight::NORMAL;`n    let is_italic = face.style != fontdb::Style::Normal;"
$queryStyle = '    // Register under the style the SWF asked for, even if fontdb chose a substitute face.'
Add-Integration 'desktop/src/backends/ui.rs' $faceStyle $queryStyle
Add-Integration 'desktop/src/player.rs' '                    "Times New Roman".into(),' "                    `"SimSun`".into(),`n                    `"Microsoft YaHei`".into(),`n                    `"Times New Roman`".into(),"
Add-Integration 'desktop/src/player.rs' '                    "Arial".into(),' "                    `"Microsoft YaHei`".into(),`n                    `"SimHei`".into(),`n                    `"Arial`".into(),"
Add-Integration 'desktop/src/main.rs' 'mod cli;' "mod cli;`nmod aola_window;"
Copy-Item "$PSScriptRoot/aola_window.rs" "$upstream/desktop/src/aola_window.rs"
Add-Integration 'desktop/src/custom_event.rs' '    ExitRequested,' "    ExitRequested,`n    AolaWindowScale(u16),"
$viewMenuStart = '        ui.menu_button(text(locale, "view-menu"), |ui| {'
Add-Integration 'desktop/src/gui/menu_bar.rs' $viewMenuStart ($viewMenuStart + "`n            crate::aola_window::show_scale_menu(ui, &self.event_loop);")
$beforeClamp = '            let window_size = Size::clamp('
$aolaMetadata = @'
            crate::aola_window::set_movie_size(movie_width, movie_height);
            let window_size = if crate::aola_window::enabled()
                && self.preferred_width.is_none()
                && self.preferred_height.is_none()
                && !self.start_fullscreen
            {
                crate::aola_window::centered_size(self.gui.window(), height_offset).into()
            } else {
                window_size
            };
'@
Add-Integration 'desktop/src/app.rs' $beforeClamp ($aolaMetadata.Replace("`r`n", "`n") + "`n" + $beforeClamp)
$openEvent = '            (Some(main_window), RuffleEvent::AolaLogin(desc, options, session)) => {'
$aolaWindowEvents = @'
            (Some(main_window), RuffleEvent::AolaWindowScale(scale)) => {
                let menu = if main_window.no_gui { 0.0 } else { MENU_HEIGHT as f64 };
                if let Some(size) = crate::aola_window::apply_scale(main_window.gui.window(), scale, menu) {
                    main_window.window_event(event_loop, WindowEvent::Resized(size));
                }
            }

'@
if (-not ((Get-Content -LiteralPath (Join-Path $upstream 'desktop/src/app.rs') -Raw) -match 'RuffleEvent::AolaWindowScale')) {
    Add-Integration 'desktop/src/app.rs' $openEvent ($aolaWindowEvents.Replace("`r`n", "`n") + "`n" + $openEvent)
}
$coreLib = Join-Path $upstream 'core/src/lib.rs'
if ([IO.File]::ReadAllText($coreLib).Contains("mod battle_visuals;") -and ![IO.File]::ReadAllText($coreLib).Contains("pub mod battle_visuals;")) {
    Add-Integration 'core/src/lib.rs' 'mod battle_visuals;' 'pub mod battle_visuals;'
} elseif (![IO.File]::ReadAllText($coreLib).Contains("pub mod battle_visuals;")) {
    Add-Integration 'core/src/lib.rs' 'pub mod bitmap;' "pub mod bitmap;`npub mod battle_visuals;"
}
Copy-Item "$PSScriptRoot/battle_visuals.rs" "$upstream/core/src/battle_visuals.rs"
Add-Integration 'core/src/lib.rs' 'pub mod battle_visuals;' "pub mod battle_visuals;`nmod battle_action;"
Copy-Item "$PSScriptRoot/battle_action.rs" "$upstream/core/src/battle_action.rs"
$functionEntry = '    let caller_dxns = activation.default_xml_namespace();'
Add-Integration 'core/src/avm2.rs' 'mod method;' "mod method;`nmod battle_skill_trace;"
Copy-Item "$PSScriptRoot/battle_skill_trace.rs" "$upstream/core/src/avm2/battle_skill_trace.rs"
$skillTraceCall = "    super::battle_skill_trace::trace_skill_method(method, receiver, activation.context.root_swf.url());`n`n"
$oldFunctionEntry = $skillTraceCall + $functionEntry
$itemMovieHook = @'
    if let Some(result) = super::battle_skill_trace::skip_item_movie(method, receiver, user_arguments, activation) {
        return result;
    }
'@
$functionSource = [IO.File]::ReadAllText((Join-Path $upstream 'core/src/avm2/function.rs')).Replace("`r`n", "`n")
if (-not $functionSource.Contains('battle_skill_trace::skip_item_movie')) {
    $functionAnchor = if ($functionSource.Contains($oldFunctionEntry)) { $oldFunctionEntry } else { $functionEntry }
    Add-Integration 'core/src/avm2/function.rs' $functionAnchor ($skillTraceCall + $itemMovieHook.Replace("`r`n", "`n") + "`n`n" + $functionEntry)
}
$staticPropertyOp = 'Op::GetPropertyStatic { multiname } => self.op_get_property_static(*multiname),'
Add-Integration 'core/src/avm2/activation.rs' $staticPropertyOp 'Op::GetPropertyStatic { multiname } => self.op_get_property_static(*multiname, method),'
$getStaticProperty = @'
    fn op_get_property_static(
        &mut self,
        multiname: Gc<'gc, Multiname<'gc>>,
    ) -> Result<(), Error<'gc>> {
        // default path for static names
        let object = self.pop_stack().null_check(self, Some(&multiname))?;

        let value = object.get_property(&multiname, self)?;
'@
$getStaticProperty = $getStaticProperty.Replace("`r`n", "`n")
$skipSkillProperty = @'
        let visuals = crate::battle_visuals::options();
        let value = if (visuals.skip_skill_movie || visuals.passive_followup || visuals.contract_attack)
            && let Some(name) = multiname.local_name()
        {
            super::battle_skill_trace::skill_movie_option(method, &name, value, self.context.root_swf.url())
        } else {
            value
        };
'@
$getStaticWithMethod = $getStaticProperty.Replace("        multiname: Gc<'gc, Multiname<'gc>>,`n", "        multiname: Gc<'gc, Multiname<'gc>>,`n        method: Method<'gc>,`n")
Add-Integration 'core/src/avm2/activation.rs' $getStaticProperty ($getStaticWithMethod + "`n" + $skipSkillProperty.Replace("`r`n", "`n"))
$anchor = '    options: RenderOptions,
) {'
$oldBattleProbe = $anchor + '
    if crate::battle_visuals::probe_enabled() && let Some(clip) = this.as_movie_clip() {
        let class_name = |object: Avm2StageObject<''gc>| {
            object.instance_class().name().to_qualified_name_err_message(context.gc_context)
                .to_utf8_lossy().into_owned()
        };
        let class = this.object2().map(class_name).unwrap_or_else(|| "timeline".to_owned());
        let parent = this.parent().and_then(|object| object.object2()).map(class_name)
            .unwrap_or_else(|| "none".to_owned());
        let asset = crate::battle_visuals::candidate_asset(this.movie().url())
            .unwrap_or_else(|| "embedded".to_owned());
        if crate::battle_visuals::probe_active() || crate::battle_visuals::relevant(&asset, &class, &parent) {
            crate::battle_visuals::observe(asset, this.id(), clip.header_frames(), &class, &parent);
        }
    }'
$battleRender = @'
    let probe = crate::battle_visuals::probe_enabled() || crate::battle_visuals::probe_active();
    let visuals = crate::battle_visuals::options();
    if (probe || visuals.enabled()) && let Some(clip) = this.as_movie_clip() {
        let object = this.object2();
        let can_hide = visuals.enabled()
            && !context.is_offscreen
            && this.maskee().is_none()
            && object.is_some_and(|object| {
                let local = object.instance_class().name().local_name();
                visuals.matches_clip_name(&local.to_utf8_lossy())
            });
        if probe || can_hide {
            let class_name = |object: Avm2StageObject<'gc>| {
                object.instance_class().name().to_qualified_name_err_message(context.gc_context)
                    .to_utf8_lossy().into_owned()
            };
            let class = object.map(class_name).unwrap_or_else(|| "timeline".to_owned());
            let parent = this.parent().and_then(|object| object.object2()).map(class_name)
                .unwrap_or_else(|| "none".to_owned());
            if probe {
                let asset = crate::battle_visuals::candidate_asset(this.movie().url())
                    .unwrap_or_else(|| "embedded".to_owned());
                if crate::battle_visuals::probe_active() || crate::battle_visuals::relevant(&asset, &class, &parent) {
                    crate::battle_visuals::observe(asset, this.id(), clip.header_frames(), &class, &parent);
                }
            }
            if can_hide && context.stage.root_clip()
                .is_some_and(|root| visuals.hides(root.movie().url(), &class, &parent))
            {
                crate::battle_visuals::observe_hidden(&class);
                return;
            }
        }
    }
'@
$displaySource = [IO.File]::ReadAllText((Join-Path $upstream 'core/src/display_object.rs')).Replace("`r`n", "`n")
$oldBattleProbe = $oldBattleProbe.Replace("`r`n", "`n")
$anchor = $anchor.Replace("`r`n", "`n")
$renderAnchor = if ($displaySource.Contains($oldBattleProbe)) { $oldBattleProbe } else { $anchor }
Add-Integration 'core/src/display_object.rs' $renderAnchor ($anchor + "`n" + $battleRender.Replace("`r`n", "`n"))
$maskCheck = '    if options.skip_masks && this.maskee().is_some() {'
$standingPose = @'
    if visuals.standing_pose
        && options.apply_transform
        && options.apply_matrix
        && !context.is_offscreen
        && this.maskee().is_none()
        && this.masker().is_none()
        && crate::battle_action::render_standing_pose(this, context)
    {
        return;
    }
'@
Add-Integration 'core/src/display_object.rs' $maskCheck ($standingPose.Replace("`r`n", "`n") + "`n" + $maskCheck)
Add-Integration 'desktop/Cargo.toml' '[dependencies]' "[dependencies]`nserde_json = `"1`""
$lock = [IO.File]::ReadAllText((Join-Path $upstream 'Cargo.lock')).Replace("`r`n","`n")
$entry = [regex]::Match($lock,'(?s)name = "ruffle_desktop".*?(?=\n\[\[package\]\])').Value
if (!$entry) { throw '缺少桌面播放器锁文件条目' }
if (!$entry.Contains('"serde_json"')) {
    Add-Integration 'Cargo.lock' $entry ($entry.Replace('dependencies = [',"dependencies = [`n `"serde_json`","))
}
Add-Integration 'desktop/src/main.rs' 'mod backends;' "mod backends;`nmod insight;`nmod insight_panel;"
Add-Integration 'desktop/src/gui.rs' '        self.dialogs.show(&locale, egui_ctx, player.as_deref_mut());' "        crate::insight_panel::show(egui_ctx);`n        self.dialogs.show(&locale, egui_ctx, player.as_deref_mut());"
$guiEvent = '        if self.gui.handle_event(&event) {'
$insightShortcut = @'
        if let WindowEvent::KeyboardInput {
            event: KeyEvent {
                logical_key: Key::Named(NamedKey::F1),
                state,
                repeat,
                ..
            },
            is_synthetic: false,
            ..
        } = &event
        {
            if *state == ElementState::Pressed && !*repeat {
                let _ = self.event_loop_proxy.send_event(RuffleEvent::AolaPanel);
            }
            return;
        }

'@
Add-Integration 'desktop/src/app.rs' $guiEvent ($insightShortcut.Replace("`r`n", "`n") + "`n" + $guiEvent)
Add-Integration 'desktop/src/player.rs' '        if opt.player.dummy_external_interface.unwrap_or_default() {' "        crate::insight_panel::clear();`n        if opt.player.dummy_external_interface.unwrap_or_default() {"
Add-Integration 'desktop/src/backends/external_interface.rs' '    ) -> ExternalValue {' "    ) -> ExternalValue {`n        if name == `"fightinfo`" {`n            crate::insight_panel::receive(args);`n            return ExternalValue::Undefined;`n        }"
Copy-Item -LiteralPath "$root/src/insight.rs","$PSScriptRoot/insight_panel.rs" -Destination "$upstream/desktop/src"
Add-Integration 'desktop/src/main.rs' 'mod insight_panel;' "mod insight_panel;`nmod login_bridge;"
Add-Integration 'desktop/src/backends/external_interface.rs' '        if let Some(ref url) = self.spoof_url
            // Check' "        if let Some(result) = crate::login_bridge::call(&self.aola, _context.root_swf.url(), name, args) {`n            return result;`n        }`n        if let Some(ref url) = self.spoof_url`n            // Check"
Copy-Item -LiteralPath "$PSScriptRoot/login_bridge.rs" -Destination "$upstream/desktop/src"
Add-Integration 'desktop/src/main.rs' 'mod login_bridge;' "mod login_bridge;`nmod recording;"
Copy-Item -LiteralPath "$root/src/recording.rs" -Destination "$upstream/desktop/src"
Add-Integration 'desktop/src/main.rs' 'mod recording;' "mod recording;`nmod perf;"
Add-Integration 'desktop/src/app.rs' '                main_window.on_metadata(swf_header)' "                crate::perf::metadata();`n                main_window.on_metadata(swf_header)"
Add-Integration 'desktop/src/gui/controller.rs' '        self.descriptors.queue.present(surface_texture);' "        self.descriptors.queue.present(surface_texture);`n        crate::perf::presented(&self.window);"
Copy-Item -LiteralPath "$PSScriptRoot/perf.rs" -Destination "$upstream/desktop/src"
$patch = Join-Path $PSScriptRoot 'navigator.patch'
$navigatorFile = Join-Path $upstream 'frontend-utils/src/backends/navigator.rs'
$navigatorAlreadyPatched = (Test-Path $navigatorFile) -and ([IO.File]::ReadAllText($navigatorFile).Contains('mod socket_preamble;'))
if (-not $navigatorAlreadyPatched) {
    git -C $upstream apply --reverse --check --quiet $patch 2>$null
    if ($LASTEXITCODE) {
        git -C $upstream apply --check $patch
        if ($LASTEXITCODE) { throw 'navigator source differs from pinned revision and installed patch' }
        git -C $upstream apply $patch
        if ($LASTEXITCODE) { throw 'navigator patch failed' }
    }
}
Copy-Item "$PSScriptRoot/socket_preamble.rs" "$upstream/frontend-utils/src/backends/navigator/socket_preamble.rs"
Copy-Item "$PSScriptRoot/flash_policy.rs" "$upstream/frontend-utils/src/backends/navigator/flash_policy.rs"
Copy-Item "$PSScriptRoot/asset_trace.rs" "$upstream/frontend-utils/src/backends/navigator/asset_trace.rs"
$feature = 'navigator = ["fs", "dep:async-io", "dep:tokio"]'
$installedFeature = 'navigator = ["fs", "dep:async-io", "dep:tokio", "dep:roxmltree"]'
if ([IO.File]::ReadAllText((Join-Path $upstream 'frontend-utils/Cargo.toml')).Contains($installedFeature)) {
    $feature = $installedFeature
}
Add-Integration 'frontend-utils/Cargo.toml' $feature 'navigator = ["fs", "dep:async-io", "dep:tokio", "dep:roxmltree", "dep:sha2"]'
$assetDependencies = "[dependencies]`nroxmltree = { version = `"0.20.0`", optional = true }"
Add-Integration 'frontend-utils/Cargo.toml' '[dependencies]' $assetDependencies
Add-Integration 'frontend-utils/Cargo.toml' $assetDependencies ($assetDependencies + "`nsha2 = { workspace = true, optional = true }")
$lock = [IO.File]::ReadAllText((Join-Path $upstream 'Cargo.lock')).Replace("`r`n","`n")
$entry = [regex]::Match($lock,'(?s)name = "ruffle_frontend_utils".*?(?=\n\[\[package\]\])').Value
if (!$entry) { throw '缺少前端工具锁文件条目' }
if (!$entry.Contains('"roxmltree"')) {
    Add-Integration 'Cargo.lock' $entry ($entry.Replace(' "reqwest",'," `"reqwest`",`n `"roxmltree`","))
}
$lock = [IO.File]::ReadAllText((Join-Path $upstream 'Cargo.lock')).Replace("`r`n","`n")
$entry = [regex]::Match($lock,'(?s)name = "ruffle_frontend_utils".*?(?=\n\[\[package\]\])').Value
if (!$entry.Contains('"sha2"')) {
    Add-Integration 'Cargo.lock' $entry ($entry.Replace(' "ruffle_render",'," `"ruffle_render`",`n `"sha2`","))
}
$anchor = '            let event_name = event.event().event_type();'
Add-Integration 'core/src/avm2/events.rs' $anchor ($anchor + '
            if matches!(event_name.to_string().as_str(), "socketData" | "connect" | "close") {
                tracing::warn!(target: "aola_transport", "socket event handler failed event={}", event_name);
            }')
$anchor = '        if amnt > buf.len() {'
Add-Integration 'core/src/avm2/object/socket_object.rs' $anchor ($anchor + '
            tracing::warn!(target: "aola_transport", "short read requested={} available={}", amnt, buf.len());')
$anchor = '                            Avm2::dispatch_event(activation.context, progress_evt, target.into());'
Add-Integration 'core/src/socket.rs' $anchor ('                            let available = target.read_buffer().len();
' + $anchor + '
                            tracing::info!(target: "aola_transport", "socketData returned available_before={} remaining={}", available, target.read_buffer().len());')
$anchor = '        let socket = Socket::new(SocketKind::Avm2(target), sender);'
Add-Integration 'core/src/socket.rs' $anchor ('        tracing::info!(target: "aola_transport", "AVM2 connect requested port={}", port);
' + $anchor)
$anchor = '                SocketAction::Close(handle) => {'
Add-Integration 'core/src/socket.rs' $anchor ($anchor + '
                    tracing::info!(target: "aola_transport", "close queued to movie alive={}", context.sockets.sockets.contains_key(handle));')
$anchor = '                            Avm2::dispatch_event(context, close_evt, target.into());'
Add-Integration 'core/src/socket.rs' $anchor ('                            tracing::info!(target: "aola_transport", "dispatching AVM2 socket close");
' + $anchor)
$anchor = '    if !handlers.is_empty() {
        evtmut.set_target(real_target);'
Add-Integration 'core/src/avm2/events.rs' $anchor ('    if name.to_string() == "close" {
        tracing::info!(target: "aola_transport", "close event listeners={}", handlers.len());
    }
' + $anchor)
$anchor = '        sockets.send(handle, data)'
Add-Integration 'core/src/avm2/globals/flash/net/socket.rs' $anchor ('        tracing::info!(target: "aola_transport", "flush handle={:?} bytes={}", handle, len);
' + $anchor)
$anchor = '            if let Err(e) = sender.borrow().try_send(data) {'
Add-Integration 'core/src/socket.rs' $anchor ('            tracing::info!(target: "aola_transport", "enqueue handle={:?} bytes={}", handle, data.len());
' + $anchor)
Add-Integration 'desktop/src/custom_event.rs' '    CloseFile,' "    AolaLogin(ContentDescriptor, Box<LaunchOptions>, crate::login_bridge::Session),`n    CloseFile,"
Add-Integration 'desktop/src/app.rs' '            (Some(main_window), RuffleEvent::Open(desc, options)) => {' "            (Some(main_window), RuffleEvent::AolaLogin(desc, options, session)) => {`n                crate::login_bridge::accept(session);`n                main_window.gui.create_movie(&mut main_window.player, *options, desc);`n            }`n`n            (Some(main_window), RuffleEvent::Open(desc, options)) => {"
Add-Integration 'desktop/src/backends/external_interface.rs' '    pub spoof_url: Option<Url>,' "    pub spoof_url: Option<Url>,`n    pub aola: crate::login_bridge::LoginBridge,"
Add-Integration 'desktop/src/player.rs' '                spoof_url: opt.player.spoof_url.clone(),' "                spoof_url: opt.player.spoof_url.clone(),`n                aola: crate::login_bridge::LoginBridge {`n                    event_loop: event_loop.clone(),`n                    movie: content_descriptor.clone(),`n                    options: opt.as_ref().clone(),`n                    busy: Default::default(),`n                },"
. "$PSScriptRoot/install-control-panel.ps1"
. "$PSScriptRoot/install-memory-probe.ps1"
. "$PSScriptRoot/install-memory-candidate.ps1"
. "$PSScriptRoot/install-native-memory-probe.ps1"
. "$PSScriptRoot/install-display-cache.ps1"
 
Copy-Item -LiteralPath "$PSScriptRoot/aola_spine_compat.rs","$PSScriptRoot/aola_local_appearance.rs" -Destination "$upstream/core/src"

Add-Integration 'desktop/src/gui/controller.rs' '        self.render_window(player, None);' @'
        #[cfg(windows)]
        if player.is_some(){crate::aola_mod_ui::play_cutin(&self.window);}
        self.render_window(player, None);
'@

# Keep the Ruffle motion module synchronized with the desktop source.
foreach ($check in @(
    @('core/src/lib.rs','pub mod aola_motion_interp;'),
    @('desktop/src/app.rs','fn advance_player('),
    @('core/src/player.rs','pub fn set_local_playback_rate('),
    @('core/src/display_object.rs','aola_motion_interp::resolve_render_transform'),
    @('core/src/context.rs','pub script_clock:')
)) {
    if (![IO.File]::ReadAllText((Join-Path $upstream $check[0])).Contains($check[1])) {
        throw "Missing patched Ruffle file $($check[0]). Restore the project source snapshot before building."
    }
}
Copy-Item -LiteralPath "$PSScriptRoot/aola_motion_interp.rs" -Destination "$upstream/core/src/aola_motion_interp.rs"
