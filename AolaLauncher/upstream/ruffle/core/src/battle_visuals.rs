use std::collections::{BTreeMap, HashSet};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

const SAMPLE_OBJECT_LIMIT: usize = 16_000;

static PROBE: LazyLock<bool> = LazyLock::new(|| {
    std::env::var_os("AOLA_BATTLE_VISUAL_PROBE").is_some_and(|value| value == "1")
});

static RECORD_UNBLOCKED: AtomicBool = AtomicBool::new(false);
static CUSTOM_BLOCKED: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static HAS_CUSTOM_BLOCKED: AtomicBool = AtomicBool::new(false);
static UNBLOCKED_RECORDS: LazyLock<Mutex<BTreeMap<String, UnblockedEffectRecord>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

#[derive(Clone, Debug)]
pub struct UnblockedEffectRecord {
    pub class: String,
    pub local: String,
    pub parent: String,
    pub frames: u16,
    pub hits: u32,
}

pub fn set_recording_unblocked(enabled: bool) {
    RECORD_UNBLOCKED.store(enabled, Ordering::Relaxed);
}

pub fn is_recording_unblocked() -> bool {
    RECORD_UNBLOCKED.load(Ordering::Relaxed)
}

pub fn set_custom_blocked(classes: impl IntoIterator<Item = String>) {
    if let Ok(mut guard) = CUSTOM_BLOCKED.lock() {
        guard.clear();
        for c in classes {
            let trimmed = c.trim();
            if !trimmed.is_empty() {
                guard.insert(trimmed.to_owned());
            }
        }
        HAS_CUSTOM_BLOCKED.store(!guard.is_empty(), Ordering::Relaxed);
    }
}

pub fn add_custom_blocked(class: &str) -> bool {
    let trimmed = class.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Ok(mut guard) = CUSTOM_BLOCKED.lock() {
        let inserted = guard.insert(trimmed.to_owned());
        HAS_CUSTOM_BLOCKED.store(!guard.is_empty(), Ordering::Relaxed);
        return inserted;
    }
    false
}

pub fn remove_custom_blocked(class: &str) -> bool {
    if let Ok(mut guard) = CUSTOM_BLOCKED.lock() {
        let removed = guard.remove(class.trim());
        HAS_CUSTOM_BLOCKED.store(!guard.is_empty(), Ordering::Relaxed);
        return removed;
    }
    false
}

pub fn list_custom_blocked() -> Vec<String> {
    if let Ok(guard) = CUSTOM_BLOCKED.lock() {
        let mut out: Vec<String> = guard.iter().cloned().collect();
        out.sort();
        return out;
    }
    Vec::new()
}

pub fn is_custom_blocked(class: &str, local: &str) -> bool {
    if !HAS_CUSTOM_BLOCKED.load(Ordering::Relaxed) {
        return false;
    }
    CUSTOM_BLOCKED
        .lock()
        .is_ok_and(|guard| guard.contains(class) || guard.contains(local))
}

pub fn has_custom_blocked() -> bool {
    HAS_CUSTOM_BLOCKED.load(Ordering::Relaxed)
}

pub fn list_unblocked_records() -> Vec<UnblockedEffectRecord> {
    if let Ok(guard) = UNBLOCKED_RECORDS.lock() {
        let mut out: Vec<UnblockedEffectRecord> = guard.values().cloned().collect();
        out.sort_by(|a, b| b.hits.cmp(&a.hits).then_with(|| a.class.cmp(&b.class)));
        return out;
    }
    Vec::new()
}

pub fn clear_unblocked_records() {
    if let Ok(mut guard) = UNBLOCKED_RECORDS.lock() {
        guard.clear();
    }
}

pub fn record_unblocked_clip(origin: &str, class: &str, local: &str, parent: &str, frames: u16) {
    if !RECORD_UNBLOCKED.load(Ordering::Relaxed)
        || frames <= 2
        || !origin.starts_with("https://aola.100bt.com/play/")
    {
        return;
    }
    // Exclude generic Flash containers, pet bodies, and static UI chrome.
    if class == "flash.display.MovieClip"
        || local == "BitmapMovieClip"
        || local == "MCPetContainer"
        || local.contains("FightPanel")
        || local.contains("SkillBtn")
        || local.contains("PetIcon")
        || local.contains("HpBar")
    {
        return;
    }
    let lc = class.to_ascii_lowercase();
    let lp = parent.to_ascii_lowercase();
    let looks_battle = [
        "petfight", "gqpet", "xinghui", "shenling", "shenbing", "appear", "switch",
        "hurt", "smoke", "effect", "attack", "summon", "skill", "transform", "movie",
    ]
    .iter()
    .any(|kw| lc.contains(kw) || lp.contains(kw));
    if !looks_battle {
        return;
    }
    if let Ok(mut guard) = UNBLOCKED_RECORDS.lock() {
        if let Some(rec) = guard.get_mut(class) {
            rec.hits = rec.hits.saturating_add(1);
            if frames > rec.frames {
                rec.frames = frames;
            }
        } else if guard.len() < 256 {
            tracing::info!(
                target: "aola_battle",
                "unblocked_effect class={class} local={local} parent={parent} frames={frames}"
            );
            guard.insert(
                class.to_owned(),
                UnblockedEffectRecord {
                    class: class.to_owned(),
                    local: local.to_owned(),
                    parent: parent.to_owned(),
                    frames,
                    hits: 1,
                },
            );
        }
    }
}

thread_local! {
    static SEEN: std::cell::RefCell<HashSet<(String, u16, String, String)>> = Default::default();
    static SAMPLE: Cell<Option<Sample>> = const { Cell::new(None) };
    static OPTIONS: Cell<Options> = Cell::new(Options::default());
    static HIDDEN: std::cell::RefCell<HashSet<String>> = Default::default();
    static POSES: std::cell::RefCell<HashSet<i32>> = Default::default();
}

#[derive(Clone, Copy)]
struct Sample {
    started: Instant,
    phase: u32,
    objects: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub opening: bool,
    pub appear_movie: bool,
    pub shenling_movie: bool,
    pub switch_effect: bool,
    pub bg_switch: bool,
    pub escape: bool,
    pub passive_followup: bool,
    pub contract_attack: bool,
    pub skip_skill_movie: bool,
    pub weapon_effect: bool,
    pub item_movie: bool,
    pub effects: bool,
    pub damage: bool,
    pub die_movie: bool,
    pub skill_name: bool,
    pub transform_effect: bool,
    pub standing_pose: bool,
    pub fast_big_bleed: bool,
}

impl Options {
    pub fn enabled(self) -> bool {
        self.opening
            || self.appear_movie
            || self.shenling_movie
            || self.switch_effect
            || self.bg_switch
            || self.escape
            || self.passive_followup
            || self.contract_attack
            || self.weapon_effect
            || self.effects
            || self.damage
            || self.die_movie
            || self.skill_name
            || self.transform_effect
            || has_custom_blocked()
    }

    pub fn matches_clip_name(self, name: &str) -> bool {
        if has_custom_blocked() {
            return true;
        }
        if self.bg_switch
            && (name.starts_with("BackGroundAppearMovie") || name == "GQcommonBackMv")
        {
            return true;
        }
        if self.appear_movie
            && (matches!(
                name,
                "GQAppearMovie"
                    | "XinghuiAppearMovie"
                    | "DegeneratorAppearMovie"
                    | "McAISuperPetAppear"
                    | "McMySuperPetAppear"
                    | "AoYiAppearMovie"
                    | "SuperSpiritAppearMovie"
            ) || name.contains("AppearMovie")
                || name.contains("AppearMv")
                || name.contains("AppearEffect")
                || name.contains("SuperPetAppear")
                || name.contains("SummonMovie")
                || name.contains("SummonMv"))
        {
            return true;
        }
        if self.shenling_movie
            && (name.starts_with("XingHuiShenLingAppearMv_")
                || name.starts_with("XingHuiShenLingGuardMv_")
                || name.starts_with("XingHuiShenLingAtAllMv_")
                || name.starts_with("XingHuiShenLing"))
        {
            return true;
        }
        if self.switch_effect
            && (name == "McMySwitch"
                || name.starts_with("McMySwitch")
                || name.starts_with("McOtherSwitch")
                || name.starts_with("McEnemySwitch")
                || name.starts_with("SwitchMovie")
                || name.starts_with("SwitchEffect"))
        {
            return true;
        }
        if self.weapon_effect && name.starts_with("ShenBingEffect_") {
            return true;
        }
        if self.effects
            && (name.contains("HurtMovie")
                || name.contains("HurtEffect")
                || name.starts_with("SmokeMovie"))
        {
            return true;
        }
        if self.transform_effect
            && (name == "ChangeToSuperSpiritMv"
                || name.contains("ChangeViewEffect")
                || name.contains("ChangeFormMv")
                || name.contains("TransformMv"))
        {
            return true;
        }
        if (self.passive_followup || self.contract_attack)
            && name.starts_with("Pet")
            && name.contains("Attack")
        {
            return true;
        }
        match name {
            "StartMovie" => self.opening,
            "McMyPetEscape" => self.escape,
            "NormalDecHp" | "StrongDecHp" | "ReallyDecHp" | "MultipleDecHp" | "AllHitHp" => {
                self.damage
            }
            "McPetDie" => self.die_movie,
            "McSkillName" => self.skill_name,
            _ => false,
        }
    }

    pub fn hides(self, origin: &str, class: &str, parent: &str) -> bool {
        if !origin.starts_with("https://aola.100bt.com/play/") {
            return false;
        }
        let local = class.rsplit('.').next().unwrap_or(class);
        if is_custom_blocked(class, local) {
            return true;
        }
        if self.opening
            && class == "mmo.petfightnew.movie.StartMovie"
            && parent == "mmo.petfightnew.common.startmovie.StartMovie"
        {
            return true;
        }
        if self.appear_movie
            && (matches!(
                class,
                "mmo.petfightnew.GQAppearMovie"
                    | "mmo.petfightnew.XinghuiAppearMovie"
                    | "mmo.petfightnew.DegeneratorAppearMovie"
                    | "mmo.petfightnew.McAISuperPetAppear"
                    | "mmo.petfightnew.McMySuperPetAppear"
                    | "mmo.petfightnew.AoYiAppearMovie"
                    | "mmo.petfightnew.SuperSpiritAppearMovie"
            ) || ((class.starts_with("mmo.petfightnew.")
                || class.starts_with("mmo.gqpet.")
                || class.starts_with("mmo.xinghuipet."))
                && (local.contains("AppearMovie")
                    || local.contains("AppearMv")
                    || local.contains("AppearEffect")
                    || local.contains("SuperPetAppear")
                    || local.contains("SummonMovie")
                    || local.contains("SummonMv"))))
        {
            return true;
        }
        if self.shenling_movie
            && (class.starts_with("mmo.xinghuipet.shenling.XingHuiShenLingAppearMv_")
                || class.starts_with("mmo.xinghuipet.shenling.XingHuiShenLingGuardMv_")
                || class.starts_with("mmo.xinghuipet.shenling.XingHuiShenLingAtAllMv_")
                || class.starts_with("mmo.xinghuipet.shenling.XingHuiShenLing"))
        {
            return true;
        }
        if self.switch_effect
            && (class == "mmo.petfightnew.McMySwitch"
                || (class.starts_with("mmo.petfightnew.")
                    && (local.starts_with("McMySwitch")
                        || local.starts_with("McOtherSwitch")
                        || local.starts_with("McEnemySwitch")
                        || local.starts_with("SwitchMovie")
                        || local.starts_with("SwitchEffect"))))
        {
            return true;
        }
        if self.bg_switch
            && (class.starts_with("BackGroundAppearMovie")
                || class == "mmo.petfight.GQcommonBackMv")
        {
            return true;
        }
        if self.escape && class == "mmo.petfightnew.McMyPetEscape" {
            return true;
        }
        if self.passive_followup
            && class.starts_with("mmo.gqpet.")
            && class.contains(".effect.")
            && !class.contains("diyue")
        {
            return true;
        }
        if self.contract_attack
            && class.starts_with("mmo.gqpet.")
            && class.contains("diyue")
            && class.contains(".effect.")
        {
            return true;
        }
        if self.weapon_effect
            && (class.starts_with("mmo.gqpet.shenbing.view.ShenBingEffect_")
                || local.starts_with("ShenBingEffect_"))
        {
            return true;
        }
        if self.effects
            && (matches!(
                class,
                "mmo.petfightnew.common.movies.GQHurtMovie"
                    | "mmo.petfightnew.common.movies.HurtMovie"
                    | "mmo.petfightnew.common.movies.SmokeMovie_Positive"
            ) || ((class.starts_with("mmo.petfightnew.") || class.starts_with("mmo.gqpet."))
                && (local.contains("HurtMovie")
                    || local.contains("HurtEffect")
                    || local.starts_with("SmokeMovie"))))
        {
            return true;
        }
        if self.damage
            && matches!(
                class,
                "mmo.petfightnew.common.useskill.NormalDecHp"
                    | "mmo.petfightnew.common.useskill.StrongDecHp"
                    | "mmo.petfightnew.common.useskill.ReallyDecHp"
                    | "mmo.petfightnew.common.useskill.MultipleDecHp"
                    | "mmo.petfightnew.common.useskill.AllHitHp"
            )
        {
            return true;
        }
        if self.die_movie && class == "mmo.petfightnew.McPetDie" {
            return true;
        }
        if self.skill_name && class == "mmo.petfightnew.common.McSkillName" {
            return true;
        }
        if self.transform_effect
            && (matches!(
                class,
                "mmo.petfightnew.common.ChangeToSuperSpiritMv"
                    | "mmo.petfightnew.common.DegeneratorGuiliChangeViewEffect"
            ) || ((class.starts_with("mmo.petfightnew.") || class.starts_with("mmo.gqpet."))
                && (local.contains("ChangeViewEffect")
                    || local.contains("ChangeFormMv")
                    || local.contains("TransformMv"))))
        {
            return true;
        }
        false
    }
}

pub fn options() -> Options {
    if probe_active() {
        return Options::default();
    }
    configured_options()
}

pub fn configured_options() -> Options {
    OPTIONS.get()
}

pub fn set_options(options: Options) {
    if OPTIONS.replace(options) != options {
        HIDDEN.with_borrow_mut(HashSet::clear);
        POSES.with_borrow_mut(HashSet::clear);
    }
}

pub fn observe_standing_pose(frame: i32) {
    if probe_enabled() && POSES.with_borrow_mut(|poses| poses.insert(frame)) {
        tracing::info!(target: "aola_battle", "rendered standing pose for attack action={frame}");
    }
}

pub fn observe_hidden(class: &str) {
    if probe_enabled() && HIDDEN.with_borrow_mut(|hidden| hidden.insert(class.to_owned())) {
        tracing::info!(target: "aola_battle", "suppressed visual class={class}");
    }
}

pub fn probe_enabled() -> bool {
    *PROBE
}

pub fn start_probe() {
    if !probe_active() {
        SEEN.with_borrow_mut(HashSet::clear);
        SAMPLE.set(Some(Sample { started: Instant::now(), phase: 0, objects: 0 }));
        tracing::info!(target: "aola_battle", "sample started");
    }
}

pub fn stop_probe() {
    if let Some(sample) = SAMPLE.take() {
        tracing::info!(target: "aola_battle", "sample stopped seconds={} phases={} objects={}",
            sample.started.elapsed().as_secs(), sample.phase, sample.objects);
        SEEN.with_borrow_mut(HashSet::clear);
    }
}

pub fn probe_active() -> bool {
    SAMPLE.get().is_some()
}

pub fn probe_elapsed_seconds() -> Option<u64> {
    SAMPLE.get().map(|sample| sample.started.elapsed().as_secs())
}

pub fn mark_phase(action: &'static str) {
    if let Some(mut sample) = SAMPLE.get() {
        sample.phase += 1;
        SAMPLE.set(Some(sample));
        SEEN.with_borrow_mut(HashSet::clear);
        tracing::info!(target: "aola_battle", "sample phase={} action={action}", sample.phase);
    }
}

pub fn relevant(asset: &str, class: &str, parent: &str) -> bool {
    [asset, class, parent].iter().any(|name| {
        let name = name.to_ascii_lowercase();
        ["fight", "battle", "skill", "effect"].iter().any(|term| name.contains(term))
    })
}

pub fn candidate_asset(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    let host = url.host_str()?;
    if !host.ends_with(".100bt.com") && !host.ends_with(".a0bi.com") {
        return None;
    }
    let filename = url.path_segments()?.next_back()?;
    let stem = filename.strip_suffix(".swf")?;
    if stem.len() > 100 || !stem.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-~".contains(&b)) {
        return None;
    }
    Some(filename.to_owned())
}

fn safe_class(class: &str) -> &str {
    if class.len() <= 160 && class.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:$".contains(&b)) { class } else { "unknown" }
}

pub fn observe(asset: String, id: u16, frames: u16, class: &str, parent: &str) {
    let sample = SAMPLE.get();
    if sample.is_some_and(|sample| sample.objects >= SAMPLE_OBJECT_LIMIT) {
        return;
    }
    let class = safe_class(class);
    let parent = safe_class(parent);
    SEEN.with_borrow_mut(|seen| {
        if seen.len() < 1024 && seen.insert((asset.clone(), id, class.to_owned(), parent.to_owned())) {
            let phase = sample.map(|sample| sample.phase);
            tracing::info!(target: "aola_battle", "display asset={} character={} frames={} class={} parent={} phase={phase:?}", asset, id, frames, class, parent);
            if let Some(mut sample) = sample {
                sample.objects += 1;
                SAMPLE.set(Some(sample));
                if sample.objects == SAMPLE_OBJECT_LIMIT {
                    tracing::info!(target: "aola_battle", "sample display limit reached");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_stays_active_and_restores_visual_options_on_stop() {
        let configured = Options { skip_skill_movie: true, ..Options::default() };
        set_options(configured);
        let started = Instant::now() - std::time::Duration::from_secs(30);
        SAMPLE.set(Some(Sample { started, phase: 0, objects: 0 }));
        assert!(probe_active());
        assert!(probe_elapsed_seconds().unwrap() >= 30);
        assert_eq!(options(), Options::default());

        observe("embedded".into(), 10, 2, "fixture.Effect", "fixture.Panel");
        observe("embedded".into(), 10, 2, "fixture.Effect", "fixture.Panel");
        assert_eq!(SAMPLE.get().unwrap().objects, 1);
        mark_phase("item");
        observe("embedded".into(), 10, 2, "fixture.Effect", "fixture.Panel");
        assert_eq!(SAMPLE.get().unwrap().objects, 2);

        stop_probe();
        assert!(!probe_active());
        assert_eq!(options(), configured);
    }

    #[test]
    fn selects_only_observed_battle_visuals() {
        let mut options = Options::default();
        let origin = "https://aola.100bt.com/play/start~2107300001.swf";
        let entry = "mmo.petfightnew.movie.StartMovie";
        let entry_parent = "mmo.petfightnew.common.startmovie.StartMovie";
        let hurt = "mmo.petfightnew.common.movies.HurtMovie";
        let pet_container = "mmo.petfightnew.common.MCPetContainer";
        let hidden = |options: Options, class, parent| options.hides(origin, class, parent);
        assert!(!hidden(options, entry, entry_parent));
        assert!(!hidden(options, hurt, pet_container));
        options.opening = true;
        assert!(hidden(options, entry, entry_parent));
        assert!(!hidden(options, hurt, pet_container));
        options.opening = false;
        options.effects = true;
        assert!(!hidden(options, entry, entry_parent));
        assert!(hidden(options, hurt, pet_container));
        assert!(!hidden(options, "mmo.common.bitmapmovie.BitmapMovieClip", pet_container));
        assert!(!hidden(options, "mmo.petfightnew.common.useskill.NormalDecHp", "flash.display.MovieClip"));
        assert!(!hidden(options, "mmo.petfightnew.common.fightcontroller.HurtPanel", "flash.display.MovieClip"));
        assert!(!options.hides("https://other.invalid/play/start~1.swf", hurt, pet_container));
    }

    #[test]
    fn newly_observed_effects_respect_their_own_controls() {
        let origin = "https://aola.100bt.com/play/start~2107300001.swf";
        let parent = "flash.display.MovieClip";
        let damage = "mmo.petfightnew.common.useskill.NormalDecHp";
        let weapon = "mmo.gqpet.shenbing.view.ShenBingEffect_5138_1";
        let switch = "mmo.petfightnew.McMySwitch";
        let switch_parent = "mmo.petfightnew.common.effectmc.McMySwitch";
        let mut options = Options { damage: true, ..Options::default() };
        assert!(options.hides(origin, damage, parent));
        assert!(!options.hides(origin, "mmo.petfightnew.common.useskill.AddHp", parent));
        assert!(!options.hides(origin, weapon, parent));
        options.damage = false;
        options.weapon_effect = true;
        assert!(options.hides(origin, weapon, parent));
        assert!(options.hides(origin, "mmo.gqpet.shenbing.view.ShenBingEffect_9999_1", parent));
        assert!(!options.hides(origin, switch, switch_parent));
        options.weapon_effect = false;
        options.switch_effect = true;
        assert!(options.hides(origin, switch, switch_parent));
        assert!(!options.hides(origin, "mmo.common.bitmapmovie.BitmapMovieClip", switch_parent));
    }

    #[test]
    fn asset_metadata_excludes_queries_and_untrusted_hosts() {
        assert_eq!(
            candidate_asset("https://aola.100bt.com/play/skill~1.swf?test=value").as_deref(),
            Some("skill~1.swf")
        );
        assert!(candidate_asset("https://aola.100bt.com.invalid/play/skill.swf").is_none());
    }

    #[test]
    fn recognizes_battle_objects_loaded_from_memory() {
        assert!(relevant("embedded", "flash.display::MovieClip", "game.battle::EffectLayer"));
        assert!(!relevant("embedded", "flash.display::MovieClip", "flash.display::Sprite"));
    }
}
