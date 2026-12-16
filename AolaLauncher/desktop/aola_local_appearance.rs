#[path = "aola_spine_compat.rs"]
mod spine_compat;

use crate::aola_h5_pet;
use crate::aola_spine::{SpineAsset, parse_atlas_page_filenames};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

const MAX_EVENTS: usize = 4096;
static SAMPLE_ID: AtomicU32 = AtomicU32::new(0);
static SAMPLE: Mutex<Option<Sample>> = Mutex::new(None);

struct Sample {
    owner: String,
    id: u32,
    start: Instant,
    stage: String,
    events: Vec<Value>,
    seen: HashSet<(String, String)>,
    dropped: usize,
}

pub fn sample_id() -> u32 {
    SAMPLE_ID.load(Relaxed)
}

pub fn start(owner: String, id: u32) -> bool {
    let Ok(mut current) = SAMPLE.lock() else { return false; };
    if id == 0 || current.is_some() {
        return false;
    }
    *current = Some(Sample {
        owner, id, start: Instant::now(), stage: "背包".into(),
        events: Vec::new(), seen: HashSet::new(), dropped: 0,
    });
    SAMPLE_ID.store(id, Relaxed);
    true
}

pub fn is_recording(owner: &str) -> bool {
    SAMPLE.lock().is_ok_and(|s| s.as_ref().is_some_and(|s| s.owner == owner))
}

fn append(sample: &mut Sample, kind: &str, detail: &str) {
    if sample.events.len() == MAX_EVENTS {
        sample.dropped = sample.dropped.saturating_add(1);
        return;
    }
    sample.events.push(json!({
        "ms": sample.start.elapsed().as_millis() as u64,
        "stage": sample.stage, "kind": kind, "detail": detail
    }));
}

pub fn mark(owner: &str, stage: &str) {
    if let Ok(mut current) = SAMPLE.lock()
        && let Some(sample) = current.as_mut().filter(|s| s.owner == owner)
    {
        sample.stage = stage.to_owned();
        sample.seen.clear();
        append(sample, "stage", stage);
    }
}

pub fn finish(owner: &str) -> Option<Value> {
    let mut current = SAMPLE.lock().ok()?;
    if !current.as_ref().is_some_and(|s| s.owner == owner) {
        return None;
    }
    SAMPLE_ID.store(0, Relaxed);
    let sample = current.take()?;
    Some(json!({"schema":1,"petId":sample.id,"dropped":sample.dropped,"events":sample.events}))
}

/// Set unique when the observation comes from a renderer and may repeat each frame.
pub fn observe(id: u32, kind: &str, detail: &str, unique: bool) {
    if id == 0 || id != sample_id() || detail.len() > 320 {
        return;
    }
    if let Ok(mut current) = SAMPLE.lock()
        && let Some(sample) = current.as_mut().filter(|s| s.id == id)
        && (!unique || sample.events.len() == MAX_EVENTS
            || sample.seen.insert((kind.to_owned(), detail.to_owned())))
    {
        append(sample, kind, detail);
    }
}

fn asset_number(path: &str) -> Option<u32> {
    path.split('/').rev().find_map(|segment| {
        let rest = ["petmovie", "peticon", "pet"].iter()
            .find_map(|prefix| segment.strip_prefix(prefix))?;
        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        rest[..end].parse().ok()
    })
}

pub fn record_url(url: &str) {
    let id = sample_id();
    if id == 0 { return; }
    let Some(path) = url.strip_prefix("https://aola.100bt.com")
        .or_else(|| url.strip_prefix("http://aola.100bt.com")) else { return; };
    let path = path.split(['?', '#']).next().unwrap_or_default();
    if path.len() > 320 || !path.bytes().all(|b|
        b.is_ascii_alphanumeric() || b"/_-.~".contains(&b))
    {
        return;
    }
    if ["/play/peticon/", "/play/fightassets/", "/h5/peticon/", "/h5/petfightassets/"]
        .iter().any(|prefix| path.starts_with(prefix))
        && asset_number(path) == Some(id)
    {
        observe(id, "asset_requested", path, true);
    } else if path.starts_with("/play/fightassets/") && asset_number(path).is_none()
        && let Ok(mut current) = SAMPLE.lock()
        && let Some(sample) = current.as_mut().filter(|s| s.id == id)
        && matches!(sample.stage.as_str(), "攻击技能" | "非攻击技能" | "受击")
        && (sample.events.len() == MAX_EVENTS
            || sample.seen.insert(("battle_asset_candidate".into(), path.into())))
    {
        append(sample, "battle_asset_candidate", path);
    }
}

static HAS_PACKS: AtomicBool = AtomicBool::new(false);
static PACK_REVISION: AtomicU64 = AtomicU64::new(1);
static PACKS: std::sync::LazyLock<RwLock<BTreeMap<u32, Pack>>> =
    std::sync::LazyLock::new(|| RwLock::new(BTreeMap::new()));

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum VisualSlot {
    BackpackPanel,
    BackpackPortrait,
    BackpackIcon,
    ListIcon(u16),
    BattleIcon,
}

struct Pack {
    idle: Option<String>,
    rear: Option<Arc<SpineAsset>>, rear_actions: HashMap<String,String>,
    layout: [(Option<f32>,f32,f32);3], cutin: Option<Cutin>,
    name: String,
    version: u64,
    portrait: Option<Arc<SpineAsset>>,
    battle: Option<Arc<SpineAsset>>,
    bag_icon: Option<Arc<SpineAsset>>,
    bag_round_icon: Option<Arc<SpineAsset>>,
    fight_icon: Option<Arc<SpineAsset>>,
    bag_png: Option<Arc<[u8]>>,
    fight_png: Option<Arc<[u8]>>,
    actions: HashMap<String, String>,
    bag_poster: Option<Arc<SpineAsset>>,
    show_poster: bool,
    hide_info: bool,
    poster: Option<(u32, Arc<[u8]>)>,
}

#[derive(Default)]
struct ByteBudget(usize);

impl ByteBudget {
    fn read(&mut self, root: &Path, path: &str, per_file: usize) -> Result<Vec<u8>, String> {
        let path = Path::new(path);
        if !valid_relative(path) {
            return Err("资源路径必须位于清单目录内".into());
        }
        let full = root.join(path).canonicalize().map_err(|e| e.to_string())?;
        if !full.starts_with(root) {
            return Err("资源路径指向清单目录之外".into());
        }
        let max_bytes = per_file.min((64 * 1024 * 1024usize).saturating_sub(self.0));
        let mut file = fs::File::open(full).map_err(|e| e.to_string())?.take(max_bytes as u64 + 1);
        let mut result = Vec::new();
        file.read_to_end(&mut result).map_err(|e| e.to_string())?;
        if result.is_empty() || result.len() > max_bytes {
            return Err("资源为空，或超出单文件及整包大小限制".into());
        }
        self.0 += result.len();
        Ok(result)
    }
}

fn valid_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.components().all(|c| matches!(c, Component::Normal(_)))
        && !path.to_string_lossy().contains(':')
}

fn png(budget: &mut ByteBudget, dir: &Path, name: &str) -> Result<Vec<u8>, String> {
    let bytes = budget.read(dir, name, 16 * 1024 * 1024)?;
    if !aola_h5_pet::parse_png_dimensions(&bytes).is_some_and(|(w,h)| w <= 2048 && h <= 2048) {
        return Err(format!("PNG 无效或尺寸超过 2048 像素：{name}"));
    }
    Ok(bytes)
}

fn spine(budget: &mut ByteBudget, dir: &Path, config: &Value) -> Result<Option<Arc<SpineAsset>>, String> {
    if config.is_null() { return Ok(None); }
    let skeleton = config["skeleton"].as_str().ok_or("缺少 skeleton 文件")?;
    let atlas_path = config["atlas"].as_str().ok_or("缺少 atlas 文件")?;
    let json = spine_compat::adapt(budget.read(dir, skeleton, 4 * 1024 * 1024)?)?;
    let atlas = String::from_utf8(budget.read(dir, atlas_path, 512 * 1024)?)
        .map_err(|e| e.to_string())?;
    let names = parse_atlas_page_filenames(&atlas);
    if names.is_empty() || names.len() > 4 {
        return Err("Spine 图集须有 1 至 4 张 PNG".into());
    }
    let atlas_dir = Path::new(atlas_path).parent().unwrap_or(Path::new(""));
    let pages = names.iter().map(|name| {
        if !valid_relative(Path::new(name)) {
            return Err("Spine 图集页路径无效".into());
        }
        png(budget, dir, &atlas_dir.join(name).to_string_lossy())
    }).collect::<Result<Vec<_>, _>>()?;
    SpineAsset::parse_pages(&json, &atlas, pages)
        .map(Some).ok_or_else(|| format!("Spine 解析失败：{skeleton}"))
}

struct Cutin {
    data: Arc<[u8]>, delay: u64,
}
static CLIP: Mutex<Option<(Instant,Arc<[u8]>)>>=Mutex::new(None);
pub fn take_cutin()->Option<Arc<[u8]>>{
    let mut slot=CLIP.lock().ok()?;
    if slot.as_ref()?.0>Instant::now(){return None}
    let (due,data)=slot.take()?;
    (due.elapsed().as_secs()<2 && has_packs()).then_some(data)
}
fn pack_id(key:&str)->Option<u32>{key.strip_prefix("custom:")?.split(':').next()?.parse().ok()}
pub fn rear_asset(key:&str,action:&str)->Option<(String,Arc<SpineAsset>)>{
    if !action.starts_with("2_")||!key.contains(":fight:"){return None}
    let id=pack_id(key)?;
    let packs=PACKS.read().ok()?;
    let p=packs.get(&id)?;
    Some((format!("custom:{id}:rear:{}",p.version),p.rear.clone()?))
}
pub fn layout(key:&str,action:&str,scale:f32)->(f32,f32,f32){
    let Some(id)=pack_id(key) else{return (scale,0.,0.)};
    let index=if key.contains(":petmovie:"){0}else if action.starts_with("2_"){2}else{1};
    let (s,x,y)=PACKS.read().ok().and_then(|p|p.get(&id).map(|p|p.layout[index])).unwrap_or_default();
    (s.unwrap_or(scale),x,y)
}
// PMSkill.getSkillType() values, NOT motion frames. Includes the nine
// PMSkillTypes.isGQKillBig variants. No inferred positives from cost or slot.
pub(crate) fn is_ultimate_type(kind: i64) -> bool {
    matches!(kind, 1..=4 | 13 | 16 | 20 | 22 | 27 | 51 | 58..=60 | 72 | 75 | 82 | 85 | 111)
}

pub(crate) fn observe_cutin(id: u32) {
    let Ok(packs) = PACKS.read() else { return };
    let Some(c) = packs.get(&id).and_then(|p| p.cutin.as_ref()) else { return };
    if let Ok(mut slot) = CLIP.lock() && slot.is_none()
    {
        *slot = Some((Instant::now() + std::time::Duration::from_millis(c.delay), c.data.clone()));
    }
}

fn load_manifest(path: &Path) -> Result<Pack, String> {
    let path = path.canonicalize().map_err(|e| e.to_string())?;
    let dir = path.parent().ok_or("找不到清单目录")?;
    let mut budget = ByteBudget::default();
    let data = budget.read(dir, &path.file_name().ok_or("清单缺少文件名")?.to_string_lossy(), 128 * 1024)?;
    let config: Value = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
    if config["schema"].as_u64() != Some(1) { return Err("资源包须使用 schema 1".into()); }
    let name = config["name"].as_str().map(str::trim).filter(|s| !s.is_empty())
        .ok_or("资源包名称不能为空")?.to_owned();
    let portrait = spine(&mut budget, dir, &config["portrait"])?;
    let battle = if config["battle"]["skeleton"].is_string()
        && config["battle"]["skeleton"] == config["portrait"]["skeleton"]
        && config["battle"]["atlas"] == config["portrait"]["atlas"] {
        portrait.clone()
    } else {
        spine(&mut budget, dir, &config["battle"])?
    };
    let back=&config["battleBack"];
    let mut rear_actions=HashMap::new();
    let mut rear=None;
    if !back.is_null(){
        if battle.is_none(){return Err("独立背面需要正面战斗模型".into())}
        for (k,v) in [("battle",&battle),("portrait",&portrait)]{
            if back["skeleton"].is_string() && back["skeleton"]==config[k]["skeleton"] && back["atlas"]==config[k]["atlas"]{rear=v.clone();break}
        }
        if rear.is_none(){rear=spine(&mut budget,dir,back)?;}
        let a=rear.as_ref().ok_or("背面模型无效")?;
        if let Some(map)=back["actions"].as_object(){
            for(k,v) in map{
                let clip=v.as_str().filter(|n|a.contains_animation(n)).ok_or_else(||format!("背面动作 {k} 无效"))?;
                rear_actions.insert(k.clone(),clip.to_owned());
            }
        }
    }
    let layout=["portrait","front","back"].map(|side|{
        let v=&config["layout"][side];
        (v["scale"].as_f64().map(|s|s.clamp(0.5,1.6) as f32),
        v["x"].as_f64().unwrap_or(0.).clamp(-100.,100.) as f32,
        v["y"].as_f64().unwrap_or(0.).clamp(-100.,100.) as f32)
    });
    let cutin=if config["cutin"].is_null(){None}else{
        let v=&config["cutin"];
        let bytes=budget.read(dir,v["file"].as_str().ok_or("缺少演出文件")?,16*1024*1024)?;
        if !(bytes.get(4..8)==Some(b"ftyp") || bytes.starts_with(&[26,69,223,163])){return Err("演出文件须为 MP4 或 WebM".into())}
        // Old manifests contain animation codes. Only native skill types trigger videos now.
        Some(Cutin{data:bytes.into(),delay:v["delay"].as_u64().unwrap_or(350).min(3000)})
    };
    let bag_png = config["bagIcon"].as_str().map(|p| png(&mut budget, dir, p)).transpose()?;
    let fight_png = config["fightIcon"].as_str().map(|p| png(&mut budget, dir, p)).transpose()?;
    let bag_icon = bag_png.as_ref()
        .map(|bytes| SpineAsset::from_static_portrait(bytes.clone()).ok_or("背包头像无法解码"))
        .transpose()?;
    let bag_round_icon = bag_png.as_ref()
        .map(|bytes| SpineAsset::from_round_portrait(bytes).ok_or("背包圆头像无法解码"))
        .transpose()?;
    let fight_icon = fight_png.as_ref()
        .map(|bytes| SpineAsset::from_round_portrait(bytes).ok_or("战斗头像无法解码"))
        .transpose()?;
    let mut actions = HashMap::new();
    if let Some(mapping) = config["battle"]["actions"].as_object() {
        let asset = battle.as_ref().ok_or("缺少战斗动画")?;
        for (key, value) in mapping {
            let clip = value.as_str().filter(|clip| asset.contains_animation(clip))
                .ok_or_else(|| format!("战斗动作 {key} 指向不存在的动画"))?;
            actions.insert(key.clone(), clip.to_owned());
        }
    }
    let bag_poster = if config["bagPoster"].is_null() { None } else {
        let path = config["bagPoster"].as_str().ok_or("bagPoster 需要 PNG 相对路径")?;
        Some(SpineAsset::from_static_portrait(png(&mut budget, dir, path)?).ok_or("背包海报无法解码")?)
    };
    let poster = if config["poster"].is_null() {
        None
    } else {
        let id = config["poster"]["id"].as_u64().and_then(|id| u32::try_from(id).ok())
            .ok_or("海报需要原海报的数字编号")?;
        let image = config["poster"]["png"].as_str().ok_or("海报缺少 png 文件")?;
        let bytes = png(&mut budget, dir, image)?;
        if image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).is_err() {
            return Err("海报 PNG 无法解码".into());
        }
        Some((id, Arc::from(bytes)))
    };
    if portrait.is_none() && battle.is_none() && bag_icon.is_none() && fight_icon.is_none() && poster.is_none() && bag_poster.is_none() {
        return Err("清单至少需要一种可替换的资源".into());
    }
    let idle=config["portrait"]["idle"].as_str().map(str::to_owned);
    if let Some(n)=&idle && !portrait.as_ref().is_some_and(|a|a.contains_animation(n)){return Err("背包待机动作不存在".into())}
    Ok(Pack { idle, rear, rear_actions, layout, cutin, name, version: PACK_REVISION.fetch_add(1, Relaxed), portrait, battle, bag_icon, bag_round_icon, fight_icon, bag_png: bag_png.map(Arc::from), fight_png: fight_png.map(Arc::from), actions, poster, bag_poster, show_poster: true, hide_info: false })
}

fn bindings_dir() -> Result<PathBuf, String> {
    Ok(PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("无法定位应用数据目录")?)
        .join("AolaLauncherDev/AppearancePacks"))
}

pub fn apply(id: u32, file: &Path) -> Result<String, String> {
    if id == 0 { return Err("源亚比编号无效".into()); }
    let file = file.canonicalize().map_err(|e| e.to_string())?;
    let pack = load_manifest(&file)?;
    let mut packs = PACKS.write().map_err(|_| "资源包状态不可用")?;
    let dir = bindings_dir()?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let pending = dir.join(format!("{id}.pending"));
    fs::write(&pending, json!({"manifest":file}).to_string()).map_err(|e| e.to_string())?;
    fs::rename(&pending, dir.join(format!("{id}.json"))).map_err(|e| e.to_string())?;
    let name = pack.name.clone();
    packs.insert(id, pack);
    HAS_PACKS.store(true, Relaxed);
    Ok(name)
}

pub fn bag_poster_enabled(id: u32) -> Option<bool> {
    let packs = PACKS.read().ok()?;
    let pack = packs.get(&id)?;
    pack.bag_poster.as_ref().map(|_| pack.show_poster)
}

// Viewing mode is temporary. Never reopen the backpack with its controls hidden.
pub fn bag_info_hidden(id: u32) -> bool {
    PACKS.read().ok().is_some_and(|packs| packs.get(&id)
        .is_some_and(|p| p.show_poster && p.hide_info && p.bag_poster.is_some()))
}

pub fn set_bag_info_hidden(id: u32, hide: bool) {
    if let Ok(mut packs) = PACKS.write()
        && let Some(p) = packs.get_mut(&id)
    {
        p.hide_info = hide && p.show_poster && p.bag_poster.is_some();
    }
}

pub fn set_bag_poster(id: u32, enabled: bool) -> Result<(), String> {
    let mut packs = PACKS.write().map_err(|_| "资源包状态不可用")?;
    let pack = packs.get_mut(&id).filter(|p| p.bag_poster.is_some()).ok_or("资源包没有背包海报")?;
    let path = bindings_dir()?.join(format!("{id}.json"));
    let mut binding: Value = serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    binding["showPoster"] = Value::Bool(enabled);
    let tmp = path.with_extension("pending");
    fs::write(&tmp, binding.to_string()).map_err(|e| e.to_string())?;
    fs::rename(tmp, path).map_err(|e| e.to_string())?;
    pack.show_poster = enabled;
    if !enabled { pack.hide_info = false; }
    Ok(())
}

pub fn remove(id: u32) -> Result<(), String> {
    let mut packs = PACKS.write().map_err(|_| "资源包状态不可用")?;
    match fs::remove_file(bindings_dir()?.join(format!("{id}.json"))) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    packs.remove(&id);
    HAS_PACKS.store(!packs.is_empty(), Relaxed);
    Ok(())
}

pub fn list() -> Vec<(u32,String)> {
    PACKS.read().map(|packs| packs.iter().map(|(id,p)| (*id,p.name.clone())).collect()).unwrap_or_default()
}

pub fn restore() {
    let Ok(dir) = bindings_dir() else { return; };
    let Ok(files) = fs::read_dir(&dir) else { return; };
    for file in files.flatten() {
        let path = file.path();
        let Some(id) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok()) else { continue; };
        if id == 0 || path.extension().and_then(|s| s.to_str()) != Some("json") { continue; }
        let Ok(bytes) = ByteBudget::default().read(&dir.canonicalize().unwrap_or_else(|_| dir.clone()),
            &file.file_name().to_string_lossy(), 64 * 1024) else { continue; };
        let Ok(binding) = serde_json::from_slice::<Value>(&bytes) else { continue; };
        let Some(manifest) = binding["manifest"].as_str() else { continue; };
        match load_manifest(Path::new(manifest)) {
            Ok(mut pack) => {
                pack.show_poster = binding["showPoster"].as_bool().unwrap_or(true);
                if let Ok(mut packs) = PACKS.write() && path.is_file() {
                    packs.entry(id).or_insert(pack);
                    HAS_PACKS.store(true, Relaxed);
                }
            }
            Err(error) => tracing::warn!(id, "自定义改模恢复失败：{error}"),
        }
    }
}

pub fn has_packs() -> bool {
    HAS_PACKS.load(Relaxed) && aola_h5_pet::is_mod_enabled()
}

/// Drops unconsumed decoded RGBA buffers inside custom `PACKS` SpineAssets (they
/// re-decode asynchronously on demand if their GPU textures are ever evicted) and
/// publishes current mod pack memory stats to `aola_telemetry`.
pub fn evict_idle_rgba(aggressive: bool) {
    let Ok(packs) = PACKS.read() else {
        return;
    };
    let mut total_rgba = 0usize;
    for pack in packs.values() {
        for slot in [
            &pack.portrait,
            &pack.battle,
            &pack.rear,
            &pack.bag_icon,
            &pack.bag_round_icon,
            &pack.fight_icon,
            &pack.bag_poster,
        ]
        .into_iter()
        .flatten()
        {
            if aggressive {
                slot.drop_unconsumed_rgba();
            }
            total_rgba = total_rgba.saturating_add(slot.rgba_bytes());
        }
    }
    crate::aola_telemetry::update_mod_stats(packs.len() as u64, total_rgba as u64);
}

pub fn is_bound(id: u32) -> bool {
    has_packs() && PACKS.read().is_ok_and(|packs| packs.contains_key(&id))
}

pub fn visual(key: &str) -> Option<(String,Arc<SpineAsset>)> {
    if !has_packs() { return None; }
    let (family, source) = key.split_once(':')?;
    let id = source.parse::<u32>().ok()?;
    let packs = PACKS.read().ok()?;
    let pack = packs.get(&id)?;
    let asset = match family {
        "bagposter" if pack.show_poster => &pack.bag_poster,
        "petmovie" => &pack.portrait,
        "fight" => &pack.battle,
        "icon" => &pack.bag_icon,
        "bagroundicon" => &pack.bag_round_icon,
        "roundicon" => &pack.fight_icon,
        _ => return None,
    }.as_ref()?;
    Some((format!("custom:{id}:{family}:{}",pack.version),asset.clone()))
}

pub fn action(resource: &str, action: &str) -> Option<String> {
    let mut parts = resource.strip_prefix("custom:")?.split(':');
    let id = parts.next()?.parse::<u32>().ok()?;
    let family=parts.next()?;
    let packs = PACKS.read().ok()?;
    let pack = packs.get(&id)?;
    if family=="petmovie"{return pack.idle.clone()}
    if family!="fight"&&family!="rear"{return None}
    if action.starts_with("2_")&&pack.rear.is_some(){return select_battle_action(&pack.rear_actions,action).cloned()}
    select_battle_action(&pack.actions, action).cloned()
}

fn select_battle_action<'a>(
    actions: &'a HashMap<String, String>,
    action: &str,
) -> Option<&'a String> {
    if let Some(clip) = actions.get(action) {
        return Some(clip);
    }
    let (side, kind) = action.split_once('_')?;
    // PetFace.BACK = 2. Explicit side codes still override directional defaults.
    let facing = if side == "2" { "back" } else { "front" };
    let directional = |role: &str| actions.get(&format!("{facing}_{role}"));
    if kind == "special" {
        return directional("special")
            .or_else(|| actions.get(&format!("{side}_9")))
            .or_else(|| actions.get("special"))
            .or_else(|| actions.get("front_special"))
            .or_else(|| actions.get("1_9"))
            .or_else(|| actions.get(&format!("{side}_4")))
            .or_else(|| directional("attack"))
            .or_else(|| actions.get("attack"))
            .or_else(|| actions.get("front_attack"))
            .or_else(|| actions.get("1_4"));
    }
    let semantic = match kind {
        "0" | "1" => "idle",
        "2" => "defend",
        "3" | "4" | "6" | "9" | "10" | "11" => "attack",
        "5" | "cast" => "cast",
        "7" => "appear",
        "8" => "hurt",
        _ => return None,
    };
    directional(semantic)
        .or_else(|| match kind {
            "1" => actions.get(&format!("{side}_0")),
            "cast" => actions.get(&format!("{side}_5")),
            "3" | "6" | "9" | "10" | "11" => actions.get(&format!("{side}_4")),
            _ => None,
        })
        .or_else(|| actions.get(semantic))
        .or_else(|| actions.get(&format!("front_{semantic}")))
        .or_else(|| actions.get(&format!("1_{kind}")))
        .or_else(|| match kind {
            "1" => actions.get("1_0"),
            "cast" => actions.get("1_5"),
            "3" | "6" | "9" | "10" | "11" => actions.get("1_4"),
            _ => None,
        })
}

pub fn icon(id: &str, fight: bool) -> Option<Arc<[u8]>> {
    if !has_packs() { return None; }
    let id = id.parse::<u32>().ok()?;
    let packs = PACKS.read().ok()?;
    let pack = packs.get(&id)?;
    if fight { pack.fight_png.clone() } else { pack.bag_png.clone() }
}

pub fn phase_event(kind: &str, detail: &str) {
    if sample_id() == 0 || detail.len() > 320 { return; }
    if let Ok(mut current) = SAMPLE.lock()
        && let Some(sample) = current.as_mut()
        && matches!(sample.stage.as_str(), "攻击技能" | "非攻击技能" | "受击")
    {
        let key = (kind.to_owned(), detail.to_owned());
        if sample.events.len() == MAX_EVENTS || sample.seen.insert(key) {
            append(sample, kind, detail);
        }
    }
}

pub fn poster(id: &str) -> Option<Arc<[u8]>> {
    if !has_packs() { return None; }
    let id = id.parse::<u32>().ok()?;
    PACKS.read().ok()?.values().find_map(|pack| {
        let (bg, data) = pack.poster.as_ref()?;
        (*bg == id).then(|| data.clone())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampler_filters_pet_and_omits_private_url_parts() {
        assert!(start("test".into(), 4400));
        record_url("https://aola.100bt.com/play/peticon/peticon4401.swf");
        record_url("https://aola.100bt.com/play/peticon/peticon4400.swf?token=test#fragment");
        record_url("https://aola.100bt.com/other/account.swf?password=test");
        observe(4400, "battle_action", "1", true);
        observe(4400, "battle_action", "1", true);
        let events = finish("test").unwrap();
        assert_eq!(events["events"].as_array().unwrap().len(), 2);
        assert_eq!(events["events"][0]["detail"], "/play/peticon/peticon4400.swf");
        assert_eq!(events["events"][1]["detail"], "1");
        assert!(!events.to_string().contains("token"));
    }

    #[test]
    fn example_pack_decodes_with_no_poster() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../examples/custom-appearance/manifest.json");
        let pack = load_manifest(&path).unwrap();
        assert!(pack.portrait.unwrap().contains_animation("0"));
        assert!(pack.battle.unwrap().contains_animation("attack"));
        assert!(pack.bag_icon.is_some() && pack.fight_icon.is_some());
        assert!(pack.poster.is_none());
    }

    #[test]
    fn front_only_and_dual_facing_packs() {
        let mut clips = HashMap::from([
            ("front_idle".into(), "front".into()),
            ("front_attack".into(), "throw".into()),
            ("1_5".into(), "charge".into()),
        ]);
        for (code, expected) in [("2_0", "front"), ("2_3", "throw"), ("2_cast", "charge")] {
            assert_eq!(select_battle_action(&clips, code).map(String::as_str), Some(expected));
        }
        clips.insert("back_idle".into(), "rear".into());
        assert_eq!(select_battle_action(&clips, "2_0").unwrap(), "rear");
        assert_eq!(select_battle_action(&clips, "1_0").unwrap(), "front");
    }

    #[test]
    fn native_ultimate_classification() {
        for k in [1,2,3,4,13,16,20,22,27,51,58,59,60,72,75,82,85,111] {
            assert!(is_ultimate_type(k));
        }
        for k in [-35,-1,0,5,6,9,11,14,15,17,23,24,28,47,49,50,52,66,83,84,86,112,125,999] {
            assert!(!is_ultimate_type(k));
        }
        let clips = HashMap::from([
            ("front_special".into(),"ult".into()), ("back_special".into(),"rear_ult".into()),
            ("attack".into(),"hit".into()), ("cast".into(),"support".into())
        ]);
        for (code, result) in [("1_special","ult"),("2_special","rear_ult"),("2_cast","support"),
                               ("1_3","hit"),("2_9","hit"),("1_11","hit")] {
            assert_eq!(select_battle_action(&clips,code).map(String::as_str),Some(result));
        }
    }

    #[test]
    fn special_moves_use_matching_side_without_overriding_hurt() {
        let mut actions = HashMap::from([
            ("1_4".into(), "front".into()),
            ("2_4".into(), "back".into()),
            ("attack".into(), "default".into()),
        ]);
        for action in ["2_3", "2_9", "2_11"] {
            assert_eq!(select_battle_action(&actions, action).map(String::as_str), Some("back"));
        }
        assert!(select_battle_action(&actions, "2_8").is_none());
        actions.insert("2_9".into(), "back_finisher".into());
        assert_eq!(select_battle_action(&actions, "2_9").map(String::as_str), Some("back_finisher"));
    }

    #[test]
    fn custom_manifest_paths_are_relative() {
        assert!(valid_relative(Path::new("art/battle.json")));
        assert!(!valid_relative(Path::new("../outside.png")));
        assert!(!valid_relative(Path::new("/outside.png")));
        assert!(!valid_relative(Path::new("C:\\outside.png")));
    }
}

