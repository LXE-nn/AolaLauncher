use super::function::FunctionArgs;
use super::method::{Method, MethodKind};
use super::property::Property;
use super::object::ScriptObject;
use super::{Activation, ArrayObject, ArrayStorage, Multiname, Object, TObject, Value};
use crate::aola_packet_tap::{self, Direction};
use crate::context::UpdateContext;
use crate::display_object::TDisplayObject;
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
    static SKILL_VISUAL: std::cell::Cell<Option<SkillVisual>> = const { std::cell::Cell::new(None) };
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

#[derive(Clone, Copy)]
struct SkillVisual {
    owner: usize,
    skill_id: u32,
    non_attack: bool,
}

pub(crate) struct VisualMethodScope {
    _legacy: Option<LegacyActionScope>,
    old_bag: Option<BagVisual>,
    old_skill: Option<Option<SkillVisual>>,
}

impl Drop for VisualMethodScope {
    fn drop(&mut self) {
        if let Some(previous) = self.old_bag {
            BAG_VISUAL.set(previous);
        }
        if let Some(previous) = self.old_skill {
            SKILL_VISUAL.set(previous);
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

fn visual_slot<'gc>(object: Object<'gc>, slot: &[u8]) -> Option<Value<'gc>> {
    object.vtable().resolved_traits().iter().find_map(|(name, _, property)| {
        match *property {
            Property::Slot { slot_id } if name == WStr::from_units(slot) => Some(object.get_slot(slot_id)),
            _ => None,
        }
    })
}

fn bind_local_bag_visual<'gc>(
    container: Value<'gc>,
    source: Option<u32>,
    slot: crate::aola_local_appearance::VisualSlot,
) {
    let Some(clip) = container.as_object()
        .and_then(Object::as_display_object)
        .and_then(|object| object.as_movie_clip()) else { return; };
    clip.set_aola_bag_visual(source.filter(|id| crate::aola_local_appearance::is_bound(*id)), slot);
}

fn modded_id(args: FunctionArgs<'_, '_>, index: usize) -> Option<(u32, i32)> {
    use crate::aola_h5_pet as visuals;
    if index >= args.len() {
        return None;
    }
    let source = visual_pet_id(args.get_at(index))?;
    if crate::aola_local_appearance::is_bound(source) {
        return None;
    }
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
    let mut scope = VisualMethodScope { _legacy: None, old_bag: None, old_skill: None };
    if (!visuals::is_mod_enabled() && crate::aola_local_appearance::sample_id() == 0) || !matches!(method.method_kind(), MethodKind::Bytecode { .. }) {
        return (None, scope);
    }

    if args.len() == 7 && visuals::is_mod_enabled() && crate::aola_local_appearance::has_packs()
        && is_visual_method(method, receiver, b"mmo.petfightnew.common", b"MCPetContainer", b"attack")
        && let Some(owner) = receiver.as_object().and_then(Object::as_display_object)
        && let Some(skill_id) = visual_pet_id(args.get_at(0))
    {
        scope.old_skill = Some(SKILL_VISUAL.replace(Some(SkillVisual {
            owner: owner.as_ptr() as usize,
            skill_id,
            non_attack: false,
        })));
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

pub(crate) fn observe_visual_method<'gc>(
    method: Method<'gc>,
    receiver: Value<'gc>,
    args: FunctionArgs<'_, 'gc>,
    activation: &mut Activation<'_, 'gc>,
) {
    use crate::aola_local_appearance::{self as sampling, VisualSlot};
    // Both IPetIcon.getPetIcon (sort/replacement) and PetIconHandler
    // (warehouse cards) ultimately load a PetIconContainer Sprite.
    // Keep the id on the sprite even when a binding is added after load.
    if args.len() <= 1
        && is_visual_method(method, receiver, b"mmo.interfaces.pet.peticon", b"PetIconContainer", b"startLoad")
        && let Some(icon) = receiver.as_object()
        && visual_slot(icon, b"_iconType").and_then(visual_pet_id) == Some(3)
        && let Some(clip) = icon.as_display_object().and_then(|d| d.as_movie_clip())
    {
        let id = visual_slot(icon, b"_viewId").and_then(visual_pet_id);
        // Old icons are scaled on the parent sprite. New icons bake the
        // requested scale into their bitmap. Both use a centered 60px mask.
        let rate = match visual_slot(icon, b"_scaleRate") {
            Some(Value::Number(v)) => v,
            Some(Value::Integer(v)) => f64::from(v),
            _ => 1.0,
        };
        let radius = if id.is_some_and(|id| id >= 4400) && rate.is_finite() && rate > 0.0 {
            (600.0 * rate).round().clamp(1.0, 65535.0) as u16
        } else { 600 };
        clip.set_aola_bag_visual(id, VisualSlot::ListIcon(radius));
    }
    if sampling::has_packs() && crate::aola_h5_pet::is_mod_enabled() {
        if args.len() == 0
            && is_visual_method(method, receiver, b"mmo.petpackage.panel.inclusion", b"PetBigIconDetail", b"afterOtherOperate")
            && let Some(detail) = receiver.as_object()
            && let Some(container) = visual_slot(detail, b"_mcPetIconContainer")
        {
            let source = visual_slot(detail, b"curPbi")
                .and_then(|value| value.as_object())
                .and_then(|pbi| get_prop(pbi, "viewId", activation))
                .and_then(visual_pet_id);
            bind_local_bag_visual(container, source, VisualSlot::BackpackPortrait);
        } else if BAG_VISUAL.get() == BagVisual::TeamIcon
            && args.len() >= 2
            && is_visual_method(method, receiver, b"mmo.play.actthings.helper", b"ActPetLoader", b"setPetViewWithCallback")
        {
            bind_local_bag_visual(args.get_at(0), visual_pet_id(args.get_at(1)), VisualSlot::BackpackIcon);
        } else if args.len() == 1
            && is_visual_method(method, receiver, b"mmo.petfightnew.common.handler", b"PetHeadIconHandler", b"setIcon")
            && let Some(container) = receiver.as_object().and_then(|handler| visual_slot(handler, b"_container"))
        {
            // Bind before stock setIcon chooses between pooled, cached and newly loaded bitmaps.
            bind_local_bag_visual(container, visual_pet_id(args.get_at(0)), VisualSlot::BattleIcon);
        }
    }
    let selected = sampling::sample_id();
    if selected == 0 || !matches!(method.method_kind(), MethodKind::Bytecode { .. }) {
        return;
    }
    if let Some(object) = match_method(method, receiver, b"MCPetContainer", b"playAction")
        && args.len() > 0
        && let Some(action) = visual_pet_id(args.get_at(0))
        && get_prop(object, "flaId", activation).and_then(visual_pet_id) == Some(selected)
    {
        sampling::observe(selected, "battle_action", &action.to_string(), false);
    }
    let bag = BAG_VISUAL.get();
    let load = if bag == BagVisual::Portrait
        && is_visual_method(method, receiver, b"mmo.play.activity.peticon", b"PetIconHandler", b"setIcon")
    {
        Some(("bag_portrait", 0))
    } else if bag == BagVisual::TeamIcon
        && is_visual_method(method, receiver, b"mmo.play.actthings.helper", b"ActPetLoader", b"setPetViewWithCallback")
    {
        Some(("bag_icon", 1))
    } else if is_visual_method(method, receiver, b"mmo.petfightnew.common.handler", b"PetHeadIconHandler", b"setIcon") {
        Some(("battle_icon", 0))
    } else {
        None
    };
    if let Some((kind, index)) = load
        && index < args.len() && visual_pet_id(args.get_at(index)) == Some(selected)
    {
        sampling::observe(selected, kind, "load", false);
    }
}

pub(crate) fn observe_visual_return<'gc>(
    method: Method<'gc>,
    receiver: Value<'gc>,
    args: FunctionArgs<'_, 'gc>,
    value: Value<'gc>,
    activation: &mut Activation<'_, 'gc>,
) {
    // SimpleViewController updates _preSkinId from pdi.viewId even for base pets.
    if args.len() == 0 && crate::aola_local_appearance::has_packs()
        && (is_visual_method(method, receiver, b"mmo.petpackage.panel", b"SimpleViewController", b"refreshSkin")
            || is_visual_method(method, receiver, b"mmo.petpackage.panel", b"SimpleViewController", b"changeBg"))
        && let Some(controller) = receiver.as_object()
        && let Some(panel) = visual_slot(controller, b"_bg").and_then(|v| v.as_object())
            .and_then(Object::as_display_object).and_then(|bg| bg.parent()).and_then(|p| p.as_movie_clip())
    {
        let source = visual_slot(controller, b"_preSkinId").and_then(visual_pet_id);
        panel.set_aola_bag_visual(source, crate::aola_local_appearance::VisualSlot::BackpackPanel);
    }
    let Some(mut skill) = SKILL_VISUAL.get() else { return; };
    if args.len() != 1 { return; }

    if visual_pet_id(args.get_at(0)) == Some(skill.skill_id)
        && is_visual_method(method, receiver, b"mmo.play.petfight.common.config", b"SkillMap", b"getAttFrame")
    {
        // Read the original attribute frame before MCPetContainer remaps special skills.
        skill.non_attack |= matches!(visual_pet_id(value), Some(5 | 6));
        SKILL_VISUAL.set(Some(skill));
        return;
    }
    if visual_pet_id(args.get_at(0)) == Some(skill.skill_id)
        && let Some(info) = value.as_object()
        && receiver.as_object().is_some_and(|object| {
            let table = object.vtable();
            table.resolved_traits().iter().any(|(name, _, property)| {
                name == WStr::from_units(b"getSkill")
                    && matches!(*property, Property::Method { disp_id } if table.get_method(disp_id) == Some(method))
            })
        })
    {
        let class = info.instance_class().name();
        if class.local_name() == WStr::from_units(b"PMSkill")
            && class.namespace().as_uri_opt().is_some_and(|uri| {
                uri == WStr::from_units(b"mmo.interfaces.pet.pm.data.custom")
            })
        {
            skill.non_attack |= get_prop(info, "attackType", activation).and_then(visual_pet_id) == Some(2);
            SKILL_VISUAL.set(Some(skill));
        }
    }
}

pub(crate) fn update_skill_visual<'gc>(
    method: Method<'gc>,
    receiver: Value<'gc>,
    args: FunctionArgs<'_, 'gc>,
) {
    if args.len() != 1 || !crate::aola_local_appearance::has_packs()
        || !is_visual_method(method, receiver, b"mmo.petfightnew.common", b"MCPetContainer", b"playAction")
    {
        return;
    }
    let Some(object) = receiver.as_object() else { return; };
    let Some(owner) = object.as_display_object() else { return; };
    let Some(clip) = visual_slot(object, b"_currentActionMovie")
        .and_then(|value| value.as_object()).and_then(Object::as_display_object)
        .and_then(|display| display.as_movie_clip()) else { return; };
    let action = visual_pet_id(args.get_at(0));
    let current = visual_slot(object, b"_currentFrame").and_then(visual_pet_id);
    if action != current { return; }
    let casting = matches!(action, Some(3 | 4 | 5 | 6 | 9 | 10 | 11))
        && SKILL_VISUAL.get().is_some_and(|skill| skill.owner == owner.as_ptr() as usize && (skill.non_attack || matches!(action, Some(5 | 6))));
    clip.set_aola_non_attack_skill(casting);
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
/// Tracks `FightData`, `SceneManager` (for World Map Teleport), and high-turn diagnostics.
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
    if local == WStr::from_units(b"SceneManager") {
        if match_method(method, receiver, b"SceneManager", b"loadScene").is_some() {
            activation.context.avm2.aola_scene_manager = Some(obj);
            aola_packet_tap::set_scene_manager_ready(true);
        }
        return;
    }
    if local == WStr::from_units(b"PetDataService") {
        let first_capture = activation.context.avm2.aola_pet_data_service.is_none();
        activation.context.avm2.aola_pet_data_service = Some(obj);
        aola_packet_tap::set_bag_service_ready(true);
        if first_capture
            || match_method(method, receiver, b"PetDataService", b"updataAllPet").is_some()
            || match_method(method, receiver, b"PetDataService", b"onRspn_set_pm_battle_list").is_some()
            || match_method(method, receiver, b"PetDataService", b"onViewAllPet").is_some()
        {
            aola_packet_tap::request_bag_refresh();
        }
        return;
    }
    if local == WStr::from_units(b"PetClient") {
        activation.context.avm2.aola_pet_client = Some(obj);
        aola_packet_tap::set_pet_client_ready(true);
        return;
    }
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
/// 2. Dispatches pending World Map teleports through `SceneManager.loadScene(key)`.
/// 3. Polls authoritative `FightData.instance` (`teammates` & `opponents`) every 200ms.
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

    // 2. World Map Teleport dispatch (`SceneManager.getInstance().loadScene(sceneKey)`)
    if let Some(sm) = context.avm2.aola_scene_manager
        && let Some(scene_key) = aola_packet_tap::take_pending_scene_teleport()
    {
        let mut activation = Activation::from_nothing(context);
        let key_str = AvmString::new_utf8(activation.gc(), &scene_key);
        let args = [Value::String(key_str)];
        let mn = Multiname::new(
            activation.avm2().find_public_namespace(),
            AvmString::new_utf8(activation.gc(), "loadScene"),
        );
        let _ = Value::from(sm).call_property(
            &mn,
            FunctionArgs::from_slice(&args),
            &mut activation,
        );
    }

    // 3. Bag lineup reader (`PetDataService.getMyPets()`)
    if let Some(pds) = context.avm2.aola_pet_data_service
        && aola_packet_tap::take_bag_refresh_request()
    {
        let mut activation = Activation::from_nothing(context);
        let mn = Multiname::new(
            activation.avm2().find_public_namespace(),
            AvmString::new_utf8(activation.gc(), "getMyPets"),
        );
        if let Ok(Value::Object(arr_obj)) =
            Value::from(pds).call_property(&mn, FunctionArgs::empty(), &mut activation)
        {
            let mut pets = Vec::new();
            let len = get_prop(arr_obj, "length", &mut activation)
                .and_then(val_to_i64)
                .unwrap_or(0)
                .clamp(0, 6);
            const IDX_KEYS: [&str; 6] = ["0", "1", "2", "3", "4", "5"];
            for &key in IDX_KEYS.iter().take(len as usize) {
                let Some(Value::Object(pet_obj)) = get_prop(arr_obj, key, &mut activation) else {
                    continue;
                };
                let id = get_prop(pet_obj, "id", &mut activation)
                    .and_then(val_to_i64)
                    .unwrap_or(0);
                if id <= 0 {
                    continue;
                }
                let race_id = get_prop(pet_obj, "raceId", &mut activation)
                    .and_then(val_to_i64)
                    .unwrap_or(0);
                let level = get_prop(pet_obj, "level", &mut activation)
                    .and_then(val_to_i64)
                    .unwrap_or(0);
                let name = get_prop(pet_obj, "name", &mut activation)
                    .and_then(val_to_string)
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        get_prop(pet_obj, "nickName", &mut activation)
                            .and_then(val_to_string)
                            .filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| {
                        get_prop(pet_obj, "pmName", &mut activation)
                            .and_then(val_to_string)
                            .filter(|s| !s.trim().is_empty())
                    })
                    .unwrap_or_else(|| format!("亚比 #{race_id}"));
                pets.push(aola_packet_tap::BagPetInfo {
                    id,
                    race_id,
                    name,
                    level,
                });
            }
            aola_packet_tap::update_current_bag(pets);
        }
    }

    // 4. One-click warehouse-to-bag team export (`PetClient.instance.setPmBattleList("id1#id2#...")`)
    if let Some(pc) = context.avm2.aola_pet_client
        && let Some(id_list) = aola_packet_tap::take_pending_battle_list()
    {
        let mut activation = Activation::from_nothing(context);
        let list_str = AvmString::new_utf8(activation.gc(), &id_list);
        let args = [Value::String(list_str)];
        let mn = Multiname::new(
            activation.avm2().find_public_namespace(),
            AvmString::new_utf8(activation.gc(), "setPmBattleList"),
        );
        let _ = Value::from(pc).call_property(
            &mn,
            FunctionArgs::from_slice(&args),
            &mut activation,
        );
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
