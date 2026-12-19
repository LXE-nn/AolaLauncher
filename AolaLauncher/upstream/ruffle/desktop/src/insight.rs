use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const STAT_KEYS: [&str; 5] = [
    "attack",
    "specialAttack",
    "defence",
    "specialDefence",
    "speed",
];

/// Stateful tracker for a single battle session.
///
/// Tracks unit identities across snapshots (preferring verifiable instance IDs,
/// falling back to `(group, slot, raceId, spawnBatch)`), preserves opening
/// 5-stat baselines when later snapshots omit them, and tags each field's
/// provenance (`实时值` / `开场基准` / `暂无数据`).
#[derive(Default)]
pub struct BattleTracker {
    snapshot_seq: u32,
    /// Active `(group, slot) -> (race_id_key, unit_key)` from the previous snapshot.
    active_slots: HashMap<(usize, usize), (String, String)>,
    /// Next spawn batch counter per `(group, slot, race_id_key)`.
    batch_counter: HashMap<(usize, usize, String), u32>,
    /// Opening 5-stat baseline cached per `unit_key`.
    opening_base: HashMap<String, HashMap<&'static str, Value>>,
}

impl BattleTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.snapshot_seq = 0;
        self.active_slots.clear();
        self.batch_counter.clear();
        self.opening_base.clear();
    }

    pub fn ingest(&mut self, groups: &Value) -> Result<Value, String> {
        let raw_cards = snapshot(groups)?;
        let Some(items) = raw_cards.as_array() else {
            return Ok(raw_cards);
        };
        self.snapshot_seq += 1;
        let is_opening = self.snapshot_seq == 1;

        let mut next_active: HashMap<(usize, usize), (String, String)> = HashMap::new();
        let mut seen_keys: HashSet<String> = HashSet::new();
        let mut enriched = Vec::with_capacity(items.len());

        for card in items {
            let group = card["group"].as_u64().unwrap_or(0) as usize;
            let slot = card["slot"].as_u64().unwrap_or(0) as usize;
            let race_key = card["raceId"]
                .as_number()
                .map(ToString::to_string)
                .unwrap_or_else(|| "unknown".to_string());

            let (unit_key, identity_source) = if let Some(inst) = card["instanceId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| card["instanceId"].as_number().map(ToString::to_string))
            {
                (format!("inst:{inst}"), "实例标识")
            } else {
                let prev = self.active_slots.get(&(group, slot));
                let key = match prev {
                    Some((prev_race, prev_key)) if prev_race == &race_key => prev_key.clone(),
                    _ => {
                        let counter = self
                            .batch_counter
                            .entry((group, slot, race_key.clone()))
                            .or_insert(0);
                        *counter += 1;
                        format!("g{group}:s{slot}:r{race_key}:b{}", *counter)
                    }
                };
                let src = if race_key == "unknown" {
                    "待确认"
                } else {
                    "阵营+站位+批次"
                };
                (key, src)
            };

            // Disambiguate if a malformed snapshot somehow yields a duplicate key.
            let final_key = if seen_keys.insert(unit_key.clone()) {
                unit_key
            } else {
                let disambig = format!("{unit_key}#{}", enriched.len());
                seen_keys.insert(disambig.clone());
                disambig
            };

            next_active.insert((group, slot), (race_key, final_key.clone()));

            let baseline = self.opening_base.entry(final_key.clone()).or_default();
            let mut base_out = serde_json::Map::new();
            let mut base_sources = serde_json::Map::new();

            for stat in STAT_KEYS {
                let current_val = &card["base"][stat];
                if current_val.is_number() {
                    let cur_num = current_val.as_f64().unwrap_or(0.0);
                    let saved_high = baseline
                        .get(stat)
                        .and_then(|s| s.as_f64().map(|n| (s, n)))
                        .filter(|(_, n)| *n >= 2000.0 && cur_num > 0.0 && cur_num <= 400.0);
                    if let Some((saved, _)) = saved_high {
                        // Guard against Lv.1 placeholder stat overwrites on high-stat BOSS units.
                        base_out.insert(stat.to_string(), saved.clone());
                        base_sources
                            .insert(stat.to_string(), Value::String("开场基准".to_string()));
                    } else {
                        baseline.entry(stat).or_insert_with(|| current_val.clone());
                        base_out.insert(stat.to_string(), current_val.clone());
                        base_sources.insert(
                            stat.to_string(),
                            Value::String(if is_opening { "开场基准" } else { "实时值" }.to_string()),
                        );
                    }
                } else if let Some(saved) = baseline.get(stat) {
                    base_out.insert(stat.to_string(), saved.clone());
                    base_sources
                        .insert(stat.to_string(), Value::String("开场基准".to_string()));
                } else {
                    base_out.insert(stat.to_string(), Value::Null);
                    base_sources
                        .insert(stat.to_string(), Value::String("暂无数据".to_string()));
                }
            }

            let hp_source = if card["hp"].is_number() || card["maxHp"].is_number() {
                "实时值"
            } else {
                "暂无数据"
            };
            let is_extra_unit = card["isExtraUnit"].as_bool().unwrap_or(false);

            let mut obj = card.clone();
            if let Some(map) = obj.as_object_mut() {
                map.insert("unitKey".into(), Value::String(final_key));
                map.insert("identitySource".into(), Value::String(identity_source.into()));
                map.insert("hpSource".into(), Value::String(hp_source.into()));
                map.insert("isExtraUnit".into(), Value::Bool(is_extra_unit));
                map.insert("snapshotSeq".into(), Value::from(self.snapshot_seq));
                map.insert("base".into(), Value::Object(base_out));
                map.insert("baseSources".into(), Value::Object(base_sources));
            }
            enriched.push(obj);
        }

        self.active_slots = next_active;
        Ok(Value::Array(enriched))
    }
}

/// Each snapshot replaces all previous slots. A race ID is not an instance ID.
pub fn snapshot(groups: &Value) -> Result<Value, String> {
    let groups = groups.as_array().ok_or("对手数据应为数组")?;
    let mut cards = Vec::new();
    for (group_index, group) in groups.iter().enumerate() {
        let pets = group["myPets"]
            .as_array()
            .ok_or_else(|| format!("分组 {group_index} 缺少 myPets 数组"))?;
        for (slot, pet) in pets.iter().enumerate() {
            if pet.is_null() {
                continue;
            }
            if !pet.is_object() {
                return Err(format!("分组 {group_index} 位置 {slot} 的单位格式错误"));
            }
            let base = &pet["maxBaseAbility"];
            let curr = &pet["currAbility"];
            let attr_levels = &pet["attrLevels"];
            let instance_id = pet
                .get("instanceId")
                .or_else(|| pet.get("uid"))
                .or_else(|| pet.get("petUid"))
                .or_else(|| pet.get("onlyId"))
                .cloned()
                .unwrap_or(Value::Null);
            let side = pet
                .get("side")
                .or_else(|| group.get("side"))
                .cloned()
                .unwrap_or_else(|| {
                    Value::String(if group_index == 0 { "我方" } else { "敌方" }.to_string())
                });
            let is_extra = pet
                .get("isSummon")
                .or_else(|| pet.get("isExtra"))
                .or_else(|| pet.get("isSoul"))
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    // Only infer extra unit from slot/group when explicit `side` metadata isn't present.
                    pet.get("side").is_none()
                        && group.get("side").is_none()
                        && (slot > 0 || group_index >= 2)
                });
            cards.push(json!({
                "group": group_index,
                "slot": slot,
                "side": side,
                "slotId": pet.get("slotId").cloned().unwrap_or_else(|| group.get("slotId").cloned().unwrap_or(Value::Null)),
                "locaId": pet.get("locaId").cloned().unwrap_or_else(|| group.get("locaId").cloned().unwrap_or(Value::Null)),
                "inBattle": pet.get("inBattle").cloned().unwrap_or(Value::Bool(true)),
                "bagIndex": pet.get("bagIndex").cloned().unwrap_or(Value::from(0)),
                "pmmId": pet.get("pmmId").cloned().unwrap_or_else(|| group.get("pmmId").cloned().unwrap_or(Value::Null)),
                "raceId": pet["raceId"],
                "instanceId": instance_id,
                "isExtraUnit": is_extra,
                "name": pet["name"],
                "hp": pet["curHp"],
                "maxHp": pet["maxHp"],
                "character": pet.get("character").cloned().unwrap_or(Value::Null),
                "gqSoul": pet.get("gqSoul").cloned().unwrap_or(Value::Null),
                "skills": pet.get("skills").cloned().unwrap_or(Value::Null),
                "base": {
                    "attack": base["attack"],
                    "specialAttack": base["specialAttack"],
                    "defence": base["defence"],
                    "specialDefence": base["specialDefence"],
                    "speed": base["speed"]
                },
                "curr": {
                    "attack": curr["attack"],
                    "specialAttack": curr["specialAttack"],
                    "defence": curr["defence"],
                    "specialDefence": curr["specialDefence"],
                    "speed": curr["speed"]
                },
                "attrLevels": {
                    "attack": attr_levels["attack"],
                    "specialAttack": attr_levels["specialAttack"],
                    "defence": attr_levels["defence"],
                    "specialDefence": attr_levels["specialDefence"],
                    "speed": attr_levels["speed"]
                }
            }));
        }
    }
    Ok(Value::Array(cards))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summons_keep_independent_hp_and_base_stats() {
        let mut groups = json!([
            {"myPets":[{"raceId":124891,"curHp":100}]},
            {"myPets":[{"raceId":42,"curHp":90,"maxBaseAbility":{"speed":0}}]},
            {"myPets":[{"raceId":42,"curHp":80}]}
        ]);
        groups[2]["myPets"][0]["curHp"] = json!(55);
        let cards = snapshot(&groups).unwrap();
        assert_eq!(cards.as_array().unwrap().len(), 3);
        assert_eq!(cards[1]["hp"], 90);
        assert_eq!(cards[2]["hp"], 55);
        assert_eq!(cards[1]["base"]["speed"], 0);
        assert!(cards[2]["base"]["speed"].is_null());
        assert!(snapshot(&json!([])).unwrap().as_array().unwrap().is_empty());
    }

    #[test]
    fn tracker_handles_same_species_swaps_soul_summons_exit_reentry_and_baseline() {
        let mut tracker = BattleTracker::new();

        // Turn 1: Opening snapshot with 5-stat baseline and a numeric 0 speed.
        let t1 = tracker
            .ingest(&json!([
                {"myPets":[{"raceId":5992,"name":"祈","curHp":60000,"maxHp":60000,"maxBaseAbility":{"attack":1000,"specialAttack":2500,"defence":1200,"specialDefence":1300,"speed":0}}]},
                {"myPets":[{"raceId":5992,"name":"敌方祈","curHp":50000,"maxHp":50000,"maxBaseAbility":{"attack":900}}]}
            ]))
            .unwrap();
        assert_eq!(t1[0]["base"]["speed"], 0);
        assert_eq!(t1[0]["baseSources"]["speed"], "开场基准");
        assert_eq!(t1[1]["baseSources"]["speed"], "暂无数据");
        assert_ne!(t1[0]["unitKey"], t1[1]["unitKey"]);

        // Turn 2: Soul pulls 2 simultaneous extra units + opening baseline carries forward when omitted.
        let t2 = tracker
            .ingest(&json!([
                {"myPets":[
                    {"raceId":5992,"name":"祈","curHp":48000,"maxHp":60000},
                    {"raceId":9001,"name":"灵魂召唤A","curHp":10000,"maxHp":10000},
                    {"raceId":9001,"name":"灵魂召唤B","curHp":8000,"maxHp":10000}
                ]},
                {"myPets":[{"raceId":5992,"name":"敌方祈","curHp":42000,"maxHp":50000}]}
            ]))
            .unwrap();
        assert_eq!(t2.as_array().unwrap().len(), 4);
        assert_eq!(t2[0]["unitKey"], t1[0]["unitKey"]);
        assert_eq!(t2[0]["base"]["specialAttack"], 2500);
        assert_eq!(t2[0]["baseSources"]["specialAttack"], "开场基准");
        assert_eq!(t2[1]["isExtraUnit"], true);
        assert_eq!(t2[2]["isExtraUnit"], true);
        assert_ne!(t2[1]["unitKey"], t2[2]["unitKey"]);

        // Turn 3: Unit exits slot 1, then re-enters on Turn 4 -> gets a new batch key.
        let _t3 = tracker
            .ingest(&json!([
                {"myPets":[{"raceId":5992,"name":"祈","curHp":45000,"maxHp":60000}, null]},
                {"myPets":[{"raceId":5992,"name":"敌方祈","curHp":40000,"maxHp":50000}]}
            ]))
            .unwrap();
        let t4 = tracker
            .ingest(&json!([
                {"myPets":[
                    {"raceId":5992,"name":"祈","curHp":45000,"maxHp":60000},
                    {"raceId":9001,"name":"灵魂召唤A(再登场)","curHp":10000,"maxHp":10000}
                ]},
                {"myPets":[{"raceId":5992,"name":"敌方祈","curHp":40000,"maxHp":50000}]}
            ]))
            .unwrap();
        assert_ne!(t4[1]["unitKey"], t2[1]["unitKey"]);

        // Reset clears all state for next battle.
        tracker.reset();
        let next = tracker
            .ingest(&json!([
                {"myPets":[{"raceId":5992,"name":"祈","curHp":60000,"maxHp":60000}]}
            ]))
            .unwrap();
        assert!(next[0]["base"]["specialAttack"].is_null());
        assert_eq!(next[0]["baseSources"]["specialAttack"], "暂无数据");
    }
}
