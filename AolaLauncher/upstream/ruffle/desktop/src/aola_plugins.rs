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
        host.register(Box::new(TeamPresetPlugin::default()), true);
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
}

impl AolaPlugin for WorldMapPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: "xingqi.world_map".to_string(),
            name: "全地图传送".to_string(),
            version: "1.1.0".to_string(),
            api_version: PLUGIN_API_VERSION,
            description: "自动解析官方 config.xml 收录 2000+ 历史及当前场景，支持搜索与自定义 key 直达。".to_string(),
            permissions: vec![Permission::BattleReadOnly],
        }
    }

    fn on_battle_snapshot(&mut self, _units: &Value) {}
    fn on_battle_reset(&mut self) {}

    fn panel_tab_label(&self) -> Option<String> {
        Some("全地图传送".to_string())
    }

    fn render_panel(&mut self, ui: &mut egui::Ui) {
        let ready = ruffle_core::aola_packet_tap::is_scene_manager_ready();
        let scenes = ruffle_core::aola_packet_tap::list_known_scenes();
        let total_count = scenes.len();
        let hidden_count = scenes.iter().filter(|s| s.hidden).count();

        ui.horizontal_wrapped(|ui| {
            ui.heading("全地图传送");
            if ready {
                ui.colored_label(egui::Color32::from_rgb(110, 224, 150), "● 场景引擎已就绪");
            } else {
                ui.weak("○ 请先登录进入游戏主场景");
            }
            ui.weak(format!("· 共 {total_count} 张官方地图（隐藏/老图 {hidden_count} 张）"));
        });
        ui.add_space(6.0);

        ui.horizontal_wrapped(|ui| {
            ui.label("直达场景 Key：");
            ui.add(
                egui::TextEdit::singleline(&mut self.custom_key)
                    .desired_width(180.0)
                    .hint_text("如 aolatree / happyark"),
            );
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
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width(200.0)
                    .hint_text("输入中文地图名或场景 key"),
            );
            ui.selectable_value(&mut self.filter, 0, "全部");
            ui.selectable_value(&mut self.filter, 1, "隐藏/老图");
            ui.selectable_value(&mut self.filter, 2, "现行地图");
        });
        if !self.status.is_empty() {
            ui.add_space(4.0);
            ui.colored_label(egui::Color32::from_rgb(130, 210, 255), &self.status);
        }
        ui.add_space(6.0);
        ui.separator();

        let q = self.search.trim().to_ascii_lowercase();
        let filtered: Vec<_> = scenes
            .into_iter()
            .filter(|s| match self.filter {
                1 => s.hidden,
                2 => !s.hidden,
                _ => true,
            })
            .filter(|s| {
                q.is_empty()
                    || s.key.to_ascii_lowercase().contains(&q)
                    || s.label.to_ascii_lowercase().contains(&q)
            })
            .collect();

        ui.weak(format!("匹配结果：{} 张", filtered.len()));
        ui.add_space(4.0);

        egui::ScrollArea::vertical()
            .id_salt("world-map-scene-list")
            .max_height(360.0)
            .show_rows(ui, 26.0, filtered.len(), |ui, row_range| {
                for entry in &filtered[row_range] {
                    ui.horizontal(|ui| {
                        let title = if entry.label.is_empty() {
                            entry.key.clone()
                        } else {
                            format!("{}  ({})", entry.label, entry.key)
                        };
                        if entry.hidden {
                            ui.colored_label(egui::Color32::from_rgb(245, 200, 120), "[老图]");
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

pub fn plugins_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| PathBuf::from(root).join("AolaLauncherDev/Plugins"))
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
            || id == "xingqi.team_presets"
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
