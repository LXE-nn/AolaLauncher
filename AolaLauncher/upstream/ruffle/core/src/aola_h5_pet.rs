use flate2::write::ZlibEncoder;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use swf::{
    BitmapFormat, CharacterId, Compression, DefineBitsLossless, FillStyle, Fixed16, Header, Matrix,
    Tag, Twips,
};

static H5_PET_HD_ENABLED: AtomicBool = AtomicBool::new(true);
static H5_ACT_ICON_ENABLED: AtomicBool = AtomicBool::new(true);

pub fn is_enabled() -> bool {
    if std::env::var_os("AOLA_NO_H5_PET").is_some_and(|v| v == "1") {
        return false;
    }
    H5_PET_HD_ENABLED.load(Ordering::Relaxed)
}

pub fn set_enabled(enabled: bool) {
    H5_PET_HD_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn is_act_icon_enabled() -> bool {
    if std::env::var_os("AOLA_NO_H5_ACT_ICON").is_some_and(|v| v == "1") {
        return false;
    }
    H5_ACT_ICON_ENABLED.load(Ordering::Relaxed)
}

pub fn set_act_icon_enabled(enabled: bool) {
    H5_ACT_ICON_ENABLED.store(enabled, Ordering::Relaxed);
}

fn disk_cache_path(key: &str) -> Option<std::path::PathBuf> {
    let root = std::env::var_os("LOCALAPPDATA")?;
    let mut safe = String::with_capacity(key.len());
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.' {
            safe.push(ch);
        } else {
            safe.push('_');
        }
    }
    Some(
        std::path::PathBuf::from(root)
            .join("AolaLauncherDev")
            .join("h5-cache")
            .join(safe),
    )
}

pub fn disk_cache_get(key: &str) -> Option<Vec<u8>> {
    let path = disk_cache_path(key)?;
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() { None } else { Some(bytes) }
}

pub fn disk_cache_put(key: &str, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let Some(path) = disk_cache_path(key) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, bytes);
}

/// Stable FNV-1a 64-bit disk cache filename for an upgraded SWF keyed by its versioned URL.
/// Allows 0.1ms direct read on repeat loads with zero SWF decompress / PNG decode / zlib work.
pub fn disk_cache_key_for_url(prefix: &str, url: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in url.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{prefix}_{hash:016x}.swf")
}

/// Directory for the general versioned static game asset cache (`%LOCALAPPDATA%\AolaLauncherDev\swf-cache`).
pub fn static_cache_dir() -> Option<std::path::PathBuf> {
    let root = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .or_else(|| std::env::var_os("TEMP"))?;
    Some(
        std::path::PathBuf::from(root)
            .join("AolaLauncherDev")
            .join("swf-cache"),
    )
}

/// Runs a one-shot, background-only LRU/TTL prune strictly scoped to the managed
/// `swf-cache` (max 1.5 GB, 30d) and `h5-pet-cache` (max 1.0 GB, 30d) directories.
/// Never touches user configs, mod packs, login data, subdirectories, or unknown files.
pub fn schedule_safe_disk_cache_prune() {
    static PRUNED_ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if PRUNED_ONCE.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let Some(swf_dir) = static_cache_dir() else {
        return;
    };
    let h5_dir = swf_dir
        .parent()
        .map(|p| p.join("h5-pet-cache"));
    let _ = std::thread::Builder::new()
        .name("aola-disk-cache-prune".to_string())
        .spawn(move || {
            let max_age = std::time::Duration::from_secs(30 * 24 * 3600);
            prune_single_cache_dir(&swf_dir, 1536 * 1024 * 1024, max_age);
            if let Some(dir) = h5_dir {
                prune_single_cache_dir(&dir, 1024 * 1024 * 1024, max_age);
            }
        });
}

fn prune_single_cache_dir(dir: &std::path::Path, max_bytes: u64, max_age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    let mut files: Vec<(std::path::PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total_bytes = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext_ok = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "swf" | "png" | "jpg" | "jpeg" | "webp" | "mp3" | "json" | "atlas" | "bin"
                )
            });
        if !ext_ok {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let len = meta.len();
        let modified = meta.modified().unwrap_or(now);
        if let Ok(age) = now.duration_since(modified)
            && age > max_age
        {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        total_bytes = total_bytes.saturating_add(len);
        files.push((path, len, modified));
    }
    if total_bytes <= max_bytes {
        return;
    }
    files.sort_by_key(|(_, _, m)| *m);
    for (path, len, _) in files {
        if total_bytes <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

/// Returns true if `url` is a content-versioned immutable static game asset on `aola.100bt.com/play/`
/// that is safe to cache persistently on disk. Strictly excludes entrypoints, version tables,
/// login/session endpoints, dynamic configs, and URLs with query strings.
pub fn is_cacheable_static_asset_url(url: &str) -> bool {
    if url.contains('?') || url.contains('#') {
        return false;
    }
    let Some(path) = url
        .strip_prefix("https://aola.100bt.com/play/")
        .or_else(|| url.strip_prefix("http://aola.100bt.com/play/"))
    else {
        return false;
    };
    let lower = path.to_ascii_lowercase();
    // Never cache entrypoints, unversioned manifests, login/auth, or dynamic config endpoints.
    // Note: `loader_res~<ver>.swf`, `versiondata~<ver>.swf`, and versioned root XMLs
    // (`config~<ver>.xml`, `sceneitem~<ver>.xml`, `iconfig~<ver>.xml`) ARE immutable versioned
    // assets whose filenames change on every update, so caching them on disk is safe.
    if lower == "loader.swf"
        || lower.starts_with("loader~")
        || lower.starts_with("loader/")
        || lower == "versiondata.swf"
        || lower.starts_with("versiondata/")
        || lower.starts_with("user/login")
        || lower.starts_with("config/")
        || lower.contains("cgi")
        || lower.contains("api")
    {
        return false;
    }
    // Must end with a known static asset extension and carry a `~<digits>` version stamp.
    let Some(fname) = lower.rsplit('/').next() else {
        return false;
    };
    let Some((stem, ext)) = fname.rsplit_once('.') else {
        return false;
    };
    if !matches!(
        ext,
        "swf" | "png" | "jpg" | "jpeg" | "webp" | "mp3" | "json" | "atlas" | "xml"
    ) {
        return false;
    }
    let Some((_, ver)) = stem.rsplit_once('~') else {
        return false;
    };
    !ver.is_empty() && ver.bytes().all(|b| b.is_ascii_digit())
}

fn static_cache_path(url: &str) -> Option<std::path::PathBuf> {
    let ext = url
        .rsplit('.')
        .next()
        .filter(|e| e.len() <= 6 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("bin");
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in url.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    Some(static_cache_dir()?.join(format!("{hash:016x}.{ext}")))
}

pub fn static_cache_get(url: &str) -> Option<Vec<u8>> {
    let path = static_cache_path(url)?;
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() { None } else { Some(bytes) }
}

pub fn static_cache_put(url: &str, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let Some(path) = static_cache_path(url) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Atomic temp-file + rename so an unexpected exit never leaves a truncated SWF.
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
    // Run a one-time background LRU size-cap sweep per process (cap: 2 GB -> trim to 1.6 GB).
    static PRUNE_STARTED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if !PRUNE_STARTED.swap(true, std::sync::atomic::Ordering::Relaxed)
        && let Some(dir) = static_cache_dir()
    {
        std::thread::Builder::new()
            .name("aola-swf-cache-prune".to_string())
            .spawn(move || {
                const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
                const TARGET_BYTES: u64 = 1600 * 1024 * 1024;
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    return;
                };
                let mut entries: Vec<(std::path::PathBuf, u64, std::time::SystemTime)> = Vec::new();
                let mut total: u64 = 0;
                for ent in rd.flatten() {
                    let p = ent.path();
                    if let Ok(meta) = ent.metadata()
                        && meta.is_file()
                    {
                        let len = meta.len();
                        let mtime = meta
                            .modified()
                            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                        total = total.saturating_add(len);
                        entries.push((p, len, mtime));
                    }
                }
                if total <= MAX_BYTES {
                    return;
                }
                entries.sort_by_key(|(_, _, t)| *t);
                for (p, len, _) in entries {
                    if total <= TARGET_BYTES {
                        break;
                    }
                    if std::fs::remove_file(p).is_ok() {
                        total = total.saturating_sub(len);
                    }
                }
            })
            .ok();
    }
}

// Lightweight per-frame performance counters for `aola_perf` slow-frame breakdown.
static FRAME_BMD_DECODE_US: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static FRAME_BMD_DECODE_COUNT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
static FRAME_SPINE_RENDER_US: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static FRAME_BMD_DRAW_US: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static FRAME_BMD_DRAW_COUNT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
static FRAME_MC_SKIP_US: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static FRAME_MC_SKIP_COUNT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
static FRAME_AVM2_CALLS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
static FRAME_ENTER_US: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static FRAME_CONSTRUCT_US: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static FRAME_SCRIPTS_US: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static FRAME_INNER_GOTO_US: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static FRAME_INNER_GOTO_COUNT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
static FRAME_ORPHAN_COUNT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

#[inline]
pub fn record_frame_phases(enter_us: u64, construct_us: u64, scripts_us: u64, orphans: usize) {
    FRAME_ENTER_US.store(enter_us, std::sync::atomic::Ordering::Relaxed);
    FRAME_CONSTRUCT_US.store(construct_us, std::sync::atomic::Ordering::Relaxed);
    FRAME_SCRIPTS_US.store(scripts_us, std::sync::atomic::Ordering::Relaxed);
    FRAME_ORPHAN_COUNT.store(orphans.min(u32::MAX as usize) as u32, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub fn record_inner_goto_us(us: u64) {
    FRAME_INNER_GOTO_US.fetch_add(us, std::sync::atomic::Ordering::Relaxed);
    FRAME_INNER_GOTO_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub fn take_frame_phase_breakdown() -> (u64, u64, u64, u64, u32, u32) {
    let e = FRAME_ENTER_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let c = FRAME_CONSTRUCT_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let s = FRAME_SCRIPTS_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let g = FRAME_INNER_GOTO_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let gc = FRAME_INNER_GOTO_COUNT.swap(0, std::sync::atomic::Ordering::Relaxed);
    let o = FRAME_ORPHAN_COUNT.load(std::sync::atomic::Ordering::Relaxed);
    (e, c, s, g, gc, o)
}

#[inline]
pub fn record_bmd_decode_us(us: u64) {
    FRAME_BMD_DECODE_US.fetch_add(us, std::sync::atomic::Ordering::Relaxed);
    FRAME_BMD_DECODE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub fn record_bmd_draw_us(us: u64) {
    FRAME_BMD_DRAW_US.fetch_add(us, std::sync::atomic::Ordering::Relaxed);
    FRAME_BMD_DRAW_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub fn record_mc_skip_us(us: u64, skipped: bool) {
    FRAME_MC_SKIP_US.fetch_add(us, std::sync::atomic::Ordering::Relaxed);
    if skipped {
        FRAME_MC_SKIP_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[inline]
pub fn record_avm2_call() {
    FRAME_AVM2_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub fn record_spine_render_us(us: u64) {
    FRAME_SPINE_RENDER_US.fetch_add(us, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub fn take_frame_perf_counters() -> (u64, u32, u64) {
    let bmd_us = FRAME_BMD_DECODE_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let bmd_cnt = FRAME_BMD_DECODE_COUNT.swap(0, std::sync::atomic::Ordering::Relaxed);
    let spine_us = FRAME_SPINE_RENDER_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    (bmd_us, bmd_cnt, spine_us)
}

#[inline]
pub fn take_frame_avm2_breakdown() -> (u64, u32, u64, u32, u32) {
    let draw_us = FRAME_BMD_DRAW_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let draw_cnt = FRAME_BMD_DRAW_COUNT.swap(0, std::sync::atomic::Ordering::Relaxed);
    let mc_us = FRAME_MC_SKIP_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let mc_cnt = FRAME_MC_SKIP_COUNT.swap(0, std::sync::atomic::Ordering::Relaxed);
    let calls = FRAME_AVM2_CALLS.swap(0, std::sync::atomic::Ordering::Relaxed);
    (draw_us, draw_cnt, mc_us, mc_cnt, calls)
}

/// Extracts the numeric pet ID from a plain warehouse/pokedex `peticon` SWF URL, e.g.:
/// `https://aola.100bt.com/play/peticon/peticon4276~1210.swf` -> `Some("4276")`
pub fn parse_plain_peticon_id(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://aola.100bt.com/play/peticon/peticon")
        .or_else(|| url.strip_prefix("http://aola.100bt.com/play/peticon/peticon"))?;
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    let suffix = &rest[end..];
    if suffix.starts_with('~') || suffix.starts_with(".swf") {
        Some(&rest[..end])
    } else {
        None
    }
}

/// Extracts the numeric pet ID from an Aola Star `petfighticon` SWF URL, e.g.:
/// `https://aola.100bt.com/play/peticon/petfighticon/peticon4734~1210.swf` -> `Some("4734")`
/// `https://aola.100bt.com/play/peticon/petfighticon/peticon4734.swf` -> `Some("4734")`
pub fn parse_petfighticon_id(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://aola.100bt.com/play/peticon/petfighticon/peticon")
        .or_else(|| url.strip_prefix("http://aola.100bt.com/play/peticon/petfighticon/peticon"))?;
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    let suffix = &rest[end..];
    if suffix.starts_with('~') || suffix.starts_with(".swf") {
        Some(&rest[..end])
    } else {
        None
    }
}

/// Returns `(half_url, face_url)` for official H5 high-resolution pet portraits:
/// - `half_url`: 160x192 lossless PNG for `mmo.pet.peticon{id}_Half` (replaces 87x100 JPEG)
/// - `face_url`: 250x250 lossless PNG for `mmo.pet.peticon{id}_F` (replaces 60x60 circular JPEG)
pub fn h5_urls_for_pet(pet_id: &str) -> (String, String) {
    (
        format!("https://aola.100bt.com/h5/peticon/fight/peticon{pet_id}.png"),
        format!(
            "https://aola.100bt.com/h5/peticon/newlarge/type1/peticon{pet_id}/peticon{pet_id}_0.png"
        ),
    )
}

/// Extracts the numeric skin background ID from an Aola Star `petskinbackground` SWF URL, e.g.:
/// `https://aola.100bt.com/play/pet/petskin/background/petskinbackground723~1210.swf` -> `Some("723")`
pub fn parse_petskinbackground_id(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://aola.100bt.com/play/pet/petskin/background/petskinbackground")
        .or_else(|| {
            url.strip_prefix("http://aola.100bt.com/play/pet/petskin/background/petskinbackground")
        })?;
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    let suffix = &rest[end..];
    if suffix.starts_with('~') || suffix.starts_with(".swf") || suffix.starts_with('_') {
        Some(&rest[..end])
    } else {
        None
    }
}

/// Official H5 1600x934 lossless HD skin poster/background PNG URL.
pub fn h5_skin_bg_url(bg_id: &str) -> String {
    format!("https://aola.100bt.com/h5/pet/petskin/background/bg/img_petskinbackground_{bg_id}.png")
}
fn poster_versions() -> &'static std::sync::RwLock<std::collections::BTreeMap<String, String>> {
    use std::sync::{OnceLock, RwLock};
    static POSTERS: OnceLock<RwLock<std::collections::BTreeMap<String, String>>> = OnceLock::new();
    POSTERS.get_or_init(|| {
        let versions = disk_cache_get("official-mod-catalog-v1.json")
            .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
            .and_then(|mut value| serde_json::from_value(value["poster_versions"].take()).ok())
            .unwrap_or_default();
        RwLock::new(versions)
    })
}

pub fn set_poster_versions(versions: std::collections::BTreeMap<String, String>) {
    if let Ok(mut current) = poster_versions().write() {
        *current = versions;
    }
}

pub fn h5_skin_bg_candidates(id: &str) -> Vec<String> {
    let plain = h5_skin_bg_url(id);
    let version = poster_versions().read().ok().and_then(|versions| versions.get(id).cloned());
    let mut urls = Vec::with_capacity(2);
    if let Some(version) = version
        && !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
        && let Some(stem) = plain.strip_suffix(".png")
    {
        urls.push(format!("{stem}~{version}.png"));
    }
    urls.push(plain);
    urls
}


/// Resolves a Flash `/play/baricons/.../<stem>~*.swf` URL to `(cache_key, candidate_h5_urls)`
/// under `https://aola.100bt.com/h5/hud/icons/`. Does not restrict to a static version.json
/// snapshot because H5 serves newer weekly event icons (e.g. `img_aolaaoqivote.png`) directly.
pub fn resolve_baricon_h5_candidates(url: &str) -> Option<(String, Vec<String>)> {
    let rest = url
        .strip_prefix("https://aola.100bt.com/play/baricons/")
        .or_else(|| url.strip_prefix("http://aola.100bt.com/play/baricons/"))?;
    let file = rest.rsplit('/').next()?;
    if !file.ends_with(".swf") {
        return None;
    }
    let stem = file
        .split('~')
        .next()
        .unwrap_or(file)
        .trim_end_matches(".swf")
        .to_ascii_lowercase();
    if stem.is_empty() {
        return None;
    }
    let trimmed = stem
        .strip_suffix("icon")
        .or_else(|| stem.strip_suffix("btn"))
        .unwrap_or(&stem);

    let mut names: Vec<String> = Vec::with_capacity(5);
    let alias: Option<&str> = match stem.as_str() {
        "usticon" | "ust" => Some("img_universesecrettreasure.png"),
        "bxfl" | "bxflicon" | "baixing" | "baixingfuli" | "baixingfuliicon"
        | "baixinghuodongye" | "baixinghuodongyeicon" => Some("img_baixinghuodongye.png"),
        "kxlzfdicon" | "kxlzfd" => Some("img_kxlzfd.png"),
        "guangqisupremegifticon" | "guangqisupremegift" => Some("img_guangqisupremegift.png"),
        "saijizonglan" | "saijizonglanicon" | "seasonoverview" | "seasonoverviewicon" => {
            Some("img_saijizonglan.png")
        }
        "liuxingpass" | "liuxingpassicon" | "liuxingpass25" | "liuxingpass25icon" => {
            Some("img_liuxingpass25.png")
        }
        "zuixinhuodong" | "zuixinhuodongicon" | "newactivity" | "newactivityicon" => {
            Some("btn_zuixinhuodong.png")
        }
        "nianfei" | "nianfeiicon" | "annualfee" | "annualfeeicon" => Some("btn_zjm_nianfei.png"),
        "laoshou" | "laoshouicon" => Some("btn_zjm_laoshou.png"),
        "ycxb" | "ycxbicon" => Some("img_ycxb.png"),
        "kuanianyue" | "kuanianyueicon" => Some("btn_zjm_kuanianyue.png"),
        "zuduizhuxing" | "zuduizhuxingicon" => Some("btn_zuduizhuxing.png"),
        "oys" | "oysicon" => Some("img_oysicon.png"),
        _ => None,
    };
    let mut push_unique = |name: String| {
        if !names.contains(&name) {
            names.push(name);
        }
    };
    if let Some(a) = alias {
        push_unique(a.to_string());
    }
    push_unique(format!("img_{trimmed}.png"));
    if stem != trimmed {
        push_unique(format!("img_{stem}.png"));
    }
    push_unique(format!("btn_{trimmed}.png"));
    push_unique(format!("btn_zjm_{trimmed}.png"));

    let urls = names
        .into_iter()
        .map(|n| format!("https://aola.100bt.com/h5/hud/icons/{n}"))
        .collect();
    Some((stem, urls))
}

/// Upgrades a Flash `/play/baricons/.../*.swf` activity icon in-place by replacing ALL primary
/// icon bitmaps (both normal `upState` and hover `overState`, skipping tiny corner badges
/// smaller than 32x32px) with the official H5 lossless HD PNG.
pub fn upgrade_baricon_swf(orig_swf: &[u8], icon_png: &[u8]) -> Option<Vec<u8>> {
    let (png_w, png_h) = parse_png_dimensions(icon_png)?;
    let swf_buf = swf::decompress_swf(orig_swf).ok()?;
    let mut parsed = swf::parse_swf(&swf_buf).ok()?;

    let mut bitmap_ids = Vec::new();
    for tag in &parsed.tags {
        match tag {
            Tag::DefineBits { id, .. } | Tag::DefineBitsJpeg2 { id, .. } => bitmap_ids.push(*id),
            Tag::DefineBitsJpeg3(b) => bitmap_ids.push(b.id),
            Tag::DefineBitsLossless(b) => bitmap_ids.push(b.id),
            _ => {}
        }
    }
    if bitmap_ids.is_empty() || bitmap_ids.len() > 6 {
        return None;
    }
    // Collect ALL bitmaps used by icon-sized shapes (>= 32x32 px = 640x640 twips),
    // so both `upState` and `overState` get upgraded while tiny "最新" badges are preserved.
    let mut target_bids: Vec<CharacterId> = Vec::new();
    let mut best_bid = bitmap_ids[0];
    let mut best_area: i64 = -1;
    for tag in &parsed.tags {
        if let Tag::DefineShape(shape) = tag {
            let w = i64::from(shape.shape_bounds.x_max.get() - shape.shape_bounds.x_min.get()).max(0);
            let h = i64::from(shape.shape_bounds.y_max.get() - shape.shape_bounds.y_min.get()).max(0);
            let area = w * h;
            for fill in &shape.styles.fill_styles {
                if let FillStyle::Bitmap { id, .. } = fill
                    && bitmap_ids.contains(id)
                {
                    if area > best_area {
                        best_area = area;
                        best_bid = *id;
                    }
                    if w >= 640 && h >= 640 && !target_bids.contains(id) {
                        target_bids.push(*id);
                    }
                }
            }
        }
    }
    if target_bids.is_empty() {
        target_bids.push(best_bid);
    }
    let mut upgraded = false;
    for tag in &mut parsed.tags {
        let tag_bid = match tag {
            Tag::DefineBits { id, .. } | Tag::DefineBitsJpeg2 { id, .. } => Some(*id),
            Tag::DefineBitsJpeg3(b) => Some(b.id),
            Tag::DefineBitsLossless(b) => Some(b.id),
            _ => None,
        };
        if let Some(bid) = tag_bid
            && target_bids.contains(&bid)
        {
            *tag = Tag::DefineBitsJpeg2 {
                id: bid,
                jpeg_data: icon_png,
            };
            upgraded = true;
            continue;
        }
        if let Tag::DefineShape(shape) = tag {
            let new_matrix = fit_bitmap_matrix(&shape.shape_bounds, png_w, png_h);
            for fill in &mut shape.styles.fill_styles {
                if let FillStyle::Bitmap {
                    id,
                    matrix,
                    is_smoothed,
                    ..
                } = fill
                    && target_bids.contains(id)
                {
                    *matrix = new_matrix;
                    *is_smoothed = true;
                }
            }
        }
    }
    if !upgraded {
        return None;
    }
    let mut header: Header = parsed.header.swf_header().clone();
    header.compression = Compression::None;
    if header.version < 8 {
        header.version = 8;
    }
    let mut out = Vec::with_capacity(orig_swf.len() + icon_png.len());
    swf::write_swf(&header, &parsed.tags, &mut out).ok()?;
    Some(out)
}

/// Replaces all bitmaps EXCEPT the first frame in a `petmovie{id}_0.swf` with a 1x1
/// transparent `DefineBitsLossless2` placeholder when H5 Spine is ready to render it.
/// Keeping frame 1 intact preserves exact Flash `parent_bounds` for Spine layout locking,
/// while stripping frames 2..N eliminates the 2-3 second main-thread decode freeze and
/// ~200 MB RAM bloat on heavy dynamic portraits like 「祈」 and 「银河」.
pub fn strip_petmovie_bitmaps_keep_first(orig_swf: &[u8]) -> Option<Vec<u8>> {
    let swf_buf = swf::decompress_swf(orig_swf).ok()?;
    let mut parsed = swf::parse_swf(&swf_buf).ok()?;

    // Pre-compressed zlib payload for 1x1 transparent ARGB `[0, 0, 0, 0]`
    let mut enc = ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(&[0u8, 0, 0, 0]).ok()?;
    let tiny_zlib = enc.finish().ok()?;

    let mut seen_first = false;
    let mut stripped_count = 0usize;
    for tag in &mut parsed.tags {
        let bmp_id = match tag {
            Tag::DefineBits { id, .. } | Tag::DefineBitsJpeg2 { id, .. } => Some(*id),
            Tag::DefineBitsJpeg3(b) => Some(b.id),
            Tag::DefineBitsLossless(b) => Some(b.id),
            _ => None,
        };
        if let Some(id) = bmp_id {
            if !seen_first {
                seen_first = true;
                continue;
            }
            *tag = Tag::DefineBitsLossless(DefineBitsLossless {
                version: 2,
                id,
                format: BitmapFormat::Rgb32,
                width: 1,
                height: 1,
                data: &tiny_zlib,
            });
            stripped_count += 1;
        }
    }
    if stripped_count == 0 {
        return None;
    }
    let mut header: Header = parsed.header.swf_header().clone();
    header.compression = Compression::None;
    if header.version < 8 {
        header.version = 8;
    }
    let mut out = Vec::with_capacity(orig_swf.len() / 8 + 4096);
    swf::write_swf(&header, &parsed.tags, &mut out).ok()?;
    Some(out)
}

/// Upgrades ONLY true single-frame, single-bitmap square `peticon{id}.swf` avatars using
/// official H5 250x250 PNG. Full-body Warehouse/Pokedex MovieClips (including vector-drawn
/// Legend/old-era pets like 传奇天使王 that have dozens of vector shapes + 1 glow bitmap)
/// MUST be passed through untouched so background glow bitmaps are never replaced with face PNGs.
pub fn upgrade_plain_peticon_swf(orig_swf: &[u8], icon_png: &[u8]) -> Option<Vec<u8>> {
    let swf_buf = swf::decompress_swf(orig_swf).ok()?;
    let parsed = swf::parse_swf(&swf_buf).ok()?;
    if parsed.header.num_frames() > 1 {
        return None;
    }
    let mut bitmap_count = 0usize;
    let mut shape_count = 0usize;
    let mut sprite_count = 0usize;
    for tag in &parsed.tags {
        match tag {
            Tag::DefineBits { .. }
            | Tag::DefineBitsJpeg2 { .. }
            | Tag::DefineBitsJpeg3(_)
            | Tag::DefineBitsLossless(_) => {
                bitmap_count += 1;
                if bitmap_count > 1 {
                    return None;
                }
            }
            Tag::DefineShape(_) => {
                shape_count += 1;
                if shape_count > 2 {
                    return None;
                }
            }
            Tag::DefineSprite(_) => {
                sprite_count += 1;
                if sprite_count > 1 {
                    return None;
                }
            }
            _ => {}
        }
    }
    if bitmap_count != 1 {
        return None;
    }
    upgrade_baricon_swf(orig_swf, icon_png)
}

/// Replaces a full-body Warehouse/Pokedex `peticon{source}.swf` (for old-era modded pets)
/// with the target pet's HD full-body portrait PNG while preserving the original SWF's
/// `DoABC`/`SymbolClass` metadata so AS3 class lookups never fail.
pub fn replace_warehouse_portrait_swf(orig_swf: &[u8], portrait_png: &[u8]) -> Option<Vec<u8>> {
    let (png_w, png_h) = parse_png_dimensions(portrait_png)?;
    let swf_buf = swf::decompress_swf(orig_swf).ok()?;
    let parsed = swf::parse_swf(&swf_buf).ok()?;

    // Compute a clean centered display rectangle inside the SWF stage (fallback 320x320).
    let stage = parsed.header.stage_size();
    let sw = (stage.x_max.get() - stage.x_min.get()).max(320 * 20);
    let sh = (stage.y_max.get() - stage.y_min.get()).max(320 * 20);
    let aspect = f64::from(png_w) / f64::from(png_h).max(1.0);
    let (dw, dh) = if (sw as f64 / sh as f64) > aspect {
        ((sh as f64 * aspect).round() as i32, sh)
    } else {
        (sw, (sw as f64 / aspect).round() as i32)
    };
    let cx = (stage.x_min.get() + stage.x_max.get()) / 2;
    let cy = (stage.y_min.get() + stage.y_max.get()) / 2;
    let bounds = swf::Rectangle {
        x_min: swf::Twips::new(cx - dw / 2),
        x_max: swf::Twips::new(cx + dw / 2),
        y_min: swf::Twips::new(cy - dh / 2),
        y_max: swf::Twips::new(cy + dh / 2),
    };

    let bmp_id: u16 = 60001;
    let shape_id: u16 = 60002;
    let matrix = fit_bitmap_matrix(&bounds, png_w, png_h);
    let shape = swf::Shape {
        version: 4,
        id: shape_id,
        shape_bounds: bounds.clone(),
        edge_bounds: bounds.clone(),
        flags: swf::ShapeFlag::HAS_NON_SCALING_STROKES,
        styles: swf::ShapeStyles {
            fill_styles: vec![FillStyle::Bitmap {
                id: bmp_id,
                matrix,
                is_smoothed: true,
                is_repeating: false,
            }],
            line_styles: vec![],
        },
        shape: vec![
            swf::ShapeRecord::StyleChange(Box::new(swf::StyleChangeData {
                move_to: Some(swf::Point::new(bounds.x_min, bounds.y_min)),
                fill_style_0: None,
                fill_style_1: Some(1),
                line_style: None,
                new_styles: None,
            })),
            swf::ShapeRecord::StraightEdge {
                delta: swf::PointDelta::new(
                    swf::Twips::new(bounds.x_max.get() - bounds.x_min.get()),
                    swf::Twips::ZERO,
                ),
            },
            swf::ShapeRecord::StraightEdge {
                delta: swf::PointDelta::new(
                    swf::Twips::ZERO,
                    swf::Twips::new(bounds.y_max.get() - bounds.y_min.get()),
                ),
            },
            swf::ShapeRecord::StraightEdge {
                delta: swf::PointDelta::new(
                    swf::Twips::new(bounds.x_min.get() - bounds.x_max.get()),
                    swf::Twips::ZERO,
                ),
            },
            swf::ShapeRecord::StraightEdge {
                delta: swf::PointDelta::new(
                    swf::Twips::ZERO,
                    swf::Twips::new(bounds.y_min.get() - bounds.y_max.get()),
                ),
            },
        ],
    };

    let mut new_tags: Vec<Tag<'_>> = Vec::new();
    for tag in parsed.tags {
        match tag {
            Tag::FileAttributes(_)
            | Tag::SetBackgroundColor(_)
            | Tag::Metadata(_)
            | Tag::ScriptLimits { .. }
            | Tag::DoAbc(_)
            | Tag::DoAbc2(_)
            | Tag::SymbolClass(_) => new_tags.push(tag),
            _ => {}
        }
    }
    new_tags.push(Tag::DefineBitsJpeg2 {
        id: bmp_id,
        jpeg_data: portrait_png,
    });
    new_tags.push(Tag::DefineShape(Box::new(shape)));
    new_tags.push(Tag::PlaceObject(Box::new(swf::PlaceObject {
        version: 2,
        action: swf::PlaceObjectAction::Place(shape_id),
        depth: 1,
        matrix: None,
        color_transform: None,
        ratio: None,
        name: None,
        clip_depth: None,
        class_name: None,
        filters: None,
        background_color: None,
        clip_actions: None,
        has_image: false,
        is_bitmap_cached: None,
        is_visible: None,
        blend_mode: None,
        amf_data: None,
    })));
    new_tags.push(Tag::ShowFrame);

    let mut header: Header = parsed.header.swf_header().clone();
    header.compression = Compression::None;
    header.num_frames = 1;
    if header.version < 9 {
        header.version = 9;
    }
    let mut out = Vec::with_capacity(portrait_png.len() + 2048);
    swf::write_swf(&header, &new_tags, &mut out).ok()?;
    Some(out)
}

/// Upgrades a static `petskinbackground{id}.swf` (960x560 JPEG, including multi-layer static
/// posters with <= 4 bitmaps for IDs < 4400) in-place with the official H5 1600x934 PNG.
pub fn upgrade_petskinbackground_swf(orig_swf: &[u8], bg_png: &[u8]) -> Option<Vec<u8>> {
    let (png_w, png_h) = parse_png_dimensions(bg_png)?;
    let swf_buf = swf::decompress_swf(orig_swf).ok()?;
    let mut parsed = swf::parse_swf(&swf_buf).ok()?;

    let mut bitmap_ids = Vec::new();
    for tag in &parsed.tags {
        match tag {
            Tag::DefineBits { id, .. } | Tag::DefineBitsJpeg2 { id, .. } => bitmap_ids.push(*id),
            Tag::DefineBitsJpeg3(b) => bitmap_ids.push(b.id),
            Tag::DefineBitsLossless(b) => bitmap_ids.push(b.id),
            _ => {}
        }
    }
    if bitmap_ids.is_empty() || bitmap_ids.len() > 4 {
        return None;
    }
    // Pick the largest bitmap (the poster background) by shape area.
    let mut target_bid = bitmap_ids[0];
    let mut best_area: i64 = -1;
    for tag in &parsed.tags {
        if let Tag::DefineShape(shape) = tag {
            let w = i64::from(shape.shape_bounds.x_max.get() - shape.shape_bounds.x_min.get()).max(0);
            let h = i64::from(shape.shape_bounds.y_max.get() - shape.shape_bounds.y_min.get()).max(0);
            let area = w * h;
            for fill in &shape.styles.fill_styles {
                if let FillStyle::Bitmap { id, .. } = fill
                    && bitmap_ids.contains(id)
                    && area > best_area
                {
                    best_area = area;
                    target_bid = *id;
                }
            }
        }
    }
    let mut upgraded = false;
    for tag in &mut parsed.tags {
        let is_target = match tag {
            Tag::DefineBits { id, .. } | Tag::DefineBitsJpeg2 { id, .. } => *id == target_bid,
            Tag::DefineBitsJpeg3(b) => b.id == target_bid,
            Tag::DefineBitsLossless(b) => b.id == target_bid,
            _ => false,
        };
        if is_target {
            *tag = Tag::DefineBitsJpeg2 {
                id: target_bid,
                jpeg_data: bg_png,
            };
            upgraded = true;
            continue;
        }
        if let Tag::DefineShape(shape) = tag {
            let new_matrix = fit_bitmap_matrix(&shape.shape_bounds, png_w, png_h);
            for fill in &mut shape.styles.fill_styles {
                if let FillStyle::Bitmap {
                    id,
                    matrix,
                    is_smoothed,
                    ..
                } = fill
                    && *id == target_bid
                {
                    *matrix = new_matrix;
                    *is_smoothed = true;
                }
            }
        }
    }
    if !upgraded {
        return None;
    }
    let mut header: Header = parsed.header.swf_header().clone();
    header.compression = Compression::None;
    if header.version < 8 {
        header.version = 8;
    }
    let mut out = Vec::with_capacity(orig_swf.len() + bg_png.len());
    swf::write_swf(&header, &parsed.tags, &mut out).ok()?;
    Some(out)
}

/// Parses `(width, height)` from a PNG IHDR chunk without decoding pixel data.
pub fn parse_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[0..8] != PNG_SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return None;
    }
    Some((w, h))
}

/// Applies a smooth anti-aliased circular alpha mask to an RGBA image and encodes it
/// as zlib-compressed premultiplied ARGB suitable for SWF `DefineBitsLossless2`.
/// Matches Flash's original circular `_F` avatar silhouette so HD portraits sit cleanly
/// inside circular team-bar / battle-HUD ring frames without square corners.
fn encode_circular_lossless2(png_bytes: &[u8]) -> Option<(u16, u16, Vec<u8>)> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || w > 2048 || h > 2048 {
        return None;
    }
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let radius = (w.min(h) as f32) * 0.485;
    let raw = img.as_raw();
    let mut argb = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for y in 0..h {
        let dy = (y as f32 + 0.5) - cy;
        let dy2 = dy * dy;
        for x in 0..w {
            let dx = (x as f32 + 0.5) - cx;
            let dist = (dx * dx + dy2).sqrt();
            let mask = ((radius + 0.75 - dist) / 1.5).clamp(0.0, 1.0);
            let idx = ((y * w + x) as usize) * 4;
            let r = raw[idx] as u32;
            let g = raw[idx + 1] as u32;
            let b = raw[idx + 2] as u32;
            let a = ((raw[idx + 3] as f32) * mask).round() as u32;
            let pr = ((r * a + 127) / 255) as u8;
            let pg = ((g * a + 127) / 255) as u8;
            let pb = ((b * a + 127) / 255) as u8;
            argb.push(a as u8);
            argb.push(pr);
            argb.push(pg);
            argb.push(pb);
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&argb).ok()?;
    let compressed = encoder.finish().ok()?;
    Some((w as u16, h as u16, compressed))
}

fn find_first_placed_character(sprite_tags: &[Tag<'_>]) -> Option<CharacterId> {
    for tag in sprite_tags {
        if let Tag::PlaceObject(po) = tag {
            match po.action {
                swf::PlaceObjectAction::Place(id) | swf::PlaceObjectAction::Replace(id) => {
                    return Some(id);
                }
                swf::PlaceObjectAction::Modify | swf::PlaceObjectAction::None => {}
            }
        }
    }
    None
}

fn find_bitmap_fill_id(fill_styles: &[FillStyle]) -> Option<CharacterId> {
    for fill in fill_styles {
        if let FillStyle::Bitmap { id, .. } = fill
            && *id != 65535
        {
            return Some(*id);
        }
    }
    None
}

fn fit_bitmap_matrix(bounds: &swf::Rectangle<Twips>, png_w: u32, png_h: u32) -> Matrix {
    let rect_w = (bounds.x_max.get() - bounds.x_min.get()).max(1) as f64;
    let rect_h = (bounds.y_max.get() - bounds.y_min.get()).max(1) as f64;
    let pw = png_w as f64;
    let ph = png_h as f64;
    // Uniform cover-fit so the HD portrait fills the exact original shape bounds
    // with zero stretching and zero empty gaps.
    let scale = (rect_w / pw).max(rect_h / ph);
    let draw_w = pw * scale;
    let draw_h = ph * scale;
    let tx = bounds.x_min.get() as f64 + (rect_w - draw_w) * 0.5;
    let ty = bounds.y_min.get() as f64 + (rect_h - draw_h) * 0.5;
    let s = Fixed16::from_f64(scale);
    Matrix {
        a: s,
        b: Fixed16::ZERO,
        c: Fixed16::ZERO,
        d: s,
        tx: Twips::new(tx.round() as i32),
        ty: Twips::new(ty.round() as i32),
    }
}

/// Upgrades a Flash `petfighticon` SWF in-place by replacing its low-res `_Half` (87x100)
/// and/or `_F` (60x60 circular) bitmaps with official H5 high-resolution PNGs while
/// preserving all original `SymbolClass` exports, `DoAbc2` scripts, `DefineSprite`
/// hierarchy, and shape bounds. `_F` is circular-masked to fit round UI frames.
pub fn upgrade_petfighticon_swf(
    orig_swf: &[u8],
    half_png: Option<&[u8]>,
    face_png: Option<&[u8]>,
) -> Option<Vec<u8>> {
    let half = half_png.and_then(|b| parse_png_dimensions(b).map(|(w, h)| (b, w, h)));
    let face_masked = face_png.and_then(encode_circular_lossless2);
    if half.is_none() && face_masked.is_none() {
        return None;
    }

    let swf_buf = swf::decompress_swf(orig_swf).ok()?;
    let mut parsed = swf::parse_swf(&swf_buf).ok()?;

    // 1. Find `_Half` and `_F` sprite IDs from `SymbolClass`.
    let mut half_sprite_id: Option<CharacterId> = None;
    let mut face_sprite_id: Option<CharacterId> = None;
    for tag in &parsed.tags {
        if let Tag::SymbolClass(links) = tag {
            for link in links {
                let name = link.class_name.to_str_lossy(swf::UTF_8);
                if name.ends_with("_Half") {
                    half_sprite_id = Some(link.id);
                } else if name.ends_with("_F") {
                    face_sprite_id = Some(link.id);
                }
            }
        }
    }

    // 2. Map sprite IDs -> shape IDs via `DefineSprite`.
    let mut half_shape_id: Option<CharacterId> = None;
    let mut face_shape_id: Option<CharacterId> = None;
    for tag in &parsed.tags {
        if let Tag::DefineSprite(sprite) = tag {
            if Some(sprite.id) == half_sprite_id {
                half_shape_id = find_first_placed_character(&sprite.tags);
            } else if Some(sprite.id) == face_sprite_id {
                face_shape_id = find_first_placed_character(&sprite.tags);
            }
        }
    }

    // 3. Map shape IDs -> bitmap IDs via `DefineShape`.
    let mut half_bitmap_id: Option<CharacterId> = None;
    let mut face_bitmap_id: Option<CharacterId> = None;
    for tag in &parsed.tags {
        if let Tag::DefineShape(shape) = tag {
            if Some(shape.id) == half_shape_id {
                half_bitmap_id = find_bitmap_fill_id(&shape.styles.fill_styles);
            } else if Some(shape.id) == face_shape_id {
                face_bitmap_id = find_bitmap_fill_id(&shape.styles.fill_styles);
            }
        }
    }

    // Ensure half and face don't accidentally share the same bitmap ID.
    let mut upgraded_any = false;
    let half_target = half.and_then(|img| Some((half_shape_id?, half_bitmap_id?, img)));
    let face_target = face_masked.as_ref().and_then(|(w, h, data)| {
        let sid = face_shape_id?;
        let bid = face_bitmap_id?;
        if half_target.is_some_and(|(_, hb, _)| hb == bid) {
            return None;
        }
        Some((sid, bid, (*w, *h, data.as_slice())))
    });

    if half_target.is_none() && face_target.is_none() {
        return None;
    }

    // 4. Replace bitmap tags and update shape bitmap fill matrices in-place.
    for tag in &mut parsed.tags {
        let tag_bmp_id = match tag {
            Tag::DefineBits { id, .. } | Tag::DefineBitsJpeg2 { id, .. } => Some(*id),
            Tag::DefineBitsJpeg3(b) => Some(b.id),
            Tag::DefineBitsLossless(b) => Some(b.id),
            _ => None,
        };
        if let Some(id) = tag_bmp_id {
            if let Some((_, bid, (png_bytes, _, _))) = half_target
                && id == bid
            {
                *tag = Tag::DefineBitsJpeg2 {
                    id,
                    jpeg_data: png_bytes,
                };
                upgraded_any = true;
                continue;
            }
            if let Some((_, bid, (w, h, zlib_data))) = face_target
                && id == bid
            {
                *tag = Tag::DefineBitsLossless(DefineBitsLossless {
                    version: 2,
                    id,
                    format: BitmapFormat::Rgb32,
                    width: w,
                    height: h,
                    data: zlib_data,
                });
                upgraded_any = true;
                continue;
            }
        }

        if let Tag::DefineShape(shape) = tag {
            // Update EVERY DefineShape referencing an upgraded bitmap ID (not just the primary shape)
            // so secondary/mask/thumbnail shapes never sample the new HD bitmap with the old 87px matrix.
            for fill in &mut shape.styles.fill_styles {
                if let FillStyle::Bitmap {
                    id,
                    matrix,
                    is_smoothed,
                    ..
                } = fill
                {
                    let dims = if let Some((_, bid, (_, w, h))) = half_target
                        && *id == bid
                    {
                        Some((w, h))
                    } else if let Some((_, bid, (w, h, _))) = face_target
                        && *id == bid
                    {
                        Some((u32::from(w), u32::from(h)))
                    } else {
                        None
                    };
                    if let Some((png_w, png_h)) = dims {
                        *matrix = fit_bitmap_matrix(&shape.shape_bounds, png_w, png_h);
                        *is_smoothed = true;
                    }
                }
            }
        }
    }

    if !upgraded_any {
        return None;
    }

    // 5. Serialize as uncompressed SWF (FWS) so Ruffle loads it immediately with zero recompression cost.
    let mut header: Header = parsed.header.swf_header().clone();
    header.compression = Compression::None;
    if header.version < 8 {
        header.version = 8;
    }
    let mut out = Vec::with_capacity(
        orig_swf.len()
            + half.map_or(0, |(b, _, _)| b.len())
            + face_masked.as_ref().map_or(0, |(_, _, d)| d.len()),
    );
    swf::write_swf(&header, &parsed.tags, &mut out).ok()?;
    Some(out)
}

// ─── Appearance Modding (形态 / 皮肤 / 官方海报 / 本地自定义海报) ─────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PosterMod {
    Official(String),
    LocalFile(String),
}

static MOD_ENABLED: AtomicBool = AtomicBool::new(true);

pub fn is_mod_enabled() -> bool {
    MOD_ENABLED.load(Ordering::Relaxed)
}

pub fn set_mod_enabled(enabled: bool) {
    MOD_ENABLED.store(enabled, Ordering::Relaxed);
    let keys: Vec<String> = with_mod_state(|st| st.pet_mods.keys().cloned().collect());
    for id in keys {
        crate::aola_spine::remove_spine(&format!("petmovie:{id}"));
        crate::aola_spine::remove_spine(&format!("fight:{id}"));
    }
}

#[derive(Default)]
struct ModState {
    loaded: bool,
    pet_mods: std::collections::BTreeMap<String, String>,
    poster_mods: std::collections::BTreeMap<String, PosterMod>,
    known_pets: std::collections::BTreeMap<String, String>,
    known_skins: std::collections::BTreeMap<String, String>,
    known_posters: std::collections::BTreeMap<String, String>,
}

static MOD_STATE: std::sync::OnceLock<std::sync::Mutex<ModState>> = std::sync::OnceLock::new();

fn mod_rules_path() -> Option<std::path::PathBuf> {
    let root = std::env::var_os("LOCALAPPDATA")?;
    Some(std::path::PathBuf::from(root).join("AolaLauncherDev").join("ModRules.json"))
}

fn ensure_mods_loaded(st: &mut ModState) {
    if st.loaded {
        return;
    }
    st.loaded = true;
    if let Some(path) = mod_rules_path()
        && let Ok(raw) = std::fs::read_to_string(&path)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        if let Some(obj) = val.get("petMods").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(dst) = v.as_str()
                    && !k.is_empty()
                    && !dst.is_empty()
                {
                    st.pet_mods.insert(k.clone(), dst.to_string());
                }
            }
        }
        if let Some(obj) = val.get("posterMods").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    if let Some(id) = s.strip_prefix("id:") {
                        st.poster_mods
                            .insert(k.clone(), PosterMod::Official(id.to_string()));
                    } else if let Some(file) = s.strip_prefix("file:") {
                        st.poster_mods
                            .insert(k.clone(), PosterMod::LocalFile(file.to_string()));
                    }
                }
            }
        }
    }
}

fn save_mods_locked(st: &ModState) {
    let Some(path) = mod_rules_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut pet_obj = serde_json::Map::new();
    for (k, v) in &st.pet_mods {
        pet_obj.insert(k.clone(), serde_json::Value::String(v.clone()));
    }
    let mut poster_obj = serde_json::Map::new();
    for (k, v) in &st.poster_mods {
        let encoded = match v {
            PosterMod::Official(id) => format!("id:{id}"),
            PosterMod::LocalFile(p) => format!("file:{p}"),
        };
        poster_obj.insert(k.clone(), serde_json::Value::String(encoded));
    }
    let root = serde_json::json!({
        "petMods": pet_obj,
        "posterMods": poster_obj,
    });
    let _ = std::fs::write(path, root.to_string());
}

fn with_mod_state<R>(f: impl FnOnce(&mut ModState) -> R) -> R {
    let m = MOD_STATE.get_or_init(|| std::sync::Mutex::new(ModState::default()));
    let mut guard = m.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mods_loaded(&mut guard);
    f(&mut guard)
}

pub const HD_PET_START: u32 = 4400;

pub fn uses_legacy_pet_assets(id: &str) -> bool {
    id.parse::<u32>().is_ok_and(|id| (1..HD_PET_START).contains(&id))
}

fn legacy_movies() -> &'static std::sync::Mutex<std::collections::HashSet<u32>> {
    static LEGACY: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u32>>> =
        std::sync::OnceLock::new();
    LEGACY.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::from([1])))
}

pub fn has_legacy_movie(id: u32) -> bool {
    legacy_movies().lock().is_ok_and(|set| set.contains(&id))
}

pub fn active_legacy_mod_target(id: u32) -> bool {
    if !is_mod_enabled() || !has_legacy_movie(id) {
        return false;
    }
    let target = id.to_string();
    with_mod_state(|state| state.pet_mods.values().any(|value| value == &target))
}

/// A legacy movie is usable only when both of the game's facing symbols exist.
pub fn register_legacy_movie(id: u32, bytes: &[u8]) -> bool {
    if !(1..HD_PET_START).contains(&id) {
        return false;
    }
    let Ok(buffer) = swf::decompress_swf(bytes) else { return false; };
    let Ok(parsed) = swf::parse_swf(&buffer) else { return false; };
    let front = format!("mmo.petfight.pet{id}_1");
    let back = format!("mmo.petfight.pet{id}_2");
    let (mut has_front, mut has_back) = (false, false);
    for tag in &parsed.tags {
        if let Tag::SymbolClass(links) = tag {
            for link in links {
                let name = link.class_name.to_str_lossy(swf::UTF_8);
                has_front |= name == front;
                has_back |= name == back;
            }
        }
    }
    if has_front && has_back && let Ok(mut ids) = legacy_movies().lock() {
        ids.insert(id);
        true
    } else {
        false
    }
}

pub fn resolve_pet_mod(id: &str) -> String {
    if !is_mod_enabled() {
        return id.to_string();
    }
    with_mod_state(|st| {
        st.pet_mods
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    })
}

pub fn resolve_poster_mod(bg_id: &str) -> Option<PosterMod> {
    if !is_mod_enabled() {
        return None;
    }
    with_mod_state(|st| st.poster_mods.get(bg_id).cloned())
}

pub fn set_pet_mod(src: String, dst: String) {
    with_mod_state(|st| {
        if src == dst || dst.trim().is_empty() {
            st.pet_mods.remove(&src);
        } else {
            st.pet_mods.insert(src.clone(), dst);
        }
        save_mods_locked(st);
    });
    crate::aola_spine::remove_spine(&format!("petmovie:{src}"));
    crate::aola_spine::remove_spine(&format!("fight:{src}"));
}

pub fn remove_pet_mod(src: &str) {
    with_mod_state(|st| {
        st.pet_mods.remove(src);
        save_mods_locked(st);
    });
    crate::aola_spine::remove_spine(&format!("petmovie:{src}"));
    crate::aola_spine::remove_spine(&format!("fight:{src}"));
}

pub fn set_poster_mod(src: String, target: PosterMod) {
    with_mod_state(|st| {
        st.poster_mods.insert(src, target);
        save_mods_locked(st);
    });
}

pub fn remove_poster_mod(src: &str) {
    with_mod_state(|st| {
        st.poster_mods.remove(src);
        save_mods_locked(st);
    });
}

pub fn clear_all_mods() {
    let keys: Vec<String> = with_mod_state(|st| {
        let k: Vec<String> = st.pet_mods.keys().cloned().collect();
        st.pet_mods.clear();
        st.poster_mods.clear();
        save_mods_locked(st);
        k
    });
    for id in keys {
        crate::aola_spine::remove_spine(&format!("petmovie:{id}"));
        crate::aola_spine::remove_spine(&format!("fight:{id}"));
    }
}

pub fn list_pet_mods() -> Vec<(String, String)> {
    with_mod_state(|st| {
        st.pet_mods
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    })
}

pub fn list_poster_mods() -> Vec<(String, PosterMod)> {
    with_mod_state(|st| {
        st.poster_mods
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    })
}

pub fn record_known_pet(id: &str, name: &str) {
    let id = id.trim();
    let name = name.trim();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return;
    }
    with_mod_state(|st| {
        if !name.is_empty() {
            st.known_pets.insert(id.to_string(), name.to_string());
        } else {
            st.known_pets.entry(id.to_string()).or_default();
        }
    });
}

pub fn list_known_pets() -> Vec<(String, String)> {
    with_mod_state(|st| {
        st.known_pets
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    })
}

pub fn record_known_skin(id: &str, name: &str) {
    let id = id.trim();
    let name = name.trim();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return;
    }
    with_mod_state(|st| {
        if !name.is_empty() {
            st.known_skins.insert(id.to_string(), name.to_string());
        } else {
            st.known_skins.entry(id.to_string()).or_default();
        }
    });
}

pub fn list_known_skins() -> Vec<(String, String)> {
    with_mod_state(|st| {
        st.known_skins
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    })
}

pub fn record_known_poster(id: &str, name: &str) {
    let id = id.trim();
    let name = name.trim();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return;
    }
    with_mod_state(|st| {
        if !name.is_empty() {
            st.known_posters.insert(id.to_string(), name.to_string());
        } else {
            st.known_posters.entry(id.to_string()).or_default();
        }
    });
}

pub fn list_known_posters() -> Vec<(String, String)> {
    with_mod_state(|st| {
        st.known_posters
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    })
}

pub fn export_mods_json() -> String {
    with_mod_state(|st| {
        let mut pet_obj = serde_json::Map::new();
        for (k, v) in &st.pet_mods {
            pet_obj.insert(k.clone(), serde_json::Value::String(v.clone()));
        }
        let mut poster_obj = serde_json::Map::new();
        for (k, v) in &st.poster_mods {
            let encoded = match v {
                PosterMod::Official(id) => format!("id:{id}"),
                PosterMod::LocalFile(p) => format!("file:{p}"),
            };
            poster_obj.insert(k.clone(), serde_json::Value::String(encoded));
        }
        serde_json::to_string_pretty(&serde_json::json!({
            "petMods": pet_obj,
            "posterMods": poster_obj,
        }))
        .unwrap_or_else(|_| "{}".to_string())
    })
}

pub fn import_mods_json(raw: &str) -> Result<usize, String> {
    let val: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("JSON 格式无效：{e}"))?;
    let mut count = 0usize;
    let mut changed_ids = Vec::new();
    with_mod_state(|st| {
        if let Some(obj) = val.get("petMods").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(dst) = v.as_str()
                    && !k.is_empty()
                    && !dst.is_empty()
                {
                    st.pet_mods.insert(k.clone(), dst.to_string());
                    changed_ids.push(k.clone());
                    count += 1;
                }
            }
        }
        if let Some(obj) = val.get("posterMods").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    if let Some(id) = s.strip_prefix("id:") {
                        st.poster_mods
                            .insert(k.clone(), PosterMod::Official(id.to_string()));
                        count += 1;
                    } else if let Some(file) = s.strip_prefix("file:") {
                        st.poster_mods
                            .insert(k.clone(), PosterMod::LocalFile(file.to_string()));
                        count += 1;
                    }
                }
            }
        }
        save_mods_locked(st);
    });
    for id in changed_ids {
        crate::aola_spine::remove_spine(&format!("petmovie:{id}"));
        crate::aola_spine::remove_spine(&format!("fight:{id}"));
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    #[test]
    fn appearance_asset_boundary_and_legacy_exports() {
        assert!(uses_legacy_pet_assets("1"));
        assert!(uses_legacy_pet_assets("4399"));
        assert!(!uses_legacy_pet_assets("4400"));
        assert!(!uses_legacy_pet_assets("4401"));
        assert!(!uses_legacy_pet_assets("0"));
        assert!(!register_legacy_movie(1, b"not a SWF"));

        if let Some(path) = std::env::var_os("AOLA_TEST_LEGACY_SWF") {
            let original = std::fs::read(path).unwrap();
            assert!(register_legacy_movie(1, &original));
            assert!(!register_legacy_movie(2, &original));
            assert!(!register_legacy_movie(4400, &original));
        }
    }

    #[test]
    fn parses_petfighticon_urls_only() {
        assert_eq!(
            parse_petfighticon_id(
                "https://aola.100bt.com/play/peticon/petfighticon/peticon4734~1210.swf"
            ),
            Some("4734")
        );
        assert_eq!(
            parse_petfighticon_id(
                "https://aola.100bt.com/play/peticon/petfighticon/peticon5119.swf"
            ),
            Some("5119")
        );
        assert_eq!(
            parse_petfighticon_id("https://aola.100bt.com/play/peticon/peticon4276~1210.swf"),
            None
        );
        assert_eq!(
            parse_petfighticon_id("https://aola.100bt.com/play/start~1234.swf"),
            None
        );
        assert_eq!(
            parse_petskinbackground_id(
                "https://aola.100bt.com/play/pet/petskin/background/petskinbackground723~1210.swf"
            ),
            Some("723")
        );
        assert_eq!(
            h5_skin_bg_url("1048"),
            "https://aola.100bt.com/h5/pet/petskin/background/bg/img_petskinbackground_1048.png"
        );
        assert_eq!(
            resolve_baricon_h5_candidates(
                "https://aola.100bt.com/play/baricons/activity240208/usticon~2026092931486490.swf"
            )
            .and_then(|(_, v)| v.into_iter().next())
            .as_deref(),
            Some("https://aola.100bt.com/h5/hud/icons/img_universesecrettreasure.png")
        );
        assert_eq!(
            resolve_baricon_h5_candidates(
                "https://aola.100bt.com/play/baricons/activity261201/aolaaoqivoteicon~12345.swf"
            )
            .and_then(|(_, v)| v.into_iter().next())
            .as_deref(),
            Some("https://aola.100bt.com/h5/hud/icons/img_aolaaoqivote.png")
        );
        assert_eq!(
            resolve_baricon_h5_candidates("https://aola.100bt.com/play/start~1234.swf"),
            None
        );
    }

    #[test]
    fn parses_valid_png_header() {
        let mut hdr = Vec::new();
        hdr.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        hdr.extend_from_slice(&13u32.to_be_bytes());
        hdr.extend_from_slice(b"IHDR");
        hdr.extend_from_slice(&250u32.to_be_bytes());
        hdr.extend_from_slice(&250u32.to_be_bytes());
        assert_eq!(parse_png_dimensions(&hdr), Some((250, 250)));
        assert_eq!(parse_png_dimensions(b"not a png"), None);
    }

    #[test]
    fn circular_mask_clears_corners_and_preserves_center() {
        let mut img = image::RgbaImage::from_pixel(32, 32, image::Rgba([200, 120, 60, 255]));
        let mut png_bytes = Vec::new();
        img.write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
        let (w, h, zlib) = encode_circular_lossless2(&png_bytes).expect("encode");
        assert_eq!((w, h), (32, 32));
        let mut decoded = Vec::new();
        ZlibDecoder::new(zlib.as_slice())
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded.len(), 32 * 32 * 4);
        // Top-left corner (0, 0) must be fully transparent
        assert_eq!(decoded[0], 0);
        // Center (16, 16) must stay opaque with original RGB
        let c = (16 * 32 + 16) * 4;
        assert_eq!(decoded[c], 255);
        assert_eq!(decoded[c + 1], 200);
        assert_eq!(decoded[c + 2], 120);
        assert_eq!(decoded[c + 3], 60);
        // Silence unused mut warning if any
        img.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
    }

    #[test]
    fn fit_bitmap_matrix_covers_bounds_centered() {
        let bounds = swf::Rectangle {
            x_min: Twips::new(-600),
            x_max: Twips::new(600),
            y_min: Twips::new(-600),
            y_max: Twips::new(600),
        };
        let m = fit_bitmap_matrix(&bounds, 250, 250);
        assert!((m.a.to_f64() - 4.8).abs() < 0.01);
        assert!((m.d.to_f64() - 4.8).abs() < 0.01);
        assert_eq!(m.tx, Twips::new(-600));
        assert_eq!(m.ty, Twips::new(-600));
    }

    #[test]
    fn static_cache_url_whitelist_is_safe() {
        assert!(is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/pet/newpetpackage~2026111953323155.swf"
        ));
        assert!(is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/petattribute/attribute29~141230.swf"
        ));
        assert!(!is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/loader~20261203133153930.swf"
        ));
        assert!(is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/versiondata~20261203133153930.swf"
        ));
        assert!(!is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/versiondata.swf"
        ));
        assert!(!is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/user/login~2026012289000603.swf"
        ));
        assert!(!is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/config/config~2026120353512417.swf"
        ));
        assert!(!is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/pet/newpetpackage~2026111953323155.swf?t=1"
        ));
        assert!(is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/loader_res~20261203133153930.swf"
        ));
        assert!(is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/config~20261210555457410.xml"
        ));
        assert!(is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/sceneitem~20261210555457410.xml"
        ));
        assert!(!is_cacheable_static_asset_url(
            "https://aola.100bt.com/play/pet/unversioned.swf"
        ));
    }
}
