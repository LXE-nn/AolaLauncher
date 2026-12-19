use crate::recording::Recording;
use ruffle_core::external::Value as FlashValue;
use serde_json::Value;
use std::cell::RefCell;

#[derive(Clone, PartialEq, Eq)]
enum NavPage {
    BattleData,
    Developer,
    Graphics,
    BattleVisuals,
    Plugins,
    Tools,
    PluginTab(String),
}

#[derive(Clone, Debug)]
struct PanelTheme {
    background_path: Option<String>,
    bg_dim: f32,
    card_alpha: f32,
}

impl Default for PanelTheme {
    fn default() -> Self {
        Self {
            background_path: None,
            bg_dim: 0.54,
            card_alpha: 0.72,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SideFilter {
    All,
    EnemyOnly,
    AllyOnly,
}

thread_local! {
    static STATE: RefCell<(bool, Value)> = const { RefCell::new((false, Value::Null)) };
    static TRACKER: RefCell<crate::insight::BattleTracker> = RefCell::new(crate::insight::BattleTracker::new());
    static LIVE_BATTLE_VER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static SIDE_FILTER: std::cell::Cell<SideFilter> = const { std::cell::Cell::new(SideFilter::All) };
    static SHOW_BAG_PETS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    static APPLY_ATTR_STAGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static AVATAR_TEX: RefCell<std::collections::HashMap<i64, egui::TextureHandle>> = RefCell::new(std::collections::HashMap::new());
    static AVATAR_FETCHED: RefCell<std::collections::HashSet<i64>> = RefCell::new(std::collections::HashSet::new());
    static RECORD: RefCell<Option<Recording>> = const { RefCell::new(None) };
    static STATUS: RefCell<String> = const { RefCell::new(String::new()) };
    static NAV: RefCell<NavPage> = const { RefCell::new(NavPage::BattleData) };
    static GRAPHICS_SAVE_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
    static WINDOW: RefCell<Option<std::sync::Weak<winit::window::Window>>> = const { RefCell::new(None) };
    static REPLAY: RefCell<Option<(usize, Vec<Value>)>> = const { RefCell::new(None) };
    static THEME: RefCell<Option<PanelTheme>> = const { RefCell::new(None) };
    static BG_TEX: RefCell<Option<(String, egui::TextureHandle)>> = const { RefCell::new(None) };
    static BG_ERR: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn panel_theme_path() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| std::path::PathBuf::from(root).join("AolaLauncherDev/PanelTheme.json"))
}

fn current_theme() -> PanelTheme {
    THEME.with_borrow_mut(|slot| {
        if let Some(t) = slot {
            return t.clone();
        }
        let loaded = panel_theme_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .map(|v| PanelTheme {
                background_path: v["backgroundPath"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                bg_dim: v["bgDim"].as_f64().unwrap_or(0.54).clamp(0.05, 0.90) as f32,
                card_alpha: v["cardAlpha"].as_f64().unwrap_or(0.72).clamp(0.28, 0.95) as f32,
            })
            .unwrap_or_default();
        *slot = Some(loaded.clone());
        loaded
    })
}

fn save_theme(theme: PanelTheme) {
    THEME.with_borrow_mut(|slot| *slot = Some(theme.clone()));
    if let Some(path) = panel_theme_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let json = serde_json::json!({
            "backgroundPath": theme.background_path,
            "bgDim": theme.bg_dim,
            "cardAlpha": theme.card_alpha,
        });
        let _ = std::fs::write(path, json.to_string());
    }
}

pub fn glass_card(_ui: &egui::Ui) -> egui::Frame {
    let alpha = (current_theme().card_alpha.clamp(0.28, 0.95) * 255.0).round() as u8;
    egui::Frame::new()
        .fill(egui::Color32::from_rgba_unmultiplied(18, 24, 38, alpha))
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(195, 220, 255, 36),
        ))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::same(14))
}

fn ensure_bg_texture(ctx: &egui::Context, path: &str) -> Option<egui::TextureHandle> {
    if let Some((cached_path, tex)) = BG_TEX.with_borrow(|c| c.clone())
        && cached_path == path
    {
        return Some(tex);
    }
    match std::fs::read(path)
        .map_err(|e| format!("无法读取背景图片：{e}"))
        .and_then(|bytes| {
            image::load_from_memory(&bytes).map_err(|e| format!("不支持的图片格式：{e}"))
        }) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let color_img = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            let tex = ctx.load_texture(
                format!("xingqi-bg-{path}"),
                color_img,
                egui::TextureOptions::LINEAR,
            );
            BG_TEX.with_borrow_mut(|c| *c = Some((path.to_string(), tex.clone())));
            BG_ERR.with_borrow_mut(|e| *e = None);
            Some(tex)
        }
        Err(err) => {
            BG_TEX.with_borrow_mut(|c| *c = None);
            BG_ERR.with_borrow_mut(|e| *e = Some(err));
            None
        }
    }
}

fn paint_panel_background(ctx: &egui::Context) {
    let theme = current_theme();
    let rect = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::background());

    if let Some(path) = theme.background_path.as_deref()
        && let Some(tex) = ensure_bg_texture(ctx, path)
    {
        let tex_size = tex.size_vec2();
        let uv = if tex_size.x > 0.0 && tex_size.y > 0.0 && rect.width() > 0.0 && rect.height() > 0.0
        {
            let rect_aspect = rect.width() / rect.height();
            let tex_aspect = tex_size.x / tex_size.y;
            if tex_aspect > rect_aspect {
                let keep = rect_aspect / tex_aspect;
                let pad = (1.0 - keep) * 0.5;
                egui::Rect::from_min_max(egui::pos2(pad, 0.0), egui::pos2(1.0 - pad, 1.0))
            } else {
                let keep = tex_aspect / rect_aspect;
                let pad = (1.0 - keep) * 0.5;
                egui::Rect::from_min_max(egui::pos2(0.0, pad), egui::pos2(1.0, 1.0 - pad))
            }
        } else {
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0))
        };
        painter.image(tex.id(), rect, uv, egui::Color32::WHITE);
        let scrim = (theme.bg_dim.clamp(0.05, 0.90) * 255.0).round() as u8;
        painter.rect_filled(rect, 0.0, egui::Color32::from_black_alpha(scrim));
        return;
    }

    // Default deep-space gradient + soft ambient nebula glow for glass cards
    let mut mesh = egui::Mesh::default();
    let top_l = egui::Color32::from_rgb(13, 19, 36);
    let top_r = egui::Color32::from_rgb(16, 28, 52);
    let bot_l = egui::Color32::from_rgb(10, 14, 26);
    let bot_r = egui::Color32::from_rgb(14, 24, 42);
    mesh.colored_vertex(rect.left_top(), top_l);
    mesh.colored_vertex(rect.right_top(), top_r);
    mesh.colored_vertex(rect.right_bottom(), bot_r);
    mesh.colored_vertex(rect.left_bottom(), bot_l);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(egui::Shape::mesh(mesh));
    painter.circle_filled(
        egui::pos2(rect.left() + rect.width() * 0.18, rect.top() + rect.height() * 0.15),
        rect.width().max(rect.height()) * 0.28,
        egui::Color32::from_rgba_unmultiplied(72, 128, 255, 22),
    );
    painter.circle_filled(
        egui::pos2(rect.right() - rect.width() * 0.15, rect.bottom() - rect.height() * 0.18),
        rect.width().max(rect.height()) * 0.25,
        egui::Color32::from_rgba_unmultiplied(56, 210, 235, 18),
    );
}

pub fn attach_window(window: &std::sync::Arc<winit::window::Window>) {
    WINDOW.with_borrow_mut(|slot| *slot = Some(std::sync::Arc::downgrade(window)));
}

fn redraw() {
    WINDOW.with_borrow(|slot| {
        if let Some(window) = slot.as_ref().and_then(std::sync::Weak::upgrade) {
            window.request_redraw();
        }
    });
}

pub fn panel_window() -> Option<std::sync::Weak<winit::window::Window>> {
    WINDOW.with_borrow(Clone::clone)
}

fn append(cards: Option<&Value>) {
    RECORD.with_borrow_mut(|record| {
        let Some(writer) = record else { return };
        let result = cards
            .ok_or_else(|| std::io::Error::other("战斗快照格式错误"))
            .and_then(|v| writer.append(v));
        if let Err(error) = result {
            STATUS.with_borrow_mut(|s| *s = format!("记录中断：{error} · {}", writer.path.display()));
            *record = None;
        }
    });
}

fn controls(ui: &mut egui::Ui, current: &Value) {
    RECORD.with_borrow_mut(|record| {
        if let Some(writer) = record {
            if ui.button("⏹ 停止记录").clicked() {
                STATUS.with_borrow_mut(|s| *s = format!("已保存 {}", writer.path.display()));
                *record = None;
            }
        } else if ui.button("⏺ 开始记录").clicked() {
            let result = std::env::var_os("LOCALAPPDATA")
                .ok_or_else(|| std::io::Error::other("缺少本地数据目录"))
                .and_then(|root| {
                    Recording::create(&std::path::PathBuf::from(root).join("AolaLauncherDev/Recordings"))
                })
                .and_then(|mut w| {
                    if current.is_array() {
                        w.append(current)?;
                    }
                    Ok(w)
                });
            match result {
                Ok(writer) => {
                    STATUS.with_borrow_mut(|s| *s = format!("正在记录 {}", writer.path.display()));
                    *record = Some(writer);
                }
                Err(e) => STATUS.with_borrow_mut(|s| *s = format!("无法开始记录：{e}")),
            }
        }
    });
}

fn json(value: &FlashValue) -> Value {
    match value {
        FlashValue::Undefined | FlashValue::Null => Value::Null,
        FlashValue::Bool(v) => Value::from(*v),
        FlashValue::Number(v) => Value::from(*v),
        FlashValue::String(v) => Value::from(v.clone()),
        FlashValue::List(v) => Value::Array(v.iter().map(json).collect()),
        FlashValue::Object(v) => Value::Object(v.iter().map(|(k, v)| (k.clone(), json(v))).collect()),
    }
}

pub fn receive(args: &[FlashValue]) {
    let cards = args
        .first()
        .and_then(|arg| TRACKER.with_borrow_mut(|t| t.ingest(&json(arg)).ok()));
    append(cards.as_ref());
    if let Some(ref units) = cards {
        crate::aola_plugins::dispatch_battle_snapshot(units);
    }
    STATE.with_borrow_mut(|s| s.1 = cards.unwrap_or(Value::Null));
    redraw();
}

pub fn clear() {
    RECORD.with_borrow_mut(|record| {
        if let Some(w) = record.take() {
            STATUS.with_borrow_mut(|s| *s = format!("已保存 {}", w.path.display()));
        }
    });
    TRACKER.with_borrow_mut(|t| t.reset());
    ruffle_core::aola_packet_tap::battle_clear();
    LIVE_BATTLE_VER.set(0);
    crate::aola_plugins::dispatch_battle_reset();
    STATE.with_borrow_mut(|s| s.1 = Value::Null);
    redraw();
    let loaded_json = battle_visuals_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let options = loaded_json
        .as_ref()
        .map(|settings| ruffle_core::battle_visuals::Options {
            opening: settings["opening"].as_bool().unwrap_or_default(),
            appear_movie: settings["appearMovie"].as_bool().unwrap_or_default(),
            shenling_movie: settings["shenlingMovie"].as_bool().unwrap_or_default(),
            switch_effect: settings["switchEffect"].as_bool().unwrap_or_default(),
            bg_switch: settings["bgSwitch"].as_bool().unwrap_or_default(),
            escape: settings["escape"].as_bool().unwrap_or_default(),
            passive_followup: settings["passiveFollowup"].as_bool().unwrap_or_default(),
            contract_attack: settings["contractAttack"].as_bool().unwrap_or_default(),
            skip_skill_movie: settings["skipSkillMovie"].as_bool().unwrap_or_default(),
            weapon_effect: settings["weaponEffect"].as_bool().unwrap_or_default(),
            item_movie: settings["itemMovie"].as_bool().unwrap_or_default(),
            effects: settings["effects"].as_bool().unwrap_or_default(),
            damage: settings["damage"].as_bool().unwrap_or_default(),
            die_movie: settings["dieMovie"].as_bool().unwrap_or_default(),
            skill_name: settings["skillName"].as_bool().unwrap_or_default(),
            transform_effect: settings["transformEffect"].as_bool().unwrap_or_default(),
            standing_pose: settings["standingPose"].as_bool().unwrap_or_default(),
            fast_big_bleed: settings["fastBigBleed"].as_bool().unwrap_or_default(),
        })
        .unwrap_or_default();
    ruffle_core::battle_visuals::set_options(options);
    if let Some(arr) = loaded_json
        .as_ref()
        .and_then(|s| s["customBlocked"].as_array())
    {
        let classes: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        ruffle_core::battle_visuals::set_custom_blocked(classes);
    }
}

fn save_battle_visuals(options: ruffle_core::battle_visuals::Options) {
    let custom = ruffle_core::battle_visuals::list_custom_blocked();
    let result = (|| -> std::io::Result<()> {
        let path = battle_visuals_path()
            .ok_or_else(|| std::io::Error::other("缺少本地数据目录"))?;
        std::fs::create_dir_all(path.parent().expect("settings path has a parent"))?;
        let settings = serde_json::json!({
            "opening": options.opening,
            "appearMovie": options.appear_movie,
            "shenlingMovie": options.shenling_movie,
            "switchEffect": options.switch_effect,
            "bgSwitch": options.bg_switch,
            "escape": options.escape,
            "passiveFollowup": options.passive_followup,
            "contractAttack": options.contract_attack,
            "skipSkillMovie": options.skip_skill_movie,
            "weaponEffect": options.weapon_effect,
            "itemMovie": options.item_movie,
            "effects": options.effects,
            "damage": options.damage,
            "dieMovie": options.die_movie,
            "skillName": options.skill_name,
            "transformEffect": options.transform_effect,
            "standingPose": options.standing_pose,
            "fastBigBleed": options.fast_big_bleed,
            "customBlocked": custom,
        });
        std::fs::write(path, settings.to_string())
    })();
    if let Err(error) = result {
        tracing::warn!(target: "aola_battle", "could not save visual settings: {error}");
    }
}

fn battle_visuals_path() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| std::path::PathBuf::from(root).join("AolaLauncherDev/BattleVisuals.json"))
}

fn battle_visuals_controls(ui: &mut egui::Ui) {
    let previous = ruffle_core::battle_visuals::configured_options();
    let mut options = previous;
    ui.horizontal_wrapped(|ui| {
        ui.heading("战斗演出");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("全部关闭").clicked() {
                options = ruffle_core::battle_visuals::Options::default();
            }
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
        });
    });
    ui.add_space(8.0);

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

    glass_card(ui).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 10.0;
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
        ui.checkbox(&mut options.fast_big_bleed, "大扣血优化")
        .on_hover_text(
            "纯客户端回放加速（不影响任何服务端判定与奖励）：\n\
             1. 队列积压连续空回合时自动合并跳过中间 UI 刷新；\n\
             2. 收到服务端战斗结算包后直接跳过剩余积压回放秒进结算。",
        );
    });
    if options != previous {
        ruffle_core::battle_visuals::set_options(options);
        save_battle_visuals(options);
    }

    ui.add_space(10.0);
    glass_card(ui).show(ui, |ui| {
        let (mut bg_enabled, bg_path, bg_status) = ruffle_core::aola_battle_bg::current_config();
        ui.horizontal_wrapped(|ui| {
            ui.strong("自定义战斗背景");
            ui.weak("（支持 PNG / JPG 静态图与 GIF 动态壁纸）");
        });
        ui.add_space(4.0);
        if ui.checkbox(&mut bg_enabled, "启用自定义战斗背景").changed() {
            ruffle_core::aola_battle_bg::set_enabled(bg_enabled);
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("选择图片 / GIF 动态壁纸...").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("图片或 GIF 动态壁纸", &["png", "jpg", "jpeg", "gif"])
                    .pick_file()
                {
                    ruffle_core::aola_battle_bg::set_background_path(
                        path.display().to_string(),
                    );
                }
            }
            if !bg_path.is_empty() && ui.button("清除背景").clicked() {
                ruffle_core::aola_battle_bg::clear_background();
            }
        });
        if !bg_path.is_empty() {
            let fname = std::path::Path::new(&bg_path)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or(bg_path);
            ui.weak(format!("当前文件：{fname}  ·  {bg_status}"));
        }
    });

    ui.add_space(10.0);
    glass_card(ui).show(ui, |ui| {
        let (mut bgm_cfg, mut previewing, is_playing, bgm_err) = crate::aola_bgm::current_config();
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            ui.strong("自定义 BGM");
            ui.weak("（支持本地 MP3 / WAV / WMA，循环播放）");
            if is_playing {
                ui.colored_label(egui::Color32::from_rgb(120, 220, 150), "♪ 播放中");
            }
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui.checkbox(&mut bgm_cfg.enabled, "启用自定义 BGM").changed() {
                changed = true;
            }
            ui.separator();
            if ui.selectable_label(bgm_cfg.mode == 0, "仅战斗中").clicked() {
                bgm_cfg.mode = 0;
                changed = true;
            }
            if ui.selectable_label(bgm_cfg.mode == 1, "全局循环").clicked() {
                bgm_cfg.mode = 1;
                changed = true;
            }
            ui.separator();
            if ui
                .checkbox(&mut bgm_cfg.mute_game_while_playing, "播放时静音游戏原声")
                .changed()
            {
                changed = true;
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("选择音频文件...").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("音频文件 (MP3 / WAV / WMA)", &["mp3", "wav", "wma", "mid"])
                    .pick_file()
            {
                bgm_cfg.path = path.display().to_string();
                bgm_cfg.enabled = true;
                changed = true;
            }
            if !bgm_cfg.path.is_empty() {
                let preview_label = if previewing { "⏹ 停止试听" } else { "▶ 试听" };
                if ui.button(preview_label).clicked() {
                    previewing = !previewing;
                    crate::aola_bgm::set_previewing(previewing);
                }
                if ui.button("清除 BGM").clicked() {
                    crate::aola_bgm::clear_path();
                    changed = false;
                }
            }
            ui.separator();
            ui.label("音量：");
            if ui
                .add(egui::Slider::new(&mut bgm_cfg.volume, 0..=100).suffix("%"))
                .changed()
            {
                changed = true;
            }
        });
        if changed {
            crate::aola_bgm::update_config(bgm_cfg.clone());
        }
        if !bgm_cfg.path.is_empty() {
            let fname = std::path::Path::new(&bgm_cfg.path)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or(bgm_cfg.path);
            ui.weak(format!("当前音频：{fname}"));
        }
        if !bgm_err.is_empty() {
            ui.colored_label(egui::Color32::from_rgb(245, 130, 120), bgm_err);
        }
    });

    ui.add_space(10.0);
    glass_card(ui).show(ui, |ui| {
        let recording = ruffle_core::battle_visuals::is_recording_unblocked();
        let records = ruffle_core::battle_visuals::list_unblocked_records();
        let custom_list = ruffle_core::battle_visuals::list_custom_blocked();
        ui.collapsing(
            format!("开发者排查：漏网战斗效果记录（已捕获 {} · 自定义屏蔽 {}）", records.len(), custom_list.len()),
            |ui| {
                ui.weak("仅用于排查漏网动画；请勿随意屏蔽倒计时、血条、图标等 UI 组件。");
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let rec_label = if recording {
                        "● 停止记录"
                    } else {
                        "○ 开始记录未屏蔽效果"
                    };
                    if ui.selectable_label(recording, rec_label).clicked() {
                        ruffle_core::battle_visuals::set_recording_unblocked(!recording);
                    }
                    if ui.button("清空记录").clicked() {
                        ruffle_core::battle_visuals::clear_unblocked_records();
                    }
                    if !records.is_empty() && ui.button("复制清单").clicked() {
                        let text = records
                            .iter()
                            .map(|r| format!("{} ({}帧, {}次, parent={})", r.class, r.frames, r.hits, r.parent))
                            .collect::<Vec<_>>()
                            .join("\n");
                        ui.ctx().copy_text(text);
                    }
                });
                if !records.is_empty() {
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical()
                        .id_salt("unblocked-battle-effects")
                        .max_height(170.0)
                        .show(ui, |ui| {
                            for rec in &records {
                                let blocked = ruffle_core::battle_visuals::is_custom_blocked(&rec.class, &rec.local);
                                ui.horizontal(|ui| {
                                    ui.monospace(&rec.class);
                                    ui.weak(format!("{}帧 · {}次", rec.frames, rec.hits));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if blocked {
                                            ui.weak("已屏蔽");
                                        } else if ui.small_button("+ 屏蔽").clicked() {
                                            ruffle_core::battle_visuals::add_custom_blocked(&rec.class);
                                            save_battle_visuals(options);
                                        }
                                    });
                                });
                            }
                        });
                }
                if !custom_list.is_empty() {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.weak("自定义屏蔽名单（即时生效并自动保存）：");
                    ui.horizontal_wrapped(|ui| {
                        for cls in &custom_list {
                            let short = cls.rsplit('.').next().unwrap_or(cls);
                            if ui
                                .small_button(format!("{short} ×"))
                                .on_hover_text(cls)
                                .clicked()
                            {
                                ruffle_core::battle_visuals::remove_custom_blocked(cls);
                                save_battle_visuals(options);
                            }
                        }
                    });
                }
            },
        );
    });
}

pub fn toggle() {
    let open = STATE.with_borrow_mut(|(open, _)| {
        *open = !*open;
        *open
    });
    tracing::info!(target: "aola_battle", "control panel toggle request={open}");
}

/// Legacy in-window overlay is disabled: all panels live inside the independent F1 Control Panel.
pub fn show(_ctx: &egui::Context) {}

pub fn take_open_request() -> bool {
    STATE.with_borrow_mut(|(open, _)| std::mem::take(open))
}

pub fn select_data() {
    NAV.with_borrow_mut(|n| *n = NavPage::BattleData);
}

pub fn load_replay(path: &std::path::Path) {
    let result = (|| -> Result<Vec<Value>, String> {
        let bytes = std::fs::read(path).map_err(|err| err.to_string())?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err("记录超过 16 MB".into());
        }
        let mut verified = Vec::new();
        if crate::recording::replay(std::io::Cursor::new(&bytes), None, &mut verified).is_ok() {
            return serde_json::Deserializer::from_slice(&verified)
                .into_iter::<Value>()
                .map(|event| {
                    event
                        .map(|value| value["units"].clone())
                        .map_err(|err| err.to_string())
                })
                .collect();
        }
        // Backwards-compatible fallback for legacy single-snapshot JSON files.
        let single: Value = serde_json::from_slice(&bytes).map_err(|err| err.to_string())?;
        if let Some(arr) = single.as_array() {
            Ok(vec![Value::Array(arr.clone())])
        } else if let Some(units) = single.get("units").and_then(Value::as_array) {
            Ok(vec![Value::Array(units.clone())])
        } else {
            Err("无法识别的回放文件格式".into())
        }
    })();
    match result {
        Ok(frames) if !frames.is_empty() => {
            crate::aola_plugins::dispatch_battle_reset();
            for frame in &frames {
                crate::aola_plugins::dispatch_battle_snapshot(frame);
            }
            REPLAY.with_borrow_mut(|replay| *replay = Some((0, frames)));
            STATUS.with_borrow_mut(|s| *s = format!("已载入回放：{}", path.display()));
        }
        Ok(_) => STATUS.with_borrow_mut(|s| *s = "回放文件不包含任何快照".into()),
        Err(error) => STATUS.with_borrow_mut(|status| *status = format!("无法打开回放：{error}")),
    }
    redraw();
}

fn apply_panel_theme(ctx: &egui::Context) {
    let alpha = (current_theme().card_alpha.clamp(0.28, 0.95) * 255.0).round() as u8;
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = egui::Color32::from_rgba_unmultiplied(16, 22, 36, alpha);
    visuals.panel_fill = egui::Color32::TRANSPARENT;
    visuals.faint_bg_color = egui::Color32::from_rgba_unmultiplied(28, 38, 58, 120);
    visuals.extreme_bg_color = egui::Color32::from_rgba_unmultiplied(10, 14, 24, 185);
    visuals.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(64, 132, 232, 210);
    visuals.selection.stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(135, 195, 255));
    visuals.widgets.noninteractive.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(195, 220, 255, 28));
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgba_unmultiplied(34, 46, 70, 165);
    visuals.widgets.inactive.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(195, 220, 255, 30));
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgba_unmultiplied(52, 72, 108, 200);
    visuals.widgets.hovered.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(150, 205, 255, 110));
    visuals.widgets.active.bg_fill = egui::Color32::from_rgba_unmultiplied(64, 126, 218, 220);
    visuals.window_corner_radius = egui::CornerRadius::same(12);
    ctx.set_visuals(visuals);
}

fn poll_live_battle() {
    ruffle_core::aola_packet_tap::mark_battle_snapshot_consumer_active();
    let last_ver = LIVE_BATTLE_VER.get();
    if let Some((ver, groups)) = ruffle_core::aola_packet_tap::battle_snapshot_if_changed(last_ver) {
        LIVE_BATTLE_VER.set(ver);
        if groups.as_array().is_some_and(|a| a.is_empty()) {
            TRACKER.with_borrow_mut(|t| t.reset());
            crate::aola_plugins::dispatch_battle_reset();
            STATE.with_borrow_mut(|s| s.1 = Value::Null);
            return;
        }
        if let Ok(cards) = TRACKER.with_borrow_mut(|t| t.ingest(&groups)) {
            append(Some(&cards));
            crate::aola_plugins::dispatch_battle_snapshot(&cards);
            STATE.with_borrow_mut(|s| s.1 = cards);
        }
    }
}

fn load_avatar_texture(ctx: &egui::Context, race_id: i64) -> Option<egui::TextureHandle> {
    if race_id <= 0 {
        return None;
    }
    if let Some(existing) = AVATAR_TEX.with_borrow(|cache| cache.get(&race_id).cloned()) {
        return Some(existing);
    }
    let candidates = [
        format!("pet_face_{race_id}.png"),
        format!("pet_fight_{race_id}.png"),
        format!("pet_newlarge_{race_id}.png"),
        format!("h5_pet_{race_id}.png"),
    ];
    for key in candidates {
        if let Some(bytes) = ruffle_core::aola_h5_pet::disk_cache_get(&key)
            && let Ok(img) = image::load_from_memory(&bytes)
        {
            let rgba = img
                .resize_exact(72, 72, image::imageops::FilterType::Triangle)
                .to_rgba8();
            let color_img = egui::ColorImage::from_rgba_unmultiplied([72, 72], rgba.as_raw());
            let tex = ctx.load_texture(
                format!("aola-avatar-{race_id}"),
                color_img,
                egui::TextureOptions::LINEAR,
            );
            AVATAR_TEX.with_borrow_mut(|cache| {
                if cache.len() > 160 {
                    cache.clear();
                }
                cache.insert(race_id, tex.clone());
            });
            return Some(tex);
        }
    }
    // Not on disk yet: fetch official H5 avatar once in background so it appears automatically.
    let should_fetch = AVATAR_FETCHED.with_borrow_mut(|set| set.insert(race_id));
    if should_fetch {
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("aola-avatar-fetch".to_string())
            .spawn(move || {
                let urls = [
                    format!("https://aola.100bt.com/h5/peticon/newlarge/type1/peticon{race_id}.png"),
                    format!("https://aola.100bt.com/h5/peticon/fight/peticon{race_id}.png"),
                ];
                for url in urls {
                    let mut cmd = std::process::Command::new("curl.exe");
                    cmd.args(["-fsSL", "--max-time", "4", &url]);
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
                    }
                    if let Ok(out) = cmd.output()
                        && out.status.success()
                        && out.stdout.starts_with(b"\x89PNG\r\n\x1a\n")
                    {
                        ruffle_core::aola_h5_pet::disk_cache_put(
                            &format!("pet_face_{race_id}.png"),
                            &out.stdout,
                        );
                        repaint.request_repaint();
                        break;
                    }
                }
            })
            .ok();
    }
    None
}

pub fn control_panel(
    ui: &mut egui::Ui,
    events: &winit::event_loop::EventLoopProxy<crate::custom_event::RuffleEvent>,
    preferences: &crate::preferences::GlobalPreferences,
    active_backend: wgpu::Backend,
) {
    poll_live_battle();
    apply_panel_theme(ui.ctx());
    paint_panel_background(ui.ctx());
    let plugin_tabs = crate::aola_plugins::active_panel_tabs();

    // If the currently selected plugin tab was disabled, fall back cleanly to Plugins.
    NAV.with_borrow_mut(|nav| {
        if let NavPage::PluginTab(pid) = nav
            && !plugin_tabs.iter().any(|(id, _)| id == pid)
        {
            *nav = NavPage::Plugins;
        }
    });

    let sidebar_alpha = ((current_theme().card_alpha + 0.08).clamp(0.36, 0.96) * 255.0).round() as u8;
    let sidebar_frame = egui::Frame::new()
        .fill(egui::Color32::from_rgba_unmultiplied(14, 19, 32, sidebar_alpha))
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(195, 220, 255, 32),
        ))
        .inner_margin(egui::Margin::symmetric(10, 12));

    egui::Panel::left("aola_control_sidebar")
        .resizable(false)
        .exact_size(152.0)
        .frame(sidebar_frame)
        .show(ui, |ui| {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("✦ 星启")
                    .strong()
                    .size(18.0)
                    .color(egui::Color32::from_rgb(138, 198, 255)),
            );
            ui.weak("F1 打开/关闭");
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);

            let mut current = NAV.with_borrow(Clone::clone);
            let nav_btn = |ui: &mut egui::Ui, current: &mut NavPage, target: NavPage, label: &str| {
                let selected = *current == target;
                let btn = egui::Button::selectable(selected, label)
                    .corner_radius(egui::CornerRadius::same(8))
                    .min_size(egui::vec2(130.0, 30.0));
                if ui.add(btn).clicked() {
                    *current = target;
                }
            };

            nav_btn(ui, &mut current, NavPage::BattleData, "对战数据");
            nav_btn(ui, &mut current, NavPage::Developer, "开发者工具");
            nav_btn(ui, &mut current, NavPage::Graphics, "画质与性能");
            nav_btn(ui, &mut current, NavPage::BattleVisuals, "战斗演出");
            nav_btn(ui, &mut current, NavPage::Plugins, "插件扩展");
            nav_btn(ui, &mut current, NavPage::Tools, "工具与帮助");

            if !plugin_tabs.is_empty() {
                ui.add_space(4.0);
                ui.separator();
                ui.weak("已启用扩展");
                for (pid, label) in &plugin_tabs {
                    nav_btn(ui, &mut current, NavPage::PluginTab(pid.clone()), label);
                }
            }

            NAV.with_borrow_mut(|n| *n = current);
        });

    let content_frame = egui::Frame::new()
        .fill(egui::Color32::TRANSPARENT)
        .inner_margin(egui::Margin::same(14));

    egui::CentralPanel::default().frame(content_frame).show(ui, |ui| {
        ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
        let page = NAV.with_borrow(Clone::clone);
        match page {
            NavPage::BattleData => show_battle_data(ui, events),
            NavPage::Developer => {
                crate::developer_panel::show(ui);
            }
            NavPage::Graphics => {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    show_graphics_page(ui, events, preferences, active_backend);
                });
            }
            NavPage::BattleVisuals => {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    battle_visuals_controls(ui);
                });
            }
            NavPage::Plugins => {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    crate::aola_plugins::render_manager_ui(ui);
                });
            }
            NavPage::PluginTab(pid) => {
                crate::aola_plugins::render_plugin_tab(&pid, ui);
            }
            NavPage::Tools => {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    show_tools_page(ui, events);
                });
            }
        }
    });
}

fn show_battle_data(
    ui: &mut egui::Ui,
    events: &winit::event_loop::EventLoopProxy<crate::custom_event::RuffleEvent>,
) {
    use crate::custom_event::RuffleEvent;
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(200));
    STATE.with_borrow(|(_, cards)| {
        ui.horizontal_wrapped(|ui| {
            ui.heading("对战数据");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("📂 打开回放").clicked() {
                    let events = events.clone();
                    tokio::spawn(async move {
                        if let Some(file) = rfd::AsyncFileDialog::new()
                            .add_filter("对战记录", &["jsonl", "json"])
                            .pick_file()
                            .await
                        {
                            let _ = events.send_event(RuffleEvent::AolaReplay(file.path().to_owned()));
                        }
                    });
                }
                if REPLAY.with_borrow(Option::is_none) {
                    controls(ui, cards);
                }
            });
        });

        STATUS.with_borrow(|s| {
            if !s.is_empty() {
                ui.weak(s);
            }
        });

        let replay = REPLAY.with_borrow_mut(|replay| {
            let (index, frames) = replay.as_mut()?;
            let frame = frames[*index].clone();
            let mut close = false;
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(egui::Color32::from_rgb(95, 180, 255), "离线回放模式");
                ui.add(egui::Slider::new(index, 0..=frames.len() - 1).text("快照序号"));
                if ui.button("返回实时数据").clicked() {
                    close = true;
                }
            });
            if close {
                *replay = None;
            }
            Some(frame)
        });
        ui.separator();

        let active_cards = replay.as_ref().unwrap_or(cards);
        let Some(units) = active_cards.as_array().filter(|u| !u.is_empty()) else {
            ui.add_space(20.0);
            ui.weak("当前未检测到在场战斗单位。进入战斗后将自动接收实时快照，也可点击右上角「打开回放」查看历史记录。");
            return;
        };

        let mut side_filter = SIDE_FILTER.get();
        let mut show_bag = SHOW_BAG_PETS.get();
        let on_field_count = units
            .iter()
            .filter(|u| u["inBattle"].as_bool().unwrap_or(true))
            .count();
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!(
                "{} · 在场 {} / 共 {} 只",
                if replay.is_some() { "离线回放" } else { "正在进行战斗" },
                on_field_count,
                units.len()
            ));
            ui.separator();
            ui.selectable_value(&mut side_filter, SideFilter::All, "全部");
            ui.selectable_value(&mut side_filter, SideFilter::EnemyOnly, "仅敌方");
            ui.selectable_value(&mut side_filter, SideFilter::AllyOnly, "仅我方");
            ui.separator();
            ui.checkbox(&mut show_bag, "显示背包全部亚比");
            if let Some(pmm_id) = units.iter().find_map(|u| u["pmmId"].as_i64()) {
                ui.separator();
                ui.colored_label(
                    egui::Color32::from_rgb(80, 210, 120),
                    format!("● 角色ID：{pmm_id}"),
                );
            }
        });
        SIDE_FILTER.set(side_filter);
        SHOW_BAG_PETS.set(show_bag);

        let visible_units: Vec<&Value> = units
            .iter()
            .filter(|u| show_bag || u["inBattle"].as_bool().unwrap_or(true))
            .filter(|u| match side_filter {
                SideFilter::All => true,
                SideFilter::EnemyOnly => u["side"].as_str() == Some("敌方") || (u["side"].is_null() && u["group"].as_u64() != Some(0)),
                SideFilter::AllyOnly => u["side"].as_str() == Some("我方") || (u["side"].is_null() && u["group"].as_u64() == Some(0)),
            })
            .collect();

        if visible_units.is_empty() {
            ui.add_space(16.0);
            ui.weak("当前筛选条件下暂无单位，可切换到「全部」或勾选「显示背包全部亚比」。");
            return;
        }

        egui::ScrollArea::vertical().id_salt("battle-main-scroll").show(ui, |ui| {
            egui::ScrollArea::horizontal().id_salt("battle-units").show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    for unit in &visible_units {
                        let in_battle = unit["inBattle"].as_bool().unwrap_or(true);
                        let race_id = unit["raceId"].as_i64().unwrap_or(0);
                        glass_card(ui)
                            .inner_margin(egui::Margin::same(12))
                            .show(ui, |ui| {
                                ui.set_width(214.0);
                                ui.vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        if let Some(tex) = load_avatar_texture(ui.ctx(), race_id) {
                                            ui.add(
                                                egui::Image::new(&tex)
                                                    .fit_to_exact_size(egui::vec2(48.0, 48.0))
                                                    .corner_radius(6.0),
                                            );
                                        }
                                        ui.vertical(|ui| {
                                            let name = unit["name"].as_str().unwrap_or("未知单位");
                                            ui.label(egui::RichText::new(name).strong());
                                            ui.horizontal(|ui| {
                                                ui.weak(unit_position(unit));
                                                if !in_battle {
                                                    ui.colored_label(
                                                        egui::Color32::from_rgb(150, 165, 190),
                                                        "后备",
                                                    );
                                                }
                                            });
                                        });
                                    });
                                    ui.add_space(6.0);
                                    let hp = &unit["hp"];
                                    let max = &unit["maxHp"];
                                    let label = format!("HP {}/{}", number(hp), number(max));
                                    if let (Some(h), Some(m)) = (hp.as_f64(), max.as_f64()) && m > 0.0 {
                                        let ratio = (h / m).clamp(0.0, 1.0) as f32;
                                        ui.add(
                                            egui::ProgressBar::new(ratio)
                                                .desired_width(206.0)
                                                .text(format!("{label} ({:.0}%)", ratio * 100.0)),
                                        );
                                    } else {
                                        ui.label(label);
                                    }
                                    if let Some(ch) = unit["character"].as_str().filter(|s| !s.is_empty()) {
                                        ui.label(format!("性格：{ch}"));
                                    }
                                    if let Some(gq) = unit["gqSoul"].as_i64() {
                                        ui.label(format!("光能：{gq}"));
                                    }
                                    if let Some(skills) = unit["skills"].as_array().filter(|a| !a.is_empty()) {
                                        ui.separator();
                                        for sk in skills.iter().take(6) {
                                            let sk_name = sk["name"].as_str().unwrap_or("技能");
                                            let pp = match (sk["pp"].as_i64(), sk["maxPp"].as_i64()) {
                                                (Some(c), Some(m)) => format!("{c}/{m}"),
                                                (Some(c), None) => format!("{c}"),
                                                _ => "-".to_string(),
                                            };
                                            ui.horizontal(|ui| {
                                                ui.label(sk_name);
                                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                    ui.monospace(pp);
                                                });
                                            });
                                        }
                                    }
                                });
                            });
                    }
                });
            });

            ui.add_space(10.0);
            let mut apply_stage = APPLY_ATTR_STAGE.get();
            ui.horizontal_wrapped(|ui| {
                ui.strong("五项基础属性");
                ui.separator();
                ui.checkbox(&mut apply_stage, "叠加属性等级修正")
                    .on_hover_text(
                        "攻击/特攻/防御/特防：正等级 × (4+n)/4，负等级 × 4/(4-n)\n速度：正等级 × (3+n)/3，负等级 × 3/(3-n)",
                    );
            });
            APPLY_ATTR_STAGE.set(apply_stage);

            let apply_stage_mul = |stat_key: &str, raw: f64, stage: i64| -> i64 {
                if stage == 0 {
                    return raw.round() as i64;
                }
                let n = stage as f64;
                let mult = if stat_key == "speed" {
                    if stage > 0 {
                        (3.0 + n) / 3.0
                    } else {
                        3.0 / (3.0 - n)
                    }
                } else if stage > 0 {
                    (4.0 + n) / 4.0
                } else {
                    4.0 / (4.0 - n)
                };
                (raw * mult).round() as i64
            };

            egui::ScrollArea::horizontal().id_salt("base-stats-scroll").show(ui, |ui| {
                egui::Grid::new("base-stats")
                    .striped(true)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        let columns = [
                            ("attack", "攻击"),
                            ("specialAttack", "特攻"),
                            ("defence", "防御"),
                            ("specialDefence", "特防"),
                            ("speed", "速度"),
                        ];
                        ui.strong("单位 / 站位");
                        for (_, name) in columns {
                            ui.strong(name);
                        }
                        ui.strong("数据来源");
                        ui.end_row();

                        for unit in &visible_units {
                            let label = unit["name"].as_str().unwrap_or("未知单位");
                            let bag_tag = if !unit["inBattle"].as_bool().unwrap_or(true) {
                                " [后备]"
                            } else {
                                ""
                            };
                            ui.label(format!("{label}{bag_tag} · {}", unit_position(unit)));
                            let mut any_base = false;
                            let mut any_stage_applied = false;
                            for (key, _) in columns {
                                let value = &unit["base"][key];
                                if let Some(raw) = value.as_f64() {
                                    any_base = true;
                                    let stage = unit["attrLevels"][key].as_i64().unwrap_or(0);
                                    if apply_stage && stage != 0 {
                                        any_stage_applied = true;
                                        let adj = apply_stage_mul(key, raw, stage);
                                        let sign = if stage > 0 { "+" } else { "" };
                                        ui.monospace(format!("{adj} ({sign}{stage})"));
                                    } else {
                                        ui.monospace(number(value));
                                    }
                                } else {
                                    ui.weak("暂无数据");
                                }
                            }
                            let src_badge = match (any_base, any_stage_applied) {
                                (true, true) => "基础值+属性修正",
                                (true, false) => "开场基准",
                                (false, _) => "暂无数据",
                            };
                            ui.weak(src_badge);
                            ui.end_row();
                        }
                    });
            });
        });
    });
}

fn show_graphics_page(
    ui: &mut egui::Ui,
    events: &winit::event_loop::EventLoopProxy<crate::custom_event::RuffleEvent>,
    preferences: &crate::preferences::GlobalPreferences,
    active_backend: wgpu::Backend,
) {
    use crate::custom_event::RuffleEvent;
    ui.heading("画质与性能");
    ui.add_space(4.0);

    glass_card(ui).show(ui, |ui| {
        graphics_backend_controls(ui, preferences, active_backend);
            ui.separator();
            ui.label("窗口分辨率 (960×560 倍数)");
            let current_scale = crate::aola_window::preferred_scale();
            ui.horizontal_wrapped(|ui| {
                for (scale, _, _, label) in crate::aola_window::RESOLUTION_PRESETS {
                    if ui.selectable_label(scale == current_scale, label).clicked() {
                        let _ = events.send_event(RuffleEvent::AolaWindowScale(scale));
                    }
                }
            });
            ui.label("高帧率设置");
            let current_fps = crate::aola_window::target_fps();
            ui.horizontal_wrapped(|ui| {
                for (fps, label) in crate::aola_window::FPS_PRESETS {
                    if ui.selectable_label(fps == current_fps, label).clicked() {
                        let _ = events.send_event(RuffleEvent::AolaFrameRate(fps));
                    }
                }
            });
            ui.label("游戏变速");
            let current_speed = crate::aola_window::speed_percent();
            ui.horizontal_wrapped(|ui| {
                for (pct, label) in crate::aola_window::SPEED_PRESETS {
                    if ui.selectable_label(pct == current_speed, label).clicked() {
                        let _ = events.send_event(RuffleEvent::AolaSpeed(pct));
                    }
                }
            });
        });

    ui.add_space(8.0);
    glass_card(ui).show(ui, |ui| {
        ui.strong("控制面板外观与自定义背景");
        let mut theme = current_theme();
        let mut theme_changed = false;
        ui.horizontal_wrapped(|ui| {
            if ui.button("🖼 选择自定义背景").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("图片文件", &["png", "jpg", "jpeg"])
                    .pick_file()
            {
                theme.background_path = Some(path.display().to_string());
                theme_changed = true;
            }
            if theme.background_path.is_some() && ui.button("恢复默认背景").clicked() {
                theme.background_path = None;
                BG_TEX.with_borrow_mut(|c| *c = None);
                BG_ERR.with_borrow_mut(|e| *e = None);
                theme_changed = true;
            }
        });
        if let Some(bg) = &theme.background_path {
            ui.weak(format!("当前背景：{bg}"));
        }
        BG_ERR.with_borrow(|err| {
            if let Some(e) = err {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
        });
        theme_changed |= ui
            .add(egui::Slider::new(&mut theme.bg_dim, 0.05..=0.90).text("背景暗度"))
            .changed();
        theme_changed |= ui
            .add(egui::Slider::new(&mut theme.card_alpha, 0.28..=0.95).text("玻璃卡片不透明度"))
            .changed();
        if theme_changed {
            save_theme(theme);
        }
    });

    ui.add_space(8.0);
    glass_card(ui).show(ui, |ui| {
        ui.strong("本地缓存目录（按当前系统用户独立存放）");
        if let Some(swf_dir) = ruffle_core::aola_h5_pet::static_cache_dir() {
            let root = swf_dir.parent().unwrap_or(&swf_dir).to_path_buf();
            ui.label(format!("缓存位置：{}", root.display()));
            ui.horizontal_wrapped(|ui| {
                if ui.button("📂 打开缓存目录").clicked() {
                    let _ = std::fs::create_dir_all(&root);
                    let _ = std::process::Command::new("explorer").arg(&root).spawn();
                }
                if ui.button("复制路径").clicked() {
                    ui.ctx().copy_text(root.display().to_string());
                }
            });
        }
    });

    ui.add_space(8.0);
    glass_card(ui).show(ui, |ui| {
        ui.strong("高清资源与渲染比例");
        ui.label("渲染质量");
        ui.horizontal_wrapped(|ui| {
            for (label, quality) in [("流畅", "medium"), ("均衡", "high"), ("高清", "best")] {
                if ui.button(label).clicked() {
                    let _ = events.send_event(RuffleEvent::AolaQuality(quality));
                }
            }
        });
        ui.label("内部渲染比例");
        ui.horizontal_wrapped(|ui| {
            for scale in [75, 100, 150, 200] {
                if ui.button(format!("{scale}%")).clicked() {
                    let _ = events.send_event(RuffleEvent::AolaRenderScale(scale));
                }
            }
        });
        let mut h5_hd = ruffle_core::aola_h5_pet::is_enabled();
        if ui.checkbox(&mut h5_hd, "亚比高清立绘与原生 Spine").changed() {
            crate::aola_window::set_h5_pet_hd(h5_hd);
        }
        let mut h5_act = ruffle_core::aola_h5_pet::is_act_icon_enabled();
        if ui.checkbox(&mut h5_act, "活动图标高清").changed() {
            crate::aola_window::set_h5_act_icon(h5_act);
        }
    });

    ui.add_space(10.0);
    glass_card(ui).show(ui, |ui| {
        let snap = ruffle_core::aola_telemetry::snapshot();
        ui.horizontal_wrapped(|ui| {
            ui.strong("性能与内存遥测");
            ui.weak(format!(
                "· 调度状态：{}",
                ruffle_core::aola_telemetry::governor_state_label(snap.governor_state)
            ));
            let mut smart_ws = crate::aola_memory_governor::is_smart_ws_trim_enabled();
            if ui
                .checkbox(&mut smart_ws, "退战/切图自动精简工作集")
                .changed()
            {
                crate::aola_memory_governor::set_smart_ws_trim_enabled(smart_ws);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("释放空闲工作集").clicked() {
                    crate::aola_memory_governor::request_manual_ws_trim();
                }
                if ui.small_button("清理冷资源").clicked() {
                    crate::aola_memory_governor::request_manual_reclaim();
                }
            });
        });
        ui.add_space(4.0);
        ui.monospace(format!(
            "FPS: {:.1}  平均: {:.1}ms  P95: {:.1}ms  P99: {:.1}ms  卡顿(>50/100/200ms): {}/{}/{}",
            snap.actual_fps,
            snap.avg_frame_ms,
            snap.p95_frame_ms,
            snap.p99_frame_ms,
            snap.stutter_50ms,
            snap.stutter_100ms,
            snap.stutter_200ms,
        ));
        ui.monospace(format!(
            "AVM2: {:.2}ms(峰{:.1})  渲染: {:.2}ms(峰{:.1})  GC: {:.2}ms({}次)  清理: {:.2}ms",
            snap.last_avm2_us as f64 / 1000.0,
            snap.max_avm2_us as f64 / 1000.0,
            snap.last_render_us as f64 / 1000.0,
            snap.max_render_us as f64 / 1000.0,
            snap.last_gc_us as f64 / 1000.0,
            snap.total_gc_cycles,
            snap.last_reclaim_us as f64 / 1000.0,
        ));
        ui.monospace(format!(
            "私有内存: {}MB  工作集: {}MB  缺页: {}  SWF: {}(唯一{})/{}MB  BitmapData: {}({}MB)",
            snap.private_bytes / (1024 * 1024),
            snap.working_set_bytes / (1024 * 1024),
            snap.page_faults,
            snap.swf_movies,
            snap.swf_unique,
            snap.swf_bytes / (1024 * 1024),
            snap.bmd_count,
            (snap.bmd_heap_bytes + snap.bmd_mapped_bytes) / (1024 * 1024),
        ));
        ui.monospace(format!(
            "Spine: {}素材/{}贴图/{}MB  改模: {}包/{}MB  后台(下载/解码): {}/{}  淘汰重载: {}",
            snap.spine_assets,
            snap.spine_gpu_textures,
            snap.spine_rgba_bytes / (1024 * 1024),
            snap.mod_packs,
            snap.mod_rgba_bytes / (1024 * 1024),
            snap.bg_downloads,
            snap.bg_decodes,
            snap.reload_after_evict,
        ));
    });
}

fn show_tools_page(
    ui: &mut egui::Ui,
    events: &winit::event_loop::EventLoopProxy<crate::custom_event::RuffleEvent>,
) {
    use crate::custom_event::RuffleEvent;
    ui.heading("工具与帮助");
    ui.add_space(8.0);
    glass_card(ui).show(ui, |ui| {
        ui.strong("星启登录器");
        ui.label("快捷键：F1 打开或关闭控制面板");
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button("切换静音").clicked() {
                let _ = events.send_event(RuffleEvent::AolaMute);
            }
            if let Some(swf_dir) = ruffle_core::aola_h5_pet::static_cache_dir() {
                let root = swf_dir.parent().unwrap_or(&swf_dir).to_path_buf();
                if ui.button("📂 打开缓存目录").clicked() {
                    let _ = std::fs::create_dir_all(&root);
                    let _ = std::process::Command::new("explorer").arg(&root).spawn();
                }
            }
            if let Some(stage) = std::env::var_os("AOLA_LOGIN_STAGE_LOG")
                && ui.button("复制日志路径").clicked()
            {
                let log = std::path::PathBuf::from(stage).with_file_name("ruffle.log");
                ui.ctx().copy_text(log.display().to_string());
            }
        });
    });
}

fn graphics_backend_controls(
    ui: &mut egui::Ui,
    preferences: &crate::preferences::GlobalPreferences,
    active: wgpu::Backend,
) {
    use ruffle_render_wgpu::clap::GraphicsBackend;
    let names = [
        (GraphicsBackend::Default, "自动"),
        (GraphicsBackend::Dx12, "DirectX 12"),
        (GraphicsBackend::Vulkan, "Vulkan"),
        (GraphicsBackend::Gl, "OpenGL"),
    ];
    let preferred = preferences.graphics_backends();
    let mut selected = preferred;
    let label = names
        .iter()
        .find(|(backend, _)| *backend == preferred)
        .map_or("自动", |(_, label)| *label);
    egui::ComboBox::from_label("渲染后端")
        .selected_text(label)
        .show_ui(ui, |ui| {
            for (backend, label) in names {
                ui.selectable_value(&mut selected, backend, label);
            }
        });
    if selected != preferred {
        let result = preferences.write_preferences(|writer| writer.set_graphics_backend(selected));
        GRAPHICS_SAVE_ERROR
            .with_borrow_mut(|error| *error = result.err().map(|error| error.to_string()));
    }
    let active = match active {
        wgpu::Backend::Dx12 => "DirectX 12",
        wgpu::Backend::Vulkan => "Vulkan",
        wgpu::Backend::Gl => "OpenGL",
        _ => active.to_str(),
    };
    ui.weak(format!("当前使用 {active} · 更改后下次启动生效"));
    GRAPHICS_SAVE_ERROR.with_borrow(|error| {
        if let Some(error) = error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("无法保存渲染后端：{error}"),
            );
        }
    });
}

fn unit_position(unit: &Value) -> String {
    let side = unit["side"].as_str().unwrap_or_else(|| {
        if unit["group"].as_u64() == Some(0) {
            "我方"
        } else {
            "敌方"
        }
    });
    if let Some(slot_id) = unit["slotId"].as_i64() {
        format!("{side} · 位置 {slot_id}")
    } else if let Some(loca_id) = unit["locaId"].as_i64() {
        format!("{side} · 位置 {loca_id}")
    } else if let Some(slot) = unit["slot"].as_u64() {
        format!("{side} · 位置 {slot}")
    } else {
        format!("{side} · 位置未知")
    }
}

fn number(value: &Value) -> String {
    value
        .as_number()
        .map(ToString::to_string)
        .unwrap_or_else(|| "暂无数据".into())
}
