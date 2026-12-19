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
static TAP_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static STATE: OnceLock<Mutex<TapState>> = OnceLock::new();

#[inline]
pub fn revision() -> u64 {
    TAP_REVISION.load(Ordering::Relaxed)
}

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
        TAP_REVISION.fetch_add(1, Ordering::Relaxed);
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
        TAP_REVISION.fetch_add(1, Ordering::Relaxed);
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
        TAP_REVISION.fetch_add(1, Ordering::Relaxed);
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
// Custom Script Timed Execution Queue (Send / Scene / Panel / ClearLoading)
// ============================================================================

#[derive(Clone, Debug)]
pub enum ScriptActionKind {
    Send {
        id: i32,
        cmd: String,
        param: serde_json::Value,
    },
    Scene(String),
    Panel {
        file: String,
        cls: String,
        show_panel_data: String,
    },
    ClearLoading,
    StatusNote(String),
}

#[derive(Clone, Debug)]
pub struct QueuedScriptAction {
    pub script_name: String,
    pub step_index: usize,
    pub step_total: usize,
    pub kind: ScriptActionKind,
    pub run_at: std::time::Instant,
}

#[derive(Default)]
struct ScriptQueueState {
    queue: VecDeque<QueuedScriptAction>,
    last_status: String,
}

static SCRIPT_QUEUE: OnceLock<Mutex<ScriptQueueState>> = OnceLock::new();

fn script_queue() -> &'static Mutex<ScriptQueueState> {
    SCRIPT_QUEUE.get_or_init(|| Mutex::new(ScriptQueueState::default()))
}

pub fn enqueue_script_actions(items: Vec<QueuedScriptAction>) {
    if items.is_empty() {
        return;
    }
    if let Ok(mut st) = script_queue().lock() {
        for item in items {
            if st.queue.len() >= 2048 {
                break;
            }
            st.queue.push_back(item);
        }
    }
}

pub fn clear_script_actions() {
    if let Ok(mut st) = script_queue().lock() {
        st.queue.clear();
        st.last_status = "已手动停止脚本执行队列".to_string();
    }
}

pub fn script_queue_status() -> (usize, String) {
    script_queue()
        .lock()
        .map_or((0, String::new()), |st| (st.queue.len(), st.last_status.clone()))
}

pub fn take_due_script_action() -> Option<QueuedScriptAction> {
    let mut st = script_queue().lock().ok()?;
    let front = st.queue.front()?;
    if std::time::Instant::now() >= front.run_at {
        let item = st.queue.pop_front()?;
        match &item.kind {
            ScriptActionKind::StatusNote(msg) => {
                st.last_status = msg.clone();
            }
            _ => {
                st.last_status = format!(
                    "正在执行：{} ({}/{})",
                    item.script_name, item.step_index, item.step_total
                );
            }
        }
        Some(item)
    } else {
        None
    }
}

// ============================================================================
// World Map Teleport Queue & Scene Catalog (`SceneManager.loadScene(key)`)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneEntry {
    pub key: String,
    pub label: String,
    pub hidden: bool,
    pub region: String,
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

fn strip_xml_comments(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut cur = text;
    while let Some(c_start) = cur.find("<!--") {
        cleaned.push_str(&cur[..c_start]);
        if let Some(c_end) = cur[c_start + 4..].find("-->") {
            cur = &cur[c_start + 4 + c_end + 3..];
        } else {
            cur = "";
            break;
        }
    }
    cleaned.push_str(cur);
    cleaned
}

/// Parses Aola Star's official `config~*.xml` `<r ...>` scene entries along with
/// `<galaxy>` / `<map>` region groupings.
pub fn parse_official_config_xml(bytes: &[u8]) -> Vec<SceneEntry> {
    let raw_text = String::from_utf8_lossy(bytes);
    let cleaned = strip_xml_comments(raw_text.as_ref());

    // 1. Parse `<g nm="galaxy_..." desc="六芒星系" .../>` galaxy names.
    let mut galaxy_desc = std::collections::HashMap::<String, String>::new();
    {
        let mut rest = cleaned.as_str();
        while let Some(start) = rest.find("<g ") {
            rest = &rest[start..];
            let Some(end) = rest.find('>') else {
                break;
            };
            let tag = &rest[..=end];
            rest = &rest[end + 1..];
            if let Some(nm) = extract_xml_attr(tag, "nm").map(str::trim)
                && !nm.is_empty()
                && let Some(desc) = extract_xml_attr(tag, "desc").map(str::trim)
                && !desc.is_empty()
            {
                galaxy_desc.insert(nm.to_string(), desc.to_string());
            }
        }
    }

    // 2. Parse `<m nm="maintown1" desc="传送核心" gy="galaxy_maintown" .../>` map-to-region lookup.
    let mut map_region = std::collections::HashMap::<String, String>::new();
    {
        let mut rest = cleaned.as_str();
        while let Some(start) = rest.find("<m ") {
            rest = &rest[start..];
            let Some(end) = rest.find('>') else {
                break;
            };
            let tag = &rest[..=end];
            rest = &rest[end + 1..];
            let Some(nm) = extract_xml_attr(tag, "nm").map(str::trim) else {
                continue;
            };
            if nm.is_empty() {
                continue;
            }
            let gy = extract_xml_attr(tag, "gy").map(str::trim).unwrap_or("");
            let desc = extract_xml_attr(tag, "desc").map(str::trim).unwrap_or("");
            let region = if !gy.is_empty() {
                galaxy_desc
                    .get(gy)
                    .cloned()
                    .unwrap_or_else(|| desc.to_string())
            } else {
                desc.to_string()
            };
            if !region.is_empty() {
                map_region.insert(nm.to_string(), region);
            }
        }
    }

    // 3. Parse `<r ...>` scene entries and attach resolved region.
    let mut out = Vec::new();
    let mut rest = cleaned.as_str();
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
        let ms = extract_xml_attr(tag, "ms").map(str::trim).unwrap_or("");
        let region = if !ms.is_empty() {
            map_region
                .get(ms)
                .or_else(|| galaxy_desc.get(ms))
                .cloned()
                .unwrap_or_default()
        } else {
            map_region.get(nm).cloned().unwrap_or_default()
        };
        out.push(SceneEntry {
            key: nm.to_string(),
            label: desc.to_string(),
            hidden,
            region,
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
        let mut buf = String::with_capacity(parsed.len() * 48);
        for e in &parsed {
            let clean_label = e.label.replace(['\t', '\r', '\n'], " ");
            let clean_region = e.region.replace(['\t', '\r', '\n'], " ");
            buf.push_str(&e.key);
            buf.push('\t');
            buf.push_str(&clean_label);
            buf.push('\t');
            buf.push(if e.hidden { '1' } else { '0' });
            buf.push('\t');
            buf.push_str(&clean_region);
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
                    region: String::new(),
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
                let region = parts.next().unwrap_or("").trim().to_string();
                m.insert(
                    key.to_string(),
                    SceneEntry {
                        key: key.to_string(),
                        label,
                        hidden,
                        region,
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
            region: String::new(),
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
// Official All-Activities Catalog (`sceneitem~*.xml`) & `Panel_Helper.loadResAndShow`
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityEntry {
    pub title: String,
    pub scene: String,
    pub file: String,
    pub cls: String,
    pub show_panel_data: String,
    pub date_range: String,
    pub hidden: bool,
    pub year: u16,
    pub note: String,
}

pub fn activity_fav_key(file: &str, cls: &str) -> String {
    format!("{file}|{cls}")
}

/// Extracts an approximate release year (2010..=2029) from `date_range`, `file`, or `cls`.
/// Returns `0` if no year can be inferred.
pub fn extract_activity_year(file: &str, cls: &str, date_range: &str) -> u16 {
    // 1. Explicit date range e.g. "2025/01/01-2025/02/01" or "2024-05-01"
    if date_range.len() >= 4 {
        let bytes = date_range.as_bytes();
        for i in 0..=bytes.len() - 4 {
            if bytes[i] == b'2'
                && bytes[i + 1] == b'0'
                && bytes[i + 2].is_ascii_digit()
                && bytes[i + 3].is_ascii_digit()
                && let Ok(y) = date_range[i..i + 4].parse::<u16>()
                && (2010..=2029).contains(&y)
            {
                return y;
            }
        }
    }

    // 2. "activityYYMMDD" or "activityYYYY" in file or cls
    for src in [file, cls] {
        let lower = src.to_ascii_lowercase();
        let mut rest = lower.as_str();
        while let Some(pos) = rest.find("activity") {
            let after = &rest[pos + 8..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.len() >= 6 {
                if let Ok(yy) = digits[..2].parse::<u16>() {
                    let y = 2000 + yy;
                    if (2010..=2029).contains(&y) {
                        return y;
                    }
                }
            } else if digits.len() == 4
                && let Ok(y) = digits.parse::<u16>()
                && (2010..=2029).contains(&y)
            {
                return y;
            }
            rest = after;
        }
    }

    // 3. Standalone 4-digit year 2010..=2029 in file or cls (e.g. "longzushengdian2026")
    for src in [file, cls] {
        let bytes = src.as_bytes();
        if bytes.len() >= 4 {
            for i in 0..=bytes.len() - 4 {
                if bytes[i] == b'2'
                    && bytes[i + 1] == b'0'
                    && bytes[i + 2].is_ascii_digit()
                    && bytes[i + 3].is_ascii_digit()
                {
                    let prev_digit = i > 0 && bytes[i - 1].is_ascii_digit();
                    let next_digit = i + 4 < bytes.len() && bytes[i + 4].is_ascii_digit();
                    if !prev_digit
                        && !next_digit
                        && let Ok(y) = src[i..i + 4].parse::<u16>()
                        && (2010..=2029).contains(&y)
                    {
                        return y;
                    }
                }
            }
        }
    }

    0
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingActivityOpen {
    pub file: String,
    pub cls: String,
    pub show_panel_data: String,
}

static PANEL_HELPER_READY: AtomicBool = AtomicBool::new(false);
static PENDING_ACTIVITY_OPEN: OnceLock<Mutex<Option<PendingActivityOpen>>> = OnceLock::new();
static KNOWN_ACTIVITIES: OnceLock<Mutex<Vec<ActivityEntry>>> = OnceLock::new();

fn pending_activity_slot() -> &'static Mutex<Option<PendingActivityOpen>> {
    PENDING_ACTIVITY_OPEN.get_or_init(|| Mutex::new(None))
}

fn official_activities_cache_path() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|root| {
        std::path::PathBuf::from(root)
            .join("AolaLauncherDev")
            .join("official-activities.tsv")
    })
}

/// Parses Aola Star's official `sceneitem~*.xml` `<action cls="LoadPanel">` activity entries.
pub fn parse_official_sceneitem_xml(bytes: &[u8]) -> Vec<ActivityEntry> {
    let text = String::from_utf8_lossy(bytes);
    let mut out: Vec<ActivityEntry> = Vec::new();
    let mut seen = std::collections::HashMap::<(String, String, String), usize>::new();

    // Strip only the header documentation template comment (`Copy用副本`), while unwrapping
    // real commented-out historical `<item>` blocks so delisted official activities are recovered.
    let mut cleaned = String::with_capacity(text.len());
    let mut cur = text.as_ref();
    while let Some(c_start) = cur.find("<!--") {
        cleaned.push_str(&cur[..c_start]);
        if let Some(c_end) = cur[c_start + 4..].find("-->") {
            let body = &cur[c_start + 4..c_start + 4 + c_end];
            if !body.contains("Copy用副本")
                && !body.contains("场景名")
                && body.contains("LoadPanel")
            {
                cleaned.push_str("<aola_comment_start/>");
                cleaned.push_str(body);
                cleaned.push_str("<aola_comment_end/>");
            }
            cur = &cur[c_start + 4 + c_end + 3..];
        } else {
            cur = "";
            break;
        }
    }
    cleaned.push_str(cur);

    let mut current_scene = String::new();
    let mut in_comment = false;
    let mut rest = cleaned.as_str();
    while let Some(lt) = rest.find('<') {
        rest = &rest[lt..];
        if let Some(after) = rest.strip_prefix("<aola_comment_start/>") {
            in_comment = true;
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix("<aola_comment_end/>") {
            in_comment = false;
            rest = after;
            continue;
        }
        if rest.starts_with("<scene ") || rest.starts_with("<scene\t") {
            let Some(end) = rest.find('>') else {
                break;
            };
            let tag = &rest[..=end];
            if let Some(sn) = extract_xml_attr(tag, "name").map(str::trim)
                && !sn.is_empty()
            {
                current_scene = sn.to_string();
            }
            rest = &rest[end + 1..];
            continue;
        }
        if rest.starts_with("<item ") || rest.starts_with("<item\t") {
            let Some(open_end) = rest.find('>') else {
                break;
            };
            let item_open = &rest[..=open_end];
            let block_end = if item_open.ends_with("/>") {
                open_end + 1
            } else if let Some(close_pos) = rest.find("</item>") {
                close_pos + "</item>".len()
            } else {
                open_end + 1
            };
            let item_block = &rest[..block_end];
            rest = &rest[block_end..];

            let tips = extract_xml_attr(item_open, "tips")
                .map(str::trim)
                .unwrap_or("");
            let item_name = extract_xml_attr(item_open, "name")
                .map(str::trim)
                .unwrap_or("");
            let date_range = extract_xml_attr(item_open, "date")
                .map(str::trim)
                .unwrap_or("");

            // Find `<action ... cls="LoadPanel" ...>`
            let Some(act_pos) = item_block.find("<action") else {
                continue;
            };
            let act_rest = &item_block[act_pos..];
            let Some(act_end) = act_rest.find('>') else {
                continue;
            };
            let act_tag = &act_rest[..=act_end];
            let act_cls = extract_xml_attr(act_tag, "cls").map(str::trim).unwrap_or("");
            if !act_cls.eq_ignore_ascii_case("LoadPanel") {
                continue;
            }
            let is_open_false = extract_xml_attr(act_tag, "isOpen")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("false"));
            let is_hide_true = extract_xml_attr(act_tag, "isHide")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
            let show_panel_data = extract_xml_attr(act_tag, "showPanelData")
                .map(str::trim)
                .unwrap_or("")
                .to_string();

            // Find `<res ... file="..." cls="..." />`
            let Some(res_pos) = act_rest.find("<res") else {
                continue;
            };
            let res_rest = &act_rest[res_pos..];
            let Some(res_end) = res_rest.find('>') else {
                continue;
            };
            let res_tag = &res_rest[..=res_end];
            let file = extract_xml_attr(res_tag, "file")
                .map(str::trim)
                .unwrap_or("");
            let cls = extract_xml_attr(res_tag, "cls")
                .map(str::trim)
                .unwrap_or("");
            if file.is_empty() || cls.is_empty() {
                continue;
            }

            let title = if !tips.is_empty() {
                tips.to_string()
            } else if !item_name.is_empty() {
                item_name.to_string()
            } else {
                cls.rsplit('.').next().unwrap_or(cls).to_string()
            };
            let hidden = in_comment || is_open_false || is_hide_true || !date_range.is_empty();
            let note = if in_comment {
                "注释老活动".to_string()
            } else {
                String::new()
            };
            let dedup_key = (file.to_string(), cls.to_string(), show_panel_data.clone());
            if let Some(&idx) = seen.get(&dedup_key) {
                // Prefer entry with a Chinese/richer tips title or non-hidden status.
                if out[idx].title == item_name && !tips.is_empty() {
                    out[idx].title = title;
                }
                if out[idx].scene.is_empty() && !current_scene.is_empty() {
                    out[idx].scene = current_scene.clone();
                }
                if !hidden {
                    out[idx].hidden = false;
                    out[idx].note.clear();
                }
                continue;
            }
            seen.insert(dedup_key, out.len());
            let year = extract_activity_year(file, cls, date_range);
            out.push(ActivityEntry {
                title,
                scene: current_scene.clone(),
                file: file.to_string(),
                cls: cls.to_string(),
                show_panel_data,
                date_range: date_range.to_string(),
                hidden,
                year,
                note,
            });
            continue;
        }
        rest = &rest[1..];
    }
    out
}

fn custom_activities_path() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|root| {
        std::path::PathBuf::from(root)
            .join("AolaLauncherDev")
            .join("custom-activities.json")
    })
}

fn parse_custom_activities_json_str(raw: &str) -> Result<Vec<ActivityEntry>, String> {
    let val: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("JSON 解析失败: {e}"))?;
    let arr = if let Some(a) = val.as_array() {
        a
    } else if let Some(a) = val.get("activities").and_then(|v| v.as_array()) {
        a
    } else {
        return Err("JSON 格式需为数组或包含 \"activities\" 数组字段".to_string());
    };

    let mut out = Vec::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let file = obj
            .get("file")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let cls = obj
            .get("cls")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if file.is_empty() || cls.is_empty() {
            continue;
        }
        let title = obj
            .get("title")
            .or_else(|| obj.get("name"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| cls.rsplit('.').next().unwrap_or(cls))
            .to_string();
        let scene = obj
            .get("scene")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let show_panel_data = obj
            .get("show_panel_data")
            .or_else(|| obj.get("data"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let date_range = obj
            .get("date_range")
            .or_else(|| obj.get("date"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let note = obj
            .get("note")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("导入")
            .to_string();
        let explicit_year = obj
            .get("year")
            .and_then(|v| v.as_u64())
            .and_then(|y| u16::try_from(y).ok())
            .filter(|y| (2010..=2029).contains(y))
            .unwrap_or(0);
        let year = if explicit_year > 0 {
            explicit_year
        } else {
            extract_activity_year(file, cls, &date_range)
        };
        let hidden = obj.get("hidden").and_then(|v| v.as_bool()).unwrap_or(true);
        out.push(ActivityEntry {
            title,
            scene,
            file: file.to_string(),
            cls: cls.to_string(),
            show_panel_data,
            date_range,
            hidden,
            year,
            note,
        });
    }
    Ok(out)
}

fn load_custom_activities() -> Vec<ActivityEntry> {
    let Some(path) = custom_activities_path() else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_custom_activities_json_str(&raw).unwrap_or_default()
}

fn save_custom_activities(entries: &[ActivityEntry]) -> Result<(), String> {
    let Some(path) = custom_activities_path() else {
        return Err("无法定位本地数据目录".to_string());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
    }
    let arr: Vec<serde_json::Value> = entries
        .iter()
        .map(|a| {
            serde_json::json!({
                "title": a.title,
                "scene": a.scene,
                "file": a.file,
                "cls": a.cls,
                "show_panel_data": a.show_panel_data,
                "date_range": a.date_range,
                "hidden": a.hidden,
                "year": a.year,
                "note": a.note,
            })
        })
        .collect();
    let json = serde_json::to_string_pretty(&arr).map_err(|e| format!("序列化失败: {e}"))?;
    std::fs::write(path, json).map_err(|e| format!("写入失败: {e}"))
}

fn merge_activities_into(target: &mut Vec<ActivityEntry>, incoming: Vec<ActivityEntry>) -> usize {
    let mut existing = std::collections::HashSet::<(String, String, String)>::with_capacity(target.len());
    for a in target.iter() {
        existing.insert((a.file.clone(), a.cls.clone(), a.show_panel_data.clone()));
    }
    let mut added = 0usize;
    for a in incoming {
        let key = (a.file.clone(), a.cls.clone(), a.show_panel_data.clone());
        if existing.insert(key) {
            target.push(a);
            added += 1;
        }
    }
    added
}

/// Imports a user/community JSON activity list, persists it to `custom-activities.json`,
/// and merges new entries into the live activity catalog.
pub fn import_custom_activities_json(path: &std::path::Path) -> Result<usize, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("读取文件失败: {e}"))?;
    let incoming = parse_custom_activities_json_str(&raw)?;
    if incoming.is_empty() {
        return Err("未在文件中找到包含 file 与 cls 的有效活动条目".to_string());
    }
    let mut persisted = load_custom_activities();
    let _ = merge_activities_into(&mut persisted, incoming.clone());
    save_custom_activities(&persisted)?;

    let added = if let Ok(mut list) = known_activities_list().lock() {
        merge_activities_into(&mut list, incoming)
    } else {
        0
    };
    Ok(added)
}

pub fn ingest_official_sceneitem_xml(bytes: &[u8]) -> usize {
    let parsed = parse_official_sceneitem_xml(bytes);
    if parsed.is_empty() {
        return 0;
    }
    let count = parsed.len();
    if let Ok(mut list) = known_activities_list().lock() {
        let mut merged = parsed.clone();
        let _ = merge_activities_into(&mut merged, load_custom_activities());
        *list = merged;
    }
    if let Some(path) = official_activities_cache_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut buf = String::with_capacity(parsed.len() * 112);
        for a in &parsed {
            let clean = |s: &str| s.replace(['\t', '\r', '\n'], " ");
            buf.push_str(&clean(&a.title));
            buf.push('\t');
            buf.push_str(&clean(&a.scene));
            buf.push('\t');
            buf.push_str(&clean(&a.file));
            buf.push('\t');
            buf.push_str(&clean(&a.cls));
            buf.push('\t');
            buf.push_str(&clean(&a.show_panel_data));
            buf.push('\t');
            buf.push_str(&clean(&a.date_range));
            buf.push('\t');
            buf.push(if a.hidden { '1' } else { '0' });
            buf.push('\t');
            buf.push_str(&a.year.to_string());
            buf.push('\t');
            buf.push_str(&clean(&a.note));
            buf.push('\n');
        }
        let _ = std::fs::write(path, buf);
    }
    count
}

fn known_activities_list() -> &'static Mutex<Vec<ActivityEntry>> {
    KNOWN_ACTIVITIES.get_or_init(|| {
        let mut list = Vec::new();
        if let Some(path) = official_activities_cache_path()
            && let Ok(text) = std::fs::read_to_string(path)
        {
            for line in text.lines() {
                let parts: Vec<&str> = line.split('\t').collect();
                if parts.len() < 4 {
                    continue;
                }
                let file = parts[2].trim();
                let cls = parts[3].trim();
                if file.is_empty() || cls.is_empty() {
                    continue;
                }
                let date_range = parts.get(5).map(|s| s.trim()).unwrap_or("").to_string();
                let parsed_year = parts
                    .get(7)
                    .and_then(|s| s.trim().parse::<u16>().ok())
                    .unwrap_or(0);
                let year = if parsed_year > 0 {
                    parsed_year
                } else {
                    extract_activity_year(file, cls, &date_range)
                };
                let note = parts.get(8).map(|s| s.trim()).unwrap_or("").to_string();
                list.push(ActivityEntry {
                    title: parts[0].trim().to_string(),
                    scene: parts[1].trim().to_string(),
                    file: file.to_string(),
                    cls: cls.to_string(),
                    show_panel_data: parts.get(4).map(|s| s.trim()).unwrap_or("").to_string(),
                    date_range,
                    hidden: parts.get(6).is_some_and(|v| v.trim() == "1"),
                    year,
                    note,
                });
            }
        }
        let _ = merge_activities_into(&mut list, load_custom_activities());
        Mutex::new(list)
    })
}

// ============================================================================
// Persistent Favorites (`favorites.json`) for World Map & All Activities
// ============================================================================

fn favorites_path() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|root| {
        std::path::PathBuf::from(root)
            .join("AolaLauncherDev")
            .join("favorites.json")
    })
}

fn load_favorites_pair() -> (
    std::collections::BTreeSet<String>,
    std::collections::BTreeSet<String>,
) {
    let mut scenes = std::collections::BTreeSet::new();
    let mut acts = std::collections::BTreeSet::new();
    let Some(path) = favorites_path() else {
        return (scenes, acts);
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (scenes, acts);
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return (scenes, acts);
    };
    if let Some(arr) = val.get("scenes").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                scenes.insert(s.to_string());
            }
        }
    }
    if let Some(arr) = val.get("activities").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                acts.insert(s.to_string());
            }
        }
    }
    (scenes, acts)
}

fn save_favorites_pair(
    scenes: &std::collections::BTreeSet<String>,
    acts: &std::collections::BTreeSet<String>,
) {
    let Some(path) = favorites_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let payload = serde_json::json!({
        "scenes": scenes.iter().collect::<Vec<_>>(),
        "activities": acts.iter().collect::<Vec<_>>(),
    });
    if let Ok(text) = serde_json::to_string_pretty(&payload) {
        let _ = std::fs::write(path, text);
    }
}

pub fn load_favorite_scenes() -> std::collections::BTreeSet<String> {
    load_favorites_pair().0
}

pub fn save_favorite_scenes(scenes: &std::collections::BTreeSet<String>) {
    let (_, acts) = load_favorites_pair();
    save_favorites_pair(scenes, &acts);
}

pub fn load_favorite_activities() -> std::collections::BTreeSet<String> {
    load_favorites_pair().1
}

pub fn save_favorite_activities(acts: &std::collections::BTreeSet<String>) {
    let (scenes, _) = load_favorites_pair();
    save_favorites_pair(&scenes, acts);
}

pub fn set_panel_helper_ready(ready: bool) {
    PANEL_HELPER_READY.store(ready, Ordering::Relaxed);
}

pub fn is_panel_helper_ready() -> bool {
    PANEL_HELPER_READY.load(Ordering::Relaxed)
}

pub fn list_known_activities() -> Vec<ActivityEntry> {
    known_activities_list()
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default()
}

pub fn queue_open_activity(file: String, cls: String, show_panel_data: String) -> bool {
    let f = file.trim().to_string();
    let c = cls.trim().to_string();
    if f.is_empty() || c.is_empty() {
        return false;
    }
    if let Ok(mut slot) = pending_activity_slot().lock() {
        *slot = Some(PendingActivityOpen {
            file: f,
            cls: c,
            show_panel_data: show_panel_data.trim().to_string(),
        });
        return true;
    }
    false
}

pub fn take_pending_activity_open() -> Option<PendingActivityOpen> {
    pending_activity_slot().lock().ok()?.take()
}

static CLEAR_LOADING_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn request_clear_loading() {
    CLEAR_LOADING_REQUESTED.store(true, Ordering::Relaxed);
}

pub fn take_clear_loading_request() -> bool {
    CLEAR_LOADING_REQUESTED.swap(false, Ordering::Relaxed)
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
static LIVE_BATTLE_CONSUMER_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn live_battle() -> &'static Mutex<LiveBattleStore> {
    LIVE_BATTLE.get_or_init(|| Mutex::new(LiveBattleStore::default()))
}

/// Called by UI panels (e.g. F1 battle insight panel) while actively rendering battle info.
pub fn mark_battle_snapshot_consumer_active() {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    LIVE_BATTLE_CONSUMER_MS.store(now_ms, Ordering::Relaxed);
}

/// Returns true only if a UI consumer rendered within the last 1.5 seconds.
/// Avoids burning AVM2 CPU & GC allocations polling `FightData` when the F1 panel is closed.
pub fn is_battle_snapshot_consumer_active() -> bool {
    let last = LIVE_BATTLE_CONSUMER_MS.load(Ordering::Relaxed);
    if last == 0 {
        return false;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    now_ms.saturating_sub(last) <= 1500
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
        TAP_REVISION.fetch_add(1, Ordering::Relaxed);
    }
}

// ============================================================================
// Battle Crit & Hit Statistics (per-skill, per-target, current & last turn)
// ============================================================================

static CRIT_STATS_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn crit_stats_is_enabled() -> bool {
    CRIT_STATS_ENABLED.load(Ordering::Relaxed)
}

pub fn crit_stats_set_enabled(enabled: bool) {
    CRIT_STATS_ENABLED.store(enabled, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CritCounter {
    pub hits: u64,
    pub crits: u64,
}

impl CritCounter {
    pub fn record(&mut self, is_crit: bool) {
        self.hits = self.hits.saturating_add(1);
        if is_crit {
            self.crits = self.crits.saturating_add(1);
        }
    }

    pub fn crit_rate(&self) -> f64 {
        if self.hits == 0 {
            0.0
        } else {
            self.crits as f64 / self.hits as f64
        }
    }

    /// Wilson score 95% confidence interval `(low, high)` in `[0.0, 1.0]`.
    pub fn wilson_95_ci(&self) -> (f64, f64) {
        if self.hits == 0 {
            return (0.0, 0.0);
        }
        let n = self.hits as f64;
        let p = self.crits as f64 / n;
        let z = 1.96_f64;
        let z2 = z * z;
        let denom = 1.0 + z2 / n;
        let center = (p + z2 / (2.0 * n)) / denom;
        let margin = (z * ((p * (1.0 - p) + z2 / (4.0 * n)) / n).sqrt()) / denom;
        ((center - margin).clamp(0.0, 1.0), (center + margin).clamp(0.0, 1.0))
    }
}

#[derive(Clone, Debug, Default)]
pub struct CritStatsSnapshot {
    pub current_turn: u32,
    pub last_turn_number: u32,
    pub cross_battle: bool,
    pub total: CritCounter,
    pub by_skill: Vec<(String, CritCounter)>,
    pub by_target: Vec<(String, CritCounter)>,
    pub current_turn_skills: Vec<(String, CritCounter)>,
    pub last_turn_skills: Vec<(String, CritCounter)>,
    pub recent_events: Vec<String>,
}

#[derive(Default)]
struct CritStatsState {
    current_turn: u32,
    last_turn_number: u32,
    cross_battle: bool,
    battle_active: bool,
    total: CritCounter,
    by_skill: std::collections::BTreeMap<String, CritCounter>,
    by_target: std::collections::BTreeMap<String, CritCounter>,
    current_turn_skills: std::collections::BTreeMap<String, CritCounter>,
    last_turn_skills: std::collections::BTreeMap<String, CritCounter>,
    recent_events: std::collections::VecDeque<String>,
    skill_names: std::collections::HashMap<i64, String>,
    pet_by_loca: std::collections::HashMap<i64, String>,
    pet_by_id: std::collections::HashMap<i64, String>,
}

static CRIT_STATS: OnceLock<Mutex<CritStatsState>> = OnceLock::new();

fn crit_stats_state() -> &'static Mutex<CritStatsState> {
    CRIT_STATS.get_or_init(|| {
        Mutex::new(CritStatsState {
            current_turn: 1,
            ..Default::default()
        })
    })
}

pub fn crit_stats_register_skill(skill_id: i64, name: &str) {
    let trimmed = name.trim();
    if skill_id <= 0 || trimmed.is_empty() {
        return;
    }
    if let Ok(mut s) = crit_stats_state().lock() {
        s.skill_names.insert(skill_id, trimmed.to_string());
    }
}

pub fn crit_stats_lookup_skill(skill_id: i64) -> Option<String> {
    if skill_id <= 0 {
        return None;
    }
    crit_stats_state()
        .lock()
        .ok()
        .and_then(|s| s.skill_names.get(&skill_id).cloned())
}

pub fn crit_stats_register_pet(loca_id: i64, pet_id: i64, name: &str) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Ok(mut s) = crit_stats_state().lock() {
        if loca_id >= 0 {
            s.pet_by_loca.insert(loca_id, trimmed.to_string());
        }
        if pet_id > 0 {
            s.pet_by_id.insert(pet_id, trimmed.to_string());
        }
    }
}

pub fn crit_stats_lookup_pet(loca_id: i64, pet_id: i64) -> Option<String> {
    let s = crit_stats_state().lock().ok()?;
    if loca_id >= 0
        && let Some(n) = s.pet_by_loca.get(&loca_id)
    {
        return Some(n.clone());
    }
    if pet_id > 0
        && let Some(n) = s.pet_by_id.get(&pet_id)
    {
        return Some(n.clone());
    }
    None
}

pub fn crit_stats_on_battle_start() {
    if let Ok(mut s) = crit_stats_state().lock() {
        if !s.battle_active {
            s.battle_active = true;
            if !s.cross_battle {
                s.total = CritCounter::default();
                s.by_skill.clear();
                s.by_target.clear();
                s.last_turn_skills.clear();
                s.last_turn_number = 0;
                s.recent_events.clear();
            }
            s.current_turn = 1;
            s.current_turn_skills.clear();
        }
    }
}

pub fn crit_stats_on_battle_end() {
    if let Ok(mut s) = crit_stats_state().lock() {
        if !s.current_turn_skills.is_empty() {
            s.last_turn_number = s.current_turn.max(1);
            s.last_turn_skills = std::mem::take(&mut s.current_turn_skills);
        }
        s.battle_active = false;
    }
}

pub fn crit_stats_next_turn() {
    if let Ok(mut s) = crit_stats_state().lock() {
        let finished_turn = s.current_turn.max(1);
        s.last_turn_number = finished_turn;
        s.last_turn_skills = std::mem::take(&mut s.current_turn_skills);
        s.current_turn = finished_turn.saturating_add(1);
    }
}

/// Parses Aola Star's `_cmd == 2411` skill-use server packet (`desc` + `pmmList[].hpType`)
/// into exact per-hit `(skill_name, target_name, is_crit)` records.
/// - `desc` format: `[施放者(id)]使用了<技能名#技能ID#类型|威力|直接伤害|普通段数|暴击段数|>`
/// - `hpType` comma-separated tokens per target:
///   - `"0"` = normal skill attack hit (non-crit)
///   - `"1"` = critical skill attack hit (crit)
///   - `"2"` = fixed/extra damage, `"3"` = heal, `"5"` = shield/special (all ignored)
/// - Non-attack skills (`power <= 0` or zero `"0"`/`"1"` tokens) produce 0 hits.
pub fn parse_cmd_2411_hits(
    skill_id: i64,
    desc: &str,
    targets: &[(i64, i64, &str)], // (slot_id, pmm_id, hp_type_csv)
) -> Vec<(String, String, bool)> {
    // 1. Extract skill name and power from `<技能名#ID#type|power|...>` inside `desc`.
    let mut skill_name = String::new();
    let mut parsed_power: Option<i64> = None;
    if let Some(lt) = desc.find('<')
        && let Some(gt_rel) = desc[lt + 1..].find('>')
    {
        let inner = &desc[lt + 1..lt + 1 + gt_rel];
        let mut hash_parts = inner.split('#');
        if let Some(nm) = hash_parts.next().map(str::trim).filter(|s| !s.is_empty()) {
            skill_name = nm.to_string();
        }
        let _id_str = hash_parts.next();
        if let Some(meta) = hash_parts.next() {
            // Format: `type|power|directDmg|normalHits|critHits|`
            let mut pipes = meta.split('|');
            let _sk_type = pipes.next();
            if let Some(pw) = pipes.next().and_then(|s| s.trim().parse::<i64>().ok()) {
                parsed_power = Some(pw);
            }
        }
    }

    // Explicitly exclude non-attack skills with power <= 0.
    if parsed_power.is_some_and(|pw| pw <= 0) {
        return Vec::new();
    }

    if skill_name.is_empty() {
        skill_name = crit_stats_lookup_skill(skill_id).unwrap_or_else(|| {
            if skill_id > 0 {
                format!("技能#{skill_id}")
            } else {
                "未知技能".to_string()
            }
        });
    } else if skill_id > 0 {
        crit_stats_register_skill(skill_id, &skill_name);
    }

    let mut out = Vec::new();
    for &(slot_id, pmm_id, hp_type_csv) in targets {
        if hp_type_csv.trim().is_empty() {
            continue;
        }
        let mut target_hits = 0usize;
        let mut target_crits = 0usize;
        for tok in hp_type_csv.split(',') {
            match tok.trim() {
                "0" => target_hits += 1,
                "1" => {
                    target_hits += 1;
                    target_crits += 1;
                }
                _ => {}
            }
        }
        if target_hits == 0 {
            continue;
        }
        let target_name = crit_stats_lookup_pet(slot_id, pmm_id).unwrap_or_else(|| {
            if slot_id >= 0 {
                format!("目标槽位#{slot_id}")
            } else if pmm_id != 0 {
                format!("目标#{pmm_id}")
            } else {
                "敌方目标".to_string()
            }
        });
        let normals = target_hits - target_crits;
        for _ in 0..normals {
            out.push((skill_name.clone(), target_name.clone(), false));
        }
        for _ in 0..target_crits {
            out.push((skill_name.clone(), target_name.clone(), true));
        }
    }
    out
}

pub fn crit_stats_record_batch(skill_name: &str, target_name: &str, hits: u64, crits: u64) {
    if hits == 0 {
        return;
    }
    let sk = if skill_name.trim().is_empty() {
        "未知技能"
    } else {
        skill_name.trim()
    };
    let tg = if target_name.trim().is_empty() {
        "未知目标"
    } else {
        target_name.trim()
    };
    if let Ok(mut s) = crit_stats_state().lock() {
        if s.current_turn == 0 {
            s.current_turn = 1;
        }
        s.battle_active = true;
        s.total.hits = s.total.hits.saturating_add(hits);
        s.total.crits = s.total.crits.saturating_add(crits);
        let se = s.by_skill.entry(sk.to_string()).or_default();
        se.hits = se.hits.saturating_add(hits);
        se.crits = se.crits.saturating_add(crits);
        let te = s.by_target.entry(tg.to_string()).or_default();
        te.hits = te.hits.saturating_add(hits);
        te.crits = te.crits.saturating_add(crits);
        let ce = s.current_turn_skills.entry(sk.to_string()).or_default();
        ce.hits = ce.hits.saturating_add(hits);
        ce.crits = ce.crits.saturating_add(crits);
        if s.recent_events.len() >= 20 {
            s.recent_events.pop_front();
        }
        let turn = s.current_turn;
        s.recent_events.push_back(format!(
            "T{} [{}] → {} · {} 暴击 / {} 命中",
            turn, sk, tg, crits, hits
        ));
    }
}

pub fn crit_stats_record_hit(skill_name: &str, target_name: &str, is_crit: bool) {
    let sk = if skill_name.trim().is_empty() {
        "未知技能"
    } else {
        skill_name.trim()
    };
    let tg = if target_name.trim().is_empty() {
        "未知目标"
    } else {
        target_name.trim()
    };
    if let Ok(mut s) = crit_stats_state().lock() {
        if s.current_turn == 0 {
            s.current_turn = 1;
        }
        s.battle_active = true;
        s.total.record(is_crit);
        s.by_skill.entry(sk.to_string()).or_default().record(is_crit);
        s.by_target.entry(tg.to_string()).or_default().record(is_crit);
        s.current_turn_skills
            .entry(sk.to_string())
            .or_default()
            .record(is_crit);
        if s.recent_events.len() >= 20 {
            s.recent_events.pop_front();
        }
        let turn = s.current_turn;
        s.recent_events.push_back(format!(
            "T{} [{}] → {} · {}",
            turn,
            sk,
            tg,
            if is_crit { "暴击" } else { "普通" }
        ));
    }
}

pub fn crit_stats_set_cross_battle(enabled: bool) {
    if let Ok(mut s) = crit_stats_state().lock() {
        s.cross_battle = enabled;
    }
}

pub fn crit_stats_reset() {
    if let Ok(mut s) = crit_stats_state().lock() {
        s.current_turn = 1;
        s.last_turn_number = 0;
        s.total = CritCounter::default();
        s.by_skill.clear();
        s.by_target.clear();
        s.current_turn_skills.clear();
        s.last_turn_skills.clear();
        s.recent_events.clear();
    }
}

fn sorted_counters(map: &std::collections::BTreeMap<String, CritCounter>) -> Vec<(String, CritCounter)> {
    let mut v: Vec<_> = map.iter().map(|(k, &c)| (k.clone(), c)).collect();
    v.sort_by(|a, b| b.1.hits.cmp(&a.1.hits).then_with(|| a.0.cmp(&b.0)));
    v
}

pub fn crit_stats_snapshot() -> CritStatsSnapshot {
    let Ok(s) = crit_stats_state().lock() else {
        return CritStatsSnapshot::default();
    };
    CritStatsSnapshot {
        current_turn: s.current_turn,
        last_turn_number: s.last_turn_number,
        cross_battle: s.cross_battle,
        total: s.total,
        by_skill: sorted_counters(&s.by_skill),
        by_target: sorted_counters(&s.by_target),
        current_turn_skills: sorted_counters(&s.current_turn_skills),
        last_turn_skills: sorted_counters(&s.last_turn_skills),
        recent_events: s.recent_events.iter().rev().cloned().collect(),
    }
}

pub fn crit_stats_format_report(snap: &CritStatsSnapshot) -> String {
    let mut out = String::new();
    let (lo, hi) = snap.total.wilson_95_ci();
    out.push_str(&format!(
        "=== 星启暴击统计 ===\n总计：{} 暴击 / {} 攻击（实测 {:.1}%，95%理论区间 {:.1}% ~ {:.1}%）\n",
        snap.total.crits,
        snap.total.hits,
        snap.total.crit_rate() * 100.0,
        lo * 100.0,
        hi * 100.0
    ));
    if !snap.last_turn_skills.is_empty() {
        out.push_str(&format!("\n[上回合 T{} 技能明细]\n", snap.last_turn_number));
        for (name, c) in &snap.last_turn_skills {
            out.push_str(&format!(
                "- {}：{} 暴击 / {} 攻击（{:.1}%）\n",
                name,
                c.crits,
                c.hits,
                c.crit_rate() * 100.0
            ));
        }
    }
    if !snap.by_skill.is_empty() {
        out.push_str("\n[按技能累计]\n");
        for (name, c) in &snap.by_skill {
            let (l, h) = c.wilson_95_ci();
            out.push_str(&format!(
                "- {}：{} 暴击 / {} 攻击（实测 {:.1}%，区间 {:.1}%~{:.1}%）\n",
                name,
                c.crits,
                c.hits,
                c.crit_rate() * 100.0,
                l * 100.0,
                h * 100.0
            ));
        }
    }
    if !snap.by_target.is_empty() {
        out.push_str("\n[按目标累计]\n");
        for (name, c) in &snap.by_target {
            let (l, h) = c.wilson_95_ci();
            out.push_str(&format!(
                "- {}：{} 暴击 / {} 攻击（实测 {:.1}%，区间 {:.1}%~{:.1}%）\n",
                name,
                c.crits,
                c.hits,
                c.crit_rate() * 100.0,
                l * 100.0,
                h * 100.0
            ));
        }
    }
    out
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
            <r nm="maintown1" rm="maintown1" swf="scene/maintown1" desc="传送核心" cansearch="true" ms="maintown1"/>
            <r nm="happyark" rm="happyark" swf="bigscene/happyark" desc="快乐方舟" cansearch="false" ms="hami"/>
            <r nm="starland" rm="starland" mf="scenemapasset/starlandmap" />
            <map>
                <m nm="maintown1" desc="传送核心" gy="galaxy_maintown"/>
                <m nm="hami" desc="哈米乐园" gy=""/>
            </map>
            <galaxy>
                <g nm="galaxy_maintown" desc="指挥中心"/>
            </galaxy>
        </config>"#
        .as_bytes();
        let scenes = parse_official_config_xml(xml);
        assert_eq!(scenes.len(), 3);
        assert_eq!(scenes[0].key, "maintown1");
        assert_eq!(scenes[0].label, "传送核心");
        assert_eq!(scenes[0].region, "指挥中心");
        assert!(!scenes[0].hidden);
        assert_eq!(scenes[1].key, "happyark");
        assert_eq!(scenes[1].label, "快乐方舟");
        assert_eq!(scenes[1].region, "哈米乐园");
        assert!(scenes[1].hidden);
        assert_eq!(scenes[2].key, "starland");
        assert_eq!(scenes[2].region, "");
    }

    #[test]
    fn extracts_activity_year_and_parses_custom_json() {
        assert_eq!(
            extract_activity_year(
                "activityres/activity220701/foo/bar",
                "mmo.activity220701.Main",
                ""
            ),
            2022
        );
        assert_eq!(
            extract_activity_year("activityres/old/code", "mmo.old.Main", "2025/01/01-2025/02/01"),
            2025
        );
        assert_eq!(
            extract_activity_year("activityres/longzushengdian2026/code", "mmo.Main", ""),
            2026
        );
        assert_eq!(extract_activity_year("activityres/old/code", "mmo.old.Main", ""), 0);

        let parsed = parse_custom_activities_json_str(
            r#"{"activities":[{"name":"端午豪礼","file":"activityres/activity210611/duanwu","cls":"mmo.duanwu.Main","note":"社区收集"}]}"#,
        )
        .unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].title, "端午豪礼");
        assert_eq!(parsed[0].year, 2021);
        assert_eq!(parsed[0].note, "社区收集");
    }

    #[test]
    fn formats_battle_list_deduplicates_and_caps_at_six() {
        assert_eq!(
            format_battle_list_ids(&[101, 202, 101, 0, -5, 303, 404, 505, 606, 707]),
            Some("101#202#303#404#505#606".to_string())
        );
        assert_eq!(format_battle_list_ids(&[]), None);
    }

    #[test]
    fn parses_official_sceneitem_xml_activities() {
        let xml = r#"<!-- Copy用副本 <item name="commented"><action cls="LoadPanel"><res file="a" cls="b"/></action></item> -->
        <config>
        <scene name="fengzhiyuan">
          <item name="btn1" tips="专属钻装连环特惠">
            <action cls="LoadPanel" RefuseTeam="true">
              <res file="activityres/activity220701/zhuanshuzuanzhuangtehui/zhuanshuzuanzhuangtehui_code"
                   cls="mmo.activity220701.zhuanshuzuanzhuangtehui.panel.ZSZZTH_MainPl"/>
            </action>
          </item>
          <item name="btn2" tips="限时老活动" date="2025/01/01-2025/02/01">
            <action cls="LoadPanel" isOpen="false" showPanelData="tab_2">
              <res file="activityres/old/code" cls="mmo.old.MainPl"/>
            </action>
          </item>
          <!-- <item name="btn3" tips="菲尔挑战"><action cls="LoadPanel"><res file="activityres/activity200501/feiertiaozhan" cls="mmo.feiertiaozhan.MainPl"/></action></item> -->
        </scene>
        </config>"#
        .as_bytes();
        let acts = parse_official_sceneitem_xml(xml);
        assert_eq!(acts.len(), 3);
        assert_eq!(acts[0].title, "专属钻装连环特惠");
        assert_eq!(acts[0].scene, "fengzhiyuan");
        assert!(!acts[0].hidden);
        assert_eq!(acts[1].title, "限时老活动");
        assert!(acts[1].hidden);
        assert_eq!(acts[1].show_panel_data, "tab_2");
        assert_eq!(acts[2].title, "菲尔挑战");
        assert!(acts[2].hidden);
        assert_eq!(acts[2].year, 2020);
        assert_eq!(acts[2].note, "注释老活动");
    }

    #[test]
    fn crit_stats_tracks_turns_targets_and_real_cmd_2411_packets() {
        crit_stats_reset();
        crit_stats_set_cross_battle(false);
        crit_stats_on_battle_start();
        crit_stats_record_hit("震魂斩", "Boss甲", true);
        crit_stats_record_hit("震魂斩", "Boss甲", false);
        crit_stats_record_hit("炎龙吼", "Boss乙", true);
        crit_stats_next_turn();
        crit_stats_record_hit("震魂斩", "Boss甲", true);

        let snap = crit_stats_snapshot();
        assert_eq!(snap.current_turn, 2);
        assert_eq!(snap.last_turn_number, 1);
        assert_eq!(snap.total, CritCounter { hits: 4, crits: 3 });
        assert_eq!(snap.last_turn_skills.len(), 2);
        assert_eq!(snap.current_turn_skills.len(), 1);
        let (lo, hi) = snap.total.wilson_95_ci();
        assert!(lo > 0.25 && lo < 0.75 && hi > 0.75 && hi <= 1.0);

        // Real `_cmd: 2411` packets:
        crit_stats_register_pet(11, -615101, "木人桩-超数码系");

        // 1. Non-attack skill (power = 0, hpType = "3" heal) -> 0 hits!
        let non_atk = parse_cmd_2411_hits(
            88033,
            "[大妖血脉-妖王冽(164342497)]使用了<灵魂侵蚀#88033#2|0|0|0|0|>$1$。",
            &[(0, 164342497, "3")],
        );
        assert!(non_atk.is_empty());

        // 2. Multi-hit attack skill (万妖百斩, power = 40, 28 normal + 1 crit = 29 hits!)
        let hp_type = "0,2,5,5,5,0,2,5,0,2,0,2,0,2,0,2,0,2,1,2,0,2,0,2,5,0,2,0,2,0,2,0,2,0,2,5,0,2,0,2,0,2,5,0,2,0,2,0,2,0,2,0,2,0,2,0,2,0,2,0,2,5,5,5,0,2,0,2,5";
        let hits = parse_cmd_2411_hits(
            88036,
            "[大妖血脉-妖王冽(164342497)]使用了<万妖百斩#88036#2|40|585|29|1|>$1$。",
            &[(0, 164342497, "3"), (11, -615101, hp_type)],
        );
        assert_eq!(hits.len(), 29);
        assert_eq!(hits.iter().filter(|h| h.2).count(), 1);
        assert_eq!(hits[0].0, "万妖百斩");
        assert_eq!(hits[0].1, "木人桩-超数码系");
        crit_stats_reset();
    }
}
