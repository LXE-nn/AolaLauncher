use serde_json::Value;
use std::cell::RefCell;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const PLUGIN_API_VERSION: u32 = 1;
const PLUGIN_WARN_BUDGET_MS: u128 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    BattleReadOnly,
    AssetTraceReadOnly,
}

impl Permission {
    pub fn label(self) -> &'static str {
        match self {
            Self::BattleReadOnly => "只读对战快照",
            Self::AssetTraceReadOnly => "只读素材与动画记录",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: u32,
    pub description: String,
    pub permissions: Vec<Permission>,
}

pub trait AolaPlugin {
    fn manifest(&self) -> PluginManifest;
    fn on_battle_snapshot(&mut self, units: &Value);
    fn on_battle_reset(&mut self);
    fn panel_tab_label(&self) -> Option<String>;
    fn render_panel(&mut self, ui: &mut egui::Ui);
    fn stop_background(&mut self) {}
    fn source_path(&self) -> Option<&Path> {
        None
    }
}

struct PluginSlot {
    plugin: Box<dyn AolaPlugin>,
    enabled: bool,
    last_error: Option<String>,
    last_duration_us: u64,
    event_count: u64,
}

pub struct PluginHost {
    slots: Vec<PluginSlot>,
    status: String,
    loaded_disk: bool,
}

impl Default for PluginHost {
    fn default() -> Self {
        let mut host = Self {
            slots: Vec::new(),
            status: String::new(),
            loaded_disk: false,
        };
        host.register(
            Box::new(AppearanceModPlugin),
            ruffle_core::aola_h5_pet::is_mod_enabled(),
        );
        host.register(Box::new(WorldMapPlugin::default()), true);
        host.register(Box::new(AllActivitiesPlugin::default()), true);
        host.register(Box::new(TeamPresetPlugin::default()), true);
        host.register(Box::new(CritStatsPlugin::default()), true);
        host.register(Box::new(CustomScriptsPlugin::default()), true);
        host
    }
}

struct AppearanceModPlugin;

impl AolaPlugin for AppearanceModPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: "xingqi.appearance_mod".to_string(),
            name: "形象改模".to_string(),
            version: "1.0.0".to_string(),
            api_version: PLUGIN_API_VERSION,
            description: "任意亚比形态、皮肤、官方海报与本地自定义海报替换（游戏内悬浮窗操作，纯本地生效）。".to_string(),
            permissions: vec![Permission::BattleReadOnly],
        }
    }

    fn on_battle_snapshot(&mut self, units: &Value) {
        if let Some(arr) = units.as_array() {
            for u in arr {
                if let Some(id) = u["raceId"].as_i64()
                    && id > 0
                {
                    let name = u["name"].as_str().unwrap_or("");
                    ruffle_core::aola_h5_pet::record_known_pet(&id.to_string(), name);
                }
            }
        }
    }

    fn on_battle_reset(&mut self) {}

    fn panel_tab_label(&self) -> Option<String> {
        None
    }

    fn render_panel(&mut self, ui: &mut egui::Ui) {
        if ui.button("打开游戏内改模悬浮窗").clicked() {
            crate::aola_mod_ui::set_open(true);
        }
    }
}

#[derive(Default)]
struct WorldMapPlugin {
    search: String,
    custom_key: String,
    status: String,
    /// 0 = all, 1 = hidden/delisted (`cansearch="false"`), 2 = searchable current maps
    filter: u8,
    region_filter: String,
    only_favorites: bool,
    favorites_loaded: bool,
    favorites: std::collections::BTreeSet<String>,
}

impl WorldMapPlugin {
    fn ensure_favorites_loaded(&mut self) {
        if !self.favorites_loaded {
            self.favorites_loaded = true;
            self.favorites = ruffle_core::aola_packet_tap::load_favorite_scenes();
        }
    }
}

impl AolaPlugin for WorldMapPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: "xingqi.world_map".to_string(),
            name: "全地图传送".to_string(),
            version: "1.2.0".to_string(),
            api_version: PLUGIN_API_VERSION,
            description: "自动解析官方 config.xml 收录 2000+ 历史及当前场景，支持按星系区域筛选、收藏置顶与自定义 key 直达。".to_string(),
            permissions: vec![Permission::BattleReadOnly],
        }
    }

    fn on_battle_snapshot(&mut self, _units: &Value) {}
    fn on_battle_reset(&mut self) {}

    fn panel_tab_label(&self) -> Option<String> {
        Some("全地图传送".to_string())
    }

    fn render_panel(&mut self, ui: &mut egui::Ui) {
        self.ensure_favorites_loaded();
        let ready = ruffle_core::aola_packet_tap::is_scene_manager_ready();
        let scenes = ruffle_core::aola_packet_tap::list_known_scenes();
        let total_count = scenes.len();
        let hidden_count = scenes.iter().filter(|s| s.hidden).count();

        let mut region_counts = std::collections::BTreeMap::<String, usize>::new();
        let mut unassigned_count = 0usize;
        for s in &scenes {
            if s.region.is_empty() {
                unassigned_count += 1;
            } else {
                *region_counts.entry(s.region.clone()).or_insert(0) += 1;
            }
        }

        ui.horizontal_wrapped(|ui| {
            ui.heading("全地图传送");
            if ready {
                ui.colored_label(egui::Color32::from_rgb(110, 224, 150), "● 场景引擎已就绪");
            } else {
                ui.weak("○ 请先登录进入游戏主场景");
            }
            ui.weak(format!(
                "· 共 {total_count} 张官方地图（隐藏/老图 {hidden_count} 张 · 收藏 {} 张）",
                self.favorites.len()
            ));
        });
        ui.add_space(6.0);

        ui.horizontal_wrapped(|ui| {
            ui.label("直达场景 Key：");
            ui.add(egui::TextEdit::singleline(&mut self.custom_key).desired_width(180.0));
            if ui
                .add_enabled(
                    ready && !self.custom_key.trim().is_empty(),
                    egui::Button::new("立即传送"),
                )
                .clicked()
            {
                let key = self.custom_key.trim().to_string();
                ruffle_core::aola_packet_tap::record_known_scene(&key, "");
                ruffle_core::aola_packet_tap::queue_scene_teleport(key.clone());
                self.status = format!("已请求传送至：{key}");
            }
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label("搜索地图：");
            ui.add(egui::TextEdit::singleline(&mut self.search).desired_width(170.0));
            ui.selectable_value(&mut self.filter, 0, "全部");
            ui.selectable_value(&mut self.filter, 1, "隐藏/老图");
            ui.selectable_value(&mut self.filter, 2, "现行地图");
            if ui
                .selectable_label(self.only_favorites, "★ 仅看收藏")
                .clicked()
            {
                self.only_favorites = !self.only_favorites;
            }
            let selected_region_label = if self.region_filter.is_empty() {
                "全部区域".to_string()
            } else if self.region_filter == "__unassigned__" {
                "其他/未分区".to_string()
            } else {
                self.region_filter.clone()
            };
            egui::ComboBox::from_id_salt("world-map-region-filter")
                .selected_text(selected_region_label)
                .width(135.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.region_filter, String::new(), "全部区域");
                    for (reg, cnt) in &region_counts {
                        ui.selectable_value(
                            &mut self.region_filter,
                            reg.clone(),
                            format!("{reg} ({cnt})"),
                        );
                    }
                    if unassigned_count > 0 {
                        ui.selectable_value(
                            &mut self.region_filter,
                            "__unassigned__".to_string(),
                            format!("其他/未分区 ({unassigned_count})"),
                        );
                    }
                });
        });
        if !self.status.is_empty() {
            ui.add_space(4.0);
            ui.colored_label(egui::Color32::from_rgb(130, 210, 255), &self.status);
        }
        ui.add_space(6.0);
        ui.separator();

        let q = self.search.trim().to_ascii_lowercase();
        let mut filtered: Vec<_> = scenes
            .into_iter()
            .filter(|s| !self.only_favorites || self.favorites.contains(&s.key))
            .filter(|s| match self.filter {
                1 => s.hidden,
                2 => !s.hidden,
                _ => true,
            })
            .filter(|s| {
                if self.region_filter.is_empty() {
                    true
                } else if self.region_filter == "__unassigned__" {
                    s.region.is_empty()
                } else {
                    s.region == self.region_filter
                }
            })
            .filter(|s| {
                q.is_empty()
                    || s.key.to_ascii_lowercase().contains(&q)
                    || s.label.to_ascii_lowercase().contains(&q)
                    || s.region.to_ascii_lowercase().contains(&q)
            })
            .collect();

        filtered.sort_by(|a, b| {
            let fa = self.favorites.contains(&a.key);
            let fb = self.favorites.contains(&b.key);
            fb.cmp(&fa).then_with(|| a.key.cmp(&b.key))
        });

        ui.weak(format!("匹配结果：{} 张（收藏自动置顶）", filtered.len()));
        ui.add_space(4.0);

        let mut toggled_fav: Option<String> = None;
        egui::ScrollArea::vertical()
            .id_salt("world-map-scene-list")
            .max_height(350.0)
            .show_rows(ui, 26.0, filtered.len(), |ui, row_range| {
                for entry in &filtered[row_range] {
                    let is_fav = self.favorites.contains(&entry.key);
                    ui.horizontal(|ui| {
                        let star_text = if is_fav {
                            egui::RichText::new("★").color(egui::Color32::from_rgb(255, 210, 80))
                        } else {
                            egui::RichText::new("☆").weak()
                        };
                        if ui
                            .add(egui::Button::new(star_text).frame(false))
                            .on_hover_text(if is_fav { "取消收藏" } else { "收藏并置顶" })
                            .clicked()
                        {
                            toggled_fav = Some(entry.key.clone());
                        }
                        let title = if entry.label.is_empty() {
                            entry.key.clone()
                        } else {
                            format!("{}  ({})", entry.label, entry.key)
                        };
                        if entry.hidden {
                            ui.colored_label(egui::Color32::from_rgb(245, 200, 120), "[老图]");
                        }
                        if !entry.region.is_empty() {
                            ui.colored_label(
                                egui::Color32::from_rgb(130, 195, 240),
                                format!("[{}]", entry.region),
                            );
                        }
                        ui.label(&title);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(ready, egui::Button::new("传送"))
                                .clicked()
                            {
                                ruffle_core::aola_packet_tap::queue_scene_teleport(
                                    entry.key.clone(),
                                );
                                self.status = format!("已请求传送至：{title}");
                            }
                        });
                    });
                }
            });

        if let Some(key) = toggled_fav {
            if !self.favorites.remove(&key) {
                self.favorites.insert(key);
            }
            ruffle_core::aola_packet_tap::save_favorite_scenes(&self.favorites);
        }
    }
}

#[derive(Default)]
struct AllActivitiesPlugin {
    search: String,
    custom_file: String,
    custom_cls: String,
    custom_data: String,
    status: String,
    /// 0 = all, 1 = hidden/timed, 2 = open/regular
    filter: u8,
    /// 0 = 全部年份, 1 = 2026, 2 = 2025, 3 = 2024, 4 = 2022-2023, 5 = 2021及更早, 6 = 未知年份
    year_filter: u8,
    scene_filter: String,
    only_favorites: bool,
    favorites_loaded: bool,
    favorites: std::collections::BTreeSet<String>,
}

impl AllActivitiesPlugin {
    fn ensure_favorites_loaded(&mut self) {
        if !self.favorites_loaded {
            self.favorites_loaded = true;
            self.favorites = ruffle_core::aola_packet_tap::load_favorite_activities();
        }
    }

    fn year_filter_label(code: u8) -> &'static str {
        match code {
            1 => "2026 年",
            2 => "2025 年",
            3 => "2024 年",
            4 => "2022–2023 年",
            5 => "2021 年及更早",
            6 => "未标年份",
            _ => "全部年份",
        }
    }

    fn matches_year(filter: u8, year: u16) -> bool {
        match filter {
            1 => year == 2026,
            2 => year == 2025,
            3 => year == 2024,
            4 => (2022..=2023).contains(&year),
            5 => year > 0 && year <= 2021,
            6 => year == 0,
            _ => true,
        }
    }
}

impl AolaPlugin for AllActivitiesPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: "xingqi.all_activities".to_string(),
            name: "全活动".to_string(),
            version: "1.1.0".to_string(),
            api_version: PLUGIN_API_VERSION,
            description: "自动解析官方 sceneitem.xml 收录 1,000+ 活动面板入口，支持按上架年份/场景筛选、收藏置顶及导入扩展活动清单。".to_string(),
            permissions: vec![Permission::BattleReadOnly],
        }
    }

    fn on_battle_snapshot(&mut self, _units: &Value) {}
    fn on_battle_reset(&mut self) {}

    fn panel_tab_label(&self) -> Option<String> {
        Some("全活动".to_string())
    }

    fn render_panel(&mut self, ui: &mut egui::Ui) {
        self.ensure_favorites_loaded();
        let panel_ready = ruffle_core::aola_packet_tap::is_panel_helper_ready();
        let scene_ready = ruffle_core::aola_packet_tap::is_scene_manager_ready();
        let activities = ruffle_core::aola_packet_tap::list_known_activities();
        let total = activities.len();
        let hidden_count = activities.iter().filter(|a| a.hidden).count();

        let mut scene_counts = std::collections::BTreeMap::<String, usize>::new();
        for a in &activities {
            if !a.scene.is_empty() {
                *scene_counts.entry(a.scene.clone()).or_insert(0) += 1;
            }
        }

        ui.horizontal_wrapped(|ui| {
            ui.heading("全活动");
            if panel_ready {
                ui.colored_label(egui::Color32::from_rgb(110, 224, 150), "● 面板引擎已就绪");
            } else {
                ui.weak("○ 请先登录进入游戏主场景");
            }
            if ui.button("消除转圈").clicked() {
                ruffle_core::aola_packet_tap::request_clear_loading();
                self.status = "已强制清除当前卡住的加载转圈/遮罩".to_string();
            }
            if ui
                .button("导入活动清单(JSON)")
                .on_hover_text("导入社区收集的历史下架活动 JSON（支持 title/name、file、cls、scene、data、year、note 字段）")
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("活动清单 JSON", &["json"])
                    .pick_file()
            {
                match ruffle_core::aola_packet_tap::import_custom_activities_json(&path) {
                    Ok(added) => {
                        self.status = format!("已导入并合并 {added} 条新活动记录");
                    }
                    Err(err) => {
                        self.status = format!("导入失败：{err}");
                    }
                }
            }
            ui.weak(format!(
                "· 共 {total} 个活动（隐藏/限时 {hidden_count} · 收藏 {}）",
                self.favorites.len()
            ));
        });
        ui.add_space(6.0);

        ui.horizontal_wrapped(|ui| {
            ui.label("搜索活动：");
            ui.add(egui::TextEdit::singleline(&mut self.search).desired_width(165.0));
            ui.selectable_value(&mut self.filter, 0, "全部");
            ui.selectable_value(&mut self.filter, 1, "隐藏/限时");
            ui.selectable_value(&mut self.filter, 2, "常规活动");
            if ui
                .selectable_label(self.only_favorites, "★ 仅看收藏")
                .clicked()
            {
                self.only_favorites = !self.only_favorites;
            }
            egui::ComboBox::from_id_salt("all-activities-year-filter")
                .selected_text(Self::year_filter_label(self.year_filter))
                .width(110.0)
                .show_ui(ui, |ui| {
                    for code in 0u8..=6u8 {
                        ui.selectable_value(
                            &mut self.year_filter,
                            code,
                            Self::year_filter_label(code),
                        );
                    }
                });
            let selected_scene_label = if self.scene_filter.is_empty() {
                "全部场景".to_string()
            } else {
                self.scene_filter.clone()
            };
            egui::ComboBox::from_id_salt("all-activities-scene-filter")
                .selected_text(selected_scene_label)
                .width(120.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.scene_filter, String::new(), "全部场景");
                    for (sc, cnt) in &scene_counts {
                        ui.selectable_value(
                            &mut self.scene_filter,
                            sc.clone(),
                            format!("{sc} ({cnt})"),
                        );
                    }
                });
        });

        ui.add_space(4.0);
        egui::CollapsingHeader::new("自定义直开面板（file / cls）")
            .default_open(false)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("file：");
                    ui.add(egui::TextEdit::singleline(&mut self.custom_file).desired_width(220.0));
                    ui.label("cls：");
                    ui.add(egui::TextEdit::singleline(&mut self.custom_cls).desired_width(220.0));
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("参数：");
                    ui.add(egui::TextEdit::singleline(&mut self.custom_data).desired_width(180.0));
                    if ui
                        .add_enabled(
                            panel_ready
                                && !self.custom_file.trim().is_empty()
                                && !self.custom_cls.trim().is_empty(),
                            egui::Button::new("直接打开"),
                        )
                        .clicked()
                    {
                        if ruffle_core::aola_packet_tap::queue_open_activity(
                            self.custom_file.clone(),
                            self.custom_cls.clone(),
                            self.custom_data.clone(),
                        ) {
                            self.status = format!("已请求打开面板：{}", self.custom_cls.trim());
                        }
                    }
                });
            });

        if !self.status.is_empty() {
            ui.add_space(4.0);
            ui.colored_label(egui::Color32::from_rgb(130, 210, 255), &self.status);
        }
        ui.add_space(4.0);
        ui.separator();

        if total == 0 {
            ui.add_space(8.0);
            ui.weak("尚未收录活动清单：登录进入游戏主场景后会自动解析官方 sceneitem.xml（1,000+ 活动），也可点击上方“导入活动清单(JSON)”。");
            return;
        }

        let q = self.search.trim().to_ascii_lowercase();
        let mut filtered: Vec<_> = activities
            .into_iter()
            .filter(|a| {
                if !self.only_favorites {
                    return true;
                }
                let fk = ruffle_core::aola_packet_tap::activity_fav_key(&a.file, &a.cls);
                self.favorites.contains(&fk)
            })
            .filter(|a| match self.filter {
                1 => a.hidden,
                2 => !a.hidden,
                _ => true,
            })
            .filter(|a| Self::matches_year(self.year_filter, a.year))
            .filter(|a| self.scene_filter.is_empty() || a.scene == self.scene_filter)
            .filter(|a| {
                q.is_empty()
                    || a.title.to_ascii_lowercase().contains(&q)
                    || a.scene.to_ascii_lowercase().contains(&q)
                    || a.file.to_ascii_lowercase().contains(&q)
                    || a.cls.to_ascii_lowercase().contains(&q)
                    || a.note.to_ascii_lowercase().contains(&q)
            })
            .collect();

        filtered.sort_by(|a, b| {
            let fa = self
                .favorites
                .contains(&ruffle_core::aola_packet_tap::activity_fav_key(&a.file, &a.cls));
            let fb = self
                .favorites
                .contains(&ruffle_core::aola_packet_tap::activity_fav_key(&b.file, &b.cls));
            fb.cmp(&fa)
                .then_with(|| b.year.cmp(&a.year))
                .then_with(|| a.title.cmp(&b.title))
        });

        ui.weak(format!("匹配结果：{} 个（收藏自动置顶）", filtered.len()));
        ui.add_space(4.0);

        let mut toggled_fav: Option<String> = None;
        egui::ScrollArea::vertical()
            .id_salt("all-activities-list")
            .max_height(340.0)
            .show_rows(ui, 28.0, filtered.len(), |ui, row_range| {
                for entry in &filtered[row_range] {
                    let fk =
                        ruffle_core::aola_packet_tap::activity_fav_key(&entry.file, &entry.cls);
                    let is_fav = self.favorites.contains(&fk);
                    ui.horizontal(|ui| {
                        let star_text = if is_fav {
                            egui::RichText::new("★").color(egui::Color32::from_rgb(255, 210, 80))
                        } else {
                            egui::RichText::new("☆").weak()
                        };
                        if ui
                            .add(egui::Button::new(star_text).frame(false))
                            .on_hover_text(if is_fav { "取消收藏" } else { "收藏并置顶" })
                            .clicked()
                        {
                            toggled_fav = Some(fk);
                        }
                        if entry.year > 0 {
                            ui.colored_label(
                                egui::Color32::from_rgb(140, 200, 245),
                                format!("[{}]", entry.year),
                            );
                        }
                        if entry.hidden {
                            ui.colored_label(egui::Color32::from_rgb(245, 200, 120), "[隐藏]");
                        }
                        if !entry.note.is_empty() {
                            ui.colored_label(
                                egui::Color32::from_rgb(160, 230, 175),
                                format!("[{}]", entry.note),
                            );
                        }
                        let resp = ui.label(&entry.title);
                        if !entry.scene.is_empty() {
                            ui.weak(format!("({})", entry.scene));
                        }
                        resp.on_hover_text(format!(
                            "文件：{}\n类名：{}{}",
                            entry.file,
                            entry.cls,
                            if entry.date_range.is_empty() {
                                String::new()
                            } else {
                                format!("\n时间：{}", entry.date_range)
                            }
                        ));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(panel_ready, egui::Button::new("打开面板"))
                                .clicked()
                            {
                                ruffle_core::aola_packet_tap::queue_open_activity(
                                    entry.file.clone(),
                                    entry.cls.clone(),
                                    entry.show_panel_data.clone(),
                                );
                                self.status = format!("已请求打开活动：{}", entry.title);
                            }
                            if !entry.scene.is_empty()
                                && ui
                                    .add_enabled(scene_ready, egui::Button::new("去场景"))
                                    .clicked()
                            {
                                ruffle_core::aola_packet_tap::queue_scene_teleport(
                                    entry.scene.clone(),
                                );
                                self.status = format!("已请求传送至场景：{}", entry.scene);
                            }
                        });
                    });
                }
            });

        if let Some(fk) = toggled_fav {
            if !self.favorites.remove(&fk) {
                self.favorites.insert(fk);
            }
            ruffle_core::aola_packet_tap::save_favorite_activities(&self.favorites);
        }
    }
}

#[derive(Default)]
struct TeamPresetPlugin {
    loaded: bool,
    presets: Vec<ruffle_core::aola_packet_tap::TeamPreset>,
    new_name: String,
    new_note: String,
    search: String,
    editing_idx: Option<usize>,
    edit_name: String,
    edit_note: String,
    status: String,
}

impl TeamPresetPlugin {
    fn ensure_loaded(&mut self) {
        if !self.loaded {
            self.loaded = true;
            self.presets = ruffle_core::aola_packet_tap::load_team_presets();
        }
    }

    fn persist(&mut self, ok_msg: String) {
        match ruffle_core::aola_packet_tap::save_team_presets(&self.presets) {
            Ok(()) => self.status = ok_msg,
            Err(err) => self.status = format!("保存失败：{err}"),
        }
    }
}

impl AolaPlugin for TeamPresetPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: "xingqi.team_presets".to_string(),
            name: "阵容预设".to_string(),
            version: "1.0.0".to_string(),
            api_version: PLUGIN_API_VERSION,
            description: "记录当前背包亚比阵容与备注，随时一键从仓库导出恢复阵容与首发顺序。".to_string(),
            permissions: vec![Permission::BattleReadOnly],
        }
    }

    fn on_battle_snapshot(&mut self, _units: &Value) {}
    fn on_battle_reset(&mut self) {}

    fn panel_tab_label(&self) -> Option<String> {
        Some("阵容预设".to_string())
    }

    fn render_panel(&mut self, ui: &mut egui::Ui) {
        self.ensure_loaded();
        let bag_ready = ruffle_core::aola_packet_tap::is_bag_service_ready();
        let client_ready = ruffle_core::aola_packet_tap::is_pet_client_ready();
        let can_export = bag_ready && client_ready;
        let bag = ruffle_core::aola_packet_tap::current_bag();

        ui.horizontal_wrapped(|ui| {
            ui.heading("阵容预设");
            if can_export {
                ui.colored_label(egui::Color32::from_rgb(110, 224, 150), "● 背包/仓库已就绪");
            } else if bag_ready {
                ui.colored_label(egui::Color32::from_rgb(245, 200, 120), "● 背包已读取（等待仓库指令就绪）");
            } else {
                ui.weak("○ 请先登录进入游戏");
            }
            if ui
                .add_enabled(bag_ready, egui::Button::new("刷新当前背包"))
                .clicked()
            {
                ruffle_core::aola_packet_tap::request_bag_refresh();
                self.status = "已请求刷新当前背包亚比".to_string();
            }
        });
        ui.add_space(6.0);

        // Current bag preview
        egui::Frame::group(ui.style())
            .fill(egui::Color32::from_rgba_unmultiplied(24, 34, 52, 130))
            .corner_radius(egui::CornerRadius::same(8))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(format!("当前背包（{} / 6）：", bag.len()));
                    if bag.is_empty() {
                        ui.weak("暂无数据（点击“刷新当前背包”或打开一次背包）");
                    } else {
                        for (i, pet) in bag.iter().enumerate() {
                            let prefix = if i == 0 { "★首发" } else { "#" };
                            let tag = if i == 0 {
                                format!("{prefix} {} Lv.{}", pet.name, pet.level)
                            } else {
                                format!("{}{} {} Lv.{}", prefix, i + 1, pet.name, pet.level)
                            };
                            ui.label(tag);
                            if i + 1 < bag.len() {
                                ui.weak("·");
                            }
                        }
                    }
                });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("阵容名：");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_name)
                            .desired_width(130.0),
                    );
                    ui.label("备注：");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_note)
                            .desired_width(190.0),
                    );
                    if ui
                        .add_enabled(!bag.is_empty(), egui::Button::new("保存当前阵容"))
                        .clicked()
                    {
                        let name = if self.new_name.trim().is_empty() {
                            format!("阵容 {}", self.presets.len() + 1)
                        } else {
                            self.new_name.trim().to_string()
                        };
                        let note = self.new_note.trim().to_string();
                        self.presets.push(ruffle_core::aola_packet_tap::TeamPreset {
                            name: name.clone(),
                            note,
                            pets: bag.clone(),
                        });
                        self.new_name.clear();
                        self.new_note.clear();
                        self.persist(format!("已保存阵容：{name}"));
                    }
                });
            });

        if !self.status.is_empty() {
            ui.add_space(4.0);
            ui.colored_label(egui::Color32::from_rgb(130, 210, 255), &self.status);
        }

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label("筛选已保存阵容：");
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width(210.0),
            );
            ui.weak(format!("共 {} 套", self.presets.len()));
        });
        ui.add_space(4.0);
        ui.separator();

        let q = self.search.trim().to_ascii_lowercase();
        let mut delete_idx: Option<usize> = None;
        let mut overwrite_idx: Option<usize> = None;
        let mut save_edit: Option<usize> = None;

        egui::ScrollArea::vertical()
            .id_salt("team-presets-list")
            .max_height(320.0)
            .show(ui, |ui| {
                if self.presets.is_empty() {
                    ui.add_space(12.0);
                    ui.weak("还没有保存任何阵容，点击上方“保存当前阵容”即可记录当前背包。");
                    return;
                }
                for idx in 0..self.presets.len() {
                    let preset = &self.presets[idx];
                    if !q.is_empty() {
                        let matched = preset.name.to_ascii_lowercase().contains(&q)
                            || preset.note.to_ascii_lowercase().contains(&q)
                            || preset
                                .pets
                                .iter()
                                .any(|p| p.name.to_ascii_lowercase().contains(&q));
                        if !matched {
                            continue;
                        }
                    }

                    let preset_name = preset.name.clone();
                    let preset_note = preset.note.clone();
                    let preset_pets = preset.pets.clone();
                    let is_editing = self.editing_idx == Some(idx);

                    egui::Frame::group(ui.style())
                        .fill(egui::Color32::from_rgba_unmultiplied(20, 28, 44, 140))
                        .corner_radius(egui::CornerRadius::same(8))
                        .show(ui, |ui| {
                            if is_editing {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("名称：");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.edit_name)
                                            .desired_width(130.0),
                                    );
                                    ui.label("备注：");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.edit_note)
                                            .desired_width(190.0),
                                    );
                                    if ui.button("确认").clicked() {
                                        save_edit = Some(idx);
                                    }
                                    if ui.button("取消").clicked() {
                                        self.editing_idx = None;
                                    }
                                });
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    ui.strong(&preset_name);
                                    if !preset_note.is_empty() {
                                        ui.weak(format!("· {preset_note}"));
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.button("删除").clicked() {
                                                delete_idx = Some(idx);
                                            }
                                            if ui.button("改备注").clicked() {
                                                self.editing_idx = Some(idx);
                                                self.edit_name = preset_name.clone();
                                                self.edit_note = preset_note.clone();
                                            }
                                            if ui
                                                .add_enabled(!bag.is_empty(), egui::Button::new("覆盖"))
                                                .on_hover_text("用当前背包替换此预设的亚比列表")
                                                .clicked()
                                            {
                                                overwrite_idx = Some(idx);
                                            }
                                            if ui
                                                .add_enabled(
                                                    can_export && !preset_pets.is_empty(),
                                                    egui::Button::new("一键从仓库导出"),
                                                )
                                                .clicked()
                                            {
                                                let ids: Vec<i64> =
                                                    preset_pets.iter().map(|p| p.id).collect();
                                                if ruffle_core::aola_packet_tap::queue_apply_battle_list(&ids) {
                                                    self.status = format!(
                                                        "已发送阵容切换请求：{preset_name}（{} 只）",
                                                        ids.len()
                                                    );
                                                }
                                            }
                                        },
                                    );
                                });
                            }
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                for (i, pet) in preset_pets.iter().enumerate() {
                                    let label = if i == 0 {
                                        format!("★{} Lv.{}", pet.name, pet.level)
                                    } else {
                                        format!("#{} {} Lv.{}", i + 1, pet.name, pet.level)
                                    };
                                    ui.weak(label);
                                    if i + 1 < preset_pets.len() {
                                        ui.weak("·");
                                    }
                                }
                            });
                        });
                    ui.add_space(4.0);
                }
            });

        if let Some(idx) = save_edit
            && let Some(p) = self.presets.get_mut(idx)
        {
            if !self.edit_name.trim().is_empty() {
                p.name = self.edit_name.trim().to_string();
            }
            p.note = self.edit_note.trim().to_string();
            let updated_name = p.name.clone();
            self.editing_idx = None;
            self.persist(format!("已更新备注：{updated_name}"));
        } else if let Some(idx) = overwrite_idx
            && let Some(p) = self.presets.get_mut(idx)
        {
            p.pets = bag;
            let updated_name = p.name.clone();
            self.persist(format!("已用当前背包覆盖：{updated_name}"));
        } else if let Some(idx) = delete_idx
            && idx < self.presets.len()
        {
            let removed = self.presets.remove(idx);
            if self.editing_idx == Some(idx) {
                self.editing_idx = None;
            }
            self.persist(format!("已删除阵容：{}", removed.name));
        }
    }
}

#[derive(Default)]
struct CritStatsPlugin {
    /// 0 = by skill, 1 = by target, 2 = recent hits
    tab: u8,
    status: String,
}

impl AolaPlugin for CritStatsPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: "xingqi.crit_stats".to_string(),
            name: "暴击统计".to_string(),
            version: "1.0.0".to_string(),
            api_version: PLUGIN_API_VERSION,
            description: "统计各技能与各目标的攻击次数、暴击次数、理论暴击率区间（95%置信区间），并单独展示上回合技能暴击明细。".to_string(),
            permissions: vec![Permission::BattleReadOnly],
        }
    }

    fn on_battle_snapshot(&mut self, _units: &Value) {}
    fn on_battle_reset(&mut self) {}

    fn panel_tab_label(&self) -> Option<String> {
        Some("暴击统计".to_string())
    }

    fn render_panel(&mut self, ui: &mut egui::Ui) {
        let snap = ruffle_core::aola_packet_tap::crit_stats_snapshot();
        let mut cross_battle = snap.cross_battle;
        let mut enabled = ruffle_core::aola_packet_tap::crit_stats_is_enabled();

        ui.horizontal_wrapped(|ui| {
            ui.heading("暴击统计");
            if ui.checkbox(&mut enabled, "开启统计").changed() {
                ruffle_core::aola_packet_tap::crit_stats_set_enabled(enabled);
                self.status = if enabled {
                    "已开启暴击统计（实时记录攻击与暴击）".to_string()
                } else {
                    "已暂停暴击统计（战斗期间零协议拦截开销）".to_string()
                };
            }
            if enabled {
                ui.colored_label(egui::Color32::from_rgb(110, 224, 150), "● 运行中");
            } else {
                ui.weak("○ 已关闭");
            }
            if ui.checkbox(&mut cross_battle, "跨场累计").changed() {
                ruffle_core::aola_packet_tap::crit_stats_set_cross_battle(cross_battle);
            }
            if ui.button("清空统计").clicked() {
                ruffle_core::aola_packet_tap::crit_stats_reset();
                self.status = "已清空暴击统计数据".to_string();
            }
            if ui.button("复制报表").clicked() {
                let report = ruffle_core::aola_packet_tap::crit_stats_format_report(&snap);
                ui.ctx().copy_text(report);
                self.status = "已复制暴击统计报表到剪贴板".to_string();
            }
            ui.weak(format!("当前回合：T{}", snap.current_turn.max(1)));
        });

        let (tot_lo, tot_hi) = snap.total.wilson_95_ci();
        ui.add_space(4.0);
        egui::Frame::group(ui.style())
            .fill(egui::Color32::from_rgba_unmultiplied(24, 34, 52, 140))
            .corner_radius(egui::CornerRadius::same(8))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(format!(
                        "总计：{} 暴击 / {} 攻击",
                        snap.total.crits, snap.total.hits
                    ));
                    if snap.total.hits > 0 {
                        ui.colored_label(
                            egui::Color32::from_rgb(255, 208, 96),
                            format!("实测 {:.1}%", snap.total.crit_rate() * 100.0),
                        );
                        ui.weak(format!(
                            "· 理论暴击率估算（95% 区间）：{:.1}% ~ {:.1}%",
                            tot_lo * 100.0,
                            tot_hi * 100.0
                        ));
                    } else {
                        ui.weak("（进入战斗并释放攻击技能后自动记录）");
                    }
                });
            });

        // Last turn & current turn dedicated highlight card
        ui.add_space(6.0);
        egui::Frame::group(ui.style())
            .fill(egui::Color32::from_rgba_unmultiplied(32, 26, 48, 145))
            .corner_radius(egui::CornerRadius::same(8))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if snap.last_turn_number > 0 {
                        ui.strong(format!("上回合明细（T{}）：", snap.last_turn_number));
                    } else {
                        ui.strong("上回合明细：");
                    }
                    if snap.last_turn_skills.is_empty() {
                        ui.weak("暂无上回合攻击记录");
                    } else {
                        for (i, (sk, c)) in snap.last_turn_skills.iter().enumerate() {
                            ui.colored_label(
                                egui::Color32::from_rgb(160, 225, 255),
                                format!(
                                    "{} {}/{} ({:.1}%)",
                                    sk,
                                    c.crits,
                                    c.hits,
                                    c.crit_rate() * 100.0
                                ),
                            );
                            if i + 1 < snap.last_turn_skills.len() {
                                ui.weak("·");
                            }
                        }
                    }
                });
                if !snap.current_turn_skills.is_empty() {
                    ui.add_space(3.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.weak(format!("本回合进行中（T{}）：", snap.current_turn.max(1)));
                        for (i, (sk, c)) in snap.current_turn_skills.iter().enumerate() {
                            ui.label(format!(
                                "{} {}/{} ({:.1}%)",
                                sk,
                                c.crits,
                                c.hits,
                                c.crit_rate() * 100.0
                            ));
                            if i + 1 < snap.current_turn_skills.len() {
                                ui.weak("·");
                            }
                        }
                    });
                }
            });

        if !self.status.is_empty() {
            ui.add_space(4.0);
            ui.colored_label(egui::Color32::from_rgb(130, 210, 255), &self.status);
        }

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.tab, 0, format!("按技能 ({})", snap.by_skill.len()));
            ui.selectable_value(&mut self.tab, 1, format!("按目标 ({})", snap.by_target.len()));
            ui.selectable_value(&mut self.tab, 2, format!("最近记录 ({})", snap.recent_events.len()));
        });
        ui.separator();

        egui::ScrollArea::vertical()
            .id_salt("crit-stats-table")
            .max_height(280.0)
            .show(ui, |ui| {
                if self.tab == 2 {
                    if snap.recent_events.is_empty() {
                        ui.weak("暂无战斗攻击记录。");
                    } else {
                        for line in &snap.recent_events {
                            if line.ends_with("暴击") {
                                ui.colored_label(egui::Color32::from_rgb(255, 200, 90), line);
                            } else {
                                ui.label(line);
                            }
                        }
                    }
                    return;
                }

                let rows = if self.tab == 0 {
                    &snap.by_skill
                } else {
                    &snap.by_target
                };
                if rows.is_empty() {
                    ui.weak("暂无统计数据，释放攻击技能后会自动显示。");
                    return;
                }
                egui::Grid::new(if self.tab == 0 {
                    "crit-grid-skill"
                } else {
                    "crit-grid-target"
                })
                .striped(true)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.strong(if self.tab == 0 { "技能名称" } else { "目标名称" });
                    ui.strong("攻击次数");
                    ui.strong("暴击次数");
                    ui.strong("实测暴击率");
                    ui.strong("理论暴击率 (95% 区间)");
                    ui.end_row();

                    for (name, c) in rows {
                        let (lo, hi) = c.wilson_95_ci();
                        ui.label(name);
                        ui.label(c.hits.to_string());
                        ui.colored_label(
                            egui::Color32::from_rgb(255, 205, 90),
                            c.crits.to_string(),
                        );
                        ui.strong(format!("{:.1}%", c.crit_rate() * 100.0));
                        ui.weak(format!("{:.1}% ~ {:.1}%", lo * 100.0, hi * 100.0));
                        ui.end_row();
                    }
                });
            });
    }
}

pub fn plugins_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| PathBuf::from(root).join("AolaLauncherDev/Plugins"))
}

// ============================================================================
// Built-in Plugin: Custom Scripts (`自定义脚本`)
// ============================================================================

const SCRIPT_CATEGORIES: [&str; 5] = ["日常", "活动", "商店", "剧情", "自定义"];

#[derive(Clone, Debug)]
pub struct CustomScriptEntry {
    pub id: u64,
    pub name: String,
    pub category: String,
    pub note: String,
    pub code: String,
    pub repeat: u32,
    pub interval_ms: u32,
    pub favorite: bool,
    pub checked: bool,
}

impl CustomScriptEntry {
    fn to_json(&self) -> Value {
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "category": self.category,
            "note": self.note,
            "code": self.code,
            "repeat": self.repeat,
            "interval_ms": self.interval_ms,
            "favorite": self.favorite,
        })
    }

    fn from_json(v: &Value, fallback_id: u64) -> Option<Self> {
        let name = v.get("name")?.as_str()?.trim().to_string();
        let code = v.get("code")?.as_str()?.to_string();
        if name.is_empty() {
            return None;
        }
        Some(Self {
            id: v.get("id").and_then(Value::as_u64).unwrap_or(fallback_id),
            name,
            category: v
                .get("category")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("自定义")
                .to_string(),
            note: v
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            code,
            repeat: v
                .get("repeat")
                .and_then(Value::as_u64)
                .map(|n| (n as u32).clamp(1, 200))
                .unwrap_or(1),
            interval_ms: v
                .get("interval_ms")
                .and_then(Value::as_u64)
                .map(|n| (n as u32).min(60_000))
                .unwrap_or(250),
            favorite: v.get("favorite").and_then(Value::as_bool).unwrap_or(false),
            checked: false,
        })
    }
}

fn parse_scripts_json(text: &str) -> Result<Vec<CustomScriptEntry>, String> {
    let val: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let arr = val.as_array().ok_or("脚本文件应为 JSON 数组")?;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        if let Some(entry) = CustomScriptEntry::from_json(item, (idx + 1) as u64) {
            out.push(entry);
        }
    }
    Ok(out)
}

fn serialize_scripts_json(entries: &[CustomScriptEntry]) -> Result<String, String> {
    let arr: Vec<Value> = entries.iter().map(CustomScriptEntry::to_json).collect();
    serde_json::to_string_pretty(&arr).map_err(|e| e.to_string())
}

#[derive(Default)]
struct CustomScriptLibrary {
    loaded: bool,
    next_id: u64,
    entries: Vec<CustomScriptEntry>,
}

static CUSTOM_SCRIPTS_LIB: std::sync::OnceLock<std::sync::Mutex<CustomScriptLibrary>> =
    std::sync::OnceLock::new();

fn custom_scripts_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| PathBuf::from(root).join("AolaLauncherDev/custom_scripts.json"))
}

fn custom_scripts_lib() -> &'static std::sync::Mutex<CustomScriptLibrary> {
    CUSTOM_SCRIPTS_LIB.get_or_init(|| std::sync::Mutex::new(CustomScriptLibrary::default()))
}

fn ensure_scripts_loaded_locked(lib: &mut CustomScriptLibrary) {
    if lib.loaded {
        return;
    }
    lib.loaded = true;
    lib.next_id = 1;
    if let Some(path) = custom_scripts_path()
        && let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(list) = parse_scripts_json(&text)
    {
        lib.next_id = list.iter().map(|e| e.id).max().unwrap_or(0).saturating_add(1);
        lib.entries = list;
        return;
    }
    // First-run starter example so users can see the syntax immediately.
    lib.entries.push(CustomScriptEntry {
        id: 1,
        name: "示例：消除加载转圈".to_string(),
        category: "自定义".to_string(),
        note: "演示脚本语法，可编辑或删除；支持从「开发者工具 -> 发包」一键存入抓包代码".to_string(),
        code: "# 支持指令：|#send={...}  |#delay=500  |#scene=场景Key  |#panel=file|cls|data  |#clear_loading\n|#clear_loading".to_string(),
        repeat: 1,
        interval_ms: 250,
        favorite: false,
        checked: false,
    });
    lib.next_id = 2;
}

fn save_scripts_locked(lib: &CustomScriptLibrary) -> Result<(), String> {
    let Some(path) = custom_scripts_path() else {
        return Err("无法定位 LOCALAPPDATA 目录".into());
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serialize_scripts_json(&lib.entries)?;
    std::fs::write(&path, json).map_err(|e| e.to_string())
}

/// Called from `developer_panel.rs` to save captured packet code directly into the script library.
pub fn save_script_from_developer(
    name: String,
    category: String,
    code: String,
    repeat: u32,
    interval_ms: u32,
) -> Result<String, String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("请先填写脚本名称".into());
    }
    if code.trim().is_empty() {
        return Err("发包文本为空，请先抓包并插入指令".into());
    }
    // Validate syntax before saving.
    compile_custom_script(&name, &code, repeat, interval_ms, std::time::Instant::now())?;
    let mut lib = custom_scripts_lib()
        .lock()
        .map_err(|_| "脚本库锁异常".to_string())?;
    ensure_scripts_loaded_locked(&mut lib);
    let cat = if category.trim().is_empty() {
        "自定义".to_string()
    } else {
        category.trim().to_string()
    };
    if let Some(existing) = lib.entries.iter_mut().find(|e| e.name == name) {
        existing.category = cat;
        existing.code = code;
        existing.repeat = repeat.clamp(1, 200);
        existing.interval_ms = interval_ms.min(60_000);
    } else {
        let id = lib.next_id;
        lib.next_id = lib.next_id.saturating_add(1);
        lib.entries.push(CustomScriptEntry {
            id,
            name: name.clone(),
            category: cat,
            note: "来自开发者工具抓包".to_string(),
            code,
            repeat: repeat.clamp(1, 200),
            interval_ms: interval_ms.min(60_000),
            favorite: false,
            checked: false,
        });
    }
    save_scripts_locked(&lib)?;
    Ok(format!("已将「{name}」保存到自定义脚本库"))
}

fn compile_custom_script(
    script_name: &str,
    code: &str,
    repeat: u32,
    interval_ms: u32,
    start_at: std::time::Instant,
) -> Result<(Vec<ruffle_core::aola_packet_tap::QueuedScriptAction>, std::time::Instant), String> {
    use ruffle_core::aola_packet_tap::{QueuedScriptAction, ScriptActionKind};
    enum Step {
        Delay(u64),
        Action(ScriptActionKind),
    }

    let mut steps = Vec::new();
    for (idx, raw_line) in code.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        if let Some(ms_str) = line.strip_prefix("|#delay=") {
            let ms = ms_str
                .trim()
                .parse::<u64>()
                .map_err(|_| format!("第 {} 行延时格式无效", idx + 1))?;
            steps.push(Step::Delay(ms.min(60_000)));
            continue;
        }
        if let Some(scene) = line.strip_prefix("|#scene=") {
            let key = scene.trim();
            if key.is_empty() {
                return Err(format!("第 {} 行 |#scene= 缺少场景 Key", idx + 1));
            }
            steps.push(Step::Action(ScriptActionKind::Scene(key.to_string())));
            continue;
        }
        if let Some(panel_spec) = line.strip_prefix("|#panel=") {
            let parts: Vec<&str> = panel_spec.split('|').map(str::trim).collect();
            if parts.len() < 2 || parts[0].is_empty() || parts[1].is_empty() {
                return Err(format!(
                    "第 {} 行 |#panel= 格式应为 file|cls 或 file|cls|data",
                    idx + 1
                ));
            }
            let data = parts.get(2).copied().unwrap_or("").to_string();
            steps.push(Step::Action(ScriptActionKind::Panel {
                file: parts[0].to_string(),
                cls: parts[1].to_string(),
                show_panel_data: data,
            }));
            continue;
        }
        if line == "|#clear_loading" {
            steps.push(Step::Action(ScriptActionKind::ClearLoading));
            continue;
        }
        let json_str = line.strip_prefix("|#send=").unwrap_or(line).trim();
        let val: serde_json::Value = serde_json::from_str(json_str)
            .map_err(|e| format!("第 {} 行 JSON 无效：{e}", idx + 1))?;
        let cmd = val
            .get("cmd")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("第 {} 行缺少字符串字段 cmd", idx + 1))?
            .to_string();
        let id = val
            .get("id")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| format!("第 {} 行缺少整数扩展号 id", idx + 1))? as i32;
        let param = val
            .get("param")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        steps.push(Step::Action(ScriptActionKind::Send { id, cmd, param }));
    }

    let action_per_round = steps.iter().filter(|s| matches!(s, Step::Action(_))).count();
    if action_per_round == 0 {
        return Err("脚本中没有可执行指令（例如 |#send={...} / |#scene=... / |#panel=...）".into());
    }

    let reps = repeat.clamp(1, 200);
    let total_actions = action_per_round.saturating_mul(reps as usize);
    let gap = std::time::Duration::from_millis(u64::from(interval_ms));
    let mut cursor = start_at;
    let mut out = Vec::with_capacity(total_actions + 1);
    let mut step_num = 0usize;

    for r in 0..reps {
        if r > 0 && interval_ms > 0 {
            cursor += gap;
        }
        for step in &steps {
            match step {
                Step::Delay(ms) => cursor += std::time::Duration::from_millis(*ms),
                Step::Action(kind) => {
                    step_num += 1;
                    out.push(QueuedScriptAction {
                        script_name: script_name.to_string(),
                        step_index: step_num,
                        step_total: total_actions,
                        kind: kind.clone(),
                        run_at: cursor,
                    });
                    if interval_ms > 0 {
                        cursor += gap;
                    }
                }
            }
        }
    }
    out.push(QueuedScriptAction {
        script_name: script_name.to_string(),
        step_index: total_actions,
        step_total: total_actions,
        kind: ScriptActionKind::StatusNote(format!("脚本：{script_name} 执行完毕")),
        run_at: cursor,
    });
    Ok((out, cursor))
}

#[derive(Default)]
struct CustomScriptsPlugin {
    search: String,
    /// "" = 全部, "__fav__" = 收藏, otherwise category name
    category_filter: String,
    editing_id: Option<u64>,
    editor_open: bool,
    edit_name: String,
    edit_category: String,
    edit_note: String,
    edit_code: String,
    edit_repeat: u32,
    edit_interval_ms: u32,
    local_status: String,
}

impl CustomScriptsPlugin {
    fn open_new_editor(&mut self) {
        self.editing_id = None;
        self.editor_open = true;
        self.edit_name.clear();
        self.edit_category = "自定义".to_string();
        self.edit_note.clear();
        self.edit_code.clear();
        self.edit_repeat = 1;
        self.edit_interval_ms = 250;
    }

    fn open_edit_editor(&mut self, entry: &CustomScriptEntry) {
        self.editing_id = Some(entry.id);
        self.editor_open = true;
        self.edit_name = entry.name.clone();
        self.edit_category = entry.category.clone();
        self.edit_note = entry.note.clone();
        self.edit_code = entry.code.clone();
        self.edit_repeat = entry.repeat.max(1);
        self.edit_interval_ms = entry.interval_ms;
    }
}

impl AolaPlugin for CustomScriptsPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: "xingqi.custom_scripts".to_string(),
            name: "自定义脚本".to_string(),
            version: "1.0.0".to_string(),
            api_version: PLUGIN_API_VERSION,
            description: "管理并批量执行自定义发包/切图/活动脚本，支持直接导入开发者工具拦截的代码。".to_string(),
            permissions: vec![Permission::BattleReadOnly],
        }
    }

    fn on_battle_snapshot(&mut self, _units: &Value) {}

    fn on_battle_reset(&mut self) {}

    fn panel_tab_label(&self) -> Option<String> {
        Some("自定义脚本".to_string())
    }

    fn render_panel(&mut self, ui: &mut egui::Ui) {
        if let Ok(mut lib) = custom_scripts_lib().lock() {
            ensure_scripts_loaded_locked(&mut lib);
        }

        let socket_ready = ruffle_core::aola_packet_tap::is_online_socket_ready();
        let (pending_cnt, queue_status) = ruffle_core::aola_packet_tap::script_queue_status();

        ui.horizontal_wrapped(|ui| {
            ui.strong("自定义脚本");
            ui.separator();
            if socket_ready {
                ui.colored_label(egui::Color32::from_rgb(120, 220, 150), "● 已连接游戏 Socket");
            } else {
                ui.colored_label(
                    egui::Color32::from_rgb(240, 180, 90),
                    "○ 等待游戏登录（进入游戏后自动就绪）",
                );
            }
            if pending_cnt > 0 {
                ui.separator();
                ui.colored_label(
                    egui::Color32::from_rgb(130, 195, 255),
                    format!("队列剩余 {pending_cnt} 步"),
                );
            }
        });

        ui.add_space(4.0);

        // Search & Category filter row
        ui.horizontal_wrapped(|ui| {
            ui.label("搜索：");
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width(170.0)
                    .hint_text("按脚本名或备注搜索..."),
            );
            ui.separator();
            if ui
                .selectable_label(self.category_filter.is_empty(), "全部")
                .clicked()
            {
                self.category_filter.clear();
            }
            if ui
                .selectable_label(self.category_filter == "__fav__", "★ 收藏")
                .clicked()
            {
                self.category_filter = "__fav__".to_string();
            }
            for cat in SCRIPT_CATEGORIES {
                if ui
                    .selectable_label(self.category_filter == cat, cat)
                    .clicked()
                {
                    self.category_filter = cat.to_string();
                }
            }
        });

        ui.add_space(4.0);

        // Batch action toolbar
        let checked_count = custom_scripts_lib()
            .lock()
            .map_or(0, |lib| lib.entries.iter().filter(|e| e.checked).count());

        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    checked_count > 0,
                    egui::Button::new(format!("▶ 执行已勾选 ({checked_count})")),
                )
                .clicked()
            {
                let selected: Vec<CustomScriptEntry> = custom_scripts_lib()
                    .lock()
                    .map(|lib| lib.entries.iter().filter(|e| e.checked).cloned().collect())
                    .unwrap_or_default();
                let mut cursor = std::time::Instant::now();
                let mut all_actions = Vec::new();
                let mut err_msg = None;
                for entry in &selected {
                    match compile_custom_script(
                        &entry.name,
                        &entry.code,
                        entry.repeat,
                        entry.interval_ms,
                        cursor,
                    ) {
                        Ok((mut acts, next_cursor)) => {
                            all_actions.append(&mut acts);
                            cursor = next_cursor + std::time::Duration::from_millis(300);
                        }
                        Err(e) => {
                            err_msg = Some(format!("「{}」解析失败：{e}", entry.name));
                            break;
                        }
                    }
                }
                if let Some(e) = err_msg {
                    self.local_status = e;
                } else {
                    let total_steps = all_actions.len();
                    ruffle_core::aola_packet_tap::enqueue_script_actions(all_actions);
                    self.local_status = format!(
                        "已提交 {} 个脚本（共 {} 步）到执行队列",
                        selected.len(),
                        total_steps
                    );
                }
            }

            if ui
                .add_enabled(pending_cnt > 0, egui::Button::new("⏹ 停止队列"))
                .clicked()
            {
                ruffle_core::aola_packet_tap::clear_script_actions();
                self.local_status = "已停止脚本执行队列".to_string();
            }

            if ui.button("＋ 新建脚本").clicked() {
                self.open_new_editor();
            }

            if ui.button("导入").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON 脚本包", &["json"])
                    .pick_file()
            {
                match std::fs::read_to_string(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|txt| parse_scripts_json(&txt))
                {
                    Ok(imported) => {
                        if let Ok(mut lib) = custom_scripts_lib().lock() {
                            let mut added = 0usize;
                            for mut item in imported {
                                item.id = lib.next_id;
                                lib.next_id = lib.next_id.saturating_add(1);
                                item.checked = false;
                                lib.entries.push(item);
                                added += 1;
                            }
                            let _ = save_scripts_locked(&lib);
                            self.local_status = format!("已导入 {added} 条脚本");
                        }
                    }
                    Err(e) => self.local_status = format!("导入失败：{e}"),
                }
            }

            if ui.button("导出").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_file_name("xingqi-scripts.json")
                    .add_filter("JSON 脚本包", &["json"])
                    .save_file()
            {
                if let Ok(lib) = custom_scripts_lib().lock() {
                    self.local_status = match serialize_scripts_json(&lib.entries)
                        .and_then(|s| std::fs::write(&path, s).map_err(|e| e.to_string()))
                    {
                        Ok(()) => format!("已导出 {} 条脚本到 {}", lib.entries.len(), path.display()),
                        Err(e) => format!("导出失败：{e}"),
                    };
                }
            }
        });

        // Inline Script Editor
        if self.editor_open {
            ui.add_space(6.0);
            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.strong(if self.editing_id.is_some() {
                        "编辑脚本"
                    } else {
                        "新建脚本"
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("名称：");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.edit_name)
                                .desired_width(160.0)
                                .hint_text("例如：购买高级活力豆*99"),
                        );
                        ui.label("分类：");
                        egui::ComboBox::from_id_salt("custom-script-cat")
                            .selected_text(&self.edit_category)
                            .show_ui(ui, |ui| {
                                for cat in SCRIPT_CATEGORIES {
                                    ui.selectable_value(
                                        &mut self.edit_category,
                                        cat.to_string(),
                                        cat,
                                    );
                                }
                            });
                        ui.label("循环：");
                        ui.add(
                            egui::DragValue::new(&mut self.edit_repeat)
                                .range(1..=200)
                                .suffix(" 次"),
                        );
                        ui.label("间隔：");
                        ui.add(
                            egui::DragValue::new(&mut self.edit_interval_ms)
                                .range(0..=10000)
                                .speed(50)
                                .suffix(" ms"),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("备注：");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.edit_note)
                                .desired_width(f32::INFINITY)
                                .hint_text("可选备注说明"),
                        );
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.weak("快捷插入：");
                        let append_line = |buf: &mut String, line: &str| {
                            if !buf.is_empty() && !buf.ends_with('\n') {
                                buf.push('\n');
                            }
                            buf.push_str(line);
                        };
                        if ui.small_button("+ 延时500ms").clicked() {
                            append_line(&mut self.edit_code, "|#delay=500");
                        }
                        if ui.small_button("+ 切地图").clicked() {
                            append_line(&mut self.edit_code, "|#scene=maincity");
                        }
                        if ui.small_button("+ 开活动面板").clicked() {
                            append_line(&mut self.edit_code, "|#panel=file|cls|data");
                        }
                        if ui.small_button("+ 消转圈").clicked() {
                            append_line(&mut self.edit_code, "|#clear_loading");
                        }
                    });
                    ui.add(
                        egui::TextEdit::multiline(&mut self.edit_code)
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY)
                            .desired_rows(7)
                            .hint_text(
                                "直接粘贴开发者工具抓到的指令，每行一条：\n|#send={\"cmd\":\"1404\",\"id\":13,\"param\":{}}\n|#delay=500\n|#scene=场景Key\n|#panel=file|cls|data\n|#clear_loading",
                            ),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("保存脚本").clicked() {
                            let name = self.edit_name.trim().to_string();
                            if name.is_empty() {
                                self.local_status = "保存失败：脚本名称不能为空".to_string();
                            } else if let Err(e) = compile_custom_script(
                                &name,
                                &self.edit_code,
                                self.edit_repeat,
                                self.edit_interval_ms,
                                std::time::Instant::now(),
                            ) {
                                self.local_status = format!("脚本语法错误：{e}");
                            } else if let Ok(mut lib) = custom_scripts_lib().lock() {
                                if let Some(eid) = self.editing_id {
                                    if let Some(target) = lib.entries.iter_mut().find(|e| e.id == eid) {
                                        target.name = name.clone();
                                        target.category = self.edit_category.clone();
                                        target.note = self.edit_note.trim().to_string();
                                        target.code = self.edit_code.clone();
                                        target.repeat = self.edit_repeat.clamp(1, 200);
                                        target.interval_ms = self.edit_interval_ms;
                                    }
                                } else {
                                    let id = lib.next_id;
                                    lib.next_id = lib.next_id.saturating_add(1);
                                    lib.entries.push(CustomScriptEntry {
                                        id,
                                        name: name.clone(),
                                        category: self.edit_category.clone(),
                                        note: self.edit_note.trim().to_string(),
                                        code: self.edit_code.clone(),
                                        repeat: self.edit_repeat.clamp(1, 200),
                                        interval_ms: self.edit_interval_ms,
                                        favorite: false,
                                        checked: false,
                                    });
                                }
                                match save_scripts_locked(&lib) {
                                    Ok(()) => {
                                        self.local_status = format!("已保存脚本「{name}」");
                                        self.editor_open = false;
                                    }
                                    Err(e) => self.local_status = format!("写入文件失败：{e}"),
                                }
                            }
                        }
                        if ui.button("测试运行").clicked() {
                            let name = if self.edit_name.trim().is_empty() {
                                "临时脚本"
                            } else {
                                self.edit_name.trim()
                            };
                            match compile_custom_script(
                                name,
                                &self.edit_code,
                                self.edit_repeat,
                                self.edit_interval_ms,
                                std::time::Instant::now(),
                            ) {
                                Ok((acts, _)) => {
                                    let n = acts.len();
                                    ruffle_core::aola_packet_tap::enqueue_script_actions(acts);
                                    self.local_status =
                                        format!("已提交「{name}」（{n} 步）到执行队列");
                                }
                                Err(e) => self.local_status = format!("脚本解析失败：{e}"),
                            }
                        }
                        if ui.button("取消").clicked() {
                            self.editor_open = false;
                        }
                    });
                });
        }

        ui.add_space(6.0);
        ui.separator();

        // Snapshot filtered entries (favorites pinned first)
        let query = self.search.trim().to_ascii_lowercase();
        let cat_filter = self.category_filter.clone();
        let mut rows: Vec<CustomScriptEntry> = custom_scripts_lib()
            .lock()
            .map(|lib| {
                lib.entries
                    .iter()
                    .filter(|e| {
                        let cat_ok = if cat_filter.is_empty() {
                            true
                        } else if cat_filter == "__fav__" {
                            e.favorite
                        } else {
                            e.category == cat_filter
                        };
                        if !cat_ok {
                            return false;
                        }
                        if query.is_empty() {
                            return true;
                        }
                        e.name.to_ascii_lowercase().contains(&query)
                            || e.note.to_ascii_lowercase().contains(&query)
                            || e.category.to_ascii_lowercase().contains(&query)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        rows.sort_by(|a, b| b.favorite.cmp(&a.favorite).then_with(|| a.id.cmp(&b.id)));

        let mut toggle_fav: Option<u64> = None;
        let mut toggle_check: Option<(u64, bool)> = None;
        let mut run_one: Option<CustomScriptEntry> = None;
        let mut edit_one: Option<CustomScriptEntry> = None;
        let mut delete_one: Option<u64> = None;

        egui::ScrollArea::vertical()
            .id_salt("custom-scripts-list")
            .max_height(320.0)
            .show(ui, |ui| {
                if rows.is_empty() {
                    ui.add_space(12.0);
                    ui.weak("暂无匹配的脚本。可点击上方「＋ 新建脚本」，或在「开发者工具 -> 发包」抓包后一键存入脚本库。");
                    return;
                }
                for entry in &rows {
                    egui::Frame::group(ui.style())
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let star = if entry.favorite { "★" } else { "☆" };
                                if ui
                                    .small_button(star)
                                    .on_hover_text("收藏置顶")
                                    .clicked()
                                {
                                    toggle_fav = Some(entry.id);
                                }
                                let mut chk = entry.checked;
                                if ui.checkbox(&mut chk, "").changed() {
                                    toggle_check = Some((entry.id, chk));
                                }
                                ui.strong(&entry.name);
                                ui.weak(format!("[{}]", entry.category));
                                if entry.repeat > 1 {
                                    ui.weak(format!("×{}", entry.repeat));
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("删除").clicked() {
                                            delete_one = Some(entry.id);
                                        }
                                        if ui.small_button("编辑").clicked() {
                                            edit_one = Some(entry.clone());
                                        }
                                        if ui.small_button("▶ 运行").clicked() {
                                            run_one = Some(entry.clone());
                                        }
                                    },
                                );
                            });
                            if !entry.note.is_empty() {
                                ui.weak(&entry.note);
                            }
                        });
                    ui.add_space(4.0);
                }
            });

        // Apply row actions
        if let Some(id) = toggle_fav
            && let Ok(mut lib) = custom_scripts_lib().lock()
        {
            if let Some(e) = lib.entries.iter_mut().find(|x| x.id == id) {
                e.favorite = !e.favorite;
            }
            let _ = save_scripts_locked(&lib);
        }
        if let Some((id, chk)) = toggle_check
            && let Ok(mut lib) = custom_scripts_lib().lock()
        {
            if let Some(e) = lib.entries.iter_mut().find(|x| x.id == id) {
                e.checked = chk;
            }
        }
        if let Some(entry) = run_one {
            match compile_custom_script(
                &entry.name,
                &entry.code,
                entry.repeat,
                entry.interval_ms,
                std::time::Instant::now(),
            ) {
                Ok((acts, _)) => {
                    let n = acts.len();
                    ruffle_core::aola_packet_tap::enqueue_script_actions(acts);
                    self.local_status = format!("已开始执行「{}」（{} 步）", entry.name, n);
                }
                Err(e) => self.local_status = format!("「{}」解析失败：{e}", entry.name),
            }
        }
        if let Some(entry) = edit_one {
            self.open_edit_editor(&entry);
        }
        if let Some(id) = delete_one
            && let Ok(mut lib) = custom_scripts_lib().lock()
        {
            lib.entries.retain(|x| x.id != id);
            let _ = save_scripts_locked(&lib);
            if self.editing_id == Some(id) {
                self.editor_open = false;
            }
            self.local_status = "已删除脚本".to_string();
        }

        // Bottom live status bar (like MyPro's bottom execution status bar)
        ui.add_space(6.0);
        egui::Frame::group(ui.style())
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let display_msg = if !queue_status.is_empty() {
                        queue_status.as_str()
                    } else if !self.local_status.is_empty() {
                        self.local_status.as_str()
                    } else {
                        "就绪：勾选脚本批量执行，或从「开发者工具 -> 发包」存入抓包脚本"
                    };
                    ui.label(display_msg);
                });
            });
    }
}

struct ExternalPlugin {
    manifest: PluginManifest,
    author: String,
    tab_label: Option<String>,
    notes: String,
    source_path: PathBuf,
    last_units_count: usize,
    asset_sampler: Option<AssetSampler>,
}

impl ExternalPlugin {
    fn load_from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path).map_err(|e| format!("读取失败：{e}"))?;
        let json: Value = serde_json::from_str(&raw).map_err(|e| format!("JSON 格式无效：{e}"))?;
        let id = json["id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "缺少有效的 id 字段".to_string())?
            .to_string();
        let name = json["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "缺少有效的 name 字段".to_string())?
            .to_string();
        let version = json["version"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("1.0.0")
            .to_string();
        let description = json["description"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string();
        let author = json["author"].as_str().unwrap_or("").trim().to_string();
        let tab_label = json["tabLabel"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let notes = json["notes"].as_str().unwrap_or("").trim().to_string();

        let sample = json["kind"].as_str() == Some("appearanceSampler");
        if sample && json["apiVersion"].as_u64() != Some(2) {
            return Err("素材采样插件需要 apiVersion 2".into());
        }
        if id == "xingqi.appearance_mod"
            || id == "xingqi.world_map"
            || id == "xingqi.all_activities"
            || id == "xingqi.team_presets"
            || id == "xingqi.crit_stats"
        {
            return Err("该编号留给星启内置插件".into());
        }
        Ok(Self {
            manifest: PluginManifest {
                id,
                name,
                version,
                api_version: if sample { 2 } else { PLUGIN_API_VERSION },
                description,
                permissions: vec![if sample { Permission::AssetTraceReadOnly } else { Permission::BattleReadOnly }],
            },
            author,
            tab_label,
            notes,
            source_path: path.to_path_buf(),
            last_units_count: 0,
            asset_sampler: sample.then(AssetSampler::default),
        })
    }
}

impl AolaPlugin for ExternalPlugin {
    fn manifest(&self) -> PluginManifest {
        self.manifest.clone()
    }

    fn on_battle_snapshot(&mut self, units: &Value) {
        self.last_units_count = units.as_array().map_or(0, Vec::len);
    }

    fn on_battle_reset(&mut self) {
        self.last_units_count = 0;
    }

    fn panel_tab_label(&self) -> Option<String> {
        self.tab_label.clone().or_else(|| self.asset_sampler.as_ref().map(|_| "素材采样".into()))
    }

    fn stop_background(&mut self) {
        if let Some(sampler) = &mut self.asset_sampler {
            sampler.stop(&self.manifest.id);
        }
    }

    fn render_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading(&self.manifest.name);
        if let Some(sampler) = &mut self.asset_sampler {
            sampler.show(ui, &self.manifest.id);
            return;
        }
        if !self.author.is_empty() {
            ui.weak(format!("v{} · {}", self.manifest.version, self.author));
        } else {
            ui.weak(format!("v{}", self.manifest.version));
        }
        if !self.manifest.description.is_empty() {
            ui.add_space(6.0);
            ui.label(&self.manifest.description);
        }
        if !self.notes.is_empty() {
            ui.add_space(6.0);
            ui.label(&self.notes);
        }
        ui.add_space(8.0);
        ui.weak(format!("当前快照单位数：{}", self.last_units_count));
    }

    fn source_path(&self) -> Option<&Path> {
        Some(&self.source_path)
    }
}

impl Drop for ExternalPlugin {
    fn drop(&mut self) {
        self.stop_background();
    }
}

#[derive(Default)]
struct AssetSampler {
    source: String,
    report: Option<Value>,
    status: String,
}

impl AssetSampler {
    fn stop(&mut self, owner: &str) {
        if let Some(report) = ruffle_core::aola_local_appearance::finish(owner) {
            self.status = format!("已记录 {} 项", report["events"].as_array().map_or(0, Vec::len));
            self.report = Some(report);
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, owner: &str) {
        use ruffle_core::aola_local_appearance as trace;
        let running = trace::is_recording(owner);
        ui.horizontal(|ui| {
            ui.label("采样亚比编号");
            ui.add_enabled(!running, egui::TextEdit::singleline(&mut self.source).desired_width(100.0));
            if running {
                if ui.button("停止采样").clicked() { self.stop(owner); }
            } else if ui.button("开始采样").clicked() {
                if let Ok(id) = self.source.trim().parse()
                    && trace::start(owner.to_owned(), id)
                {
                    self.report = None;
                    self.status = "正在采样".into();
                } else {
                    self.status = "请输入有效编号，或先停止另一个采样任务。".into();
                }
            }
        });
        if running {
            ui.horizontal_wrapped(|ui| {
                for stage in ["背包", "进战与待机", "攻击技能", "非攻击技能", "受击", "换下与换回"] {
                    if ui.button(stage).clicked() { trace::mark(owner, stage); }
                }
            });
        }
        if let Some(report) = &self.report
            && ui.button("导出素材清单").clicked()
            && let Some(path) = rfd::FileDialog::new().add_filter("素材清单", &["json"])
                .set_file_name("appearance-capture.json").save_file()
        {
            self.status = match serde_json::to_vec_pretty(report)
                .map_err(std::io::Error::other).and_then(|bytes| std::fs::write(path, bytes))
            {
                Ok(()) => "已导出素材清单".into(),
                Err(error) => format!("导出失败：{error}"),
            };
        }
        ui.label(&self.status);
    }
}

impl PluginHost {
    pub fn register(&mut self, plugin: Box<dyn AolaPlugin>, enabled: bool) {
        let id = plugin.manifest().id;
        self.slots.retain(|s| s.plugin.manifest().id != id);
        self.slots.push(PluginSlot {
            plugin,
            enabled,
            last_error: None,
            last_duration_us: 0,
            event_count: 0,
        });
    }

    fn ensure_disk_loaded(&mut self) {
        if self.loaded_disk {
            return;
        }
        self.loaded_disk = true;
        self.reload_from_disk();
    }

    pub fn reload_from_disk(&mut self) {
        let Some(dir) = plugins_dir() else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
                && let Ok(plugin) = ExternalPlugin::load_from_file(&path)
            {
                self.register(Box::new(plugin), true);
            }
        }
    }

    pub fn import_plugin_file(&mut self, src: &Path) -> Result<String, String> {
        let parsed = ExternalPlugin::load_from_file(src)?;
        let dir = plugins_dir().ok_or_else(|| "无法定位本地插件目录".to_string())?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建插件目录失败：{e}"))?;

        let safe_id: String = parsed
            .manifest
            .id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let dest = dir.join(format!("{safe_id}.json"));
        std::fs::copy(src, &dest).map_err(|e| format!("复制插件文件失败：{e}"))?;

        let loaded = ExternalPlugin::load_from_file(&dest)?;
        let display_name = loaded.manifest.name.clone();
        self.register(Box::new(loaded), true);
        Ok(display_name)
    }

    pub fn dispatch_battle_snapshot(&mut self, units: &Value) {
        self.ensure_disk_loaded();
        for slot in &mut self.slots {
            if !slot.enabled {
                continue;
            }
            if !slot
                .plugin
                .manifest()
                .permissions
                .contains(&Permission::BattleReadOnly)
            {
                continue;
            }
            let t0 = Instant::now();
            let res = panic::catch_unwind(AssertUnwindSafe(|| {
                slot.plugin.on_battle_snapshot(units);
            }));
            let elapsed = t0.elapsed();
            slot.last_duration_us = elapsed.as_micros() as u64;
            match res {
                Ok(()) => {
                    slot.event_count += 1;
                    if elapsed.as_millis() > PLUGIN_WARN_BUDGET_MS {
                        slot.last_error =
                            Some(format!("处理耗时偏高 ({} ms)", elapsed.as_millis()));
                    }
                }
                Err(_) => {
                    slot.enabled = false;
                    slot.last_error = Some("插件异常已自动停用".to_string());
                }
            }
        }
    }

    pub fn dispatch_battle_reset(&mut self) {
        for slot in &mut self.slots {
            let _ = panic::catch_unwind(AssertUnwindSafe(|| {
                slot.plugin.on_battle_reset();
            }));
        }
    }

    pub fn active_panel_tabs(&mut self) -> Vec<(String, String)> {
        self.ensure_disk_loaded();
        self.slots
            .iter()
            .filter(|s| s.enabled)
            .filter_map(|s| {
                let m = s.plugin.manifest();
                s.plugin.panel_tab_label().map(|label| (m.id, label))
            })
            .collect()
    }

    pub fn render_plugin_tab(&mut self, plugin_id: &str, ui: &mut egui::Ui) -> bool {
        let Some(slot) = self
            .slots
            .iter_mut()
            .find(|s| s.enabled && s.plugin.manifest().id == plugin_id)
        else {
            return false;
        };
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            slot.plugin.render_panel(ui);
        }));
        if res.is_err() {
            slot.enabled = false;
            slot.last_error = Some("插件渲染异常已自动停用".to_string());
            ui.colored_label(ui.visuals().error_fg_color, "该插件已异常停用。");
        }
        true
    }

    pub fn set_enabled(&mut self, plugin_id: &str, enabled: bool) {
        if let Some(slot) = self
            .slots
            .iter_mut()
            .find(|s| s.plugin.manifest().id == plugin_id)
        {
            slot.enabled = enabled;
            if !enabled {
                slot.plugin.stop_background();
                let _ = panic::catch_unwind(AssertUnwindSafe(|| {
                    slot.plugin.on_battle_reset();
                }));
            } else {
                slot.last_error = None;
            }
        }
    }

    pub fn render_manager_ui(&mut self, ui: &mut egui::Ui) {
        self.ensure_disk_loaded();
        ui.horizontal_wrapped(|ui| {
            ui.heading("插件扩展");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("📂 打开插件目录").clicked()
                    && let Some(dir) = plugins_dir()
                {
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                }
                if ui.button("刷新列表").clicked() {
                    self.reload_from_disk();
                    self.status = "已刷新插件列表".to_string();
                }
                if ui.button("＋ 导入插件").clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter("星启插件", &["json"])
                        .pick_file()
                {
                    match self.import_plugin_file(&path) {
                        Ok(name) => self.status = format!("已导入插件：{name}"),
                        Err(err) => self.status = format!("导入失败：{err}"),
                    }
                }
            });
        });

        if !self.status.is_empty() {
            ui.add_space(4.0);
            ui.weak(&self.status);
        }
        ui.add_space(8.0);

        if self.slots.is_empty() {
            crate::insight_panel::glass_card(ui).show(ui, |ui| {
                ui.label("当前尚未导入任何扩展插件。");
                ui.weak("点击右上角「＋ 导入插件」选择 .json 插件文件即可载入。");
            });
            return;
        }

        let mut remove_id: Option<(String, Option<PathBuf>)> = None;
        for slot in &mut self.slots {
            let m = slot.plugin.manifest();
            let src_path = slot.plugin.source_path().map(Path::to_path_buf);
            crate::insight_panel::glass_card(ui).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(&m.name);
                    ui.weak(format!("v{} · {}", m.version, m.id));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if src_path.is_some() && ui.button("移除").clicked() {
                            remove_id = Some((m.id.clone(), src_path.clone()));
                        }
                        if m.id == "xingqi.appearance_mod" && slot.enabled && ui.button("打开窗口").clicked() {
                            crate::aola_mod_ui::set_open(true);
                        }
                        let label = if slot.enabled { "已启用" } else { "已停用" };
                        let mut enabled = slot.enabled;
                        if ui.checkbox(&mut enabled, label).changed() {
                            slot.enabled = enabled;
                            if m.id == "xingqi.appearance_mod" {
                                ruffle_core::aola_h5_pet::set_mod_enabled(enabled);
                                if !enabled {
                                    crate::aola_mod_ui::set_open(false);
                                }
                            }
                            if !enabled {
                                slot.plugin.stop_background();
                                let _ = panic::catch_unwind(AssertUnwindSafe(|| {
                                    slot.plugin.on_battle_reset();
                                }));
                            } else {
                                slot.last_error = None;
                            }
                        }
                    });
                });
                if !m.description.is_empty() {
                    ui.label(&m.description);
                }
                if let Some(err) = &slot.last_error {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }
            });
            ui.add_space(8.0);
        }

        if let Some((id, Some(path))) = remove_id {
            match std::fs::remove_file(path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    self.status = format!("移除失败：{error}");
                }
                _ => {
                    self.slots.retain(|s| s.plugin.manifest().id != id);
                    self.status = format!("已移除插件：{id}");
                }
            }
        }
    }
}

thread_local! {
    static HOST: RefCell<PluginHost> = RefCell::new(PluginHost::default());
}

pub fn dispatch_battle_snapshot(units: &Value) {
    HOST.with_borrow_mut(|host| host.dispatch_battle_snapshot(units));
}

pub fn dispatch_battle_reset() {
    HOST.with_borrow_mut(|host| host.dispatch_battle_reset());
}

pub fn active_panel_tabs() -> Vec<(String, String)> {
    HOST.with_borrow_mut(|host| host.active_panel_tabs())
}

pub fn render_plugin_tab(plugin_id: &str, ui: &mut egui::Ui) -> bool {
    HOST.with_borrow_mut(|host| host.render_plugin_tab(plugin_id, ui))
}

pub fn render_manager_ui(ui: &mut egui::Ui) {
    HOST.with_borrow_mut(|host| host.render_manager_ui(ui));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct DummyPlugin;
    impl AolaPlugin for DummyPlugin {
        fn manifest(&self) -> PluginManifest {
            PluginManifest {
                id: "test.dummy".to_string(),
                name: "示例扩展".to_string(),
                version: "1.0.0".to_string(),
                api_version: PLUGIN_API_VERSION,
                description: String::new(),
                permissions: vec![Permission::BattleReadOnly],
            }
        }
        fn on_battle_snapshot(&mut self, _units: &Value) {}
        fn on_battle_reset(&mut self) {}
        fn panel_tab_label(&self) -> Option<String> {
            Some("示例".to_string())
        }
        fn render_panel(&mut self, _ui: &mut egui::Ui) {}
    }

    struct PanicPlugin;
    impl AolaPlugin for PanicPlugin {
        fn manifest(&self) -> PluginManifest {
            PluginManifest {
                id: "test.panic".to_string(),
                name: "故障测试".to_string(),
                version: "0.1.0".to_string(),
                api_version: PLUGIN_API_VERSION,
                description: String::new(),
                permissions: vec![Permission::BattleReadOnly],
            }
        }
        fn on_battle_snapshot(&mut self, _units: &Value) {
            panic!("simulated plugin crash");
        }
        fn on_battle_reset(&mut self) {}
        fn panel_tab_label(&self) -> Option<String> {
            Some("故障页".to_string())
        }
        fn render_panel(&mut self, _ui: &mut egui::Ui) {}
    }

    #[test]
    fn appearance_sampler_manifest_subscribes_and_stops() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples/appearance-sampler.json");
        let mut plugin = ExternalPlugin::load_from_file(&path).unwrap();
        let manifest = plugin.manifest();
        assert_eq!(manifest.api_version, 2);
        assert_eq!(manifest.permissions, vec![Permission::AssetTraceReadOnly]);
        assert!(ruffle_core::aola_local_appearance::start(manifest.id.clone(), 4400));
        ruffle_core::aola_local_appearance::observe(4400, "battle_action", "1", false);
        plugin.stop_background();
        assert!(!ruffle_core::aola_local_appearance::is_recording(&manifest.id));
        assert_eq!(plugin.asset_sampler.as_ref().unwrap().report.as_ref().unwrap()["events"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn host_isolates_panics_and_cleans_up_disabled_plugins() {
        let mut host = PluginHost {
            loaded_disk: true,
            ..PluginHost::default()
        };
        host.register(Box::new(DummyPlugin), true);
        host.register(Box::new(PanicPlugin), true);
        assert_eq!(host.active_panel_tabs().len(), 2);

        let snap = json!([{"group":0,"slot":0,"name":"祈","unitKey":"g0:s0:r5992:b1","hp":100,"maxHp":100}]);
        host.dispatch_battle_snapshot(&snap);

        // PanicPlugin should be auto-disabled, while DummyPlugin remains active.
        let tabs = host.active_panel_tabs();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].0, "test.dummy");

        // Disabling DummyPlugin removes its panel entry cleanly.
        host.set_enabled("test.dummy", false);
        assert!(host.active_panel_tabs().is_empty());
    }
}
