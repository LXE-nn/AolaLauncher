//! World Map Teleport & All-Activity Direct Launcher UI for Android.

use ruffle_core::aola_packet_tap as tap;
use std::collections::BTreeSet;

pub struct MapActivityUi {
    map_search: String,
    map_only_fav: bool,
    map_show_hidden: bool,
    fav_scenes: BTreeSet<String>,
    fav_scenes_loaded: bool,

    act_search: String,
    act_only_fav: bool,
    act_year_filter: u16, // 0 = All, 2026..2010
    fav_acts: BTreeSet<String>,
    fav_acts_loaded: bool,

    pub status: String,
}

impl Default for MapActivityUi {
    fn default() -> Self {
        Self {
            map_search: String::new(),
            map_only_fav: false,
            map_show_hidden: true,
            fav_scenes: BTreeSet::new(),
            fav_scenes_loaded: false,
            act_search: String::new(),
            act_only_fav: false,
            act_year_filter: 0,
            fav_acts: BTreeSet::new(),
            fav_acts_loaded: false,
            status: String::new(),
        }
    }
}

impl MapActivityUi {
    pub fn show_maps(&mut self, ui: &mut egui::Ui) {
        if !self.fav_scenes_loaded {
            self.fav_scenes = tap::load_favorite_scenes();
            self.fav_scenes_loaded = true;
        }
        let ready = tap::is_scene_manager_ready();
        let all_scenes = tap::list_known_scenes();

        ui.horizontal_wrapped(|ui| {
            ui.label("搜索地图：");
            ui.add(
                egui::TextEdit::singleline(&mut self.map_search)
                    .desired_width(150.0)
                    .hint_text("中文名 / Key"),
            );
            ui.checkbox(&mut self.map_only_fav, "仅收藏");
            ui.checkbox(&mut self.map_show_hidden, "含隐藏老图");
            ui.weak(format!("共 {} 张", all_scenes.len()));
        });
        if !ready {
            ui.colored_label(
                egui::Color32::YELLOW,
                "提示：登录进入游戏主场景后，地图传送接口将自动就绪。",
            );
        }
        ui.separator();

        let q = self.map_search.trim().to_lowercase();
        let mut filtered: Vec<_> = all_scenes
            .into_iter()
            .filter(|s| {
                if self.map_only_fav && !self.fav_scenes.contains(&s.key) {
                    return false;
                }
                if !self.map_show_hidden && s.hidden {
                    return false;
                }
                q.is_empty()
                    || s.label.to_lowercase().contains(&q)
                    || s.key.to_lowercase().contains(&q)
                    || s.region.to_lowercase().contains(&q)
            })
            .collect();

        filtered.sort_by(|a, b| {
            let fa = self.fav_scenes.contains(&a.key);
            let fb = self.fav_scenes.contains(&b.key);
            fb.cmp(&fa).then_with(|| a.label.cmp(&b.label))
        });

        if filtered.is_empty() {
            ui.weak("暂无匹配的场景记录（首次进游戏后会自动解析官方 config.xml）。");
            return;
        }
        for scene in filtered.iter().take(120) {
            let is_fav = self.fav_scenes.contains(&scene.key);
            ui.horizontal(|ui| {
                if ui.button(if is_fav { "★" } else { "☆" }).clicked() {
                    if is_fav {
                        self.fav_scenes.remove(&scene.key);
                    } else {
                        self.fav_scenes.insert(scene.key.clone());
                    }
                    tap::save_favorite_scenes(&self.fav_scenes);
                }
                if ui.button("传送").clicked() {
                    tap::queue_scene_teleport(scene.key.clone());
                    self.status = format!("已派发地图传送：{} ({})", scene.label, scene.key);
                }
                let tag = if scene.hidden { " [隐藏]" } else { "" };
                ui.label(format!("{} ({}){tag}", scene.label, scene.key));
            });
        }
    }

    pub fn show_activities(&mut self, ui: &mut egui::Ui) {
        if !self.fav_acts_loaded {
            self.fav_acts = tap::load_favorite_activities();
            self.fav_acts_loaded = true;
        }
        let ready = tap::is_panel_helper_ready();
        let all_acts = tap::list_known_activities();

        ui.horizontal_wrapped(|ui| {
            ui.label("搜索活动：");
            ui.add(
                egui::TextEdit::singleline(&mut self.act_search)
                    .desired_width(140.0)
                    .hint_text("活动名 / 面板类"),
            );
            ui.checkbox(&mut self.act_only_fav, "仅收藏");
            ui.weak(format!("共 {} 项", all_acts.len()));
        });
        ui.horizontal_wrapped(|ui| {
            ui.weak("年份：");
            for (yr, label) in [
                (0u16, "全部"),
                (2026, "2026"),
                (2025, "2025"),
                (2024, "2024"),
                (2023, "2023"),
                (2022, "2022及更早"),
            ] {
                if ui.selectable_label(self.act_year_filter == yr, label).clicked() {
                    self.act_year_filter = yr;
                }
            }
        });
        if !ready {
            ui.colored_label(
                egui::Color32::YELLOW,
                "提示：登录进入游戏后，全活动直达接口将自动就绪。",
            );
        }
        ui.separator();

        let q = self.act_search.trim().to_lowercase();
        let mut filtered: Vec<_> = all_acts
            .into_iter()
            .filter(|a| {
                let fk = tap::activity_fav_key(&a.file, &a.cls);
                if self.act_only_fav && !self.fav_acts.contains(&fk) {
                    return false;
                }
                if self.act_year_filter != 0 {
                    let y = if a.year != 0 {
                        a.year
                    } else {
                        tap::extract_activity_year(&a.file, &a.cls, &a.date_range)
                    };
                    if self.act_year_filter == 2022 {
                        if y == 0 || y > 2022 {
                            return false;
                        }
                    } else if y != self.act_year_filter {
                        return false;
                    }
                }
                q.is_empty()
                    || a.title.to_lowercase().contains(&q)
                    || a.cls.to_lowercase().contains(&q)
                    || a.file.to_lowercase().contains(&q)
                    || a.scene.to_lowercase().contains(&q)
            })
            .collect();

        filtered.sort_by(|a, b| {
            let fa = self.fav_acts.contains(&tap::activity_fav_key(&a.file, &a.cls));
            let fb = self.fav_acts.contains(&tap::activity_fav_key(&b.file, &b.cls));
            fb.cmp(&fa)
                .then_with(|| b.year.cmp(&a.year))
                .then_with(|| a.title.cmp(&b.title))
        });

        if filtered.is_empty() {
            ui.weak("暂无匹配的活动入口（进游戏后会自动解析官方活动配置）。");
            return;
        }
        for act in filtered.iter().take(120) {
            let fk = tap::activity_fav_key(&act.file, &act.cls);
            let is_fav = self.fav_acts.contains(&fk);
            ui.horizontal(|ui| {
                if ui.button(if is_fav { "★" } else { "☆" }).clicked() {
                    if is_fav {
                        self.fav_acts.remove(&fk);
                    } else {
                        self.fav_acts.insert(fk);
                    }
                    tap::save_favorite_activities(&self.fav_acts);
                }
                if ui.button("打开").clicked() {
                    tap::queue_open_activity(
                        act.file.clone(),
                        act.cls.clone(),
                        act.show_panel_data.clone(),
                    );
                    self.status = format!("已请求打开活动：{}", act.title);
                }
                let yr_str = if act.year != 0 {
                    format!("[{}] ", act.year)
                } else {
                    String::new()
                };
                ui.label(format!("{yr_str}{}", act.title));
            });
        }
    }
}
