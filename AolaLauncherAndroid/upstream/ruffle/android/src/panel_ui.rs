//! StarStart (星启) Android Control Panel, aligned with Windows desktop naming
//! and expanded with v0.8.0 high-refresh diagnostics, performance presets, GPU latency,
//! optional dynamic resolution, and mobile touch/hover/magnifier/virtual-cursor settings.

use crate::backends::AndroidUserEvent;
use crate::battle_data_ui::BattleDataUi;
use crate::entry::NetworkProbeReport;
use crate::gesture::TouchMode;
use crate::map_activity_ui::MapActivityUi;
use crate::mod_ui::OfficialModUi;
use crate::pacing::FrameLimitReason;
use crate::prefs::{
    self, ASPECT_FILL, ASPECT_FIT, FPS_FOLLOW_DISPLAY, GFX_AUTO, GFX_GLES, GFX_VULKAN,
    PERF_BALANCED, PERF_CUSTOM, PERF_HIGH, PERF_POWER_SAVER, QUALITY_BEST, QUALITY_HIGH,
    QUALITY_MEDIUM,
};
use crate::team_script_ui::TeamScriptUi;
use winit::event_loop::EventLoopProxy;

#[derive(Clone)]
pub struct PerfMetrics {
    pub display_current_hz: f32,
    pub display_max_hz: f32,
    pub display_supports_144: bool,
    pub display_verified: bool,
    pub target_fps_effective: u32,
    pub limit_reason: FrameLimitReason,
    pub actual_present_fps: f64,
    pub game_render_fps: f64,
    pub logic_fps_measured: f64,
    pub swf_logic_fps: f64,
    pub frame_avg_ms: f64,
    pub frame_p95_ms: f64,
    pub frame_p99_ms: f64,
    pub one_pct_low_fps: f64,
    pub last_logic_us: u64,
    pub last_engine_wait_us: u64,
    pub last_render_us: u64,
    pub last_input_queue_us: u64,
    pub render_width: u32,
    pub render_height: u32,
    pub effective_scale_pct: u32,
    pub gfx_backend: String,
    pub thermal_status: i32,
    pub last_memory_pressure: i32,
    pub rss_mb: u64,
}

impl Default for PerfMetrics {
    fn default() -> Self {
        Self {
            display_current_hz: 60.0,
            display_max_hz: 60.0,
            display_supports_144: false,
            display_verified: false,
            target_fps_effective: 60,
            limit_reason: FrameLimitReason::UserTarget,
            actual_present_fps: 0.0,
            game_render_fps: 0.0,
            logic_fps_measured: 0.0,
            swf_logic_fps: 25.0,
            frame_avg_ms: 0.0,
            frame_p95_ms: 0.0,
            frame_p99_ms: 0.0,
            one_pct_low_fps: 0.0,
            last_logic_us: 0,
            last_engine_wait_us: 0,
            last_render_us: 0,
            last_input_queue_us: 0,
            render_width: 960,
            render_height: 560,
            effective_scale_pct: 100,
            gfx_backend: String::new(),
            thermal_status: 0,
            last_memory_pressure: 0,
            rss_mb: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PanelTab {
    BattleData,
    Performance,
    Controls,
    BattleVisuals,
    WorldMap,
    Activities,
    Teams,
    CritStats,
    Scripts,
    Diagnostics,
}

pub struct AndroidPanelUi {
    pub panel_open: bool,
    pub tab: PanelTab,
    pub mod_ui: OfficialModUi,
    battle_data: BattleDataUi,
    map_activity: MapActivityUi,
    team_script: TeamScriptUi,
    pub status_toast: String,
    pub show_keyboard_requested: bool,
    pub release_memory_requested: bool,
    pub volume_changed: bool,
    pub render_scale_changed: bool,
    pub quality_changed: bool,
    pub fps_or_vsync_changed: bool,
    pub touch_mode_changed: bool,
    pub clear_disk_cache_requested: bool,
    pub copy_diag_requested: bool,
    pub disk_cache_summary: String,
    pub probe_running: bool,
    pub probe_report: Option<NetworkProbeReport>,
}

impl Default for AndroidPanelUi {
    fn default() -> Self {
        Self {
            panel_open: false,
            tab: PanelTab::BattleData,
            mod_ui: OfficialModUi::default(),
            battle_data: BattleDataUi::default(),
            map_activity: MapActivityUi::default(),
            team_script: TeamScriptUi::default(),
            status_toast: String::new(),
            show_keyboard_requested: false,
            release_memory_requested: false,
            volume_changed: false,
            render_scale_changed: false,
            quality_changed: false,
            fps_or_vsync_changed: false,
            touch_mode_changed: false,
            clear_disk_cache_requested: false,
            copy_diag_requested: false,
            disk_cache_summary: String::new(),
            probe_running: false,
            probe_report: None,
        }
    }
}

pub fn thermal_label(status: i32) -> &'static str {
    match status {
        0 => "正常",
        1 => "轻微温热",
        2 => "中度发热",
        3 => "严重发热（已限渲染）",
        4 => "临界过热",
        5 | 6 => "紧急过热",
        _ => "未知",
    }
}

impl AndroidPanelUi {
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        proxy: &EventLoopProxy<AndroidUserEvent>,
        perf: &PerfMetrics,
    ) {
        if prefs::perf_hud_visible() {
            let snap = ruffle_core::aola_motion_interp::perf_snapshot();
            let screen = ctx.content_rect();
            egui::Area::new(egui::Id::new("xingqi_android_perf_hud"))
                .fixed_pos(egui::pos2((screen.width() - 256.0).max(8.0), 8.0))
                .interactable(false)
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgba_unmultiplied(10, 14, 22, 200))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            let white = egui::Color32::WHITE;
                            let target_str = if perf.target_fps_effective == 0 {
                                "原生".to_string()
                            } else {
                                format!("{} FPS", perf.target_fps_effective)
                            };
                            ui.colored_label(
                                white,
                                format!("屏幕刷新   {:.0}Hz (最高 {:.0}Hz)", perf.display_current_hz, perf.display_max_hz),
                            );
                            ui.colored_label(
                                white,
                                format!("逻辑帧率   {:.1} / {:.0} FPS  ({:.1}x)", snap.measured_logic_fps, snap.swf_logic_fps, prefs::speed_multiplier()),
                            );
                            ui.colored_label(
                                white,
                                format!("游戏渲染   {:.1} FPS  |  目标 {}", perf.game_render_fps, target_str),
                            );
                            ui.colored_label(
                                white,
                                format!("提交呈现   {:.1} FPS  |  1%Low {:.1}", perf.actual_present_fps, perf.one_pct_low_fps),
                            );
                            ui.colored_label(
                                white,
                                format!("帧时间     均{:.1} P95:{:.1} P99:{:.1}ms", perf.frame_avg_ms, perf.frame_p95_ms, perf.frame_p99_ms),
                            );
                            ui.colored_label(
                                white,
                                format!(
                                    "耗时(ms)   逻辑:{:.2} 渲染:{:.2} 等待:{:.2}",
                                    perf.last_logic_us as f64 / 1000.0,
                                    perf.last_render_us as f64 / 1000.0,
                                    perf.last_engine_wait_us as f64 / 1000.0,
                                ),
                            );
                            ui.colored_label(
                                white,
                                format!("限制原因   {}", perf.limit_reason.label()),
                            );
                            ui.colored_label(
                                white,
                                format!(
                                    "分辨率     {}x{} ({}%) | 内存 {}MB",
                                    perf.render_width, perf.render_height, perf.effective_scale_pct, perf.rss_mb
                                ),
                            );
                            ui.colored_label(
                                white,
                                format!("插值缓存   {} 项 | 温控 {}", snap.cache_entries, thermal_label(perf.thermal_status)),
                            );
                        });
                });
        }

        if self.panel_open {
            let mut keep_open = self.panel_open;
            let screen = ctx.content_rect();
            let mut close_clicked = false;
            egui::Window::new("星启控制面板")
                .open(&mut keep_open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .fixed_size([
                    (screen.width() * 0.88).clamp(320.0, 660.0),
                    (screen.height() * 0.86).clamp(240.0, 450.0),
                ])
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.selectable_value(&mut self.tab, PanelTab::BattleData, "对战数据");
                        ui.selectable_value(&mut self.tab, PanelTab::Performance, "画质与性能");
                        ui.selectable_value(&mut self.tab, PanelTab::Controls, "操作与手势");
                        ui.selectable_value(&mut self.tab, PanelTab::BattleVisuals, "战斗演出");
                        ui.selectable_value(&mut self.tab, PanelTab::WorldMap, "全地图传送");
                        ui.selectable_value(&mut self.tab, PanelTab::Activities, "全活动");
                        ui.selectable_value(&mut self.tab, PanelTab::Teams, "阵容预设");
                        ui.selectable_value(&mut self.tab, PanelTab::CritStats, "暴击统计");
                        ui.selectable_value(&mut self.tab, PanelTab::Scripts, "自定义脚本");
                        ui.selectable_value(&mut self.tab, PanelTab::Diagnostics, "工具与帮助");
                        if ui.button("✕ 关闭").clicked() {
                            close_clicked = true;
                        }
                    });
                    ui.separator();

                    egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                        PanelTab::Performance => self.show_performance_tab(ui, perf),
                        PanelTab::Controls => self.show_controls_tab(ui),
                        PanelTab::BattleVisuals => self.show_battle_visuals_tab(ui),
                        PanelTab::BattleData => self.battle_data.show_battle_data(ui),
                        PanelTab::CritStats => self.battle_data.show_crit_stats(ui),
                        PanelTab::WorldMap => self.map_activity.show_maps(ui),
                        PanelTab::Activities => self.map_activity.show_activities(ui),
                        PanelTab::Teams => self.team_script.show_teams(ui),
                        PanelTab::Scripts => self.team_script.show_scripts(ui),
                        PanelTab::Diagnostics => self.show_diagnostics_tab(ui, proxy, perf),
                    });

                    let toast = if !self.map_activity.status.is_empty() {
                        &self.map_activity.status
                    } else if !self.team_script.status.is_empty() {
                        &self.team_script.status
                    } else {
                        &self.status_toast
                    };
                    if !toast.is_empty() {
                        ui.separator();
                        ui.colored_label(egui::Color32::from_rgb(122, 224, 166), toast);
                    }
                });
            self.panel_open = keep_open && !close_clicked;
        }

        self.mod_ui.show(ctx);
    }

    fn show_performance_tab(&mut self, ui: &mut egui::Ui, perf: &PerfMetrics) {
        ui.strong("性能预设（绝不自动降低画质或渲染分辨率）");
        ui.horizontal_wrapped(|ui| {
            for (mode, label) in [
                (PERF_POWER_SAVER, "省电 (30FPS)"),
                (PERF_BALANCED, "均衡 (60FPS)"),
                (PERF_HIGH, "极致流畅 (跟随屏幕)"),
                (PERF_CUSTOM, "自定义"),
            ] {
                if ui.selectable_label(prefs::perf_mode() == mode, label).clicked() {
                    prefs::set_perf_mode(mode);
                    self.fps_or_vsync_changed = true;
                }
            }
        });
        ui.add_space(6.0);

        ui.strong(format!(
            "显示帧率（当前屏幕 {:.0}Hz / 最高 {:.0}Hz · 生效 {} · {}）",
            perf.display_current_hz,
            perf.display_max_hz,
            if perf.target_fps_effective == 0 {
                "原生".to_string()
            } else {
                format!("{} FPS", perf.target_fps_effective)
            },
            perf.limit_reason.label(),
        ));
        ui.horizontal_wrapped(|ui| {
            let mut choices = vec![
                (0u32, "原生"),
                (30, "30"),
                (45, "45"),
                (60, "60"),
                (90, "90"),
                (120, "120"),
            ];
            if perf.display_supports_144 {
                choices.push((144, "144"));
            }
            choices.push((FPS_FOLLOW_DISPLAY, "跟随屏幕"));
            for (fps, label) in choices {
                if ui.selectable_label(prefs::target_fps() == fps, label).clicked() {
                    prefs::set_target_fps(fps);
                    self.fps_or_vsync_changed = true;
                }
            }
        });
        ui.add_space(6.0);

        ui.strong("游戏变速（独立于刷新率，仅作用于本地模拟时间）");
        ui.horizontal_wrapped(|ui| {
            for s in [0.5_f64, 1.0, 1.5, 2.0, 3.0] {
                let active = (prefs::speed_multiplier() - s).abs() < 0.05;
                if ui.selectable_label(active, format!("{s}x")).clicked() {
                    prefs::set_speed_multiplier(s);
                }
            }
        });
        ui.add_space(6.0);

        ui.strong("引擎级运动插值与 GPU 帧队列延迟");
        ui.horizontal_wrapped(|ui| {
            ui.weak("插值：");
            for (mode, label) in [(0, "关闭"), (1, "标准"), (2, "增强")] {
                if ui.selectable_label(prefs::interp_mode() == mode, label).clicked() {
                    prefs::set_interp_mode(mode);
                }
            }
            ui.separator();
            ui.weak("GPU 队列：");
            for (lat, label) in [(1u8, "极低延迟(1)"), (2, "均衡(2)"), (3, "稳定优先(3)")] {
                if ui.selectable_label(prefs::gpu_latency_mode() == lat, label).clicked() {
                    prefs::set_gpu_latency_mode(lat);
                    self.fps_or_vsync_changed = true;
                }
            }
        });
        ui.add_space(6.0);

        ui.strong("渲染分辨率与画面比例（默认 100% 原生画质 + 保持比例）");
        ui.horizontal_wrapped(|ui| {
            for (pct, label) in [(75, "75% 省电"), (100, "100% 原生"), (125, "125% 超采")] {
                if ui.selectable_label(prefs::render_scale_pct() == pct, label).clicked() {
                    prefs::set_render_scale_pct(pct);
                    self.render_scale_changed = true;
                }
            }
            ui.separator();
            for (mode, label) in [(ASPECT_FIT, "保持比例"), (ASPECT_FILL, "铺满全屏")] {
                if ui.selectable_label(prefs::aspect_mode() == mode, label).clicked() {
                    prefs::set_aspect_mode(mode);
                    self.render_scale_changed = true;
                }
            }
        });
        ui.add_space(6.0);

        let mut dyn_on = prefs::dyn_res_enabled();
        if ui
            .checkbox(&mut dyn_on, "动态分辨率（默认关闭；开启后持续掉帧时小幅调低比例以稳帧）")
            .changed()
        {
            prefs::set_dyn_res_enabled(dyn_on);
            self.render_scale_changed = true;
        }
        if dyn_on {
            ui.horizontal_wrapped(|ui| {
                let mut min_p = prefs::dyn_res_min_pct() as i32;
                if ui.add(egui::Slider::new(&mut min_p, 65..=100).text("最低%")).changed() {
                    prefs::set_dyn_res_min_pct(min_p as u32);
                }
                let mut max_p = prefs::dyn_res_max_pct() as i32;
                if ui.add(egui::Slider::new(&mut max_p, 75..=125).text("最高%")).changed() {
                    prefs::set_dyn_res_max_pct(max_p as u32);
                }
                let mut tfps = prefs::dyn_res_target_fps() as i32;
                if ui.add(egui::Slider::new(&mut tfps, 30..=120).text("目标FPS")).changed() {
                    prefs::set_dyn_res_target_fps(tfps as u32);
                }
                let mut cd = prefs::dyn_res_cooldown_s() as i32;
                if ui.add(egui::Slider::new(&mut cd, 3..=20).text("冷却(秒)")).changed() {
                    prefs::set_dyn_res_cooldown_s(cd as u32);
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.weak("恢复速度：");
                for (r, label) in [(0u8, "慢(10s)"), (1, "中(6s)"), (2, "快(4s)")] {
                    if ui.selectable_label(prefs::dyn_res_recovery() == r, label).clicked() {
                        prefs::set_dyn_res_recovery(r);
                    }
                }
            });
        }
        ui.add_space(6.0);

        ui.strong("高清资源与渲染质量");
        ui.horizontal_wrapped(|ui| {
            for (q, label) in [
                (QUALITY_MEDIUM, "流畅"),
                (QUALITY_HIGH, "均衡"),
                (QUALITY_BEST, "高清"),
            ] {
                if ui.selectable_label(prefs::stage_quality() == q, label).clicked() {
                    prefs::set_stage_quality(q);
                    self.quality_changed = true;
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let mut h5_hd = prefs::h5_pet_hd();
            if ui.checkbox(&mut h5_hd, "亚比高清立绘与原生 Spine").changed() {
                prefs::set_h5_pet_hd(h5_hd);
            }
            let mut h5_act = prefs::h5_act_icon();
            if ui.checkbox(&mut h5_act, "活动图标高清").changed() {
                prefs::set_h5_act_icon(h5_act);
            }
        });
        ui.add_space(6.0);

        ui.strong("图形后端兼容模式（重启生效）");
        ui.horizontal_wrapped(|ui| {
            for (pref, label) in [
                (GFX_AUTO, "自动(Vulkan优先)"),
                (GFX_VULKAN, "仅 Vulkan"),
                (GFX_GLES, "OpenGL ES 兼容"),
            ] {
                if ui.selectable_label(prefs::gfx_backend_pref() == pref, label).clicked() {
                    prefs::set_gfx_backend_pref(pref);
                    self.status_toast = "图形后端设置已保存，重新打开游戏生效".into();
                }
            }
        });
        ui.add_space(6.0);

        let mut vol = prefs::volume_pct() as f32;
        ui.horizontal_wrapped(|ui| {
            let mut muted = prefs::muted();
            if ui.checkbox(&mut muted, "静音").changed() {
                prefs::set_muted(muted);
                self.volume_changed = true;
            }
            if ui.add(egui::Slider::new(&mut vol, 0.0..=100.0).text("音量 %")).changed() {
                prefs::set_volume_pct(vol as u8);
                self.volume_changed = true;
            }
        });
        let mut spine_hf = prefs::spine_high_fps();
        if ui.checkbox(&mut spine_hf, "Spine 原生高帧率采样").changed() {
            prefs::set_spine_high_fps(spine_hf);
        }
        let mut vsync = prefs::vsync_enabled();
        if ui.checkbox(&mut vsync, "垂直同步（VSync）").changed() {
            prefs::set_vsync_enabled(vsync);
            self.fps_or_vsync_changed = true;
        }
        let mut hud = prefs::perf_hud_visible();
        if ui.checkbox(&mut hud, "显示性能诊断浮层（默认关闭）").changed() {
            prefs::set_perf_hud_visible(hud);
        }
    }

    fn show_controls_tab(&mut self, ui: &mut egui::Ui) {
        ui.strong("操作模式（三种模式独立保存，双指捏合/滚动绝不误触点击）");
        ui.horizontal_wrapped(|ui| {
            for mode in [TouchMode::Direct, TouchMode::VirtualCursor, TouchMode::SmartHybrid] {
                if ui.selectable_label(prefs::touch_mode() == mode, mode.label()).clicked() {
                    prefs::set_touch_mode(mode);
                    self.touch_mode_changed = true;
                    self.status_toast = format!("已切换为{}", mode.label());
                }
            }
        });
        ui.weak(match prefs::touch_mode() {
            TouchMode::Direct => "直触：轻点即点、按住拖动、长按悬停查看技能说明、双指捏合缩放/平行滚动。",
            TouchMode::VirtualCursor => "虚拟鼠标：屏幕当触控板、低速精细定位、快速大范围滑动、轻触点击、双击按住拖动。",
            TouchMode::SmartHybrid => "智能混合：轻点点击、拖出阈值拖动、长按悬停/微移开局部放大镜、双指平行滚轮、双指双击还原视野。",
        });
        ui.separator();

        ui.strong("点击防抖与长按悬停（查看技能/Buff说明绝不释放技能）");
        ui.horizontal_wrapped(|ui| {
            let mut slop = prefs::tap_slop_dp() as i32;
            if ui.add(egui::Slider::new(&mut slop, 6..=28).text("点击防抖(dp)")).changed() {
                prefs::set_tap_slop_dp(slop as u32);
            }
        });
        ui.horizontal_wrapped(|ui| {
            let mut hv = prefs::hover_enabled();
            if ui.checkbox(&mut hv, "开启长按鼠标悬停").changed() {
                prefs::set_hover_enabled(hv);
            }
            let mut sticky = prefs::hover_sticky();
            if ui.checkbox(&mut sticky, "松手保持悬停").changed() {
                prefs::set_hover_sticky(sticky);
            }
            let mut delay = prefs::hover_delay_ms() as i32;
            if ui.add(egui::Slider::new(&mut delay, 200..=800).text("长按触发(ms)")).changed() {
                prefs::set_hover_delay_ms(delay as u32);
            }
        });
        ui.separator();

        ui.strong("局部放大镜（零拷贝 GPU 纹理放大，无额外渲染开销）");
        ui.horizontal_wrapped(|ui| {
            let mut mag = prefs::magnifier_enabled();
            if ui.checkbox(&mut mag, "开启长按放大镜").changed() {
                prefs::set_magnifier_enabled(mag);
            }
            let mut obs = prefs::magnifier_observe_only();
            if ui.checkbox(&mut obs, "纯观察模式（松手绝不点击）").changed() {
                prefs::set_magnifier_observe_only(obs);
            }
            let mut circ = prefs::magnifier_circle();
            if ui.checkbox(&mut circ, "圆形外观（取消为圆角矩形）").changed() {
                prefs::set_magnifier_circle(circ);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.weak("放大倍率：");
            for (z10, label) in [(15u32, "1.5x"), (20, "2.0x"), (25, "2.5x"), (30, "3.0x")] {
                if ui.selectable_label(prefs::magnifier_zoom_x10() == z10, label).clicked() {
                    prefs::set_magnifier_zoom_x10(z10);
                }
            }
            let mut sz = prefs::magnifier_size_dp() as i32;
            if ui.add(egui::Slider::new(&mut sz, 90..=200).text("窗口大小(dp)")).changed() {
                prefs::set_magnifier_size_dp(sz as u32);
            }
        });
        ui.separator();

        ui.strong("虚拟鼠标设置（触控板加速度、外观与自动平移）");
        ui.horizontal_wrapped(|ui| {
            let mut sens = prefs::cursor_sensitivity_pct() as i32;
            if ui.add(egui::Slider::new(&mut sens, 50..=300).text("灵敏度%")).changed() {
                prefs::set_cursor_sensitivity_pct(sens as u32);
            }
            let mut accel = prefs::cursor_accel_enabled();
            if ui.checkbox(&mut accel, "速度加速曲线").changed() {
                prefs::set_cursor_accel_enabled(accel);
            }
            if accel {
                let mut ast = prefs::cursor_accel_pct() as i32;
                if ui.add(egui::Slider::new(&mut ast, 0..=120).text("加速强度%")).changed() {
                    prefs::set_cursor_accel_pct(ast as u32);
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let mut csz = prefs::cursor_size_pct() as i32;
            if ui.add(egui::Slider::new(&mut csz, 70..=180).text("光标大小%")).changed() {
                prefs::set_cursor_size_pct(csz as u32);
            }
            let mut cal = prefs::cursor_alpha_pct() as i32;
            if ui.add(egui::Slider::new(&mut cal, 40..=100).text("不透明度%")).changed() {
                prefs::set_cursor_alpha_pct(cal as u32);
            }
            let mut ap = prefs::cursor_auto_pan();
            if ui.checkbox(&mut ap, "边缘自动平移").changed() {
                prefs::set_cursor_auto_pan(ap);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.weak("光标颜色：");
            for (idx, label) in [(0u8, "纯白"), (1, "青蓝"), (2, "亮黄"), (3, "品红")] {
                if ui.selectable_label(prefs::cursor_color_idx() == idx, label).clicked() {
                    prefs::set_cursor_color_idx(idx);
                }
            }
        });
        ui.separator();

        ui.strong("双指缩放与双指滚动（锚点锁定 + 惯性滚动）");
        ui.horizontal_wrapped(|ui| {
            let mut mz = prefs::max_zoom_x10() as f32 / 10.0;
            if ui.add(egui::Slider::new(&mut mz, 2.5..=4.0).step_by(0.5).text("最大缩放")).changed() {
                prefs::set_max_zoom_x10((mz * 10.0).round() as u32);
            }
            let mut ss = prefs::scroll_sensitivity_pct() as i32;
            if ui.add(egui::Slider::new(&mut ss, 40..=300).text("滚轮灵敏度%")).changed() {
                prefs::set_scroll_sensitivity_pct(ss as u32);
            }
            let mut inv = prefs::scroll_invert();
            if ui.checkbox(&mut inv, "反向滚动").changed() {
                prefs::set_scroll_invert(inv);
            }
            let mut ine = prefs::scroll_inertia();
            if ui.checkbox(&mut ine, "惯性滚动").changed() {
                prefs::set_scroll_inertia(ine);
            }
        });
    }

    fn show_battle_visuals_tab(&mut self, ui: &mut egui::Ui) {
        let previous = ruffle_core::battle_visuals::configured_options();
        let mut options = previous;
        ui.horizontal_wrapped(|ui| {
            ui.strong("战斗演出");
            if ui.button("一键推荐").clicked() {
                options = ruffle_core::battle_visuals::Options {
                    opening: true,
                    appear_movie: true,
                    shenling_movie: true,
                    switch_effect: true,
                    bg_switch: true,
                    escape: true,
                    passive_followup: true,
                    contract_attack: true,
                    skip_skill_movie: true,
                    weapon_effect: true,
                    item_movie: true,
                    effects: true,
                    damage: false,
                    die_movie: true,
                    skill_name: false,
                    transform_effect: true,
                    standing_pose: false,
                    fast_big_bleed: options.fast_big_bleed,
                };
            }
            if ui.button("全部关闭").clicked() {
                options = ruffle_core::battle_visuals::Options::default();
            }
        });
        ui.add_space(4.0);
        let mut action_all = options.appear_movie
            && options.shenling_movie
            && options.switch_effect
            && options.escape
            && options.passive_followup
            && options.contract_attack
            && options.skip_skill_movie
            && options.weapon_effect
            && options.item_movie
            && options.effects
            && options.die_movie
            && options.transform_effect;
        if ui.checkbox(&mut action_all, "屏蔽行动动画").changed() {
            options.appear_movie = action_all;
            options.shenling_movie = action_all;
            options.switch_effect = action_all;
            options.escape = action_all;
            options.passive_followup = action_all;
            options.contract_attack = action_all;
            options.skip_skill_movie = action_all;
            options.weapon_effect = action_all;
            options.item_movie = action_all;
            options.effects = action_all;
            options.die_movie = action_all;
            options.transform_effect = action_all;
            options.standing_pose = false;
        }
        ui.checkbox(&mut options.opening, "跳过战斗开场过场");
        ui.checkbox(&mut options.bg_switch, "屏蔽战斗背景切换");
        ui.checkbox(&mut options.damage, "隐藏伤害显示");
        ui.checkbox(&mut options.skill_name, "隐藏其他效果");
        ui.separator();
        ui.checkbox(&mut options.fast_big_bleed, "大扣血优化");
        if options != previous {
            ruffle_core::battle_visuals::set_options(options);
            prefs::save_battle_visuals(options);
        }
        ui.separator();
        ui.weak("安卓端仅保留游戏内官方资源形象替换（形态 / 皮肤 / 官方海报），已彻底移除外部自定义资源包与改模工坊。");
        if ui.button("打开形象改模悬浮窗").clicked() {
            self.mod_ui.open = true;
        }
    }

    fn show_diagnostics_tab(
        &mut self,
        ui: &mut egui::Ui,
        proxy: &EventLoopProxy<AndroidUserEvent>,
        perf: &PerfMetrics,
    ) {
        let tel = ruffle_core::aola_telemetry::snapshot();
        let snap = ruffle_core::aola_motion_interp::perf_snapshot();
        ui.strong("刷新率与帧调度诊断（所有数值均为真实测量，不虚报）");
        ui.monospace(format!(
            "屏幕刷新: {:.1}Hz (最高 {:.1}Hz, OS验证:{}) | 目标: {} | 生效: {}\n\
             限制原因: {} | 图形后端: {} | GPU队列: {}\n\
             逻辑FPS: {:.1}/{:.0} | 游戏渲染FPS: {:.1} | 提交呈现FPS: {:.1} | 1%Low: {:.1}\n\
             帧间隔: 均{:.2}ms / P95:{:.2}ms / P99:{:.2}ms\n\
             耗时: CPU逻辑 {:.2}ms | 引擎等待 {:.2}ms | 游戏渲染 {:.2}ms | 输入排队 {:.2}ms | GPU合成: 暂不可用\n\
             分辨率: {}x{} ({}%) | 温控: {} | 内存压力: {} | 插值模式: {}",
            perf.display_current_hz,
            perf.display_max_hz,
            if perf.display_verified { "是" } else { "回退" },
            prefs::target_fps_label(prefs::target_fps()),
            if perf.target_fps_effective == 0 {
                "原生".to_string()
            } else {
                format!("{} FPS", perf.target_fps_effective)
            },
            perf.limit_reason.label(),
            perf.gfx_backend,
            prefs::gpu_latency_label(prefs::gpu_latency_mode()),
            snap.measured_logic_fps,
            snap.swf_logic_fps,
            perf.game_render_fps,
            perf.actual_present_fps,
            perf.one_pct_low_fps,
            perf.frame_avg_ms,
            perf.frame_p95_ms,
            perf.frame_p99_ms,
            perf.last_logic_us as f64 / 1000.0,
            perf.last_engine_wait_us as f64 / 1000.0,
            perf.last_render_us as f64 / 1000.0,
            perf.last_input_queue_us as f64 / 1000.0,
            perf.render_width,
            perf.render_height,
            perf.effective_scale_pct,
            thermal_label(perf.thermal_status),
            perf.last_memory_pressure,
            match prefs::interp_mode() {
                0 => "关闭",
                2 => "增强",
                _ => "标准",
            },
        ));
        ui.monospace(format!(
            "SWF: {}({}MB) | BitmapData: {}({}MB) | Spine: {}贴图/{}MB | GC: {}次 | RSS: {}MB",
            tel.swf_movies,
            tel.swf_bytes / (1024 * 1024),
            tel.bmd_count,
            (tel.bmd_heap_bytes + tel.bmd_mapped_bytes) / (1024 * 1024),
            tel.spine_gpu_textures,
            tel.spine_rgba_bytes / (1024 * 1024),
            tel.total_gc_cycles,
            perf.rss_mb,
        ));
        if !self.disk_cache_summary.is_empty() {
            ui.weak(format!("本地磁盘缓存（自动 512MB 上限）：{}", self.disk_cache_summary));
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!self.probe_running, egui::Button::new("运行网络诊断 (DNS/TLS/入口)"))
                .clicked()
            {
                self.probe_running = true;
                let _ = proxy.send_event(AndroidUserEvent::ProbeNetwork);
            }
            if ui.button("复制脱敏诊断报告").clicked() {
                self.copy_diag_requested = true;
            }
            if ui.button("释放闲置内存").clicked() {
                self.release_memory_requested = true;
                self.status_toast = "已释放闲置插值与临时缓存".into();
            }
            if ui.button("清理本地资源缓存").clicked() {
                self.clear_disk_cache_requested = true;
            }
            if ui.button("清转圈/提示").clicked() {
                ruffle_core::aola_packet_tap::request_clear_loading();
                self.status_toast = "已清理加载转圈与残留提示".into();
            }
        });
        if self.probe_running {
            ui.colored_label(egui::Color32::LIGHT_BLUE, "正在后台检测 DNS / 登录服 / 游戏入口 / SWF 资源服…");
        }
        if let Some(report) = &self.probe_report {
            ui.separator();
            ui.strong(&report.summary);
            for item in &report.items {
                let color = if item.ok {
                    egui::Color32::from_rgb(122, 224, 166)
                } else {
                    egui::Color32::from_rgb(255, 115, 115)
                };
                ui.colored_label(
                    color,
                    format!(
                        "[{}] {} ({} ms) - {}",
                        if item.ok { "正常" } else { "异常" },
                        item.name,
                        item.latency_ms,
                        item.detail
                    ),
                );
            }
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button("运行 25 FPS 离线基准测试").clicked() {
                let swf = prefs::data_dir().join("bench_motion.swf");
                if let Ok(url) = url::Url::from_file_path(&swf) {
                    let _ = proxy.send_event(AndroidUserEvent::LoadSwf {
                        url: url.to_string(),
                        callback_href: String::new(),
                        cookie: None,
                        referer: None,
                        flashvars: Vec::new(),
                    });
                    self.status_toast = "已加载 25 FPS 运动插值基准场景".into();
                }
            }
            if ui.button("刷新游戏").clicked() {
                let _ = proxy.send_event(AndroidUserEvent::ReloadCurrent);
            }
            if ui.button("返回登录").clicked() {
                let _ = proxy.send_event(AndroidUserEvent::OpenLogin);
            }
            if ui.button("切换账号").clicked() {
                let _ = proxy.send_event(AndroidUserEvent::SwitchAccount);
            }
        });
    }
}
