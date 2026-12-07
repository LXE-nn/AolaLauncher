use super::function::FunctionArgs;
use super::method::{Method, MethodKind};
use super::property::Property;
use super::object::ScriptObject;
use super::{Activation, ArrayObject, ArrayStorage, Multiname, Object, TObject, Value};
use crate::aola_packet_tap::{self, Direction};
use crate::context::UpdateContext;
use crate::string::AvmString;
use ruffle_wstr::WStr;
use serde_json::{Map, Value as JsonValue, json};
use std::time::{Duration, Instant};

fn match_method<'gc>(
    method: Method<'gc>,
    receiver: Value<'gc>,
    expected_class: &[u8],
    expected_method: &[u8],
) -> Option<Object<'gc>> {
    if !matches!(method.method_kind(), MethodKind::Bytecode { .. }) {
        return None;
    }
    let obj = receiver.as_object()?;
    let cls_name = obj.instance_class().name().local_name();
    if cls_name != WStr::from_units(expected_class) {
        return None;
    }
    let vtable = obj.vtable();
    let expected_w = WStr::from_units(expected_method);
    let matched = vtable.resolved_traits().iter().any(|(name, _, prop)| {
        matches!(*prop, Property::Method { disp_id } if name == expected_w && vtable.get_method(disp_id) == Some(method))
    });
    if matched { Some(obj) } else { None }
}

thread_local! {
    static LEGACY_ACTION_ID: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static BAG_VISUAL: std::cell::Cell<BagVisual> = const { std::cell::Cell::new(BagVisual::None) };
}

pub(crate) struct LegacyActionScope(u32);

impl Drop for LegacyActionScope {
    fn drop(&mut self) {
        LEGACY_ACTION_ID.set(self.0);
    }
}

fn is_visual_method<'gc>(
    method: Method<'gc>,
    receiver: Value<'gc>,
    package: &[u8],
    class: &[u8],
    name: &[u8],
) -> bool {
    match_method(method, receiver, class, name).is_some_and(|obj| {
        obj.instance_class().name().namespace().as_uri_opt()
            .is_some_and(|uri| uri == WStr::from_units(package))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BagVisual {
    None,
    Portrait,
    TeamIcon,
}

pub(crate) struct VisualMethodScope {
    _legacy: Option<LegacyActionScope>,
    old_bag: Option<BagVisual>,
}

impl Drop for VisualMethodScope {
    fn drop(&mut self) {
        if let Some(previous) = self.old_bag {
            BAG_VISUAL.set(previous);
        }
    }
}

fn visual_pet_id(value: Value<'_>) -> Option<u32> {
    match value {
        Value::Integer(n) if n > 0 => Some(n as u32),
        Value::Number(n) if n >= 1.0 && n <= f64::from(i32::MAX) && n.fract() == 0.0 => Some(n as u32),
        _ => None,
    }
}

fn modded_id(args: FunctionArgs<'_, '_>, index: usize) -> Option<(u32, i32)> {
    use crate::aola_h5_pet as visuals;
    if index >= args.len() {
        return None;
    }
    let source = visual_pet_id(args.get_at(index))?;
    let target = visuals::resolve_pet_mod(&source.to_string()).parse::<i32>().ok()?;
    (target > 0 && target as u32 != source).then_some((source, target))
}

fn is_bag_bitmap_type<'gc>(method: Method<'gc>, receiver: Value<'gc>) -> bool {
    let Some(object) = receiver.as_object() else { return false; };
    let Some(class) = object.as_class_object() else { return false; };
    let class_name = class.inner_class_definition().name();
    if class_name.local_name() != WStr::from_units(b"PetIconContainer")
        || !class_name.namespace().as_uri_opt().is_some_and(|name| name == WStr::from_units(b"mmo.interfaces.pet.peticon"))
    {
        return false;
    }
    let vtable = object.vtable();
    vtable.resolved_traits().iter().any(|(name, _, member)| {
        name == WStr::from_units(b"isBitMapType")
            && matches!(*member, Property::Method { disp_id } if vtable.get_method(disp_id) == Some(method))
    })
}

pub(crate) fn visual_method_context<'gc>(
    method: Method<'gc>,
    receiver: Value<'gc>,
    args: FunctionArgs<'_, 'gc>,
) -> (Option<(usize, Value<'gc>)>, VisualMethodScope) {
    use crate::aola_h5_pet as visuals;
    let mut scope = VisualMethodScope { _legacy: None, old_bag: None };
    if !visuals::is_mod_enabled() || !matches!(method.method_kind(), MethodKind::Bytecode { .. }) {
        return (None, scope);
    }

    if args.len() == 0 {
        let caller = if is_visual_method(
            method, receiver, b"mmo.petpackage.panel.inclusion", b"PetBigIconDetail", b"afterOtherOperate",
        ) {
            BagVisual::Portrait
        } else if is_visual_method(
            method, receiver, b"mmo.petpackage.panel.inclusion.petlist", b"PetSingleIconDetail", b"loadYabiFightHead",
        ) {
            BagVisual::TeamIcon
        } else {
            BagVisual::None
        };
        if caller != BagVisual::None {
            scope.old_bag = Some(BAG_VISUAL.replace(caller));
        }
        return (None, scope);
    }

    let bag = BAG_VISUAL.get();
    let index = if bag == BagVisual::Portrait
        && (is_visual_method(method, receiver, b"mmo.play.activity.peticon", b"PetIconHandler", b"setIcon")
            || is_bag_bitmap_type(method, receiver))
    {
        Some(0)
    } else if bag == BagVisual::TeamIcon
        && is_visual_method(method, receiver, b"mmo.play.actthings.helper", b"ActPetLoader", b"setPetViewWithCallback")
    {
        Some(1)
    } else {
        None
    };
    if let Some(index) = index
        && let Some((source, target)) = modded_id(args, index)
    {
        tracing::info!(target: "aola_appearance", source, target, "selected backpack visual asset");
        return (Some((index, Value::Integer(target))), scope);
    }

    if args.len() != 1 {
        return (None, scope);
    }
    if is_visual_method(method, receiver, b"mmo.petfightnew.common.handler", b"PetHeadIconHandler", b"setIcon") {
        if let Some((source, target)) = modded_id(args, 0) {
            tracing::info!(target: "aola_appearance", source, target, "selected battle head icon");
            return (Some((0, Value::Integer(target))), scope);
        }
    } else if is_visual_method(method, receiver, b"mmo.petfightnew.common", b"MCPetContainer", b"getMovieStrategy") {
        if let Some((source, target)) = modded_id(args, 0)
            && visuals::has_legacy_movie(target as u32)
        {
            tracing::info!(target: "aola_appearance", source, target, "selecting native vector action movie");
            scope._legacy = Some(LegacyActionScope(LEGACY_ACTION_ID.replace(target as u32)));
            return (Some((0, Value::Integer(target))), scope);
        }
    } else if is_visual_method(method, receiver, b"mmo.petfightnew.common.pet", b"PetAssetsLoader", b"getResPath")
        && let Some(id) = visual_pet_id(args.get_at(0))
        && visuals::active_legacy_mod_target(id)
    {
        scope._legacy = Some(LegacyActionScope(LEGACY_ACTION_ID.replace(id)));
    }
    (None, scope)
}

pub(crate) fn legacy_movie_strategy_type<'gc>(
    method: Method<'gc>,
    domain: super::Domain<'gc>,
    receiver: Value<'gc>,
    args: FunctionArgs<'_, 'gc>,
    activation: &mut Activation<'_, 'gc>,
) -> Option<Value<'gc>> {
    use super::{Namespace, QName, api_version::ApiVersion};
    let id = LEGACY_ACTION_ID.get();
    if id == 0 || args.len() != 1 || visual_pet_id(args.get_at(0)) != Some(id)
        || !is_visual_method(method, receiver, b"mmo.petfightnew.common", b"FightData", b"getPetMovieStrategyType")
    {
        return None;
    }
    let package = AvmString::new_utf8(activation.gc(), "mmo.play.petfight.common");
    let name = AvmString::new_utf8(activation.gc(), "PetMovieStrategyType");
    let namespace = Namespace::package(package, ApiVersion::AllVersions, activation.strings());
    let class = domain.get_defined_value(activation, QName::new(namespace, name)).ok()?.as_object()?;
    let kind = get_prop(class, "VECTORGRAPH", activation).filter(|value| matches!(value, Value::Integer(_) | Value::Number(_)))?;
    tracing::info!(target: "aola_appearance", id, "selected native vector strategy");
    Some(kind)
}

fn get_prop<'gc>(
    obj: Object<'gc>,
    name: &'static str,
    activation: &mut Activation<'_, 'gc>,
) -> Option<Value<'gc>> {
    let avm_name = AvmString::new_utf8(activation.gc(), name);
    let multiname = Multiname::new(activation.avm2().find_public_namespace(), avm_name);
    Value::from(obj).get_property(&multiname, activation).ok()
}

fn val_to_i64<'gc>(val: Value<'gc>) -> Option<i64> {
    match val {
        Value::Integer(i) => Some(i64::from(i)),
        Value::Number(n) if n.is_finite() => Some(n as i64),
        _ => None,
    }
}

fn val_to_string<'gc>(val: Value<'gc>) -> Option<String> {
    match val {
        Value::String(s) => Some(s.to_utf8_lossy().into_owned()),
        _ => None,
    }
}

fn avm2_to_json<'gc>(
    val: Value<'gc>,
    activation: &mut Activation<'_, 'gc>,
    depth: u8,
) -> JsonValue {
    if depth == 0 {
        return JsonValue::String("...".to_string());
    }
    match val {
        Value::Undefined | Value::Null => JsonValue::Null,
        Value::Bool(b) => JsonValue::Bool(b),
        Value::Integer(i) => JsonValue::from(i),
        Value::Number(n) => {
            if n.is_finite() {
                if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
                    JsonValue::from(n as i64)
                } else {
                    JsonValue::from(n)
                }
            } else {
                JsonValue::Null
            }
        }
        Value::String(s) => JsonValue::String(s.to_utf8_lossy().into_owned()),
        Value::Object(obj) => {
            if let Some(arr) = obj.as_array_storage() {
                let len = arr.length().min(64);
                let mut out = Vec::with_capacity(len);
                for i in 0..len {
                    let item = arr.get(i).unwrap_or(Value::Null);
                    out.push(avm2_to_json(item, activation, depth - 1));
                }
                return JsonValue::Array(out);
            }
            let mut map = Map::new();
            let mut idx = 0u32;
            let mut count = 0usize;
            while count < 48 {
                let Ok(next) = obj.get_next_enumerant(idx, activation) else {
                    break;
                };
                if next == 0 {
                    break;
                }
                idx = next;
                let Ok(name_val) = obj.get_enumerant_name(idx, activation) else {
                    break;
                };
                let key = match name_val {
                    Value::String(s) => s.to_utf8_lossy().into_owned(),
                    Value::Integer(i) => i.to_string(),
                    Value::Number(n) => n.to_string(),
                    _ => continue,
                };
                if let Ok(prop_val) = obj.get_enumerant_value(idx, activation) {
                    map.insert(key, avm2_to_json(prop_val, activation, depth - 1));
                    count += 1;
                }
            }
            JsonValue::Object(map)
        }
    }
}

fn json_to_avm2<'gc>(val: &JsonValue, activation: &mut Activation<'_, 'gc>) -> Value<'gc> {
    match val {
        JsonValue::Null => Value::Null,
        JsonValue::Bool(b) => Value::Bool(*b),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64()
                && let Ok(i32_v) = i32::try_from(i)
            {
                Value::Integer(i32_v)
            } else {
                Value::Number(n.as_f64().unwrap_or(0.0))
            }
        }
        JsonValue::String(s) => Value::String(AvmString::new_utf8(activation.gc(), s)),
        JsonValue::Array(items) => {
            let mut storage = ArrayStorage::new(items.len());
            for (idx, item) in items.iter().enumerate() {
                let avm_val = json_to_avm2(item, activation);
                storage.set(idx, avm_val);
            }
            ArrayObject::from_storage(activation.context, storage).into()
        }
        JsonValue::Object(map) => {
            let obj = ScriptObject::new_object(activation.context);
            for (k, v) in map {
                let avm_val = json_to_avm2(v, activation);
                let key = AvmString::new_utf8(activation.gc(), k);
                let mn = Multiname::new(activation.avm2().find_public_namespace(), key);
                let _ = Value::from(obj).set_property(&mn, avm_val, activation);
            }
            obj.into()
        }
    }
}

fn extract_pet_json<'gc>(
    pet: Object<'gc>,
    activation: &mut Activation<'_, 'gc>,
) -> JsonValue {
    let pet_id = get_prop(pet, "id", activation).and_then(val_to_i64);
    let race_id = get_prop(pet, "raceId", activation).and_then(val_to_i64);
    let name = get_prop(pet, "name", activation)
        .and_then(val_to_string)
        .unwrap_or_else(|| "未知亚比".to_string());
    let cur_hp = get_prop(pet, "curHp", activation).and_then(val_to_i64);
    let max_hp = get_prop(pet, "maxHp", activation).and_then(val_to_i64);
    let character = get_prop(pet, "character", activation).and_then(val_to_string);
    let gq_soul = get_prop(pet, "curGQSoulNum", activation).and_then(val_to_i64);

    let mut skills_out = Vec::new();
    if let Some(Value::Object(sk_arr)) = get_prop(pet, "skills", activation)
        && let Some(storage) = sk_arr.as_array_storage()
    {
        for i in 0..storage.length().min(8) {
            if let Some(Value::Object(sk)) = storage.get(i) {
                let sk_name = get_prop(sk, "name", activation)
                    .and_then(val_to_string)
                    .or_else(|| {
                        get_prop(sk, "id", activation)
                            .and_then(val_to_i64)
                            .map(|id| format!("技能#{id}"))
                    })
                    .unwrap_or_else(|| "未知技能".to_string());
                let cur_pp = get_prop(sk, "canUseTimes", activation)
                    .or_else(|| get_prop(sk, "pp", activation))
                    .or_else(|| get_prop(sk, "curPP", activation))
                    .and_then(val_to_i64);
                let max_pp = get_prop(sk, "maxUseTimes", activation)
                    .or_else(|| get_prop(sk, "maxPP", activation))
                    .and_then(val_to_i64);
                skills_out.push(json!({
                    "name": sk_name,
                    "pp": cur_pp,
                    "maxPp": max_pp,
                }));
            }
        }
    }

    let mut base = Map::new();
    if let Some(Value::Object(ba)) = get_prop(pet, "maxBaseAbility", activation) {
        for key in ["attack", "specialAttack", "defence", "specialDefence", "speed"] {
            if let Some(v) = get_prop(ba, key, activation).and_then(val_to_i64) {
                base.insert(key.to_string(), JsonValue::from(v));
            }
        }
    }

    json!({
        "instanceId": pet_id,
        "raceId": race_id,
        "name": name,
        "curHp": cur_hp,
        "maxHp": max_hp,
        "character": character,
        "gqSoul": gq_soul,
        "skills": skills_out,
        "maxBaseAbility": JsonValue::Object(base),
    })
}

fn collect_side_pets<'gc>(
    fight_data: Object<'gc>,
    prop_name: &'static str,
    side_label: &'static str,
    activation: &mut Activation<'_, 'gc>,
) -> Vec<JsonValue> {
    let mut pets_out = Vec::new();
    let Some(Value::Object(arr)) = get_prop(fight_data, prop_name, activation) else {
        return pets_out;
    };
    let Some(storage) = arr.as_array_storage() else {
        return pets_out;
    };
    for i in 0..storage.length().min(16) {
        let Some(Value::Object(pbi)) = storage.get(i) else {
            continue;
        };
        let slot_id = get_prop(pbi, "slotId", activation)
            .and_then(val_to_i64)
            .unwrap_or(i as i64) as i32;
        let loca_id = get_prop(pbi, "locaId", activation)
            .and_then(val_to_i64)
            .unwrap_or(slot_id as i64) as i32;
        let pmm_id = get_prop(pbi, "pmmId", activation).and_then(val_to_i64);
        let caller_master_id = get_prop(pbi, "callerMasterId", activation)
            .and_then(val_to_i64)
            .unwrap_or(0);
        let lingshou_slot = get_prop(pbi, "lingshouRealitySlotId", activation)
            .and_then(val_to_i64)
            .unwrap_or(-1);
        let maid_slot = get_prop(pbi, "maidservantMsterSlotId", activation)
            .and_then(val_to_i64)
            .unwrap_or(-1);
        let is_summon = caller_master_id != 0
            || lingshou_slot >= 0
            || maid_slot >= 0
            || (3..=8).contains(&loca_id)
            || loca_id == 12
            || loca_id == 13;

        if let Some(Value::Object(pet_arr)) = get_prop(pbi, "myPets", activation)
            && let Some(pet_storage) = pet_arr.as_array_storage()
        {
            // Collect ALL pets in this player's battle bag (index 0 = active on-field,
            // indices 1..N = reserve bag pets so the user can toggle full-team visibility).
            for pet_idx in 0..pet_storage.length().min(12) {
                if let Some(Value::Object(pet)) = pet_storage.get(pet_idx) {
                    let mut pjson = extract_pet_json(pet, activation);
                    if let Some(m) = pjson.as_object_mut() {
                        m.insert("side".into(), JsonValue::String(side_label.to_string()));
                        m.insert("inBattle".into(), JsonValue::Bool(pet_idx == 0));
                        m.insert("bagIndex".into(), json!(pet_idx));
                        m.insert("pmmId".into(), json!(pmm_id));
                        m.insert("slotId".into(), json!(slot_id));
                        m.insert("locaId".into(), json!(loca_id));
                    }
                    pets_out.push(pjson);
                }
            }
        }
    }
    pets_out
}

/// Called right before AVM2 bytecode method execution.
/// Always caches `SocketServerClient` for live online sending, and captures decoded
/// `sendXtMessage` (TX) / `onExtensionResponse` (RX) when capture is active.
pub(crate) fn on_method_enter<'gc>(
    method: Method<'gc>,
    receiver: Value<'gc>,
    args: FunctionArgs<'_, 'gc>,
    activation: &mut Activation<'_, 'gc>,
) {
    if !matches!(method.method_kind(), MethodKind::Bytecode { .. }) {
        return;
    }
    let Some(obj) = receiver.as_object() else {
        return;
    };
    let cls_name = obj.instance_class().name().local_name();

    if cls_name == WStr::from_units(b"SocketServerClient")
        && match_method(method, receiver, b"SocketServerClient", b"sendXtMessage").is_some()
    {
        activation.context.avm2.aola_socket_server = Some(obj);
        aola_packet_tap::set_online_socket_ready(true);
        if aola_packet_tap::is_capturing() {
            let slice = args.to_slice();
            if slice.len() >= 2 {
                let ext_id = val_to_i64(slice[0]).map(|v| v as i32);
                let cmd = val_to_string(slice[1]).unwrap_or_default();
                let param = slice
                    .get(2)
                    .map(|&v| avm2_to_json(v, activation, 5))
                    .unwrap_or(JsonValue::Null);
                aola_packet_tap::record_avm2_packet(Direction::Tx, cmd, ext_id, param);
            }
        }
        return;
    }

    if aola_packet_tap::is_capturing()
        && cls_name == WStr::from_units(b"SocketClient")
        && match_method(method, receiver, b"SocketClient", b"onExtensionResponse").is_some()
    {
        let slice = args.to_slice();
        if let Some(Value::Object(evt)) = slice.first().copied()
            && let Some(Value::Object(params)) = get_prop(evt, "params", activation)
            && let Some(data_obj) = get_prop(params, "dataObj", activation)
        {
            let cmd = if let Value::Object(d) = data_obj {
                get_prop(d, "_cmd", activation)
                    .and_then(val_to_string)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let payload = avm2_to_json(data_obj, activation, 5);
            aola_packet_tap::record_avm2_packet(Direction::Rx, cmd, None, payload);
        }
    }
}

/// Called right after AVM2 bytecode method returns `Ok`.
/// Tracks the authoritative `FightData` singleton lifecycle (no stray `PetBriefInfo` overwrites!).
pub(crate) fn on_method_exit<'gc>(
    method: Method<'gc>,
    receiver: Value<'gc>,
    activation: &mut Activation<'_, 'gc>,
) {
    if !matches!(method.method_kind(), MethodKind::Bytecode { .. }) {
        return;
    }
    let Some(obj) = receiver.as_object() else {
        return;
    };
    let local = obj.instance_class().name().local_name();
    if local == WStr::from_units(b"FightData") {
        if match_method(method, receiver, b"FightData", b"addPlayer").is_some() {
            activation.context.avm2.aola_fight_data = Some(obj);
        } else if match_method(method, receiver, b"FightData", b"clear").is_some()
            || match_method(method, receiver, b"FightData", b"dispose").is_some()
        {
            activation.context.avm2.aola_fight_data = None;
            aola_packet_tap::battle_clear();
        }
        return;
    }
}

/// Called once per frame on the AVM2 main thread after `run_all_phases_avm2`:
/// 1. Dispatches due online packets through the live `SocketServerClient.sendXtMessage`.
/// 2. Polls authoritative `FightData.instance` (`teammates` & `opponents`) every 200ms.
pub(crate) fn tick_frame<'gc>(context: &mut UpdateContext<'gc>) {
    // 1. Live online packet dispatch
    if let Some(ssc) = context.avm2.aola_socket_server {
        while let Some(item) = aola_packet_tap::take_due_online_send() {
            let mut activation = Activation::from_nothing(context);
            let cmd_str = AvmString::new_utf8(activation.gc(), &item.cmd);
            let param_val = json_to_avm2(&item.param, &mut activation);
            let args = [
                Value::Integer(item.id),
                Value::String(cmd_str),
                param_val,
            ];
            let mn = Multiname::new(
                activation.avm2().find_public_namespace(),
                AvmString::new_utf8(activation.gc(), "sendXtMessage"),
            );
            let _ = Value::from(ssc).call_property(
                &mn,
                FunctionArgs::from_slice(&args),
                &mut activation,
            );
        }
    }

    // 2. Authoritative live battle snapshot (throttled to every 200ms)
    let Some(fd) = context.avm2.aola_fight_data else {
        return;
    };
    thread_local! {
        static LAST_POLL: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    }
    let now = Instant::now();
    let should_poll = LAST_POLL.with(|c| {
        if c.get()
            .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(200))
        {
            c.set(Some(now));
            true
        } else {
            false
        }
    });
    if !should_poll {
        return;
    }

    let mut activation = Activation::from_nothing(context);
    let teammates = collect_side_pets(fd, "teammates", "我方", &mut activation);
    let opponents = collect_side_pets(fd, "opponents", "敌方", &mut activation);
    if teammates.is_empty() && opponents.is_empty() {
        return;
    }
    let groups = json!([
        { "side": "我方", "myPets": teammates },
        { "side": "敌方", "myPets": opponents },
    ]);
    aola_packet_tap::battle_set_snapshot(groups);
}
