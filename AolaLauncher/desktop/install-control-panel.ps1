Add-Integration 'core/src/lib.rs' 'pub mod aola_spine;' @'
pub mod aola_spine;
pub mod aola_local_appearance;
'@
Copy-Item -LiteralPath "$PSScriptRoot/aola_local_appearance.rs" -Destination "$upstream/core/src/aola_local_appearance.rs" -Force
Add-Integration 'desktop/src/main.rs' '    subscriber.init();' @'
    subscriber.init();
    let _ = std::thread::Builder::new().name("aola-custom-appearance".into()).spawn(ruffle_core::aola_local_appearance::restore);
'@
$events = '    AolaWindowScale(u16),'
Add-Integration 'desktop/src/main.rs' 'mod aola_window;' "mod aola_window;`nmod aola_mod_ui;`nmod aola_plugins;`nmod developer_panel;`nmod packet_lab;"
Copy-Item -LiteralPath "$PSScriptRoot/aola_catalog.rs","$PSScriptRoot/aola_mod_ui.rs","$PSScriptRoot/aola_plugins.rs","$PSScriptRoot/developer_panel.rs","$PSScriptRoot/packet_lab.rs" -Destination "$upstream/desktop/src" -Force
Copy-Item -LiteralPath "$PSScriptRoot/aola_packet_tap.rs" -Destination "$upstream/core/src/aola_packet_tap.rs" -Force
Copy-Item -LiteralPath "$PSScriptRoot/aola_avm2_hook.rs" -Destination "$upstream/core/src/avm2/aola_avm2_hook.rs" -Force
$controller = 'desktop/src/gui/controller.rs'
Add-Integration $controller '    descriptors: Arc<Descriptors>,' "    descriptors: Arc<Descriptors>,`n    system_fonts: FontDefinitions,"
Add-Integration $controller "        no_gui: bool,`n    ) -> anyhow::Result<Self> {" "        no_gui: bool,`n        shared: Option<&Self>,`n    ) -> anyhow::Result<Self> {"
$deviceSetup = "        let (instance, backend) =`n"
$sharedSetup = @'
        let (surface, descriptors) = if let Some(main) = shared {
            let descriptors = main.descriptors.clone();
            let surface = descriptors.wgpu_instance.create_surface(window.clone())?;
            (surface, descriptors)
        } else {
            let (instance, backend) =
                select_wgpu_backend(preferences.graphics_backends().into(), &window)?;
            let surface = instance.create_surface(window.clone())?;
            let (adapter, device, queue) = futures::executor::block_on(request_adapter_and_device(
                backend,
                &instance,
                Some(&surface),
                preferences.graphics_power_preference().into(),
            ))
            .map_err(|e| anyhow!(e.to_string()))?;
            let adapter_info = adapter.get_info();
            tracing::info!(
                "Using graphics API {} on {} (type: {:?})",
                adapter_info.backend.to_str(),
                adapter_info.name,
                adapter_info.device_type
            );
            let descriptors = Arc::new(Descriptors::new(instance, adapter, device, queue));
            (surface, descriptors)
        };
        let device = &descriptors.device;
'@
$controllerPath = Join-Path $upstream $controller
$controllerSource = [IO.File]::ReadAllText($controllerPath).Replace("`r`n", "`n")
if (!$controllerSource.Contains('let (surface, descriptors) = if let Some(main) = shared')) {
    $start = $controllerSource.IndexOf($deviceSetup, [StringComparison]::Ordinal)
    $end = $controllerSource.IndexOf('        let preferred_formats = [', [StringComparison]::Ordinal)
    if ($start -lt 0 -or $end -le $start) { throw '无法定位 GPU 初始化' }
    Add-Integration $controller $controllerSource.Substring($start, $end - $start) ($sharedSetup.Replace("`r`n", "`n") + "`n")
}
Add-Integration $controller 'surface.get_capabilities(&adapter).formats' 'surface.get_capabilities(&descriptors.adapter).formats'
Add-Integration $controller '            &device,' '            device,'
Add-Integration $controller "        let descriptors = Descriptors::new(instance, adapter, device, queue);`n        let egui_ctx" "        // Each window keeps its own egui context.`n        let egui_ctx"
Add-Integration $controller "        let descriptors = Arc::new(descriptors);`n        let gui" "        // Surface resources belong to this window.`n        let gui"
Add-Integration $controller "        let system_fonts = load_system_fonts(font_database, preferences.language());`n        egui_winit.egui_ctx().set_fonts(system_fonts);" @'
        let system_fonts = shared.map_or_else(
            || load_system_fonts(font_database, preferences.language()),
            |main| main.system_fonts.clone(),
        );
        egui_winit.egui_ctx().set_fonts(system_fonts.clone());
'@
Add-Integration $controller "        Ok(Self {`n            descriptors," "        Ok(Self {`n            descriptors,`n            system_fonts,"
Add-Integration 'desktop/src/app.rs' "                movie_url.clone(),`n                no_gui," "                movie_url.clone(),`n                no_gui,`n                None,"
Add-Integration 'desktop/src/app.rs' 'let ime_enabled = main_window.preferences.ime_enabled().unwrap_or(false);' "let ime_enabled = main_window.preferences.ime_enabled()`n                            .unwrap_or_else(crate::aola_window::enabled);"
Copy-Item -LiteralPath "$root/assets/aola-32.rgba" -Destination "$upstream/desktop/assets/aola-32.rgba"
Add-Integration 'desktop/src/app.rs' 'include_bytes!("../assets/favicon-32.rgba")' 'include_bytes!("../assets/aola-32.rgba")'
$winres = "    Ok(())`n}`n`nfn get_channel()"
$iconResource = @'
    println!("cargo:rerun-if-env-changed=AOLA_ICON_RES");
    if target_os == "windows" && let Ok(path) = env::var("AOLA_ICON_RES") {
        println!("cargo:rerun-if-changed={path}");
        println!("cargo:rustc-link-arg={path}");
    }
'@
Add-Integration 'desktop/build.rs' $winres ($iconResource.Replace("`r`n", "`n") + "`n`n" + $winres)
Add-Integration 'desktop/src/custom_event.rs' $events ($events + "`n    AolaPanel,`n    AolaMute,`n    AolaQuality(&'static str),")
Add-Integration 'desktop/src/custom_event.rs' '    AolaQuality(&''static str),' "    AolaQuality(&'static str),`n    AolaReplay(std::path::PathBuf),`n    AolaRenderScale(u16),`n    AolaSpatialScale(bool),"

$menu = '        if show_menu {'
$toolbar = @'
        let aola = crate::aola_window::enabled();
        if aola && crate::insight_panel::take_open_request() {
            let _ = self.event_loop.send_event(RuffleEvent::AolaPanel);
        }
        if show_menu && aola {
            egui::Panel::top("aola_toolbar").exact_size(MENU_HEIGHT as f32).show(egui_ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    if ui.button("控制面板").clicked() {
                        let _ = self.event_loop.send_event(RuffleEvent::AolaPanel);
                    }
                    crate::aola_window::show_scale_menu(ui, &self.event_loop);
                    crate::aola_window::show_fps_menu(ui, &self.event_loop);
                    crate::aola_window::show_speed_menu(ui, &self.event_loop);
                    if ui.button("全屏").clicked() {
                        let _ = self.event_loop.send_event(RuffleEvent::EnterFullScreen);
                    }
                    let muted = player.as_deref().is_some_and(|player| player.volume() == 0.0);
                    if ui.button(if muted { "取消静音" } else { "静音" }).clicked() {
                        let _ = self.event_loop.send_event(RuffleEvent::AolaMute);
                    }
                });
            });
        } else if show_menu {
'@
if (-not ((Get-Content -LiteralPath (Join-Path $upstream 'desktop/src/gui.rs') -Raw) -match 'aola_toolbar')) {
    Add-Integration 'desktop/src/gui.rs' $menu $toolbar.Replace("`r`n", "`n")
}

$render = '    pub fn render(&mut self, mut player: Option<MutexGuard<Player>>) {'
$panelRender = @'
    pub fn render(&mut self, player: Option<MutexGuard<Player>>) {
        self.render_window(player, None);
    }

    pub fn render_control_panel(&mut self, events: &EventLoopProxy<RuffleEvent>) {
        self.render_window(None, Some(events));
    }

    fn render_window(
        &mut self,
        mut player: Option<MutexGuard<Player>>,
        panel_events: Option<&EventLoopProxy<RuffleEvent>>,
    ) {
'@
Add-Integration 'desktop/src/gui/controller.rs' $render $panelRender.Replace("`r`n", "`n")
$updateGui = '            self.gui.update('
$drawPanel = @'
            if let Some(events) = panel_events {
                let mut visuals = egui::Visuals::dark();
                visuals.panel_fill = egui::Color32::from_rgb(17, 27, 28);
                visuals.selection.bg_fill = egui::Color32::from_rgb(18, 93, 79);
                ui.ctx().set_visuals(visuals);
                crate::insight_panel::control_panel(ui, events, &self.gui.preferences, self.descriptors.backend);
                return;
            }
'@
if (![IO.File]::ReadAllText($controllerPath).Contains('crate::insight_panel::control_panel(')) {
    Add-Integration $controller $updateGui ($drawPanel.Replace("`r`n", "`n") + "`n" + $updateGui)
}
Add-Integration $controller 'crate::insight_panel::control_panel(ui, events);' 'crate::insight_panel::control_panel(ui, events, &self.gui.preferences, self.descriptors.backend);'

Add-Integration 'desktop/src/app.rs' '    main_window: Option<MainWindow>,' "    main_window: Option<MainWindow>,`n    control_panel: Option<GuiController>,`n    previous_volume: f32,"
Add-Integration 'desktop/src/app.rs' '                main_window: None,' "                main_window: None,`n                control_panel: None,`n                previous_volume: 1.0,"
$scaleHandler = '            (Some(main_window), RuffleEvent::AolaWindowScale(scale)) => {'
$panelHandlers = @'
            (Some(main_window), RuffleEvent::AolaPanel) => {
                crate::insight_panel::select_data();
                if let Some(panel) = &self.control_panel {
                    panel.window().focus_window();
                    panel.window().request_redraw();
                } else {
                    let attributes = WindowAttributes::default()
                        .with_title("奥拉星 · 控制面板")
                        .with_window_icon(Icon::from_rgba(include_bytes!("../assets/aola-32.rgba").to_vec(), 32, 32).ok())
                        .with_inner_size(LogicalSize::new(500, 610))
                        .with_min_inner_size(LogicalSize::new(340, 320));
                    let result = (|| -> anyhow::Result<_> {
                        let window = Arc::new(event_loop.create_window(attributes)?);
                        let gui = GuiController::new(
                            window.clone(), self.event_loop_proxy.clone(), self.preferences.clone(),
                            &self.font_database, None, true, Some(&main_window.gui),
                        )?;
                        crate::insight_panel::attach_window(&window);
                        window.request_redraw();
                        Ok(gui)
                    })();
                    match result {
                        Ok(panel) => self.control_panel = Some(panel),
                        Err(error) => tracing::error!("Could not open control panel: {error}"),
                    }
                }
            }
            (Some(main_window), RuffleEvent::AolaMute) => {
                if let Some(mut player) = main_window.player.get() {
                    if player.volume() > 0.0 {
                        self.previous_volume = player.volume();
                        player.set_volume(0.0);
                    } else {
                        player.set_volume(self.previous_volume);
                    }
                }
                main_window.gui.window().request_redraw();
            }
            (Some(main_window), RuffleEvent::AolaQuality(quality)) => {
                if let Some(mut player) = main_window.player.get()
                    && let Ok(quality) = quality.parse()
                {
                    player.set_quality(quality);
                }
                main_window.gui.window().request_redraw();
            }
'@
$appPath = Join-Path $upstream 'desktop/src/app.rs'
if (![IO.File]::ReadAllText($appPath).Contains('RuffleEvent::AolaMute) =>')) {
    Add-Integration 'desktop/src/app.rs' $scaleHandler ($panelHandlers.Replace("`r`n", "`n") + "`n" + $scaleHandler)
}
$extraHandlers = @'
            (Some(_), RuffleEvent::AolaReplay(path)) => {
                crate::insight_panel::load_replay(&path);
            }
            (Some(main_window), RuffleEvent::AolaRenderScale(scale)) => {
                crate::aola_window::set_render_scale(scale);
                let size = main_window.gui.window().inner_size();
                main_window.window_event(event_loop, WindowEvent::Resized(size));
            }
            (Some(main_window), RuffleEvent::AolaSpatialScale(active)) => {
                crate::aola_window::set_spatial_scale(active);
                main_window.gui.window().request_redraw();
            }
'@
Add-Integration 'desktop/src/app.rs' '            (Some(_), RuffleEvent::AolaPanel) => {' '            (Some(main_window), RuffleEvent::AolaPanel) => {'
Add-Integration 'desktop/src/app.rs' '&self.font_database, None, true,' '&self.font_database, None, true, Some(&main_window.gui),'
if (![IO.File]::ReadAllText($appPath).Contains('RuffleEvent::AolaSpatialScale(active)) =>')) {
    Add-Integration 'desktop/src/app.rs' '            (Some(main_window), RuffleEvent::AolaPanel) => {' ($extraHandlers.Replace("`r`n", "`n") + "`n            (Some(main_window), RuffleEvent::AolaPanel) => {")
}
Add-Integration 'desktop/src/app.rs' '        _window_id: WindowId,' '        window_id: WindowId,'
$mainDispatch = "        if let Some(main_window) = &mut self.main_window {`n            main_window.window_event(event_loop, event);"
$panelDispatch = @'
        if let Some(panel) = &mut self.control_panel && panel.window().id() == window_id {
            match event {
                WindowEvent::CloseRequested
                | WindowEvent::KeyboardInput { event: KeyEvent {
                    logical_key: Key::Named(NamedKey::Escape | NamedKey::F1),
                    state: ElementState::Pressed, repeat: false, ..
                }, .. } => {
                    self.control_panel = None;
                    if let Some(main) = &self.main_window {
                        main.gui.window().focus_window();
                    }
                }
                WindowEvent::RedrawRequested => panel.render_control_panel(&self.event_loop_proxy),
                _ => { let _ = panel.handle_event(&event); }
            }
            return;
        }
'@
if (![IO.File]::ReadAllText($appPath).Contains('panel.window().id() == window_id')) {
    Add-Integration 'desktop/src/app.rs' $mainDispatch ($panelDispatch.Replace("`r`n", "`n") + "`n" + $mainDispatch)
}
$renderDimensions = @'
    pub fn render_dimensions(&self, size: PhysicalSize<u32>) -> ViewportDimensions {
        let height = size.height.saturating_sub(self.height_offset() as u32);
        let factor = crate::aola_window::render_scale(size.width, height);
        ViewportDimensions {
            width: (f64::from(size.width) * factor).round().max(1.0) as u32,
            height: (f64::from(height) * factor).round().max(1.0) as u32,
            scale_factor: self.window.scale_factor() * factor,
        }
    }
'@
$coordinateMap = '    pub fn window_to_movie_position(&self, position: PhysicalPosition<f64>) -> (f64, f64) {'
Add-Integration 'desktop/src/gui/controller.rs' $coordinateMap ($renderDimensions.Replace("`r`n", "`n").Replace('ViewportDimensions', 'ruffle_render::backend::ViewportDimensions') + "`n`n" + $coordinateMap)
Add-Integration 'desktop/src/gui/controller.rs' "        (x, y)`n    }`n`n    pub fn movie_to_window_position" "        let factor = crate::aola_window::render_scale(self.size.width, self.size.height.saturating_sub(self.height_offset() as u32));`n        (x * factor, y * factor)`n    }`n`n    pub fn movie_to_window_position"
Add-Integration 'desktop/src/gui/controller.rs' "        let y = y + self.height_offset();`n        PhysicalPosition::new(x, y)" "        let factor = crate::aola_window::render_scale(self.size.width, self.size.height.saturating_sub(self.height_offset() as u32));`n        PhysicalPosition::new(x / factor, y / factor + self.height_offset())"
$oldResize = @'
                    let viewport_scale_factor = self.gui.window().scale_factor();
                    player.set_viewport_dimensions(ViewportDimensions {
                        width: size.width,
                        height: size.height.saturating_sub(self.gui.height_offset() as u32),
                        scale_factor: viewport_scale_factor,
                    });
'@
Add-Integration 'desktop/src/app.rs' $oldResize.Replace("`r`n", "`n") '                    player.set_viewport_dimensions(self.gui.render_dimensions(size));'
$oldMetadata = @'
        let viewport_scale_factor = self.gui.window().scale_factor();
        if let Some(mut player) = self.player.get() {
            player.set_viewport_dimensions(ViewportDimensions {
                width: viewport_size.width,
                height: viewport_size.height - (height_offset * viewport_scale_factor) as u32,
                scale_factor: viewport_scale_factor,
            });
        }
'@
$newMetadata = "        if let Some(mut player) = self.player.get() {`n            player.set_viewport_dimensions(self.gui.render_dimensions(viewport_size));`n        }"
Add-Integration 'desktop/src/app.rs' $oldMetadata.Replace("`r`n", "`n") $newMetadata

$movieShader = 'include_str!("blit.wgsl")'
Copy-Item -LiteralPath "$PSScriptRoot/spatial-blit.wgsl" -Destination "$upstream/desktop/src/gui/aola-blit.wgsl"
if (-not ((Get-Content -LiteralPath (Join-Path $upstream 'desktop/src/gui/movie.rs') -Raw) -match 'sr_mode')) {
Add-Integration 'desktop/src/gui/movie.rs' $movieShader 'include_str!("aola-blit.wgsl")'
Add-Integration 'desktop/src/gui/movie.rs' '    pipeline: wgpu::RenderPipeline,' "    pipeline: wgpu::RenderPipeline,`n    spatial_pipeline: wgpu::RenderPipeline,"
Add-Integration 'desktop/src/gui/movie.rs' '        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {' '        let create_pipeline = |spatial: bool| device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {'
$fragment = "                compilation_options: Default::default(),`n            }),`n            multiview_mask: None,"
Add-Integration 'desktop/src/gui/movie.rs' $fragment ("                compilation_options: wgpu::PipelineCompilationOptions {`n                    constants: &[(`"spatial`", if spatial { 1.0 } else { 0.0 })],`n                    ..Default::default()`n                },`n            }),`n            multiview_mask: None,")
Add-Integration 'desktop/src/gui/movie.rs' "            pipeline,`n            sampler," "            pipeline: create_pipeline(false),`n            spatial_pipeline: create_pipeline(true),`n            sampler,"
Add-Integration 'desktop/src/gui/movie.rs' '        render_pass.set_pipeline(&renderer.pipeline);' @'
        let pipeline = if crate::aola_window::spatial_scale() {
            &renderer.spatial_pipeline
        } else {
            &renderer.pipeline
        };
        render_pass.set_pipeline(pipeline);
'@
}
