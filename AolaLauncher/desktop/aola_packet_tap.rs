use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_CAPACITY: usize = 1024;
const MAX_STORED_BYTES: usize = 16_384;

const SENSITIVE_KEYS: &[&str] = &[
    "cookie",
    "token",
    "ticket",
    "password",
    "passwd",
    "pwd",
    "captcha",
    "verifycode",
    "vcode",
    "session",
    "sessionid",
    "sid",
    "auth",
    "secret",
    "credential",
    "oauth",
    "skey",
    "pskey",
    "bt_auth",
    "access_token",
    "refresh_token",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Tx,
    Rx,
}

impl Direction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tx => "发送",
            Self::Rx => "接收",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Tx => "TX",
            Self::Rx => "RX",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketSource {
    LiveSocket,
    LocalTest,
}

impl PacketSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::LiveSocket => "线上实时",
            Self::LocalTest => "本机测试",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseKind {
    StructuredJson,
    Utf8Text,
    BinaryHeader,
    RawBytes,
    Redacted,
}

impl ParseKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::StructuredJson => "结构化 JSON",
            Self::Utf8Text => "UTF-8 文本",
            Self::BinaryHeader => "帧头+原始字节",
            Self::RawBytes => "原始字节",
            Self::Redacted => "已脱敏",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PacketRecord {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub direction: Direction,
    pub source: PacketSource,
    pub handle_id: u32,
    pub raw_len: usize,
    pub command_label: String,
    pub parse_kind: ParseKind,
    pub summary: String,
    pub structured_json: Option<String>,
    pub bytes: Vec<u8>,
    pub truncated: bool,
    pub redacted: bool,
}

struct TapState {
    entries: VecDeque<PacketRecord>,
    capacity: usize,
    next_seq: u64,
    dropped_count: u64,
}

impl Default for TapState {
    fn default() -> Self {
        Self {
            entries: VecDeque::with_capacity(256),
            capacity: DEFAULT_CAPACITY,
            next_seq: 1,
            dropped_count: 0,
        }
    }
}

static CAPTURING: AtomicBool = AtomicBool::new(false);
static RAW_TCP_CAPTURE: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<Mutex<TapState>> = OnceLock::new();

fn state() -> &'static Mutex<TapState> {
    STATE.get_or_init(|| Mutex::new(TapState::default()))
}

#[inline]
pub fn is_capturing() -> bool {
    CAPTURING.load(Ordering::Relaxed)
}

pub fn set_capturing(enabled: bool) {
    CAPTURING.store(enabled, Ordering::Relaxed);
}

#[inline]
pub fn is_raw_tcp_capture() -> bool {
    RAW_TCP_CAPTURE.load(Ordering::Relaxed)
}

pub fn set_raw_tcp_capture(enabled: bool) {
    RAW_TCP_CAPTURE.store(enabled, Ordering::Relaxed);
}

pub fn clear() {
    if let Ok(mut s) = state().lock() {
        s.entries.clear();
        s.dropped_count = 0;
    }
}

pub fn set_capacity(cap: usize) {
    let cap = cap.clamp(64, 4096);
    if let Ok(mut s) = state().lock() {
        s.capacity = cap;
        while s.entries.len() > cap {
            s.entries.pop_front();
            s.dropped_count += 1;
        }
    }
}

pub fn snapshot() -> (Vec<PacketRecord>, u64, usize) {
    if let Ok(s) = state().lock() {
        (s.entries.iter().cloned().collect(), s.dropped_count, s.capacity)
    } else {
        (Vec::new(), 0, DEFAULT_CAPACITY)
    }
}

#[inline]
pub fn record_tx(handle_id: u32, data: &[u8]) {
    if !is_capturing() || !is_raw_tcp_capture() || data.is_empty() {
        return;
    }
    push_record(Direction::Tx, PacketSource::LiveSocket, handle_id, data);
}

#[inline]
pub fn record_rx(handle_id: u32, data: &[u8]) {
    if !is_capturing() || !is_raw_tcp_capture() || data.is_empty() {
        return;
    }
    push_record(Direction::Rx, PacketSource::LiveSocket, handle_id, data);
}

/// Records a decoded AVM2 SocketClient message (`sendXtMessage` / `onExtensionResponse`)
/// in clean MyPro-compatible JSON (`{"cmd":...,"id":...,"param":...}`) with automatic
/// credential redaction.
pub fn record_avm2_packet(
    direction: Direction,
    cmd: String,
    ext_id: Option<i32>,
    payload: serde_json::Value,
) {
    if !is_capturing() {
        return;
    }
    let mut envelope = match direction {
        Direction::Tx => serde_json::json!({
            "cmd": cmd,
            "id": ext_id.unwrap_or(0),
            "param": payload,
        }),
        Direction::Rx => payload,
    };
    let redacted = redact_json_value(&mut envelope);
    let compact = serde_json::to_string(&envelope).unwrap_or_default();
    let pretty = serde_json::to_string_pretty(&envelope).ok();
    let raw_bytes = compact.as_bytes().to_vec();
    let raw_len = raw_bytes.len();
    let command_label = match ext_id {
        Some(id) => format!("{cmd} (id:{id})"),
        None => {
            if cmd.is_empty() {
                "响应消息".to_string()
            } else {
                cmd
            }
        }
    };
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    if let Ok(mut s) = state().lock() {
        let seq = s.next_seq;
        s.next_seq += 1;
        while s.entries.len() >= s.capacity {
            s.entries.pop_front();
            s.dropped_count += 1;
        }
        s.entries.push_back(PacketRecord {
            seq,
            timestamp_ms,
            direction,
            source: PacketSource::LiveSocket,
            handle_id: ext_id.unwrap_or(0).max(0) as u32,
            raw_len,
            command_label,
            parse_kind: if redacted {
                ParseKind::Redacted
            } else {
                ParseKind::StructuredJson
            },
            summary: compact,
            structured_json: pretty,
            bytes: raw_bytes,
            truncated: false,
            redacted,
        });
    }
}

// ============================================================================
// Online AVM2 Send Queue (`SocketServerClient.sendXtMessage`)
// ============================================================================

#[derive(Clone, Debug)]
pub struct QueuedOnlineSend {
    pub id: i32,
    pub cmd: String,
    pub param: serde_json::Value,
    pub send_at: std::time::Instant,
}

static ONLINE_SOCKET_READY: AtomicBool = AtomicBool::new(false);
static ONLINE_SEND_QUEUE: OnceLock<Mutex<VecDeque<QueuedOnlineSend>>> = OnceLock::new();

fn online_queue() -> &'static Mutex<VecDeque<QueuedOnlineSend>> {
    ONLINE_SEND_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

#[inline]
pub fn is_online_socket_ready() -> bool {
    ONLINE_SOCKET_READY.load(Ordering::Relaxed)
}

#[inline]
pub fn set_online_socket_ready(ready: bool) {
    ONLINE_SOCKET_READY.store(ready, Ordering::Relaxed);
}

pub fn enqueue_online_sends(items: Vec<QueuedOnlineSend>) {
    if let Ok(mut q) = online_queue().lock() {
        for item in items {
            if q.len() >= 256 {
                break;
            }
            q.push_back(item);
        }
    }
}

pub fn clear_online_sends() {
    if let Ok(mut q) = online_queue().lock() {
        q.clear();
    }
}

pub fn pending_online_send_count() -> usize {
    online_queue().lock().map_or(0, |q| q.len())
}

// ============================================================================
// World Map Teleport Queue & Scene Catalog (`SceneManager.loadScene(key)`)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneEntry {
    pub key: String,
    pub label: String,
    pub hidden: bool,
}

static SCENE_MANAGER_READY: AtomicBool = AtomicBool::new(false);
static PENDING_SCENE_TELEPORT: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static KNOWN_SCENES: OnceLock<Mutex<std::collections::BTreeMap<String, SceneEntry>>> =
    OnceLock::new();

fn scene_teleport_slot() -> &'static Mutex<Option<String>> {
    PENDING_SCENE_TELEPORT.get_or_init(|| Mutex::new(None))
}

fn official_scenes_cache_path() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| std::path::PathBuf::from(root).join("AolaLauncherDev").join("official-scenes.tsv"))
}

fn extract_xml_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let needle = format!("{attr}=");
    let mut offset = 0usize;
    while let Some(pos) = tag[offset..].find(&needle) {
        let abs = offset + pos;
        let boundary_ok = abs == 0
            || bytes[abs - 1].is_ascii_whitespace()
            || bytes[abs - 1] == b'<';
        let after_eq = abs + needle.len();
        if boundary_ok && after_eq < bytes.len() {
            let rest = tag[after_eq..].trim_start();
            if let Some(quote) = rest.as_bytes().first().copied()
                && (quote == b'"' || quote == b'\'')
            {
                let inner = &rest[1..];
                if let Some(end) = inner.find(quote as char) {
                    return Some(&inner[..end]);
                }
            }
        }
        offset = after_eq;
    }
    None
}

/// Parses Aola Star's official `config~*.xml` `<r ...>` scene entries.
pub fn parse_official_config_xml(bytes: &[u8]) -> Vec<SceneEntry> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = Vec::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find("<r ") {
        rest = &rest[start..];
        let Some(end) = rest.find('>') else {
            break;
        };
        let tag = &rest[..=end];
        rest = &rest[end + 1..];

        let Some(nm) = extract_xml_attr(tag, "nm").map(str::trim) else {
            continue;
        };
        if nm.is_empty() || nm.len() > 80 {
            continue;
        }
        let swf = extract_xml_attr(tag, "swf").unwrap_or("");
        let mf = extract_xml_attr(tag, "mf").unwrap_or("");
        let desc = extract_xml_attr(tag, "desc").unwrap_or("").trim();
        let is_scene = swf.contains("scene") || mf.contains("scene") || !desc.is_empty();
        if !is_scene {
            continue;
        }
        let hidden = extract_xml_attr(tag, "cansearch")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("false"));
        out.push(SceneEntry {
            key: nm.to_string(),
            label: desc.to_string(),
            hidden,
        });
    }
    out
}

/// Ingests Aola Star's official `config~*.xml` into the in-memory scene catalog
/// and persists a compact local TSV cache for instant availability on next launch.
pub fn ingest_official_config_xml(bytes: &[u8]) -> usize {
    let parsed = parse_official_config_xml(bytes);
    if parsed.is_empty() {
        return 0;
    }
    let count = parsed.len();
    if let Ok(mut map) = known_scenes_map().lock() {
        for entry in &parsed {
            map.insert(entry.key.clone(), entry.clone());
        }
    }
    if let Some(path) = official_scenes_cache_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut buf = String::with_capacity(parsed.len() * 32);
        for e in &parsed {
            let clean_label = e.label.replace(['\t', '\r', '\n'], " ");
            buf.push_str(&e.key);
            buf.push('\t');
            buf.push_str(&clean_label);
            buf.push('\t');
            buf.push(if e.hidden { '1' } else { '0' });
            buf.push('\n');
        }
        let _ = std::fs::write(path, buf);
    }
    count
}

fn known_scenes_map() -> &'static Mutex<std::collections::BTreeMap<String, SceneEntry>> {
    KNOWN_SCENES.get_or_init(|| {
        let mut m = std::collections::BTreeMap::new();
        for (k, v) in [
            ("aolasquare", "奥拉广场"),
            ("aolatree", "奥拉之树"),
            ("starland", "星光大道 / 梦幻星域"),
            ("lanbaoshengdian", "蓝宝石圣殿"),
            ("expisland", "经验岛"),
            ("summerhotspring", "夏日温泉"),
            ("employmenttown", "职业小镇"),
            ("musicstar1", "音乐星"),
            ("huanming", "幻冥界"),
            ("huanfinal", "幻之终章"),
            ("firedragonisland", "火龙岛"),
            ("jiemencheng", "界门城"),
            ("wanyeshengting", "万夜圣庭"),
            ("jiduzuidian", "极度罪殿"),
            ("yuyuanzhiting", "欲愿之庭"),
            ("longzushengdian2026", "龙族圣殿"),
            ("smileamusementpark0", "微笑游乐园"),
            ("spacetimechallenge11", "时空挑战"),
            ("battlehall", "对战空间"),
            ("petclinic", "亚比医院"),
            ("magiccollege", "魔法学院"),
            ("hero", "英雄殿"),
        ] {
            m.insert(
                k.to_string(),
                SceneEntry {
                    key: k.to_string(),
                    label: v.to_string(),
                    hidden: false,
                },
            );
        }
        if let Some(path) = official_scenes_cache_path()
            && let Ok(text) = std::fs::read_to_string(path)
        {
            for line in text.lines() {
                let mut parts = line.split('\t');
                let Some(key) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let label = parts.next().unwrap_or("").trim().to_string();
                let hidden = parts.next().is_some_and(|v| v.trim() == "1");
                m.insert(
                    key.to_string(),
                    SceneEntry {
                        key: key.to_string(),
                        label,
                        hidden,
                    },
                );
            }
        }
        Mutex::new(m)
    })
}

pub fn set_scene_manager_ready(ready: bool) {
    SCENE_MANAGER_READY.store(ready, Ordering::Relaxed);
}

pub fn is_scene_manager_ready() -> bool {
    SCENE_MANAGER_READY.load(Ordering::Relaxed)
}

pub fn queue_scene_teleport(scene_key: String) {
    let key = scene_key.trim().to_string();
    if key.is_empty() {
        return;
    }
    if let Ok(mut slot) = scene_teleport_slot().lock() {
        *slot = Some(key);
    }
}

pub fn take_pending_scene_teleport() -> Option<String> {
    scene_teleport_slot().lock().ok()?.take()
}

pub fn record_known_scene(key: &str, label: &str) {
    let k = key.trim();
    if k.is_empty() || k.len() > 80 {
        return;
    }
    if let Ok(mut map) = known_scenes_map().lock() {
        let entry = map.entry(k.to_string()).or_insert_with(|| SceneEntry {
            key: k.to_string(),
            label: String::new(),
            hidden: false,
        });
        if !label.is_empty() {
            entry.label = label.to_string();
        }
    }
}

pub fn list_known_scenes() -> Vec<SceneEntry> {
    known_scenes_map()
        .lock()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default()
}

// ============================================================================
// Bag Lineup Snapshot, Team Presets & One-Click Warehouse Export (`setPmBattleList`)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BagPetInfo {
    pub id: i64,
    pub race_id: i64,
    pub name: String,
    pub level: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamPreset {
    pub name: String,
    pub note: String,
    pub pets: Vec<BagPetInfo>,
}

static BAG_SERVICE_READY: AtomicBool = AtomicBool::new(false);
static PET_CLIENT_READY: AtomicBool = AtomicBool::new(false);
static BAG_REFRESH_REQUESTED: AtomicBool = AtomicBool::new(false);
static CURRENT_BAG: OnceLock<Mutex<Vec<BagPetInfo>>> = OnceLock::new();
static PENDING_BATTLE_LIST: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn current_bag_slot() -> &'static Mutex<Vec<BagPetInfo>> {
    CURRENT_BAG.get_or_init(|| Mutex::new(Vec::new()))
}

fn pending_battle_list_slot() -> &'static Mutex<Option<String>> {
    PENDING_BATTLE_LIST.get_or_init(|| Mutex::new(None))
}

pub fn set_bag_service_ready(ready: bool) {
    BAG_SERVICE_READY.store(ready, Ordering::Relaxed);
}

pub fn is_bag_service_ready() -> bool {
    BAG_SERVICE_READY.load(Ordering::Relaxed)
}

pub fn set_pet_client_ready(ready: bool) {
    PET_CLIENT_READY.store(ready, Ordering::Relaxed);
}

pub fn is_pet_client_ready() -> bool {
    PET_CLIENT_READY.load(Ordering::Relaxed)
}

pub fn request_bag_refresh() {
    BAG_REFRESH_REQUESTED.store(true, Ordering::Relaxed);
}

pub fn take_bag_refresh_request() -> bool {
    BAG_REFRESH_REQUESTED.swap(false, Ordering::Relaxed)
}

pub fn update_current_bag(pets: Vec<BagPetInfo>) {
    if let Ok(mut slot) = current_bag_slot().lock() {
        *slot = pets;
    }
}

pub fn current_bag() -> Vec<BagPetInfo> {
    current_bag_slot()
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default()
}

pub fn format_battle_list_ids(ids: &[i64]) -> Option<String> {
    let mut parts = Vec::new();
    for &id in ids {
        if id > 0 && !parts.iter().any(|&x| x == id) {
            parts.push(id);
            if parts.len() >= 6 {
                break;
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(
        parts
            .into_iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join("#"),
    )
}

pub fn queue_apply_battle_list(ids: &[i64]) -> bool {
    let Some(encoded) = format_battle_list_ids(ids) else {
        return false;
    };
    if let Ok(mut slot) = pending_battle_list_slot().lock() {
        *slot = Some(encoded);
        return true;
    }
    false
}

pub fn take_pending_battle_list() -> Option<String> {
    pending_battle_list_slot().lock().ok()?.take()
}

fn team_presets_path() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| std::path::PathBuf::from(root).join("AolaLauncherDev").join("team-presets.json"))
}

pub fn load_team_presets() -> Vec<TeamPreset> {
    let Some(path) = team_presets_path() else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(&raw)
    else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|v| {
            let name = v.get("name")?.as_str()?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            let note = v
                .get("note")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string();
            let pets = v
                .get("pets")
                .and_then(|p| p.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| {
                            let id = p.get("id")?.as_i64()?;
                            if id <= 0 {
                                return None;
                            }
                            let race_id = p.get("race_id").and_then(|x| x.as_i64()).unwrap_or(0);
                            let level = p.get("level").and_then(|x| x.as_i64()).unwrap_or(0);
                            let pet_name = p
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string();
                            Some(BagPetInfo {
                                id,
                                race_id,
                                name: pet_name,
                                level,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(TeamPreset { name, note, pets })
        })
        .collect()
}

pub fn save_team_presets(presets: &[TeamPreset]) -> Result<(), String> {
    let Some(path) = team_presets_path() else {
        return Err("未找到本地配置目录".to_string());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
    }
    let arr: Vec<serde_json::Value> = presets
        .iter()
        .map(|preset| {
            let pets: Vec<serde_json::Value> = preset
                .pets
                .iter()
                .map(|pet| {
                    serde_json::json!({
                        "id": pet.id,
                        "race_id": pet.race_id,
                        "name": pet.name,
                        "level": pet.level,
                    })
                })
                .collect();
            serde_json::json!({
                "name": preset.name,
                "note": preset.note,
                "pets": pets,
            })
        })
        .collect();
    let json = serde_json::to_string_pretty(&arr).map_err(|e| format!("序列化失败：{e}"))?;
    std::fs::write(path, json).map_err(|e| format!("写入失败：{e}"))
}

pub fn take_due_online_send() -> Option<QueuedOnlineSend> {
    let mut q = online_queue().lock().ok()?;
    let front = q.front()?;
    if std::time::Instant::now() >= front.send_at {
        q.pop_front()
    } else {
        None
    }
}

// ============================================================================
// Live AVM2 Battle Data Store (authoritative snapshot from FightData.instance)
// ============================================================================

#[derive(Default)]
struct LiveBattleStore {
    version: u64,
    last_json_text: String,
    groups: serde_json::Value,
}

static LIVE_BATTLE: OnceLock<Mutex<LiveBattleStore>> = OnceLock::new();

fn live_battle() -> &'static Mutex<LiveBattleStore> {
    LIVE_BATTLE.get_or_init(|| Mutex::new(LiveBattleStore::default()))
}

pub fn battle_set_snapshot(groups_json: serde_json::Value) {
    let serialized = serde_json::to_string(&groups_json).unwrap_or_default();
    if let Ok(mut store) = live_battle().lock() {
        if store.last_json_text != serialized {
            store.last_json_text = serialized;
            store.groups = groups_json;
            store.version = store.version.wrapping_add(1);
        }
    }
}

pub fn battle_clear() {
    if let Ok(mut store) = live_battle().lock() {
        if !store.last_json_text.is_empty() {
            store.last_json_text.clear();
            store.groups = serde_json::Value::Array(Vec::new());
            store.version = store.version.wrapping_add(1);
        }
    }
}

/// Returns `Some((new_version, groups_json))` if the live battle snapshot changed since `last_version`.
pub fn battle_snapshot_if_changed(last_version: u64) -> Option<(u64, serde_json::Value)> {
    let store = live_battle().lock().ok()?;
    if store.version == last_version {
        return None;
    }
    Some((store.version, store.groups.clone()))
}

pub fn record_local_test(direction: Direction, data: &[u8]) {
    if !is_capturing() || data.is_empty() {
        return;
    }
    push_record(direction, PacketSource::LocalTest, 0, data);
}

fn contains_sensitive_token(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    SENSITIVE_KEYS.iter().any(|k| {
        let Some(pos) = lower.find(k) else {
            return false;
        };
        // Require delimiter boundary around short keys like `sid`/`pwd` to avoid false positives.
        let before_ok = pos == 0
            || !lower.as_bytes()[pos - 1].is_ascii_alphanumeric();
        let after_idx = pos + k.len();
        let after_ok = after_idx >= lower.len()
            || !lower.as_bytes()[after_idx].is_ascii_alphanumeric();
        before_ok && after_ok
    })
}

fn redact_json_value(val: &mut serde_json::Value) -> bool {
    let mut touched = false;
    match val {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if contains_sensitive_token(k) {
                    *v = serde_json::Value::String("[已脱敏]".to_string());
                    touched = true;
                } else if redact_json_value(v) {
                    touched = true;
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr.iter_mut() {
                if redact_json_value(item) {
                    touched = true;
                }
            }
        }
        serde_json::Value::String(s) => {
            if contains_sensitive_token(s) {
                *s = "[已脱敏]".to_string();
                touched = true;
            }
        }
        _ => {}
    }
    touched
}

fn format_hex_preview(bytes: &[u8], max_bytes: usize) -> String {
    let take = bytes.len().min(max_bytes);
    let mut s = bytes[..take]
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    if bytes.len() > take {
        s.push_str(" ...");
    }
    s
}

fn extract_ascii_runs(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut run = Vec::new();
    for &b in bytes.iter().take(1024) {
        if (0x20..=0x7E).contains(&b) {
            run.push(b);
        } else {
            if run.len() >= 4 {
                if !out.is_empty() {
                    out.push(' ');
                }
                if let Ok(s) = std::str::from_utf8(&run) {
                    out.push_str(s);
                }
            }
            run.clear();
        }
    }
    if run.len() >= 4
        && let Ok(s) = std::str::from_utf8(&run)
    {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(s);
    }
    out
}

fn inspect_payload(data: &[u8]) -> (String, ParseKind, String, Option<String>, Vec<u8>, bool, bool) {
    let raw_len = data.len();
    let truncated = raw_len > MAX_STORED_BYTES;
    let stored = data[..raw_len.min(MAX_STORED_BYTES)].to_vec();

    // 1. Check UTF-8 JSON first (structured parameters + field-level redaction).
    if let Ok(text) = std::str::from_utf8(data) {
        let trimmed = text.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
        let looks_json = (trimmed.starts_with('{') && trimmed.ends_with('}'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']'));
        if looks_json
            && let Ok(mut val) = serde_json::from_str::<serde_json::Value>(trimmed)
        {
            let redacted = redact_json_value(&mut val);
            let cmd = val
                .get("cmd")
                .or_else(|| val.get("command"))
                .or_else(|| val.get("type"))
                .or_else(|| val.get("action"))
                .or_else(|| val.get("op"))
                .map(|v| match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_else(|| "JSON 消息".to_string());
            let pretty = serde_json::to_string_pretty(&val).ok();
            let compact = serde_json::to_string(&val).unwrap_or_default();
            let summary = if compact.chars().count() > 110 {
                let head: String = compact.chars().take(110).collect();
                format!("{head}...")
            } else {
                compact
            };
            let safe_bytes = if redacted {
                serde_json::to_vec(&val).unwrap_or_default()
            } else {
                stored
            };
            return (
                cmd,
                if redacted {
                    ParseKind::Redacted
                } else {
                    ParseKind::StructuredJson
                },
                summary,
                pretty,
                safe_bytes,
                truncated,
                redacted,
            );
        }

        // 2. Flash XML policy or readable UTF-8 text.
        if trimmed.contains("policy-file-request") || trimmed.contains("cross-domain-policy") {
            return (
                "Flash安全策略".to_string(),
                ParseKind::Utf8Text,
                trimmed.chars().take(110).collect(),
                None,
                stored,
                truncated,
                false,
            );
        }

        if contains_sensitive_token(trimmed) {
            return (
                "凭据/会话消息".to_string(),
                ParseKind::Redacted,
                format!("[已脱敏：检测到凭据/验证码/令牌相关字段，原始长度 {raw_len} 字节]"),
                None,
                Vec::new(),
                false,
                true,
            );
        }

        if !trimmed.is_empty()
            && trimmed
                .bytes()
                .all(|b| b >= 0x20 || matches!(b, b'\n' | b'\r' | b'\t'))
        {
            let summary: String = trimmed.chars().take(110).collect();
            return (
                "文本消息".to_string(),
                ParseKind::Utf8Text,
                summary,
                None,
                stored,
                truncated,
                false,
            );
        }
    }

    // 3. Binary payload: scan embedded ASCII runs for sensitive keywords before keeping bytes.
    let ascii = extract_ascii_runs(data);
    if !ascii.is_empty() && contains_sensitive_token(&ascii) {
        return (
            "凭据/会话封包".to_string(),
            ParseKind::Redacted,
            format!("[已脱敏：二进制负载包含凭据/令牌字段，原始长度 {raw_len} 字节]"),
            None,
            Vec::new(),
            false,
            true,
        );
    }

    // 4. Inspect common length-prefixed binary frame header (4-byte BE length + 2-byte/4-byte cmd).
    if data.len() >= 6 {
        let be_len = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
        if be_len == raw_len || be_len + 4 == raw_len {
            let cmd16 = u16::from_be_bytes([data[4], data[5]]);
            let cmd_label = format!("CMD 0x{cmd16:04X} ({cmd16})");
            let mut summary = format!("帧长 {be_len} · {}", format_hex_preview(data, 16));
            if !ascii.is_empty() {
                let snippet: String = ascii.chars().take(48).collect();
                summary.push_str(&format!(" · ASCII: {snippet}"));
            }
            return (
                cmd_label,
                ParseKind::BinaryHeader,
                summary,
                None,
                stored,
                truncated,
                false,
            );
        }
    }

    // 5. Honest raw-bytes fallback.
    let mut summary = format!("{raw_len} 字节 · {}", format_hex_preview(data, 16));
    if !ascii.is_empty() {
        let snippet: String = ascii.chars().take(48).collect();
        summary.push_str(&format!(" · ASCII: {snippet}"));
    }
    (
        "原始字节".to_string(),
        ParseKind::RawBytes,
        summary,
        None,
        stored,
        truncated,
        false,
    )
}

fn push_record(direction: Direction, source: PacketSource, handle_id: u32, data: &[u8]) {
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let (command_label, parse_kind, summary, structured_json, bytes, truncated, redacted) =
        inspect_payload(data);

    if let Ok(mut s) = state().lock() {
        let seq = s.next_seq;
        s.next_seq += 1;
        while s.entries.len() >= s.capacity {
            s.entries.pop_front();
            s.dropped_count += 1;
        }
        s.entries.push_back(PacketRecord {
            seq,
            timestamp_ms,
            direction,
            source,
            handle_id,
            raw_len: data.len(),
            command_label,
            parse_kind,
            summary,
            structured_json,
            bytes,
            truncated,
            redacted,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_json_and_binary_credentials() {
        let (cmd, kind, summary, pretty, bytes, _, redacted) =
            inspect_payload(br#"{"cmd":"login","cookie":"secret123","petId":42}"#);
        assert_eq!(cmd, "login");
        assert_eq!(kind, ParseKind::Redacted);
        assert!(redacted);
        assert!(!summary.contains("secret123"));
        assert!(!pretty.unwrap().contains("secret123"));
        assert!(!String::from_utf8_lossy(&bytes).contains("secret123"));

        let (_, bin_kind, _, _, bin_bytes, _, bin_redacted) =
            inspect_payload(b"\x00\x00\x00\x20token=abcde12345\x00\x01");
        assert_eq!(bin_kind, ParseKind::Redacted);
        assert!(bin_redacted);
        assert!(bin_bytes.is_empty());
    }

    #[test]
    fn parses_length_prefixed_binary_and_raw_bytes_honestly() {
        let frame = [0x00, 0x00, 0x00, 0x04, 0x01, 0x2C, 0xAA, 0xBB];
        let (cmd, kind, _, _, bytes, _, redacted) = inspect_payload(&frame);
        assert_eq!(cmd, "CMD 0x012C (300)");
        assert_eq!(kind, ParseKind::BinaryHeader);
        assert!(!redacted);
        assert_eq!(bytes, frame);

        let raw = [0xDE, 0xAD, 0xBE];
        let (raw_cmd, raw_kind, _, _, _, _, _) = inspect_payload(&raw);
        assert_eq!(raw_cmd, "原始字节");
        assert_eq!(raw_kind, ParseKind::RawBytes);
    }

    #[test]
    fn parses_official_config_xml_scenes() {
        let xml = r#"<config>
            <r nm="maintown1" rm="maintown1" swf="scene/maintown1" desc="传送核心" cansearch="true"/>
            <r nm="happyark" rm="happyark" swf="bigscene/happyark" desc="快乐方舟" cansearch="false"/>
            <r nm="starland" rm="starland" mf="scenemapasset/starlandmap" />
        </config>"#
        .as_bytes();
        let scenes = parse_official_config_xml(xml);
        assert_eq!(scenes.len(), 3);
        assert_eq!(scenes[0].key, "maintown1");
        assert_eq!(scenes[0].label, "传送核心");
        assert!(!scenes[0].hidden);
        assert_eq!(scenes[1].key, "happyark");
        assert_eq!(scenes[1].label, "快乐方舟");
        assert!(scenes[1].hidden);
        assert_eq!(scenes[2].key, "starland");
    }

    #[test]
    fn formats_battle_list_deduplicates_and_caps_at_six() {
        assert_eq!(
            format_battle_list_ids(&[101, 202, 101, 0, -5, 303, 404, 505, 606, 707]),
            Some("101#202#303#404#505#606".to_string())
        );
        assert_eq!(format_battle_list_ids(&[]), None);
    }
}
