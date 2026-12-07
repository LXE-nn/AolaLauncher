use super::method::{Method, MethodKind};
use super::{TObject, Value, property::Property};
use super::function::FunctionArgs;
use super::{Activation, Error};

pub(crate) fn skip_item_movie<'gc>(
    method: Method<'gc>,
    receiver: Value<'gc>,
    args: FunctionArgs<'_, 'gc>,
    activation: &mut Activation<'_, 'gc>,
) -> Option<Result<Value<'gc>, Error<'gc>>> {
    let visuals = crate::battle_visuals::options();
    if !(visuals.item_movie
        || visuals.passive_followup
        || visuals.contract_attack
        || visuals.bg_switch
        || visuals.skip_skill_movie)
        || !activation.context.root_swf.url().starts_with("https://aola.100bt.com/play/")
        || !matches!(method.method_kind(), MethodKind::Bytecode { .. })
    {
        return None;
    }

    // 0. Guard already in-flight async `BackGroundAppearMovie*` resource callbacks
    //    if `bg_switch` was enabled mid-battle so `_sceneBack` is never removed.
    if visuals.bg_switch && method.bound_class().is_none() {
        let values = args.to_slice();
        if values.len() == 1
            && let Value::Object(arg_obj) = values[0]
            && arg_obj
                .instance_class()
                .name()
                .local_name()
                .to_utf8_lossy()
                .starts_with("BackGroundAppearMovie")
        {
            tracing::info!(
                target: "aola_battle",
                "blocked in-flight BackGroundAppearMovie callback to preserve base background"
            );
            return Some(Ok(Value::Undefined));
        }
    }

    let object = receiver.as_object()?;

    // Static methods on helper classes
    if let Some(cls_obj) = object.as_class_object() {
        let name = cls_obj.inner_class_definition().name();
        let local_name = name.local_name();
        let local = local_name.to_utf8_lossy();
        let pkg_uri = name.namespace().as_uri_opt()?;
        let pkg = pkg_uri.to_utf8_lossy();

        // 1. Item use movie (`UseItemMovieHelper.getRevertMovie(url, callback)`)
        if visuals.item_movie
            && local == "UseItemMovieHelper"
            && pkg == "mmo.petfightnew.common.helper"
        {
            let table = object.vtable();
            let is_visual_loader = table.resolved_traits().iter().any(|(name, _, property)| {
                matches!(*property, Property::Method { disp_id } if
                    name.to_utf8_lossy() == "getRevertMovie" && table.get_method(disp_id) == Some(method))
            });
            if !is_visual_loader {
                return None;
            }
            let values = args.to_slice();
            let [Value::String(_), callback @ Value::Object(function)] = values.as_ref() else {
                return None;
            };
            function.as_function_object()?;
            tracing::info!(target: "aola_battle", "item movie continuing without visual asset");
            let callback_args = [Value::Null];
            return Some(
                callback
                    .call(activation, Value::Null, FunctionArgs::from_slice(&callback_args))
                    .map(|_| Value::Undefined),
            );
        }

        // 2. Qi passive followup (`GQWanyuZhichaoEffectHelper.playAttackMovie(layer, locaId, raceId, endFunc)`)
        // 3. Dream Contract extra attack (`GQMenghuanDiyueEffectHelper.playAttackMovie(layer, locaId, raceId, endFunc)`)
        let is_qi = visuals.passive_followup
            && local == "GQWanyuZhichaoEffectHelper"
            && pkg == "mmo.petfightnew.common.util";
        let is_contract = visuals.contract_attack
            && local == "GQMenghuanDiyueEffectHelper"
            && pkg == "mmo.petfightnew.common.util";
        if is_qi || is_contract {
            let table = object.vtable();
            let is_play_attack = table.resolved_traits().iter().any(|(name, _, property)| {
                matches!(*property, Property::Method { disp_id } if
                    name.to_utf8_lossy() == "playAttackMovie" && table.get_method(disp_id) == Some(method))
            });
            if !is_play_attack {
                return None;
            }
            let values = args.to_slice();
            if values.len() < 4 {
                return None;
            }
            let end_func = values[3];
            if let Value::Object(func_obj) = end_func {
                func_obj.as_function_object()?;
                tracing::info!(
                    target: "aola_battle",
                    "skipping {}::playAttackMovie with immediate callback",
                    local
                );
                return Some(
                    end_func
                        .call(activation, Value::Null, FunctionArgs::empty())
                        .map(|_| Value::Undefined),
                );
            }
            return Some(Ok(Value::Undefined));
        }

        return None;
    }

    // Instance methods on battle handlers / controllers
    let inst_name = object.instance_class().name();
    let local_name = inst_name.local_name();
    let local = local_name.to_utf8_lossy();
    let pkg_uri = inst_name.namespace().as_uri_opt()?;
    let pkg = pkg_uri.to_utf8_lossy();

    // 4. Block battle background switching (`BackGroundViewHandler::changeSkillBackGround`)
    //    while keeping `setSkillBackGroundIcon` (field name, icon, tips) and `_sceneBack` intact.
    if visuals.bg_switch
        && local == "BackGroundViewHandler"
        && pkg == "mmo.petfightnew.common.handler"
    {
        let table = object.vtable();
        let is_change_bg = table.resolved_traits().iter().any(|(name, _, property)| {
            matches!(*property, Property::Method { disp_id } if
                name.to_utf8_lossy() == "changeSkillBackGround" && table.get_method(disp_id) == Some(method))
        });
        if is_change_bg {
            tracing::info!(
                target: "aola_battle",
                "blocked BackGroundViewHandler::changeSkillBackGround to preserve base background"
            );
            return Some(Ok(Value::Undefined));
        }
    }

    // 5. Eliminate `UseSkill::handleSkillEnd()` multi-hit `delayDo` tail wait (0.5-1.8s)
    //    and `handleGQWanyuZhichaoEffect`'s orphan `delayDo(15, setDefendView)` timer.
    if (visuals.skip_skill_movie || visuals.passive_followup || visuals.contract_attack)
        && local == "UseSkill"
        && pkg == "mmo.petfightnew.common.fightcontroller"
    {
        let table = object.vtable();
        for (name, _, property) in table.resolved_traits().iter() {
            let Property::Method { disp_id } = *property else {
                continue;
            };
            if table.get_method(disp_id) != Some(method) {
                continue;
            }
            let m = name.to_utf8_lossy();
            if m == "checkIsMultipleHit" {
                return Some(Ok(Value::Bool(false)));
            }
            if visuals.passive_followup && m == "delayDo" {
                let values = args.to_slice();
                if matches!(values.first(), Some(Value::Integer(15))) {
                    return Some(Ok(Value::Undefined));
                }
            }
            break;
        }
    }

    None
}

pub(crate) fn skill_movie_option<'gc>(
    method: Method<'gc>,
    name: &crate::string::WStr,
    value: Value<'gc>,
    origin: &str,
) -> Value<'gc> {
    if !matches!(value, Value::Bool(false))
        || name != crate::string::WStr::from_units(b"isDebugSkipFightMv")
        || !origin.starts_with("https://aola.100bt.com/play/")
    {
        return value;
    }
    let Some(class) = method.bound_class() else {
        return value;
    };
    let class_name = class.name();
    if class_name.local_name().to_utf8_lossy() != "UseSkill"
        || !class_name.namespace().as_uri_opt().is_some_and(|package| {
            package.to_utf8_lossy() == "mmo.petfightnew.common.fightcontroller"
        })
    {
        return value;
    }
    let visuals = crate::battle_visuals::options();
    let table = class.vtable();
    let is_skip_target = table.resolved_traits().iter().any(|(name, _, property)| {
        if let Property::Method { disp_id } = *property
            && table.get_method(disp_id) == Some(method)
        {
            let m = name.to_utf8_lossy();
            (visuals.skip_skill_movie && m == "handleMovie")
                || (visuals.passive_followup && m == "handleGQWanyuZhichaoEffect")
                || (visuals.contract_attack && m == "handleGQMenghuanDiyueEffect")
        } else {
            false
        }
    });
    if is_skip_target {
        tracing::info!(target: "aola_battle", "skill movie using existing skip branch");
        Value::Bool(true)
    } else {
        value
    }
}

pub(crate) fn trace_skill_method<'gc>(method: Method<'gc>, receiver: Value<'gc>, origin: &str) {
    if !crate::battle_visuals::probe_active()
        || !origin.starts_with("https://aola.100bt.com/play/")
        || !matches!(method.method_kind(), MethodKind::Bytecode { .. })
    {
        return;
    }
    let Some(object) = receiver.as_object() else {
        return;
    };
    let name = object.instance_class().name();
    let local = name.local_name();
    let namespace = name.namespace().as_uri_opt();
    let Some(package) = namespace else { return };
    let pkg_str = package.to_utf8_lossy();
    let local_str = local.to_utf8_lossy();
    let vtable = object.vtable();

    // Probe-only discovery of battle controllers (Qi, Contract, Background, BitmapMovieClip).
    if pkg_str.starts_with("mmo.gqpet.")
        || pkg_str.starts_with("mmo.petfightnew.common.fightcontroller")
        || pkg_str.starts_with("mmo.petfightnew.common.background")
        || pkg_str == "mmo.petfight"
        || (pkg_str == "mmo.common.bitmapmovie" && local_str == "BitmapMovieClip")
    {
        thread_local! {
            static SEEN_CALLS: std::cell::RefCell<std::collections::HashSet<(String, String)>> =
                Default::default();
            static DUMPED_BMC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        if pkg_str == "mmo.common.bitmapmovie"
            && local_str == "BitmapMovieClip"
            && !DUMPED_BMC.get()
        {
            DUMPED_BMC.set(true);
            let mut slots = Vec::new();
            let mut methods_list = Vec::new();
            for (tname, _, prop) in vtable.resolved_traits().iter() {
                match *prop {
                    Property::Slot { .. } => slots.push(tname.to_utf8_lossy().into_owned()),
                    Property::Method { .. } => methods_list.push(tname.to_utf8_lossy().into_owned()),
                    _ => {}
                }
            }
            tracing::info!(
                target: "aola_battle",
                "BitmapMovieClip traits slots=[{}] methods=[{}]",
                slots.join(","),
                methods_list.join(",")
            );
        }
        for (mname, _, prop) in vtable.resolved_traits().iter() {
            let Property::Method { disp_id } = *prop else {
                continue;
            };
            if vtable.get_method(disp_id) == Some(method) {
                let full_cls = format!("{pkg_str}.{local_str}");
                let m = mname.to_utf8_lossy().into_owned();
                SEEN_CALLS.with_borrow_mut(|seen| {
                    if seen.len() < 300 && seen.insert((full_cls.clone(), m.clone())) {
                        tracing::info!(target: "aola_battle", "ctrl_call {full_cls}::{m}");
                    }
                });
                break;
            }
        }
    }

    let methods: &[&str] = match (pkg_str.as_ref(), local_str.as_ref()) {
        ("mmo.petfightnew.common.fightcontroller", "UseSkill") => &[
            "handleUseSkill", "handleDatas", "handleMovie", "onMove", "onAttackEnd",
            "refreshInfos", "handleSkillEnd", "afterSkillUseEnd",
        ],
        ("mmo.petfightnew.common", "FightController") => &["startHandle"],
        ("mmo.petfightnew.common.fightcontroller", "UseItem") => &["useItem"],
        ("mmo.petfightnew.common.fightcontroller", "SwitchPm") => &["switchPm", "showSwitchMc", "onSwitchEnd"],
        ("mmo.petfightnew.common.fightcontroller", "BattleNextTurn") => &["battleNextTurn"],
        ("mmo.petfightnew.common.fightcontroller", "FinBattle") => &["finBattle", "showEndFightPanel"],
        ("mmo.petfightnew.common.fightcontroller", "SummonPetProcessor") => &["summonPet"],
        ("mmo.petfightnew.common.skilleffect", "GQShenBingEffectHelper") => &["attack"],
        _ => return,
    };
    for (name, _, property) in vtable.resolved_traits().iter() {
        let Property::Method { disp_id } = *property else {
            continue;
        };
        if methods.contains(&name.to_utf8_lossy().as_ref())
            && vtable.get_method(disp_id) == Some(method)
        {
            let name = name.to_utf8_lossy();
            match name.as_ref() {
                "handleUseSkill" => crate::battle_visuals::mark_phase("skill"),
                "useItem" => crate::battle_visuals::mark_phase("item"),
                "switchPm" => crate::battle_visuals::mark_phase("switch"),
                "battleNextTurn" => crate::battle_visuals::mark_phase("next_turn"),
                "finBattle" => crate::battle_visuals::mark_phase("finish"),
                "summonPet" => crate::battle_visuals::mark_phase("summon"),
                "attack" => crate::battle_visuals::mark_phase("weapon_effect"),
                _ => {}
            }
            tracing::info!(target: "aola_battle", "skill flow {name}");
            break;
        }
    }
}

