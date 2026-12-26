//! Team Presets & Custom Timed Action Scripts + Packet Tap UI for Android.

use crate::prefs;
use ruffle_core::aola_packet_tap::{self as tap, QueuedScriptAction, ScriptActionKind, TeamPreset};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
struct SavedScriptStep {
    kind: String, // "send" | "scene" | "panel" | "clear_loading"
    delay_ms: u64,
    arg1: String, // send: cmd | scene: key | panel: file
    arg2: String, // send: param json | panel: cls
    arg3: String, // send: id | panel: show_panel_data
}

#[derive(Clone, Debug)]
struct SavedScript {
    name: String,
    pinned: bool,
    steps: Vec<SavedScriptStep>,
}

pub struct TeamScriptUi {
    presets: Vec<TeamPreset>,
    presets_loaded: bool,
    preset_name: String,
    preset_note: String,

    scripts: Vec<SavedScript>,
    scripts_loaded: bool,
    new_script_name: String,
    new_step_kind: usize, // 0=Send, 1=Scene, 2=Panel, 3=ClearLoading
    new_step_delay: String,
    new_step_arg1: String,
    new_step_arg2: String,
    new_step_arg3: String,
    selected_script: Option<usize>,

    pub status: String,
}

impl Default for TeamScriptUi {
    fn default() -> Self {
        Self {
            presets: Vec::new(),
            presets_loaded: false,
            preset_name: String::new(),
            preset_note: String::new(),
            scripts: Vec::new(),
            scripts_loaded: false,
            new_script_name: String::new(),
            new_step_kind: 0,
            new_step_delay: "300".into(),
            new_step_arg1: String::new(),
            new_step_arg2: "{}".into(),
            new_step_arg3: "0".into(),
            selected_script: None,
            status: String::new(),
        }
    }
}

fn scripts_path() -> PathBuf {
    prefs::data_dir().join("android-custom-scripts.json")
}

impl TeamScriptUi {
    fn ensure_scripts_loaded(&mut self) {
        if self.scripts_loaded {
            return;
        }
        self.scripts_loaded = true;
        let Ok(text) = std::fs::read_to_string(scripts_path()) else {
            return;
        };
        let Ok(arr) = serde_json::from_str::<Vec<Value>>(&text) else {
            return;
        };
        for item in arr {
            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if name.is_empty() {
                continue;
            }
            let pinned = item.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut steps = Vec::new();
            if let Some(st_arr) = item.get("steps").and_then(|v| v.as_array()) {
                for st in st_arr {
                    steps.push(SavedScriptStep {
                        kind: st.get("kind").and_then(|v| v.as_str()).unwrap_or("clear_loading").to_string(),
                        delay_ms: st.get("delay_ms").and_then(|v| v.as_u64()).unwrap_or(300),
                        arg1: st.get("arg1").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        arg2: st.get("arg2").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        arg3: st.get("arg3").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    });
                }
            }
            self.scripts.push(SavedScript { name, pinned, steps });
        }
    }

    fn save_scripts(&self) {
        let arr: Vec<Value> = self
            .scripts
            .iter()
            .map(|s| {
                let steps: Vec<Value> = s
                    .steps
                    .iter()
                    .map(|st| {
                        json!({
                            "kind": st.kind,
                            "delay_ms": st.delay_ms,
                            "arg1": st.arg1,
                            "arg2": st.arg2,
                            "arg3": st.arg3,
                        })
                    })
                    .collect();
                json!({
                    "name": s.name,
                    "pinned": s.pinned,
                    "steps": steps,
                })
            })
            .collect();
        let path = scripts_path();
        if let Some(p) = path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if let Ok(s) = serde_json::to_string_pretty(&arr) {
            let _ = std::fs::write(path, s);
        }
    }

    fn run_script(script: &SavedScript) {
        let mut cursor = Instant::now();
        let mut items = Vec::with_capacity(script.steps.len());
        let total = script.steps.len();
        for (idx, st) in script.steps.iter().enumerate() {
            cursor += Duration::from_millis(st.delay_ms);
            let kind = match st.kind.as_str() {
                "send" => {
                    let id = st.arg3.trim().parse::<i32>().unwrap_or(0);
                    let param = serde_json::from_str::<Value>(&st.arg2).unwrap_or(json!({}));
                    ScriptActionKind::Send {
                        id,
                        cmd: st.arg1.clone(),
                        param,
                    }
                }
                "scene" => ScriptActionKind::Scene(st.arg1.clone()),
                "panel" => ScriptActionKind::Panel {
                    file: st.arg1.clone(),
                    cls: st.arg2.clone(),
                    show_panel_data: st.arg3.clone(),
                },
                _ => ScriptActionKind::ClearLoading,
            };
            items.push(QueuedScriptAction {
                script_name: script.name.clone(),
                step_index: idx + 1,
                step_total: total,
                kind,
                run_at: cursor,
            });
        }
        tap::enqueue_script_actions(items);
    }

    pub fn show_teams(&mut self, ui: &mut egui::Ui) {
        if !self.presets_loaded {
            self.presets = tap::load_team_presets();
            self.presets_loaded = true;
        }
        let bag = tap::current_bag();

        ui.horizontal_wrapped(|ui| {
            if ui.button("刷新当前背包").clicked() {
                tap::request_bag_refresh();
                self.status = "已请求刷新当前背包亚比列表".into();
            }
            ui.weak(format!("当前背包：{} 只", bag.len()));
        });
        if !bag.is_empty() {
            let summary: Vec<String> = bag
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    if i == 0 {
                        format!("[首发]{}(Lv.{})", p.name, p.level)
                    } else {
                        format!("{}(Lv.{})", p.name, p.level)
                    }
                })
                .collect();
            ui.label(summary.join(" / "));
        }

        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.preset_name)
                    .desired_width(120.0)
                    .hint_text("阵容名称"),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.preset_note)
                    .desired_width(120.0)
                    .hint_text("备注（可选）"),
            );
            if ui.add_enabled(!bag.is_empty(), egui::Button::new("保存当前阵容")).clicked() {
                let name = if self.preset_name.trim().is_empty() {
                    format!("阵容 #{}", self.presets.len() + 1)
                } else {
                    self.preset_name.trim().to_string()
                };
                self.presets.push(TeamPreset {
                    name: name.clone(),
                    note: self.preset_note.trim().to_string(),
                    pets: bag.clone(),
                });
                let _ = tap::save_team_presets(&self.presets);
                self.preset_name.clear();
                self.preset_note.clear();
                self.status = format!("已保存阵容预设：{name}");
            }
        });
        ui.separator();

        let mut remove_idx: Option<usize> = None;
        egui::ScrollArea::vertical().max_height(210.0).show(ui, |ui| {
            if self.presets.is_empty() {
                ui.weak("暂无保存的阵容预设。");
                return;
            }
            for (idx, preset) in self.presets.iter().enumerate() {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&preset.name);
                    if !preset.note.is_empty() {
                        ui.weak(&preset.note);
                    }
                    if ui.small_button("一键恢复").clicked() {
                        let ids: Vec<i64> = preset.pets.iter().map(|p| p.id).collect();
                        if tap::queue_apply_battle_list(&ids) {
                            self.status = format!("已派发恢复阵容：{}", preset.name);
                        } else {
                            self.status = "阵容恢复失败：当前未就绪或列表为空".into();
                        }
                    }
                    if ui.small_button("删除").clicked() {
                        remove_idx = Some(idx);
                    }
                });
                let names: Vec<String> = preset.pets.iter().map(|p| p.name.clone()).collect();
                ui.weak(format!("  {}", names.join(" · ")));
            }
        });
        if let Some(idx) = remove_idx {
            self.presets.remove(idx);
            let _ = tap::save_team_presets(&self.presets);
            self.status = "已删除阵容预设".into();
        }
    }

    pub fn show_scripts(&mut self, ui: &mut egui::Ui) {
        self.ensure_scripts_loaded();
        let (pending, queue_msg) = tap::script_queue_status();

        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.new_script_name)
                    .desired_width(140.0)
                    .hint_text("新脚本名称"),
            );
            if ui.button("新建脚本").clicked() {
                let name = if self.new_script_name.trim().is_empty() {
                    format!("脚本 #{}", self.scripts.len() + 1)
                } else {
                    self.new_script_name.trim().to_string()
                };
                self.scripts.push(SavedScript {
                    name,
                    pinned: false,
                    steps: Vec::new(),
                });
                self.selected_script = Some(self.scripts.len() - 1);
                self.new_script_name.clear();
                self.save_scripts();
            }
            if pending > 0 && ui.button(format!("停止队列 ({pending})")).clicked() {
                tap::clear_script_actions();
            }
        });
        if !queue_msg.is_empty() {
            ui.colored_label(egui::Color32::from_rgb(122, 224, 166), &queue_msg);
        }
        ui.separator();

        let mut delete_idx: Option<usize> = None;
        let mut changed = false;
        egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
            for (idx, sc) in self.scripts.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button(if sc.pinned { "★" } else { "☆" }).clicked() {
                        sc.pinned = !sc.pinned;
                        changed = true;
                    }
                    let sel = self.selected_script == Some(idx);
                    if ui
                        .selectable_label(sel, format!("{} ({} 步)", sc.name, sc.steps.len()))
                        .clicked()
                    {
                        self.selected_script = Some(idx);
                    }
                    if ui.small_button("执行").clicked() {
                        Self::run_script(sc);
                        self.status = format!("已加入执行队列：{}", sc.name);
                    }
                    if ui.small_button("删").clicked() {
                        delete_idx = Some(idx);
                    }
                });
            }
        });
        if let Some(idx) = delete_idx {
            self.scripts.remove(idx);
            self.selected_script = None;
            changed = true;
        }

        if let Some(sel) = self.selected_script
            && sel < self.scripts.len()
        {
            ui.separator();
            ui.strong(format!("编辑步骤：{}", self.scripts[sel].name));
            ui.horizontal_wrapped(|ui| {
                for (i, label) in [(0, "发包Send"), (1, "切场景Scene"), (2, "开面板Panel"), (3, "清转圈")] {
                    ui.selectable_value(&mut self.new_step_kind, i, label);
                }
                ui.label("延迟ms:");
                ui.add(egui::TextEdit::singleline(&mut self.new_step_delay).desired_width(50.0));
            });
            ui.horizontal_wrapped(|ui| {
                match self.new_step_kind {
                    0 => {
                        ui.add(egui::TextEdit::singleline(&mut self.new_step_arg1).desired_width(90.0).hint_text("cmd"));
                        ui.add(egui::TextEdit::singleline(&mut self.new_step_arg2).desired_width(130.0).hint_text("param JSON"));
                        ui.add(egui::TextEdit::singleline(&mut self.new_step_arg3).desired_width(45.0).hint_text("id"));
                    }
                    1 => {
                        ui.add(egui::TextEdit::singleline(&mut self.new_step_arg1).desired_width(150.0).hint_text("场景 Key"));
                    }
                    2 => {
                        ui.add(egui::TextEdit::singleline(&mut self.new_step_arg1).desired_width(110.0).hint_text("SWF 路径"));
                        ui.add(egui::TextEdit::singleline(&mut self.new_step_arg2).desired_width(110.0).hint_text("面板类名"));
                    }
                    _ => {
                        ui.weak("无需参数：一键清理转圈与残留提示");
                    }
                }
                if ui.button("添加步骤").clicked() {
                    let kind = match self.new_step_kind {
                        0 => "send",
                        1 => "scene",
                        2 => "panel",
                        _ => "clear_loading",
                    }
                    .to_string();
                    let delay_ms = self.new_step_delay.trim().parse::<u64>().unwrap_or(300);
                    self.scripts[sel].steps.push(SavedScriptStep {
                        kind,
                        delay_ms,
                        arg1: self.new_step_arg1.trim().to_string(),
                        arg2: self.new_step_arg2.trim().to_string(),
                        arg3: self.new_step_arg3.trim().to_string(),
                    });
                    changed = true;
                }
            });
        }
        if changed {
            self.save_scripts();
        }
    }
}
