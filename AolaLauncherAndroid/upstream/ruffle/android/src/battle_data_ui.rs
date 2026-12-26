//! Battle Data (with official stat-stage multiplier toggle) & Crit Statistics UI for Android.

use ruffle_core::aola_packet_tap as tap;
use serde_json::Value;

pub struct BattleDataUi {
    pub apply_stat_stages: bool,
    last_snapshot_ver: u64,
    cached_snapshot: Value,
}

impl Default for BattleDataUi {
    fn default() -> Self {
        Self {
            apply_stat_stages: true,
            last_snapshot_ver: 0,
            cached_snapshot: Value::Null,
        }
    }
}

/// Official Aola Star stat-stage multiplier:
/// - Atk / SpA / Def / SpD: positive `(4 + n) / 4`, negative `4 / (4 - n)`
/// - Speed: positive `(3 + n) / 3`, negative `3 / (3 - n)`
fn stage_multiplier(stage: i64, is_speed: bool) -> f64 {
    let base = if is_speed { 3.0 } else { 4.0 };
    let n = stage.clamp(-6, 6) as f64;
    if n >= 0.0 {
        (base + n) / base
    } else {
        base / (base - n)
    }
}

fn read_i64(obj: &Value, keys: &[&str]) -> i64 {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(n) = v.as_i64() {
                return n;
            }
            if let Some(f) = v.as_f64() {
                return f.round() as i64;
            }
            if let Some(s) = v.as_str()
                && let Ok(n) = s.trim().parse::<i64>()
            {
                return n;
            }
        }
    }
    0
}

fn read_str(obj: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(|v| v.as_str())
            && !s.trim().is_empty()
        {
            return s.trim().to_string();
        }
    }
    String::new()
}

impl BattleDataUi {
    pub fn show_battle_data(&mut self, ui: &mut egui::Ui) {
        tap::mark_battle_snapshot_consumer_active();
        if let Some((ver, val)) = tap::battle_snapshot_if_changed(self.last_snapshot_ver) {
            self.last_snapshot_ver = ver;
            self.cached_snapshot = val;
        }

        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.apply_stat_stages, "叠加属性等级修正");
            ui.weak("(攻/防/特攻/特防 ±25% | 速度 ±1/3)");
        });
        ui.separator();

        let Some(groups) = self.cached_snapshot.as_array() else {
            ui.weak("当前未在战斗中，进入战斗后自动采集实时对战数据。");
            return;
        };
        if groups.is_empty() {
            ui.weak("等待战斗快照数据…");
            return;
        }

        for (g_idx, group) in groups.iter().enumerate() {
                let side_label = read_str(group, &["side", "name", "label"]);
                let header = if side_label.is_empty() {
                    if g_idx == 0 { "我方单位".to_string() } else { "敌方单位".to_string() }
                } else {
                    side_label
                };
                ui.strong(header);

                let units = group
                    .get("units")
                    .or_else(|| group.get("pets"))
                    .and_then(|v| v.as_array())
                    .map(|v| v.as_slice())
                    .unwrap_or(&[]);

                for unit in units {
                    let name = {
                        let n = read_str(unit, &["name", "nick", "petName"]);
                        if n.is_empty() { "未知亚比".to_string() } else { n }
                    };
                    let hp = read_i64(unit, &["hp", "curHp"]);
                    let max_hp = read_i64(unit, &["maxHp", "hpMax"]).max(1);
                    let hp_pct = (hp as f64 / max_hp as f64 * 100.0).clamp(0.0, 100.0);

                    let atk = read_i64(unit, &["atk", "attack", "a"]);
                    let spa = read_i64(unit, &["spa", "spAtk", "sa"]);
                    let def = read_i64(unit, &["def", "defense", "d"]);
                    let spd_def = read_i64(unit, &["spd", "spDef", "sd"]);
                    let speed = read_i64(unit, &["speed", "spe", "s"]);

                    let st_atk = read_i64(unit, &["atkStage", "aStage", "stAtk"]);
                    let st_spa = read_i64(unit, &["spaStage", "saStage", "stSpa"]);
                    let st_def = read_i64(unit, &["defStage", "dStage", "stDef"]);
                    let st_spd = read_i64(unit, &["spdStage", "sdStage", "stSpd"]);
                    let st_spe = read_i64(unit, &["speedStage", "speStage", "stSpe"]);

                    let eff = |base: i64, st: i64, is_spe: bool| -> i64 {
                        if self.apply_stat_stages && base > 0 {
                            (base as f64 * stage_multiplier(st, is_spe)).round() as i64
                        } else {
                            base
                        }
                    };

                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgba_unmultiplied(28, 38, 58, 180))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(&name);
                                ui.colored_label(
                                    egui::Color32::from_rgb(122, 224, 166),
                                    format!("HP {hp}/{max_hp} ({hp_pct:.1}%)"),
                                );
                            });
                            if atk > 0 || spa > 0 || def > 0 || speed > 0 {
                                ui.label(format!(
                                    "攻:{}({:+})  特攻:{}({:+})  防:{}({:+})  特防:{}({:+})  速:{}({:+})",
                                    eff(atk, st_atk, false), st_atk,
                                    eff(spa, st_spa, false), st_spa,
                                    eff(def, st_def, false), st_def,
                                    eff(spd_def, st_spd, false), st_spd,
                                    eff(speed, st_spe, true), st_spe,
                                ));
                            } else if st_atk != 0 || st_spa != 0 || st_def != 0 || st_spd != 0 || st_spe != 0 {
                                ui.label(format!(
                                    "属性等级：攻{:+} 特攻{:+} 防{:+} 特防{:+} 速{:+}",
                                    st_atk, st_spa, st_def, st_spd, st_spe
                                ));
                            }
                        });
                    ui.add_space(4.0);
                }
            }
    }

    pub fn show_crit_stats(&mut self, ui: &mut egui::Ui) {
        let mut enabled = tap::crit_stats_is_enabled();
        let snap = tap::crit_stats_snapshot();
        let mut cross_battle = snap.cross_battle;

        ui.horizontal_wrapped(|ui| {
            if ui.checkbox(&mut enabled, "开启暴击统计（关闭时零开销）").changed() {
                tap::crit_stats_set_enabled(enabled);
            }
            if ui.checkbox(&mut cross_battle, "跨战斗累计").changed() {
                tap::crit_stats_set_cross_battle(cross_battle);
            }
            if ui.button("清空统计").clicked() {
                tap::crit_stats_reset();
            }
        });
        ui.separator();

        if !enabled && snap.total.hits == 0 {
            ui.weak("暴击统计已关闭。勾选「开启暴击统计」后将在战斗中自动记录多段攻击命中与暴击率。");
            return;
        }

        let (ci_lo, ci_hi) = snap.total.wilson_95_ci();
        ui.strong(format!(
            "总计：暴击 {} / 命中 {}  |  理论暴击率 {:.2}%（95% 区间 {:.1}%~{:.1}%）",
            snap.total.crits,
            snap.total.hits,
            snap.total.crit_rate() * 100.0,
            ci_lo * 100.0,
            ci_hi * 100.0
        ));

        if !snap.last_turn_skills.is_empty() {
            ui.add_space(4.0);
            ui.colored_label(
                egui::Color32::from_rgb(255, 214, 102),
                format!("上回合（第 {} 回合）技能统计：", snap.last_turn_number),
            );
            for (skill, c) in &snap.last_turn_skills {
                ui.label(format!(
                    "  • {skill}：暴击 {} / 命中 {}（{:.1}%）",
                    c.crits,
                    c.hits,
                    c.crit_rate() * 100.0
                ));
            }
        }

        ui.add_space(4.0);
        if !snap.by_skill.is_empty() {
            ui.strong("按技能汇总：");
            for (skill, c) in &snap.by_skill {
                ui.label(format!(
                    "  • {skill}：暴击 {} / 命中 {}（{:.2}%）",
                    c.crits,
                    c.hits,
                    c.crit_rate() * 100.0
                ));
            }
        }
        if !snap.by_target.is_empty() {
            ui.add_space(4.0);
            ui.strong("按目标汇总：");
            for (target, c) in &snap.by_target {
                ui.label(format!(
                    "  • {target}：暴击 {} / 命中 {}（{:.2}%）",
                    c.crits,
                    c.hits,
                    c.crit_rate() * 100.0
                ));
            }
        }
    }
}
