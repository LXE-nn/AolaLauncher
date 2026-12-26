//! Official H5 pet/skin/poster catalog loader for Android (pure-Rust reqwest/rustls, no curl.exe).

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BASE: &str = "https://aola.100bt.com/h5/";
const CACHE_KEY: &str = "official-mod-catalog-v1.json";

#[derive(Default, Clone)]
pub struct Catalog {
    pub forms: BTreeMap<String, String>,
    pub skins: BTreeMap<String, String>,
    pub posters: BTreeMap<String, String>,
    pub poster_versions: BTreeMap<String, String>,
    version: String,
}

fn http_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(30))
        .user_agent("Mozilla/5.0 (Linux; Android 14; ARM64) AppleWebKit/537.36")
        .build()
        .context("初始化官方目录 HTTP 客户端失败")
}

pub fn fetch_url(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let resp = http_client()?.get(url).send().with_context(|| format!("请求 {url} 失败"))?;
    ensure!(resp.status().is_success(), "HTTP {}", resp.status());
    let bytes = resp.bytes().context("读取响应体失败")?;
    ensure!(bytes.len() <= max_bytes, "资源体积超出上限");
    Ok(bytes.to_vec())
}

fn fetch(path: &str, max_bytes: usize) -> Result<Vec<u8>> {
    fetch_url(&format!("{BASE}{path}"), max_bytes)
}

fn versioned(path: &str, version: &str) -> Option<String> {
    if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (stem, ext) = path.rsplit_once('.')?;
    Some(format!("{stem}~{version}.{ext}"))
}

fn resource_version(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.as_u64()?.to_string()),
        _ => None,
    }
}

fn download(path: &str, versions: &Value, limit: usize) -> Result<Vec<u8>> {
    let version = resource_version(&versions[path])
        .with_context(|| format!("官方清单缺少 {path} 的资源版本"))?;
    fetch(
        &versioned(path, &version).context("官方资源版本格式异常")?,
        limit,
    )
}

pub fn poster_url(id: &str, version: &str) -> Option<String> {
    let path = format!("pet/petskin/background/bg/img_petskinbackground_{id}.png");
    Some(format!("{BASE}{}", versioned(&path, version)?))
}

fn load_cached() -> Option<Catalog> {
    let bytes = ruffle_core::aola_h5_pet::disk_cache_get(CACHE_KEY)?;
    let root: Value = serde_json::from_slice(&bytes).ok()?;
    let read_map = |field: &str| -> BTreeMap<String, String> {
        root.get(field)
            .and_then(|v| v.as_object())
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    };
    let cat = Catalog {
        forms: read_map("forms"),
        skins: read_map("skins"),
        posters: read_map("posters"),
        poster_versions: read_map("poster_versions"),
        version: root
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    };
    if cat.forms.is_empty() { None } else { Some(cat) }
}

fn save_cached(cat: &Catalog) {
    let payload = serde_json::json!({
        "version": cat.version,
        "forms": cat.forms,
        "skins": cat.skins,
        "posters": cat.posters,
        "poster_versions": cat.poster_versions,
    });
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        ruffle_core::aola_h5_pet::disk_cache_put(CACHE_KEY, &bytes);
    }
}

fn fetch_fresh() -> Result<Catalog> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ver_bytes = fetch(&format!("version.json?t={ts}"), 8 * 1024 * 1024)?;
    let versions: Value = serde_json::from_slice(&ver_bytes).context("解析 version.json 失败")?;

    let mut forms = BTreeMap::new();
    let mut skins = BTreeMap::new();
    let mut posters = BTreeMap::new();
    let mut poster_versions = BTreeMap::new();

    if let Some(obj) = versions.as_object() {
        for (path, val) in obj {
            if let Some(rest) = path.strip_prefix("pet/petskin/background/bg/img_petskinbackground_")
                && let Some(id) = rest.strip_suffix(".png")
                && id.bytes().all(|b| b.is_ascii_digit())
                && let Some(ver) = resource_version(val)
            {
                poster_versions.insert(id.to_string(), ver);
            }
        }
    }

    if let Ok(pet_bytes) = download("config/pet.json", &versions, 16 * 1024 * 1024)
        && let Ok(pet_val) = serde_json::from_slice::<Value>(&pet_bytes)
    {
        let mut collect_pet = |item: &Value| {
            let Some(id) = item
                .get("id")
                .or_else(|| item.get("petId"))
                .and_then(|v| v.as_u64().map(|n| n.to_string()).or_else(|| v.as_str().map(String::from)))
            else {
                return;
            };
            let name = item
                .get("name")
                .or_else(|| item.get("petName"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if !name.is_empty() {
                forms.insert(id, name.to_string());
            }
        };
        if let Some(arr) = pet_val.as_array() {
            for item in arr {
                collect_pet(item);
            }
        } else if let Some(obj) = pet_val.as_object() {
            for item in obj.values() {
                collect_pet(item);
            }
        }
    }

    let mut skin_ids = HashSet::new();
    if let Ok(skin_bytes) = download("config/petskin.json", &versions, 8 * 1024 * 1024)
        && let Ok(skin_val) = serde_json::from_slice::<Value>(&skin_bytes)
    {
        let mut collect_skin = |item: &Value| {
            let Some(id) = item
                .get("id")
                .or_else(|| item.get("skinId"))
                .and_then(|v| v.as_u64().map(|n| n.to_string()).or_else(|| v.as_str().map(String::from)))
            else {
                return;
            };
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if !name.is_empty() {
                skin_ids.insert(id.clone());
                skins.insert(id, name.to_string());
            }
        };
        if let Some(arr) = skin_val.as_array() {
            for item in arr {
                collect_skin(item);
            }
        } else if let Some(obj) = skin_val.as_object() {
            for item in obj.values() {
                collect_skin(item);
            }
        }
    }

    for id in poster_versions.keys() {
        let label = skins
            .get(id)
            .or_else(|| forms.get(id))
            .cloned()
            .unwrap_or_else(|| format!("官方海报 #{id}"));
        posters.insert(id.clone(), label);
    }

    if forms.is_empty() && skins.is_empty() && posters.is_empty() {
        bail!("未能从官方配置解析出有效亚比目录");
    }

    let cat = Catalog {
        forms,
        skins,
        posters,
        poster_versions,
        version: ts.to_string(),
    };
    save_cached(&cat);
    Ok(cat)
}

pub fn load() -> Result<(Catalog, bool)> {
    match fetch_fresh() {
        Ok(cat) => Ok((cat, false)),
        Err(err) => {
            if let Some(cached) = load_cached() {
                Ok((cached, true))
            } else {
                Err(err)
            }
        }
    }
}
