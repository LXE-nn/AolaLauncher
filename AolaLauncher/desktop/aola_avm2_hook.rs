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
    kind: Option<i64>,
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
) -> (Option<(usize, Value<'gc>)>, Option<VisualMethodScope>) {
    use crate::aola_h5_pet as visuals;
    if !visuals::is_mod_enabled() && crate::aola_local_appearance::sample_id() == 0 {
        return (None, None);
    }
    let Some(obj) = receiver.as_object() else {
        return (None, None);
    };
    let local = obj.instance_class().name().local_name();
    // Fast length reject: only these classes are inspected here:
    // 12: ActPetLoader
    // 14: MCPetContainer, PetIconHandler
    // 15: PetAssetsLoader
    // 16: PetBigIconDetail, PetIconContainer (class object)
    // 18: PetHeadIconHandler
    // 19: PetSingleIconDetail
    // Also check class object for static PetIconContainer.isBitMapType (its instance_class is Class, len 5).
    let len = local.len();
    match len {
        5 | 12 | 14 | 15 | 16 | 18 | 19 => {}
        _ => return (None, None),
    }

    let mut scope = VisualMethodScope { _legacy: None, old_bag: None, old_skill: None };
    let mut has_scope = false;

    if len == 14
        && args.len() == 7
        && visuals::is_mod_enabled()
        && crate::aola_local_appearance::has_packs()
        && is_visual_method(method, receiver, b"mmo.petfightnew.common", b"MCPetContainer", b"attack")
        && let Some(owner) = obj.as_display_object()
        && let Some(skill_id) = visual_pet_id(args.get_at(0))
    {
        scope.old_skill = Some(SKILL_VISUAL.replace(Some(SkillVisual {
            owner: owner.as_ptr() as usize,
            skill_id,
            non_attack: false,
            kind: None,
        })));
        has_scope = true;
    }

    if args.len() == 0 {
        let caller = if len == 16
            && is_visual_method(
                method, receiver, b"mmo.petpackage.panel.inclusion", b"PetBigIconDetail", b"afterOtherOperate",
            )
        {
            BagVisual::Portrait
        } else if len == 19
            && is_visual_method(
                method, receiver, b"mmo.petpackage.panel.inclusion.petlist", b"PetSingleIconDetail", b"loadYabiFightHead",
            )
        {
            BagVisual::TeamIcon
        } else {
            BagVisual::None
        };
        if caller != BagVisual::None {
            scope.old_bag = Some(BAG_VISUAL.replace(caller));
            has_scope = true;
        }
        return (None, has_scope.then_some(scope));
    }

    let bag = BAG_VISUAL.get();
    let index = if bag == BagVisual::Portrait
        && ((len == 14 && is_visual_method(method, receiver, b"mmo.play.activity.peticon", b"PetIconHandler", b"setIcon"))
            || (len == 5 && is_bag_bitmap_type(method, receiver)))
    {
        Some(0)
    } else if bag == BagVisual::TeamIcon
        && len == 12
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
        return (Some((index, Value::Integer(target))), has_scope.then_some(scope));
    }

    if args.len() != 1 {
        return (None, has_scope.then_some(scope));
    }
    if len == 18 && is_visual_method(method, receiver, b"mmo.petfightnew.common.handler", b"PetHeadIconHandler", b"setIcon") {
        if let Some((source, target)) = modded_id(args, 0) {
            tracing::info!(target: "aola_appearance", source, target, "selected battle head icon");
            return (Some((0, Value::Integer(target))), has_scope.then_some(scope));
        }
    } else if len == 14 && is_visual_method(method, receiver, b"mmo.petfightnew.common", b"MCPetContainer", b"getMovieStrategy") {
        if let Some((source, target)) = modded_id(args, 0)
            && visuals::has_legacy_movie(target as u32)
        {
            tracing::info!(target: "aola_appearance", source, target, "selecting native vector action movie");
            scope._legacy = Some(LegacyActionScope(LEGACY_ACTION_ID.replace(target as u32)));
            has_scope = true;
            return (Some((0, Value::Integer(target))), has_scope.then_some(scope));
        }
    } else if len == 15
        && is_visual_method(method, receiver, b"mmo.petfightnew.common.pet", b"PetAssetsLoader", b"getResPath")
        && let Some(id) = visual_pet_id(args.get_at(0))
        && visuals::active_legacy_mod_target(id)
    {
        scope._legacy = Some(LegacyActionScope(LEGACY_ACTION_ID.replace(id)));
        has_scope = true;
    }
    (None, has_scope.then_some(scope))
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
    let Some(obj) = receiver.as_object() else {
        return;
    };
    let len = obj.instance_class().name().local_name().len();
    // Fast length reject:
    // 9: PetDetail (warehouse portrait)
    // 12: ActPetLoader
    // 14: MCPetContainer, PetIconHandler (sampling only)
    // 16: PetIconContainer, PetBigIconDetail
    // 18: PetHeadIconHandler
    match len {
        9 | 12 | 14 | 16 | 18 => {}
        _ => return,
    }
    // Both IPetIcon.getPetIcon (sort/replacement) and PetIconHandler
    // (warehouse cards) ultimately load a PetIconContainer Sprite.
    // Keep the id on the sprite even when a binding is added after load.
    if len == 16
        && args.len() <= 1
        && is_visual_method(method, receiver, b"mmo.interfaces.pet.peticon", b"PetIconContainer", b"startLoad")
        && visual_slot(obj, b"_iconType").and_then(visual_pet_id) == Some(3)
        && let Some(clip) = obj.as_display_object().and_then(|d| d.as_movie_clip())
    {
        let id = visual_slot(obj, b"_viewId").and_then(visual_pet_id);
        // Old icons are scaled on the parent sprite. New icons bake the
        // requested scale into their bitmap. Both use a centered 60px mask.
        let rate = match visual_slot(obj, b"_scaleRate") {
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
        if len == 9
            && args.len() == 1
            && is_visual_method(
                method,
                receiver,
                b"mmo.petwarehouse.panel.inclusion",
                b"PetDetail",
                b"updateBigView",
            )
            && let Some(container) = visual_slot(obj, b"iconBasePlace")
        {
            let source = args
                .get_at(0)
                .as_object()
                .and_then(|pdi| get_prop(pdi, "viewId", activation))
                .and_then(visual_pet_id);
            bind_local_bag_visual(container, source, VisualSlot::BackpackPortrait);
        } else if len == 16
            && args.len() == 0
            && is_visual_method(method, receiver, b"mmo.petpackage.panel.inclusion", b"PetBigIconDetail", b"afterOtherOperate")
            && let Some(container) = visual_slot(obj, b"_mcPetIconContainer")
        {
            let source = visual_slot(obj, b"curPbi")
                .and_then(|value| value.as_object())
                .and_then(|pbi| get_prop(pbi, "viewId", activation))
                .and_then(visual_pet_id);
            bind_local_bag_visual(container, source, VisualSlot::BackpackPortrait);
        } else if len == 12
            && BAG_VISUAL.get() == BagVisual::TeamIcon
            && args.len() >= 2
            && is_visual_method(method, receiver, b"mmo.play.actthings.helper", b"ActPetLoader", b"setPetViewWithCallback")
        {
            bind_local_bag_visual(args.get_at(0), visual_pet_id(args.get_at(1)), VisualSlot::BackpackIcon);
        } else if len == 18
            && args.len() == 1
            && is_visual_method(method, receiver, b"mmo.petfightnew.common.handler", b"PetHeadIconHandler", b"setIcon")
            && let Some(container) = visual_slot(obj, b"_container")
        {
            // Bind before stock setIcon chooses between pooled, cached and newly loaded bitmaps.
            bind_local_bag_visual(container, visual_pet_id(args.get_at(0)), VisualSlot::BattleIcon);
        }
    }
    let selected = sampling::sample_id();
    if selected == 0 {
        return;
    }
    if len == 14
        && let Some(object) = match_method(method, receiver, b"MCPetContainer", b"playAction")
        && args.len() > 0
        && let Some(action) = visual_pet_id(args.get_at(0))
        && get_prop(object, "flaId", activation).and_then(visual_pet_id) == Some(selected)
    {
        sampling::observe(selected, "battle_action", &action.to_string(), false);
    }
    let bag = BAG_VISUAL.get();
    let load = if len == 14
        && bag == BagVisual::Portrait
        && is_visual_method(method, receiver, b"mmo.play.activity.peticon", b"PetIconHandler", b"setIcon")
    {
        Some(("bag_portrait", 0))
    } else if len == 12
        && bag == BagVisual::TeamIcon
        && is_visual_method(method, receiver, b"mmo.play.actthings.helper", b"ActPetLoader", b"setPetViewWithCallback")
    {
        Some(("bag_icon", 1))
    } else if len == 18
        && is_visual_method(method, receiver, b"mmo.petfightnew.common.handler", b"PetHeadIconHandler", b"setIcon")
    {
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

/// Unified post-execution hook for bytecode methods.
/// Extracts `receiver` and class local name ONCE and fast-rejects by length.
pub(crate) fn on_bytecode_return<'gc>(
    method: Method<'gc>,
    receiver: Value<'gc>,
    args: FunctionArgs<'_, 'gc>,
    value: Value<'gc>,
    activation: &mut Activation<'_, 'gc>,
) {
    let Some(obj) = receiver.as_object() else {
        return;
    };
    let local = obj.instance_class().name().local_name();
    let len = local.len();

    // Fast path for active SKILL_VISUAL (only active during MCPetContainer.attack call stack).
    if let Some(mut skill) = SKILL_VISUAL.get()
        && args.len() == 1
        && visual_pet_id(args.get_at(0)) == Some(skill.skill_id)
    {
        if len == 8
            && is_visual_method(method, receiver, b"mmo.play.petfight.common.config", b"SkillMap", b"getAttFrame")
        {
            skill.non_attack |= matches!(visual_pet_id(value), Some(5 | 6));
            SKILL_VISUAL.set(Some(skill));
            return;
        }
        if let Some(info) = value.as_object() {
            let table = obj.vtable();
            let is_get_skill = table.resolved_traits().iter().any(|(name, _, property)| {
                name == WStr::from_units(b"getSkill")
                    && matches!(*property, Property::Method { disp_id } if table.get_method(disp_id) == Some(method))
            });
            if is_get_skill {
                let class = info.instance_class().name();
                if class.local_name() == WStr::from_units(b"PMSkill")
                    && class.namespace().as_uri_opt().is_some_and(|uri| {
                        uri == WStr::from_units(b"mmo.interfaces.pet.pm.data.custom")
                    })
                {
                    if skill.kind.is_none() {
                        let mn = Multiname::new(
                            activation.avm2().find_public_namespace(),
                            AvmString::new_utf8(activation.gc(), "getSkillType"),
                        );
                        skill.kind = value
                            .call_property(&mn, FunctionArgs::empty(), activation)
                            .ok()
                            .and_then(val_to_i64);
                    }
                    skill.non_attack |=
                        get_prop(info, "attackType", activation).and_then(visual_pet_id) == Some(2);
                    SKILL_VISUAL.set(Some(skill));
                }
            }
        }
    }

    // Fast integer length reject for all remaining exit hooks:
    //  8: UseSkill
    //  9: PetClient, FightData
    // 12: SceneManager
    // 14: MCPetContainer, PetDataService, BattleNextTurn
    // 20: SimpleViewController
    match len {
        8 => {
            if args.len() == 1
                && matches!(value, Value::Bool(false))
                && crate::aola_local_appearance::has_packs()
                && crate::aola_h5_pet::is_mod_enabled()
                && is_visual_method(
                    method,
                    receiver,
                    b"mmo.petfightnew.common.fightcontroller",
                    b"UseSkill",
                    b"isDoNothingDuringMultiRounds",
                )
                && !matches!(visual_slot(obj, b"_disposed"), Some(Value::Bool(true)))
                && let Some(skill_id) = visual_slot(obj, b"skillId").and_then(visual_pet_id)
                && let Some(kind) = visual_slot(obj, b"pmSkillType").and_then(val_to_i64)
                && crate::aola_local_appearance::is_ultimate_type(kind)
                && let Some(idx) = visual_slot(obj, b"reqLocaId")
                    .and_then(val_to_i64)
                    .and_then(|n| usize::try_from(n).ok())
                && let Some(Value::Object(panel)) = visual_slot(obj, b"fightPanel")
                && let Some(Value::Object(list)) = visual_slot(panel, b"petMCList")
                && let Some(Value::Object(actor)) = list.as_array_storage().and_then(|v| v.get(idx))
                && let Some(id) = visual_slot(actor, b"flaId").and_then(visual_pet_id)
            {
                tracing::debug!(target: "aola_appearance", skill_id, kind, id, "native ultimate");
                crate::aola_local_appearance::observe_cutin(id);
            }
        }
        9 => {
            if local == WStr::from_units(b"FightData") {
                if match_method(method, receiver, b"FightData", b"addPlayer").is_some() {
                    activation.context.avm2.aola_fight_data = Some(obj);
                    crate::aola_telemetry::set_in_battle(true);
                    aola_packet_tap::crit_stats_on_battle_start();
                } else if match_method(method, receiver, b"FightData", b"clear").is_some()
                    || match_method(method, receiver, b"FightData", b"dispose").is_some()
                {
                    activation.context.avm2.aola_fight_data = None;
                    crate::aola_telemetry::set_in_battle(false);
                    crate::aola_telemetry::mark_transition_trim_hint();
                    aola_packet_tap::crit_stats_on_battle_end();
                    aola_packet_tap::battle_clear();
                }
            } else if local == WStr::from_units(b"PetClient") {
                activation.context.avm2.aola_pet_client = Some(obj);
                aola_packet_tap::set_pet_client_ready(true);
            }
        }
        12 => {
            if local == WStr::from_units(b"SceneManager")
                && match_method(method, receiver, b"SceneManager", b"loadScene").is_some()
            {
                activation.context.avm2.aola_scene_manager = Some(obj);
                activation.context.avm2.aola_game_domain = Some(activation.domain());
                aola_packet_tap::set_scene_manager_ready(true);
                aola_packet_tap::set_panel_helper_ready(true);
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                crate::aola_telemetry::mark_scene_switch_ms(now_ms);
                crate::aola_telemetry::mark_transition_trim_hint();
            }
        }
        14 => {
            if local == WStr::from_units(b"MCPetContainer") {
                if args.len() == 1
                    && crate::aola_local_appearance::has_packs()
                    && is_visual_method(method, receiver, b"mmo.petfightnew.common", b"MCPetContainer", b"playAction")
                    && let Some(owner) = obj.as_display_object()
                    && let Some(clip) = visual_slot(obj, b"_currentActionMovie")
                        .and_then(|value| value.as_object())
                        .and_then(Object::as_display_object)
                        .and_then(|display| display.as_movie_clip())
                {
                    let action = visual_pet_id(args.get_at(0));
                    let current = visual_slot(obj, b"_currentFrame").and_then(visual_pet_id);
                    if action == current {
                        let casting = matches!(action, Some(3 | 4 | 5 | 6 | 9 | 10 | 11))
                            && SKILL_VISUAL.get().is_some_and(|skill| {
                                skill.owner == owner.as_ptr() as usize
                                    && (skill.non_attack || matches!(action, Some(5 | 6)))
                            });
                        let ultimate = matches!(action, Some(3..=6 | 9..=11))
                            && SKILL_VISUAL.get().is_some_and(|s| {
                                s.owner == owner.as_ptr() as usize
                                    && s.kind.is_some_and(crate::aola_local_appearance::is_ultimate_type)
                            });
                        clip.set_aola_non_attack_skill(casting && !ultimate);
                        clip.set_aola_ultimate(ultimate);
                    }
                }
            } else if local == WStr::from_units(b"PetDataService") {
                let first_capture = activation.context.avm2.aola_pet_data_service.is_none();
                activation.context.avm2.aola_pet_data_service = Some(obj);
                if activation.context.avm2.aola_game_domain.is_none() {
                    activation.context.avm2.aola_game_domain = Some(activation.domain());
                    aola_packet_tap::set_panel_helper_ready(true);
                }
                aola_packet_tap::set_bag_service_ready(true);
                if first_capture
                    || match_method(method, receiver, b"PetDataService", b"updataAllPet").is_some()
                    || match_method(method, receiver, b"PetDataService", b"onRspn_set_pm_battle_list").is_some()
                    || match_method(method, receiver, b"PetDataService", b"onViewAllPet").is_some()
                {
                    aola_packet_tap::request_bag_refresh();
                }
            } else if local == WStr::from_units(b"BattleNextTurn")
                && match_method(method, receiver, b"BattleNextTurn", b"battleNextTurn").is_some()
            {
                aola_packet_tap::crit_stats_next_turn();
            }
        }
        15 => {
            if crate::battle_visuals::options().fast_big_bleed
                && local == WStr::from_units(b"FightController")
                && (match_method(method, receiver, b"FightController", b"onFinish").is_some()
                    || match_method(method, receiver, b"FightController", b"onFinishBefore").is_some())
            {
                fast_big_bleed_jump_to_finish(obj, activation);
            }
        }
        20 => {
            if args.len() == 0
                && crate::aola_local_appearance::has_packs()
                && (is_visual_method(method, receiver, b"mmo.petpackage.panel", b"SimpleViewController", b"refreshSkin")
                    || is_visual_method(method, receiver, b"mmo.petpackage.panel", b"SimpleViewController", b"changeBg"))
                && let Some(panel) = visual_slot(obj, b"_bg")
                    .and_then(|v| v.as_object())
                    .and_then(Object::as_display_object)
                    .and_then(|bg| bg.parent())
                    .and_then(|p| p.as_movie_clip())
            {
                let source = visual_slot(obj, b"_preSkinId").and_then(visual_pet_id);
                panel.set_aola_bag_visual(source, crate::aola_local_appearance::VisualSlot::BackpackPanel);
            }
        }
        _ => {}
    }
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
                let sk_id = get_prop(sk, "id", activation).and_then(val_to_i64).unwrap_or(0);
                let sk_name = get_prop(sk, "name", activation)
                    .and_then(val_to_string)
                    .or_else(|| (sk_id > 0).then(|| format!("技能#{sk_id}")))
                    .unwrap_or_else(|| "未知技能".to_string());
                if sk_id > 0 {
                    aola_packet_tap::crit_stats_register_skill(sk_id, &sk_name);
                }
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

    // Live attribute stage levels (`PetBriefInfo.attributeLevelArr`, 8 ints:
    // [0]=attack, [1]=defence, [2]=specialAttack, [3]=specialDefence, [4]=speed,
    // [5]=hit, [6]=dodge, [7]=crit). Read via the public getter first.
    let mut attr_levels = Map::new();
    let attr_arr_obj = get_prop(pet, "attributeLevelArr", activation)
        .or_else(|| visual_slot(pet, b"_attributeLevelArr"))
        .and_then(|v| v.as_object());
    if let Some(arr) = attr_arr_obj
        && let Some(st) = arr.as_array_storage()
    {
        for (idx, key) in [
            (0usize, "attack"),
            (1usize, "defence"),
            (2usize, "specialAttack"),
            (3usize, "specialDefence"),
            (4usize, "speed"),
        ] {
            if let Some(v) = st.get(idx).and_then(val_to_i64) {
                attr_levels.insert(key.to_string(), JsonValue::from(v));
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
        "attrLevels": JsonValue::Object(attr_levels),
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
                        if pet_idx == 0 {
                            let pid = m.get("instanceId").and_then(|v| v.as_i64()).unwrap_or(0);
                            if let Some(pname) = m.get("name").and_then(|v| v.as_str()) {
                                aola_packet_tap::crit_stats_register_pet(loca_id as i64, pid, pname);
                            }
                        }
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
    // Fast exit: when crit stats is off (or outside battle), fast_big_bleed is off,
    // packet capture is off, AND SocketServerClient is already cached, no work is needed on method entry.
    let fast_big_bleed = crate::battle_visuals::options().fast_big_bleed;
    if !(crate::aola_telemetry::is_in_battle()
        && (aola_packet_tap::crit_stats_is_enabled() || fast_big_bleed))
        && !aola_packet_tap::is_capturing()
        && activation.context.avm2.aola_socket_server.is_some()
    {
        return;
    }
    let Some(obj) = receiver.as_object() else {
        return;
    };
    let cls_name = obj.instance_class().name().local_name();
    match cls_name.len() {
        12 => {
            if cls_name == WStr::from_units(b"SocketClient")
                && match_method(method, receiver, b"SocketClient", b"onExtensionResponse").is_some()
            {
                let slice = args.to_slice();
                if let Some(Value::Object(evt)) = slice.first().copied()
                    && let Some(Value::Object(params)) = get_prop(evt, "params", activation)
                    && let Some(data_obj) = get_prop(params, "dataObj", activation)
                {
                    if aola_packet_tap::crit_stats_is_enabled()
                        && let Value::Object(d) = data_obj
                    {
                        let cmd_num = get_prop(d, "_cmd", activation).and_then(val_to_i64);
                        if cmd_num == Some(2411) {
                            record_crit_stats_from_cmd_2411(d, activation);
                        }
                    }
                    if aola_packet_tap::is_capturing() {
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
        }
        15 => {
            if fast_big_bleed
                && cls_name == WStr::from_units(b"FightController")
                && match_method(method, receiver, b"FightController", b"handle").is_some()
            {
                fast_big_bleed_coalesce_turns(obj, activation);
            }
        }
        18 => {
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
            }
        }
        _ => {}
    }
}

fn record_crit_stats_from_cmd_2411<'gc>(
    data_obj: Object<'gc>,
    activation: &mut Activation<'_, 'gc>,
) {
    let skill_id = get_prop(data_obj, "id", activation)
        .and_then(val_to_i64)
        .unwrap_or(0);
    let desc = get_prop(data_obj, "desc", activation)
        .and_then(val_to_string)
        .unwrap_or_default();

    let Some(Value::Object(pmm_list)) = get_prop(data_obj, "pmmList", activation) else {
        return;
    };
    let Some(storage) = pmm_list.as_array_storage() else {
        return;
    };
    let mut target_rows: Vec<(i64, i64, String)> = Vec::new();
    for i in 0..storage.length().min(16) {
        let Some(Value::Object(entry)) = storage.get(i) else {
            continue;
        };
        let hp_type = get_prop(entry, "hpType", activation)
            .and_then(val_to_string)
            .unwrap_or_default();
        if hp_type.trim().is_empty() {
            continue;
        }
        let (slot_id, pmm_id) = if let Some(Value::Object(bv)) =
            get_prop(entry, "battleView", activation)
        {
            let sid = get_prop(bv, "slotId", activation)
                .and_then(val_to_i64)
                .unwrap_or(-1);
            let pid = get_prop(bv, "pmmId", activation)
                .and_then(val_to_i64)
                .unwrap_or(0);
            (sid, pid)
        } else {
            (-1, 0)
        };
        target_rows.push((slot_id, pmm_id, hp_type));
    }
    if target_rows.is_empty() {
        return;
    }
    let refs: Vec<(i64, i64, &str)> = target_rows
        .iter()
        .map(|(s, p, h)| (*s, *p, h.as_str()))
        .collect();
    let hits = aola_packet_tap::parse_cmd_2411_hits(skill_id, &desc, &refs);
    if hits.is_empty() {
        return;
    }
    // Group per (skill, target) into one clean batch record per cast!
    let mut grouped: std::collections::BTreeMap<(String, String), (u64, u64)> =
        std::collections::BTreeMap::new();
    for (sk, tg, is_crit) in hits {
        let e = grouped.entry((sk, tg)).or_insert((0, 0));
        e.0 += 1;
        if is_crit {
            e.1 += 1;
        }
    }
    for ((sk, tg), (h, c)) in grouped {
        aola_packet_tap::crit_stats_record_batch(&sk, &tg, h, c);
    }
}

/// Reads `FightController`'s private static `_processQueue:Array` from its `ClassObject`.
fn fight_controller_queue<'gc>(fc: Object<'gc>) -> Option<Object<'gc>> {
    let cls_obj = fc.instance_class().class_object()?;
    let cls_as_obj = Object::from(cls_obj);
    match visual_slot(cls_as_obj, b"_processQueue")? {
        Value::Object(arr) => Some(arr),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueEntryKind {
    /// `RSPN_BATTLE_NEXT_TURN` (`_cmd == 2402`): advances turnCount by 1.
    NextTurn,
    /// `RSPN_BATTLE_PM_STATUS` (`_cmd == 2423`): carries full pet HP/status snapshot.
    PmStatus,
    /// `RSPN_USE_SKILL` (`_cmd == 2411`) or other safe non-interactive per-turn update.
    SafePlayback,
    /// Critical / interactive / unknown entry (`RSPN_FIN_BATTLE`, `RSPN_BATTLE_PM_DYING`,
    /// `RSPN_SWITCH_PM`, `RSPN_ESCAPE`, `RSPN_USE_ITEM`, etc.) — never coalesce past this.
    Critical,
}

/// Classifies a `_processQueue` entry `{ cmd, params }` for safe multi-turn coalescing.
fn classify_queue_entry<'gc>(
    entry: Value<'gc>,
    activation: &mut Activation<'_, 'gc>,
) -> QueueEntryKind {
    let Value::Object(obj) = entry else {
        return QueueEntryKind::Critical;
    };
    let Some(Value::Object(params)) = get_prop(obj, "params", activation) else {
        return QueueEntryKind::Critical;
    };
    let cmd_num = match get_prop(params, "_cmd", activation) {
        Some(Value::Integer(n)) => Some(n as i64),
        Some(Value::Number(n)) => Some(n as i64),
        Some(Value::String(s)) => s.to_utf8_lossy().parse::<i64>().ok(),
        _ => None,
    };
    match cmd_num {
        Some(2402) => {
            if get_prop(params, "be", activation).is_some_and(|v| !matches!(v, Value::Undefined)) {
                QueueEntryKind::NextTurn
            } else {
                QueueEntryKind::Critical
            }
        }
        Some(2423) => QueueEntryKind::PmStatus,
        Some(2411) => QueueEntryKind::SafePlayback,
        _ => {
            // `onStatusUpdate` wraps `{"info": PlayerBattleInfo}` without `_cmd`.
            if cmd_num.is_none()
                && get_prop(params, "info", activation)
                    .is_some_and(|v| matches!(v, Value::Object(_)))
                && get_prop(params, "wl", activation).is_none_or(|v| matches!(v, Value::Undefined))
            {
                QueueEntryKind::SafePlayback
            } else {
                QueueEntryKind::Critical
            }
        }
    }
}

/// Directly updates the top-left turn number `EditText` inside `mcDefaultFightUI`
/// so the HUD always matches `FightController.turnCount` during big-bleed coalescing.
fn sync_turn_hud_text<'gc>(
    container: crate::display_object::DisplayObjectContainer<'gc>,
    display_turn: i32,
    depth: u8,
    context: &mut UpdateContext<'gc>,
) -> bool {
    use crate::display_object::TDisplayObjectContainer;
    if depth > 4 {
        return false;
    }
    let mut updated = false;
    let children: Vec<crate::display_object::DisplayObject<'gc>> =
        container.iter_render_list().collect();
    for child in children {
        if let Some(et) = child.as_edit_text() {
            let cur = et.text().to_utf8_lossy().into_owned();
            let trimmed = cur.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
                let next = ruffle_wstr::WString::from_utf8(&display_turn.to_string());
                et.set_text(&next, context);
                updated = true;
            } else if trimmed.contains('第') && trimmed.contains('回') {
                let next = ruffle_wstr::WString::from_utf8(&format!("第 {display_turn} 回合"));
                et.set_text(&next, context);
                updated = true;
            }
        }
        if let Some(sub) = child.as_container()
            && sync_turn_hud_text(sub, display_turn, depth + 1, context)
        {
            updated = true;
        }
    }
    updated
}

/// Increments `FightController.turnCount` by `delta`, and keeps the top-left HUD
/// (`FightPanel._defaultFightUI` / `uiLayer.mcDefaultFightUI`) synchronized.
fn advance_fight_turn_count<'gc>(
    fc: Object<'gc>,
    delta: usize,
    extra_display_offset: i32,
    activation: &mut Activation<'_, 'gc>,
) {
    if delta == 0 {
        return;
    }
    let turn_slot = fc.vtable().resolved_traits().iter().find_map(|(name, _, prop)| {
        if let Property::Slot { slot_id } = *prop
            && name == WStr::from_units(b"turnCount")
        {
            Some(slot_id)
        } else {
            None
        }
    });
    let mut updated_turn: Option<i32> = None;
    if let Some(slot_id) = turn_slot
        && let Some(old_turn) = val_to_i64(fc.get_slot(slot_id))
    {
        let new_turn = old_turn
            .saturating_add(delta as i64)
            .min(i64::from(i32::MAX)) as i32;
        let _ = fc.set_slot(slot_id, Value::Integer(new_turn), activation);
        updated_turn = Some(new_turn);
    }

    let Some(new_turn) = updated_turn else {
        return;
    };
    let display_turn = new_turn.saturating_add(extra_display_offset);

    if let Some(Value::Object(panel)) = visual_slot(fc, b"fightPanel") {
        // 1. Sync any turn/round/count int slot on `_defaultFightUI` (`FightTurnUIProxy`).
        if let Some(Value::Object(ui_proxy)) = visual_slot(panel, b"_defaultFightUI") {
            let traits: Vec<(String, usize)> = ui_proxy
                .vtable()
                .resolved_traits()
                .iter()
                .filter_map(|(name, _, prop)| {
                    if let Property::Slot { slot_id } = *prop {
                        Some((name.to_utf8_lossy().into_owned(), slot_id))
                    } else {
                        None
                    }
                })
                .collect();
            for (slot_name, slot_id) in &traits {
                let lower = slot_name.to_ascii_lowercase();
                if (lower.contains("turn") || lower.contains("round") || lower.contains("count"))
                    && matches!(
                        ui_proxy.get_slot(*slot_id),
                        Value::Integer(_) | Value::Number(_)
                    )
                {
                    let _ = ui_proxy.set_slot(*slot_id, Value::Integer(new_turn), activation);
                }
            }
        }

        // 2. Directly update the visible `EditText` inside `panel.uiLayer.mcDefaultFightUI`
        //    (`uiLayer` is a `private var` on `FightPanel`, so it must be read via `visual_slot`).
        if let Some(Value::Object(ui_layer)) = visual_slot(panel, b"uiLayer")
            && let Some(Value::Object(mc_default)) =
                get_prop(ui_layer, "mcDefaultFightUI", activation)
            && let Some(dobj) = mc_default.as_display_object()
            && let Some(cont) = dobj.as_container()
        {
            sync_turn_hud_text(cont, display_turn, 0, activation.context);
        }
    }
}

/// Fast Big-Bleed Hook 1: when `FightController.handle()` is about to dequeue the next item
/// and `_processQueue` has >= 2 `RSPN_BATTLE_NEXT_TURN` (`_cmd == 2402`) turns piled up in its
/// safe playback prefix (including interleaved `2423` PmStatus / `2411` UseSkill entries),
/// collapse the intermediate turns into `[latest_status_before_last_turn, last_2402, ...rest]`
/// so `turnCount` and boss HP stay synced with server dispatch in real time without queue bloat.
fn fast_big_bleed_coalesce_turns<'gc>(
    fc: Object<'gc>,
    activation: &mut Activation<'_, 'gc>,
) {
    let Some(queue_obj) = fight_controller_queue(fc) else {
        return;
    };
    let len = match queue_obj.as_array_storage() {
        Some(st) => st.length(),
        None => return,
    };
    if len < 2 {
        return;
    }

    // Scan safe prefix from index 0 until the first Critical entry.
    let mut turns_found = 0usize;
    let mut last_2402_idx = 0usize;
    let mut latest_state_idx: Option<usize> = None;
    let mut state_before_last_2402: Option<usize> = None;

    for i in 0..len {
        let item = queue_obj
            .as_array_storage()
            .and_then(|st| st.get(i))
            .unwrap_or(Value::Undefined);
        match classify_queue_entry(item, activation) {
            QueueEntryKind::NextTurn => {
                turns_found += 1;
                last_2402_idx = i;
                state_before_last_2402 = latest_state_idx;
            }
            QueueEntryKind::PmStatus => {
                latest_state_idx = Some(i);
            }
            QueueEntryKind::SafePlayback => {
                if latest_state_idx.is_none() {
                    latest_state_idx = Some(i);
                }
            }
            QueueEntryKind::Critical => break,
        }
    }
    if turns_found < 2 {
        return;
    }

    let dropped_turns = turns_found - 1;
    let mut dropped_items = 0usize;

    // Rebuild `_processQueue`: keep `[state_before_last_2402 (if any), last_2402_idx, (last_2402_idx+1)..len]`.
    if let Some(mut storage) = queue_obj.as_array_storage_mut(activation.gc()) {
        let tail_len = len.saturating_sub(last_2402_idx + 1);
        let mut remaining = Vec::with_capacity(tail_len + 2);
        if let Some(st_idx) = state_before_last_2402
            && st_idx < last_2402_idx
            && let Some(v) = storage.get(st_idx)
        {
            remaining.push(v);
        }
        if let Some(v) = storage.get(last_2402_idx) {
            remaining.push(v);
        }
        for i in (last_2402_idx + 1)..len {
            if let Some(v) = storage.get(i) {
                remaining.push(v);
            }
        }
        dropped_items = len.saturating_sub(remaining.len());
        storage.set_length(0);
        for v in remaining {
            storage.push(v);
        }
    } else {
        return;
    }

    advance_fight_turn_count(fc, dropped_turns, 2, activation);

    if dropped_turns >= 10 {
        tracing::info!(
            target: "aola_battle",
            dropped_turns,
            dropped_items,
            remaining = len.saturating_sub(dropped_items),
            "fast_big_bleed: coalesced backlogged turns in real time"
        );
    }
}

/// Fast Big-Bleed Hook 2: right after `FightController.onFinish` / `onFinishBefore` pushes
/// the server-authoritative `RSPN_FIN_BATTLE` entry onto the back of `_processQueue`,
/// if there are backlogged intermediate turns ahead of it, count any remaining `2402` turns
/// into `turnCount`, drop the backlog, and keep only `RSPN_FIN_BATTLE` so settlement triggers immediately.
fn fast_big_bleed_jump_to_finish<'gc>(
    fc: Object<'gc>,
    activation: &mut Activation<'_, 'gc>,
) {
    let Some(queue_obj) = fight_controller_queue(fc) else {
        return;
    };
    let len = match queue_obj.as_array_storage() {
        Some(st) => st.length(),
        None => return,
    };
    if len <= 1 {
        return;
    }

    // Count remaining `2402` turns in `[0..len-1]` so `turnCount` reflects the true final turn,
    // and sample the first few entries if a large backlog still accumulated.
    let mut dropped_turns = 0usize;
    let mut sample_cmds = Vec::new();
    for i in 0..(len - 1) {
        let item = queue_obj
            .as_array_storage()
            .and_then(|st| st.get(i))
            .unwrap_or(Value::Undefined);
        if classify_queue_entry(item, activation) == QueueEntryKind::NextTurn {
            dropped_turns += 1;
        }
        if len > 50 && i < 6 {
            if let Value::Object(o) = item {
                let c = get_prop(o, "cmd", activation)
                    .and_then(val_to_string)
                    .unwrap_or_default();
                let pc = get_prop(o, "params", activation)
                    .and_then(|v| match v {
                        Value::Object(p) => get_prop(p, "_cmd", activation).and_then(val_to_string),
                        _ => None,
                    })
                    .unwrap_or_default();
                sample_cmds.push(format!("{c}({pc})"));
            }
        }
    }

    let skipped = {
        let Some(mut storage) = queue_obj.as_array_storage_mut(activation.gc()) else {
            return;
        };
        let fin_entry = storage.pop();
        if matches!(fin_entry, Value::Object(_)) {
            let sk = storage.length();
            storage.set_length(0);
            storage.push(fin_entry);
            Some(sk)
        } else {
            // Safety fallback: restore popped value if unexpected.
            storage.push(fin_entry);
            None
        }
    };
    if let Some(skipped) = skipped {
        advance_fight_turn_count(fc, dropped_turns, 1, activation);
        tracing::info!(
            target: "aola_battle",
            skipped,
            dropped_turns,
            sample = %sample_cmds.join(","),
            "fast_big_bleed: skipped backlogged turns directly to RSPN_FIN_BATTLE"
        );
    }
}

/// Walks the top display-list layers on `stage` and removes stuck floating tooltip /
/// toast boxes (e.g. `SkillTip`, `ToolTip`, `SimpleTip`, `TipLayer` children) that were
/// left behind by rapid clicks or battle transitions.
fn clear_stuck_tooltips<'gc>(context: &mut UpdateContext<'gc>) {
    use crate::display_object::{DisplayObject, DisplayObjectContainer, TDisplayObjectContainer};

    fn collect_tips<'gc>(
        parent: DisplayObjectContainer<'gc>,
        parent_is_tip_layer: bool,
        depth: u8,
        out: &mut Vec<(DisplayObjectContainer<'gc>, DisplayObject<'gc>, String)>,
    ) {
        if depth > 6 {
            return;
        }
        let children: Vec<DisplayObject<'gc>> = parent.iter_render_list().collect();
        for child in children {
            let cls_lower = child
                .object2()
                .map(|o| {
                    o.instance_class()
                        .name()
                        .local_name()
                        .to_utf8_lossy()
                        .to_ascii_lowercase()
                })
                .unwrap_or_default();
            let name_lower = child
                .name()
                .map(|n| n.to_utf8_lossy().to_ascii_lowercase())
                .unwrap_or_default();

            if parent_is_tip_layer {
                out.push((parent, child, format!("{cls_lower}({name_lower})")));
                continue;
            }

            let is_tip_layer = cls_lower.contains("tiplayer")
                || cls_lower.contains("layertip")
                || name_lower.contains("tiplayer")
                || name_lower.contains("layertip");

            let is_tip_box = !is_tip_layer
                && (cls_lower.contains("tooltip")
                    || cls_lower.contains("tips")
                    || cls_lower.contains("simpletip")
                    || cls_lower.contains("skilltip")
                    || cls_lower.contains("fighttip")
                    || cls_lower.contains("floattip")
                    || cls_lower.contains("texttip")
                    || cls_lower.contains("basetip")
                    || cls_lower.contains("tipview")
                    || cls_lower.contains("tippanel")
                    || cls_lower.contains("tipbox")
                    || cls_lower.contains("tipsprite"))
                && !cls_lower.contains("btn")
                && !cls_lower.contains("button")
                && !cls_lower.contains("manager")
                && !cls_lower.contains("bubble")
                && !cls_lower.contains("fleet")
                && !cls_lower.contains("icon");

            if is_tip_box {
                out.push((parent, child, format!("{cls_lower}({name_lower})")));
                continue;
            }

            // Direct overlay children added to `stage` after the root SWF (e.g. generic `Sprite`
            // skill description / PP warning boxes floating above the game) that contain a TextField.
            if depth == 0 && (cls_lower == "sprite" || cls_lower == "movieclip") {
                let has_text = child.as_container().is_some_and(|c| {
                    c.iter_render_list().any(|gc| gc.as_edit_text().is_some())
                });
                if has_text {
                    out.push((parent, child, format!("stage:{cls_lower}({name_lower})")));
                    continue;
                }
            }

            if let Some(sub) = child.as_container() {
                collect_tips(sub, is_tip_layer, depth + 1, out);
            }
        }
    }

    let mut to_remove = Vec::new();
    let stage_container: DisplayObjectContainer<'gc> = context.stage.into();
    collect_tips(stage_container, false, 0, &mut to_remove);
    if to_remove.is_empty() {
        let mut top_classes = Vec::new();
        for c in stage_container.iter_render_list() {
            let cls = c
                .object2()
                .map(|o| o.instance_class().name().local_name().to_utf8_lossy().into_owned())
                .unwrap_or_else(|| "?".to_string());
            let nm = c.name().map(|n| n.to_utf8_lossy().into_owned()).unwrap_or_default();
            top_classes.push(format!("{cls}({nm})"));
            if let Some(sub) = c.as_container() {
                for sc in sub.iter_render_list() {
                    let scls = sc
                        .object2()
                        .map(|o| o.instance_class().name().local_name().to_utf8_lossy().into_owned())
                        .unwrap_or_else(|| "?".to_string());
                    let snm = sc.name().map(|n| n.to_utf8_lossy().into_owned()).unwrap_or_default();
                    if top_classes.len() < 40 {
                        top_classes.push(format!("  {cls}>{scls}({snm})"));
                    }
                }
            }
        }
        tracing::info!(target: "aola_battle", layers = %top_classes.join(", "), "clear_stuck_tooltips found 0 matching tips");
    }
    let count = to_remove.len();
    for (mut parent, child, label) in to_remove {
        tracing::info!(target: "aola_battle", tooltip = %label, "cleared stuck tooltip");
        parent.remove_child(context, child);
    }
    if count > 0 {
        tracing::info!(target: "aola_battle", count, "clear_stuck_tooltips completed");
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

    // 1b. Custom script timed action dispatch (`Send` / `Scene` / `Panel` / `ClearLoading`)
    while let Some(action) = aola_packet_tap::take_due_script_action() {
        match action.kind {
            aola_packet_tap::ScriptActionKind::Send { id, cmd, param } => {
                if let Some(ssc) = context.avm2.aola_socket_server {
                    let mut activation = Activation::from_nothing(context);
                    let cmd_str = AvmString::new_utf8(activation.gc(), &cmd);
                    let param_val = json_to_avm2(&param, &mut activation);
                    let args = [Value::Integer(id), Value::String(cmd_str), param_val];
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
            aola_packet_tap::ScriptActionKind::Scene(scene_key) => {
                aola_packet_tap::queue_scene_teleport(scene_key);
            }
            aola_packet_tap::ScriptActionKind::Panel {
                file,
                cls,
                show_panel_data,
            } => {
                let _ = aola_packet_tap::queue_open_activity(file, cls, show_panel_data);
            }
            aola_packet_tap::ScriptActionKind::ClearLoading => {
                aola_packet_tap::request_clear_loading();
            }
            aola_packet_tap::ScriptActionKind::StatusNote(_) => {}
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

    // 5. All-Activities panel open (`mmo.play.activity.helper.Panel_Helper.loadResAndShow(file, cls, data?)`)
    if let Some(req) = aola_packet_tap::take_pending_activity_open() {
        let domain = context
            .avm2
            .aola_game_domain
            .unwrap_or_else(|| context.avm2.stage_domain());
        let mut activation = Activation::from_nothing(context);
        let helper_name =
            AvmString::new_utf8(activation.gc(), "mmo.play.activity.helper.Panel_Helper");
        let helper_val = domain
            .get_defined_value_handling_vector(&mut activation, helper_name)
            .or_else(|_| {
                let stage_dom = activation.avm2().stage_domain();
                stage_dom.get_defined_value_handling_vector(&mut activation, helper_name)
            });
        if let Ok(helper_cls) = helper_val {
            let file_val = Value::String(AvmString::new_utf8(activation.gc(), &req.file));
            let cls_val = Value::String(AvmString::new_utf8(activation.gc(), &req.cls));
            let mn = Multiname::new(
                activation.avm2().find_public_namespace(),
                AvmString::new_utf8(activation.gc(), "loadResAndShow"),
            );
            if req.show_panel_data.is_empty() {
                let args = [file_val, cls_val];
                let _ = helper_cls.call_property(
                    &mn,
                    FunctionArgs::from_slice(&args),
                    &mut activation,
                );
            } else {
                let mut map = serde_json::Map::new();
                let tokens: Vec<&str> = req.show_panel_data.split('_').collect();
                for pair in tokens.chunks_exact(2) {
                    if let Ok(n) = pair[1].parse::<i64>() {
                        map.insert(pair[0].to_string(), JsonValue::Number(n.into()));
                    } else {
                        map.insert(pair[0].to_string(), JsonValue::String(pair[1].to_string()));
                    }
                }
                let data_val = json_to_avm2(&JsonValue::Object(map), &mut activation);
                let args = [file_val, cls_val, data_val];
                let _ = helper_cls.call_property(
                    &mn,
                    FunctionArgs::from_slice(&args),
                    &mut activation,
                );
            }
        }
    }

    // 6. Clear stuck loading spinner / modal overlay (`ProgressFullSprite` + `ModalDialogManager`)
    if aola_packet_tap::take_clear_loading_request() {
        let domain = context
            .avm2
            .aola_game_domain
            .unwrap_or_else(|| context.avm2.stage_domain());
        let mut activation = Activation::from_nothing(context);
        let pub_ns = activation.avm2().find_public_namespace();

        // 6a. `mmo.common.ProgressFullSprite.close()` & `.unlockScreen()`
        let pfs_name = AvmString::new_utf8(activation.gc(), "mmo.common.ProgressFullSprite");
        if let Ok(pfs_cls) = domain
            .get_defined_value_handling_vector(&mut activation, pfs_name)
            .or_else(|_| {
                let stage_dom = activation.avm2().stage_domain();
                stage_dom.get_defined_value_handling_vector(&mut activation, pfs_name)
            })
        {
            let close_mn = Multiname::new(pub_ns, AvmString::new_utf8(activation.gc(), "close"));
            let _ = pfs_cls.call_property(&close_mn, FunctionArgs::empty(), &mut activation);
            let unlock_mn =
                Multiname::new(pub_ns, AvmString::new_utf8(activation.gc(), "unlockScreen"));
            let _ = pfs_cls.call_property(&unlock_mn, FunctionArgs::empty(), &mut activation);
        }

        // 6b. `mmo.common.utils.panel.modaldialog.ModalDialogManager.getInstance().clearAll()`
        let mdm_name = AvmString::new_utf8(
            activation.gc(),
            "mmo.common.utils.panel.modaldialog.ModalDialogManager",
        );
        if let Ok(mdm_cls) = domain
            .get_defined_value_handling_vector(&mut activation, mdm_name)
            .or_else(|_| {
                let stage_dom = activation.avm2().stage_domain();
                stage_dom.get_defined_value_handling_vector(&mut activation, mdm_name)
            })
        {
            let get_inst_mn =
                Multiname::new(pub_ns, AvmString::new_utf8(activation.gc(), "getInstance"));
            if let Ok(inst) =
                mdm_cls.call_property(&get_inst_mn, FunctionArgs::empty(), &mut activation)
            {
                let clear_mn =
                    Multiname::new(pub_ns, AvmString::new_utf8(activation.gc(), "clearAll"));
                let _ = inst.call_property(&clear_mn, FunctionArgs::empty(), &mut activation);
            }
        }

        // 6c. Clear stuck floating tooltip / toast boxes (`*Tip*` / `TipLayer` children) on stage
        clear_stuck_tooltips(context);
    }

    // 7. Authoritative live battle snapshot (only polled when F1 panel is actively consuming it!)
    let Some(fd) = context.avm2.aola_fight_data else {
        return;
    };
    if !aola_packet_tap::is_battle_snapshot_consumer_active() {
        return;
    }
    thread_local! {
        static LAST_POLL: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    }
    let now = Instant::now();
    let should_poll = LAST_POLL.with(|c| {
        if c.get()
            .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(250))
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
