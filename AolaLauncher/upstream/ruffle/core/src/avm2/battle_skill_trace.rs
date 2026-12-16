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
    use crate::string::WStr;
    let visuals = crate::battle_visuals::options();
    if !(visuals.item_movie
        || visuals.passive_followup
        || visuals.contract_attack
        || visuals.bg_switch
        || visuals.skip_skill_movie
        || visuals.appear_movie
        || visuals.switch_effect)
    {
        return None;
    }

    // 0. Guard already in-flight async `BackGroundAppearMovie*` resource callbacks
    //    if `bg_switch` was enabled mid-battle so `_sceneBack` is never removed.
    if visuals.bg_switch && args.len() == 1 && method.bound_class().is_none() {
        if let Value::Object(arg_obj) = args.get_at(0)
            && arg_obj
                .instance_class()
                .name()
                .local_name()
                .starts_with(WStr::from_units(b"BackGroundAppearMovie"))
            && activation.context.root_swf.url().starts_with("https://aola.100bt.com/play/")
        {
            tracing::debug!(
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
        match local_name.len() {
            18 | 26 | 27 => {}
            _ => return None,
        }
        let pkg_uri = name.namespace().as_uri_opt()?;
        if !activation.context.root_swf.url().starts_with("https://aola.100bt.com/play/") {
            return None;
        }

        // 1. Item use movie (`UseItemMovieHelper.getRevertMovie(url, callback)`)
        if visuals.item_movie
            && local_name == WStr::from_units(b"UseItemMovieHelper")
            && pkg_uri == WStr::from_units(b"mmo.petfightnew.common.helper")
        {
            let table = object.vtable();
            let is_visual_loader = table.resolved_traits().iter().any(|(name, _, property)| {
                matches!(*property, Property::Method { disp_id } if
                    name == WStr::from_units(b"getRevertMovie") && table.get_method(disp_id) == Some(method))
            });
            if !is_visual_loader {
                return None;
            }
            let values = args.to_slice();
            let [Value::String(_), callback @ Value::Object(function)] = values.as_ref() else {
                return None;
            };
            function.as_function_object()?;
            tracing::debug!(target: "aola_battle", "item movie continuing without visual asset");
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
            && local_name == WStr::from_units(b"GQWanyuZhichaoEffectHelper")
            && pkg_uri == WStr::from_units(b"mmo.petfightnew.common.util");
        let is_contract = visuals.contract_attack
            && local_name == WStr::from_units(b"GQMenghuanDiyueEffectHelper")
            && pkg_uri == WStr::from_units(b"mmo.petfightnew.common.util");
        if is_qi || is_contract {
            let table = object.vtable();
            let is_play_attack = table.resolved_traits().iter().any(|(name, _, property)| {
                matches!(*property, Property::Method { disp_id } if
                    name == WStr::from_units(b"playAttackMovie") && table.get_method(disp_id) == Some(method))
            });
            if !is_play_attack {
                return None;
            }
            if args.len() < 4 {
                return None;
            }
            let end_func = args.get_at(3);
            if let Value::Object(func_obj) = end_func {
                func_obj.as_function_object()?;
                tracing::debug!(
                    target: "aola_battle",
                    "skipping {}::playAttackMovie with immediate callback",
                    local_name.to_utf8_lossy()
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

    // Instance methods on battle handlers / controllers — fast integer length reject first!
    let inst_name = object.instance_class().name();
    let local_name = inst_name.local_name();
    match local_name.len() {
        8 | 13 | 14 | 21 => {}
        _ => return None,
    }
    let pkg_uri = inst_name.namespace().as_uri_opt()?;
    if !pkg_uri.starts_with(WStr::from_units(b"mmo.petfightnew.common"))
        || !activation.context.root_swf.url().starts_with("https://aola.100bt.com/play/")
    {
        return None;
    }

    // 4. Block battle background switching (`BackGroundViewHandler::changeSkillBackGround`)
    //    while keeping `setSkillBackGroundIcon` (field name, icon, tips) and `_sceneBack` intact.
    if visuals.bg_switch
        && local_name == WStr::from_units(b"BackGroundViewHandler")
        && pkg_uri == WStr::from_units(b"mmo.petfightnew.common.handler")
    {
        let table = object.vtable();
        let is_change_bg = table.resolved_traits().iter().any(|(name, _, property)| {
            matches!(*property, Property::Method { disp_id } if
                name == WStr::from_units(b"changeSkillBackGround") && table.get_method(disp_id) == Some(method))
        });
        if is_change_bg {
            tracing::debug!(
                target: "aola_battle",
                "blocked BackGroundViewHandler::changeSkillBackGround to preserve base background"
            );
            return Some(Ok(Value::Undefined));
        }
    }

    // 5. Eliminate `UseSkill::handleSkillEnd()` multi-hit `delayDo` tail wait (0.5-1.8s)
    //    and `handleGQWanyuZhichaoEffect`'s orphan `delayDo(15, setDefendView)` timer.
    if (visuals.skip_skill_movie || visuals.passive_followup || visuals.contract_attack)
        && local_name == WStr::from_units(b"UseSkill")
        && pkg_uri == WStr::from_units(b"mmo.petfightnew.common.fightcontroller")
    {
        let table = object.vtable();
        for (name, _, property) in table.resolved_traits().iter() {
            let Property::Method { disp_id } = *property else {
                continue;
            };
            if table.get_method(disp_id) != Some(method) {
                continue;
            }
            if name == WStr::from_units(b"checkIsMultipleHit") {
                return Some(Ok(Value::Bool(false)));
            }
            // Skip piling up `2 连击` / ShenYuanHuiXiang combo popups on `layerTop`.
            if visuals.skip_skill_movie && name == WStr::from_units(b"showComboMovie") {
                return Some(Ok(Value::Undefined));
            }
            // Instant attack phase (`UseSkill::playFight` / `onMove` -> `onEffectStart(null)` + `onAttackEnd()`):
            // Eliminates both `MoveUtil.move` TweenMax dash (200-400ms) and `MCPetContainer::attack()`
            // 15-frame (~500ms) animation wait, while running every official state update in exact order.
            if visuals.skip_skill_movie
                && (name == WStr::from_units(b"playFight") || name == WStr::from_units(b"onMove"))
            {
                let on_effect_start = table.resolved_traits().iter().find_map(|(n, _, p)| {
                    if let Property::Method { disp_id } = *p
                        && n == WStr::from_units(b"onEffectStart")
                    {
                        table.get_method(disp_id)
                    } else {
                        None
                    }
                });
                let on_attack_end = table.resolved_traits().iter().find_map(|(n, _, p)| {
                    if let Property::Method { disp_id } = *p
                        && n == WStr::from_units(b"onAttackEnd")
                    {
                        table.get_method(disp_id)
                    } else {
                        None
                    }
                });
                if let (Some(effect_m), Some(end_m)) = (on_effect_start, on_attack_end) {
                    let null_arg = [Value::Null];
                    tracing::debug!(
                        target: "aola_battle",
                        "skipping UseSkill::{} via direct onEffectStart(null) + onAttackEnd()",
                        name.to_utf8_lossy()
                    );
                    if let Err(err) = super::function::exec(
                        effect_m,
                        super::scope::ScopeChain::new(activation.domain()),
                        receiver,
                        None,
                        FunctionArgs::from_slice(&null_arg),
                        activation,
                        None,
                    ) {
                        return Some(Err(err));
                    }
                    return Some(
                        super::function::exec(
                            end_m,
                            super::scope::ScopeChain::new(activation.domain()),
                            receiver,
                            None,
                            FunctionArgs::empty(),
                            activation,
                            None,
                        )
                        .map(|_| Value::Undefined),
                    );
                }
            }
            if (visuals.skip_skill_movie || visuals.passive_followup)
                && name == WStr::from_units(b"delayDo")
            {
                let values = args.to_slice();
                // Line 581 of `UseSkill.as`: orphan `delayDo(15, setDefendView)` after Qi followup.
                if visuals.passive_followup && matches!(values.first(), Some(Value::Integer(15))) {
                    return Some(Ok(Value::Undefined));
                }
                // Line 1040 of `UseSkill.as`: `this.delayDo(18, this.playFight)` — 18-frame (0.6s)
                // frozen pause before every skill execution! Invoke `this.playFight()` immediately.
                if visuals.skip_skill_movie
                    && values.len() == 2
                    && matches!(values.first(), Some(Value::Integer(18)))
                    && let Value::Object(cb_obj) = values[1]
                    && cb_obj.as_function_object().is_some()
                {
                    tracing::debug!(
                        target: "aola_battle",
                        "skipping UseSkill::delayDo(18, playFight) for instant turn flow"
                    );
                    return Some(
                        values[1]
                            .call(activation, Value::Null, FunctionArgs::empty())
                            .map(|_| Value::Undefined),
                    );
                }
            }
            break;
        }
    }

    // 6. Instant pet switch for ALL eras (`SwitchPm::showSwitchMc(locaId:int)` -> direct
    //    `this.onSwitchEnd(locaId)`). Verified from `SwitchPm.as`: `onSwitchEnd` takes the exact
    //    `locaId:int` argument passed into `showSwitchMc`.
    if visuals.switch_effect
        && local_name == WStr::from_units(b"SwitchPm")
        && pkg_uri == WStr::from_units(b"mmo.petfightnew.common.fightcontroller")
    {
        let table = object.vtable();
        let is_show_switch = table.resolved_traits().iter().any(|(name, _, property)| {
            matches!(*property, Property::Method { disp_id } if
                name == WStr::from_units(b"showSwitchMc") && table.get_method(disp_id) == Some(method))
        });
        if is_show_switch && args.len() >= 1 {
            let loca_id = args.get_at(0);
            let on_end = table.resolved_traits().iter().find_map(|(name, _, property)| {
                if let Property::Method { disp_id } = *property
                    && name == WStr::from_units(b"onSwitchEnd")
                {
                    table.get_method(disp_id)
                } else {
                    None
                }
            });
            if let Some(cb_method) = on_end {
                let fwd = [loca_id];
                tracing::debug!(
                    target: "aola_battle",
                    "skipping SwitchPm::showSwitchMc via direct onSwitchEnd(locaId)"
                );
                return Some(
                    super::function::exec(
                        cb_method,
                        super::scope::ScopeChain::new(activation.domain()),
                        receiver,
                        None,
                        FunctionArgs::from_slice(&fwd),
                        activation,
                        None,
                    )
                    .map(|_| Value::Undefined),
                );
            }
        }
    }

    // 7. Instant appear for ALL eras (`ChangePetView.as` lines 144-184):
    //    AoYi (`getAoYiMovie`), Bargain (`getBargainMovie`), Degenerator (`showDegeneratorMovie`),
    //    Xinghui Juexing (`showXinghuiJuexingBigMovie`), Old-era (`showTalkMovie`), etc.
    //    All jump directly to `this.onTalkMoviePlayed()` (0 required args, verified from `ChangePetView.as`).
    if visuals.appear_movie
        && local_name == WStr::from_units(b"ChangePetView")
        && pkg_uri == WStr::from_units(b"mmo.petfightnew.common.fightcontroller")
    {
        let table = object.vtable();
        let is_appear_movie_method = table.resolved_traits().iter().any(|(name, _, property)| {
            if let Property::Method { disp_id } = *property
                && table.get_method(disp_id) == Some(method)
            {
                name == WStr::from_units(b"getAoYiMovie")
                    || name == WStr::from_units(b"getBargainMovie")
                    || name == WStr::from_units(b"showDegeneratorMovie")
                    || name == WStr::from_units(b"showXinghuiJuexingBigMovie")
                    || name == WStr::from_units(b"showTalkMovie")
                    || name == WStr::from_units(b"showXinghuiMovie")
                    || name == WStr::from_units(b"showGQMovie")
            } else {
                false
            }
        });
        if is_appear_movie_method {
            let has_cb = table.resolved_traits().iter().find_map(|(name, _, property)| {
                if let Property::Method { disp_id } = *property
                    && name == WStr::from_units(b"onTalkMoviePlayed")
                {
                    table.get_method(disp_id)
                } else {
                    None
                }
            });
            if let Some(cb_method) = has_cb {
                tracing::debug!(
                    target: "aola_battle",
                    "skipping ChangePetView appear movie via direct onTalkMoviePlayed()"
                );
                return Some(
                    super::function::exec(
                        cb_method,
                        super::scope::ScopeChain::new(activation.domain()),
                        receiver,
                        None,
                        FunctionArgs::empty(),
                        activation,
                        None,
                    )
                    .map(|_| Value::Undefined),
                );
            }
        }
    }

    // 8. Instant appear for ALL eras (`MCPetContainer::showAppearEffect()` -> direct
    //    `this.dispatchGotPet(this._loacId)`). Verified from `MCPetContainer.as` lines 151, 551-558,
    //    664-669: identical to the official `if (!this.isShowAppearEffect)` instant branch!
    if visuals.appear_movie
        && local_name == WStr::from_units(b"MCPetContainer")
        && pkg_uri == WStr::from_units(b"mmo.petfightnew.common")
    {
        let table = object.vtable();
        let is_show_appear = table.resolved_traits().iter().any(|(name, _, property)| {
            matches!(*property, Property::Method { disp_id } if
                name == WStr::from_units(b"showAppearEffect") && table.get_method(disp_id) == Some(method))
        });
        if is_show_appear {
            let loca_val = table.resolved_traits().iter().find_map(|(name, _, property)| {
                if let Property::Slot { slot_id } = *property
                    && name == WStr::from_units(b"_loacId")
                {
                    Some(object.get_slot(slot_id))
                } else {
                    None
                }
            });
            let dispatch_method = table.resolved_traits().iter().find_map(|(name, _, property)| {
                if let Property::Method { disp_id } = *property
                    && name == WStr::from_units(b"dispatchGotPet")
                {
                    table.get_method(disp_id)
                } else {
                    None
                }
            });
            if let (Some(loca_id), Some(cb_method)) = (loca_val, dispatch_method) {
                let fwd = [loca_id];
                tracing::debug!(
                    target: "aola_battle",
                    "skipping MCPetContainer::showAppearEffect via direct dispatchGotPet(_loacId)"
                );
                return Some(
                    super::function::exec(
                        cb_method,
                        super::scope::ScopeChain::new(activation.domain()),
                        receiver,
                        None,
                        FunctionArgs::from_slice(&fwd),
                        activation,
                        None,
                    )
                    .map(|_| Value::Undefined),
                );
            }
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
    // Fast-path filter on property name FIRST (zero allocation; rejects 99.99% of GetProperty ops).
    let is_appear_flag = name == crate::string::WStr::from_units(b"isShowAppearEffect");
    let is_skip_flag = !is_appear_flag && name == crate::string::WStr::from_units(b"isDebugSkipFightMv");
    let is_low_quality =
        !is_appear_flag && !is_skip_flag && name == crate::string::WStr::from_units(b"isLowQuality");
    if !is_appear_flag && !is_skip_flag && !is_low_quality {
        return value;
    }
    if !origin.starts_with("https://aola.100bt.com/play/") {
        return value;
    }
    let Some(class) = method.bound_class() else {
        return value;
    };
    let class_name = class.name();
    let Some(pkg_uri) = class_name.namespace().as_uri_opt() else {
        return value;
    };
    if !pkg_uri.starts_with(crate::string::WStr::from_units(b"mmo.petfightnew.common")) {
        return value;
    }
    let visuals = crate::battle_visuals::options();
    use crate::string::WStr;

    // `MCPetContainer.as` line 551:
    //   `if (this.isShowAppearEffect) { this.showAppearEffect(); } else { this.dispatchGotPet(this.locaId); }`
    // Returning `false` takes the game's own official instant-appear branch for EVERY pet
    // across ALL eras (classic, super, legend, yiciyuan, xinghui, degenerator, gq, summons).
    if is_appear_flag {
        if visuals.appear_movie
            && matches!(value, Value::Bool(true))
            && class_name.local_name() == WStr::from_units(b"MCPetContainer")
            && pkg_uri == WStr::from_units(b"mmo.petfightnew.common")
        {
            tracing::debug!(
                target: "aola_battle",
                "MCPetContainer::isShowAppearEffect -> false (instant all-era appear)"
            );
            return Value::Bool(false);
        }
        return value;
    }

    if !matches!(value, Value::Bool(false)) {
        return value;
    }

    // Activate the game's own built-in `FightData.instance.isLowQuality` instant-skip
    // branches inside battle controllers (`ChangePetView`, `SwitchPm`, `SummonPetProcessor`,
    // `UseSkill`, `StartMovie`) so pet switches and new-unit appearances are 100% instant
    // (0 SWF load, 0 frame wait) without lowering visual quality anywhere else!
    if is_low_quality {
        let wants_instant = visuals.appear_movie || visuals.switch_effect || visuals.opening;
        if wants_instant
            && (pkg_uri == WStr::from_units(b"mmo.petfightnew.common.fightcontroller")
                || pkg_uri == WStr::from_units(b"mmo.petfightnew.common.startmovie"))
        {
            return Value::Bool(true);
        }
        return value;
    }

    if class_name.local_name() != WStr::from_units(b"UseSkill")
        || pkg_uri != WStr::from_units(b"mmo.petfightnew.common.fightcontroller")
    {
        return value;
    }
    let table = class.vtable();
    let is_skip_target = table.resolved_traits().iter().any(|(name, _, property)| {
        if let Property::Method { disp_id } = *property
            && table.get_method(disp_id) == Some(method)
        {
            (visuals.skip_skill_movie && name == WStr::from_units(b"handleMovie"))
                || (visuals.passive_followup && name == WStr::from_units(b"handleGQWanyuZhichaoEffect"))
                || (visuals.contract_attack && name == WStr::from_units(b"handleGQMenghuanDiyueEffect"))
        } else {
            false
        }
    });
    if is_skip_target {
        tracing::debug!(target: "aola_battle", "skill movie using existing skip branch");
        Value::Bool(true)
    } else {
        value
    }
}

pub(crate) fn trace_skill_method<'gc>(method: Method<'gc>, receiver: Value<'gc>, origin: &str) {
    let probe = crate::battle_visuals::probe_active();
    if (!probe && crate::aola_local_appearance::sample_id() == 0)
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
    if probe && (pkg_str.starts_with("mmo.gqpet.")
        || pkg_str.starts_with("mmo.petfightnew.common.fightcontroller")
        || pkg_str.starts_with("mmo.petfightnew.common.background")
        || pkg_str == "mmo.petfight"
        || (pkg_str == "mmo.common.bitmapmovie" && local_str == "BitmapMovieClip"))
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
            crate::aola_local_appearance::phase_event("battle_flow", &format!("{local_str}::{name}"));
            if !probe { break; }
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

