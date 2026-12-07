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
}

impl Permission {
    pub fn label(self) -> &'static str {
        match self {
            Self::BattleReadOnly => "只读对战快照",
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

        Ok(Self {
            manifest: PluginManifest {
                id,
                name,
                version,
                api_version: PLUGIN_API_VERSION,
                description,
                permissions: vec![Permission::BattleReadOnly],
            },
            author,
            tab_label,
            notes,
            source_path: path.to_path_buf(),
            last_units_count: 0,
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
        self.tab_label.clone()
    }

    fn render_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading(&self.manifest.name);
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

        if let Some((id, path)) = remove_id {
            self.slots.retain(|s| s.plugin.manifest().id != id);
            if let Some(p) = path {
                let _ = std::fs::remove_file(p);
            }
            self.status = format!("已移除插件：{id}");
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
