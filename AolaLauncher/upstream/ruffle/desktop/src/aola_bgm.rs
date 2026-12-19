//! Custom Battle / Global BGM player for 星启 (AolaLauncher).
//!
//! Uses Windows built-in `winmm.dll` (`mciSendStringW`) on a dedicated worker thread
//! so MP3 / WAV / WMA playback works offline with zero extra crate dependencies and
//! never blocks the main game or UI loop.

use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BgmConfig {
    pub enabled: bool,
    pub path: String,
    pub volume: u8,
    /// `0` = 仅战斗中播放, `1` = 全局循环播放
    pub mode: u8,
    /// When true, temporarily mutes Flash game audio while custom BGM is actively playing.
    pub mute_game_while_playing: bool,
}

impl Default for BgmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path: String::new(),
            volume: 70,
            mode: 0,
            mute_game_while_playing: true,
        }
    }
}

struct BgmState {
    loaded: bool,
    config: BgmConfig,
    previewing: bool,
    playing_active: bool,
    active_path: String,
    active_volume: u8,
    ducked_game_audio: bool,
    last_error: String,
}

impl Default for BgmState {
    fn default() -> Self {
        Self {
            loaded: false,
            config: BgmConfig::default(),
            previewing: false,
            playing_active: false,
            active_path: String::new(),
            active_volume: 70,
            ducked_game_audio: false,
            last_error: String::new(),
        }
    }
}

enum WorkerCmd {
    Play { path: String, volume: u8 },
    SetVolume(u8),
    Stop,
    Shutdown,
}

static STATE: OnceLock<Mutex<BgmState>> = OnceLock::new();
static WORKER: OnceLock<Sender<WorkerCmd>> = OnceLock::new();

fn state() -> &'static Mutex<BgmState> {
    STATE.get_or_init(|| Mutex::new(BgmState::default()))
}

fn config_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| PathBuf::from(root).join("AolaLauncherDev/aola-bgm.json"))
}

fn ensure_loaded_locked(st: &mut BgmState) {
    if st.loaded {
        return;
    }
    st.loaded = true;
    let Some(path) = config_path() else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    if let Some(v) = val.get("enabled").and_then(|v| v.as_bool()) {
        st.config.enabled = v;
    }
    if let Some(v) = val.get("path").and_then(|v| v.as_str()) {
        st.config.path = v.to_string();
    }
    if let Some(v) = val.get("volume").and_then(|v| v.as_u64()) {
        st.config.volume = (v as u8).min(100);
    }
    if let Some(v) = val.get("mode").and_then(|v| v.as_u64()) {
        st.config.mode = if v == 1 { 1 } else { 0 };
    }
    if let Some(v) = val
        .get("mute_game_while_playing")
        .and_then(|v| v.as_bool())
    {
        st.config.mute_game_while_playing = v;
    }
}

fn save_locked(st: &BgmState) {
    let Some(path) = config_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serde_json::json!({
        "enabled": st.config.enabled,
        "path": st.config.path,
        "volume": st.config.volume,
        "mode": st.config.mode,
        "mute_game_while_playing": st.config.mute_game_while_playing,
    });
    if let Ok(text) = serde_json::to_string_pretty(&json) {
        let _ = std::fs::write(&path, text);
    }
}

#[cfg(windows)]
#[link(name = "winmm")]
unsafe extern "system" {
    fn mciSendStringW(
        lpsz_command: *const u16,
        lpsz_return_string: *mut u16,
        cch_return: u32,
        hwnd_callback: isize,
    ) -> u32;
}

#[cfg(windows)]
fn mci_send(cmd: &str) -> u32 {
    let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { mciSendStringW(wide.as_ptr(), std::ptr::null_mut(), 0, 0) }
}

#[cfg(not(windows))]
fn mci_send(_cmd: &str) -> u32 {
    0
}

fn worker() -> &'static Sender<WorkerCmd> {
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<WorkerCmd>();
        let _ = std::thread::Builder::new()
            .name("aola-bgm".into())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        WorkerCmd::Play { path, volume } => {
                            let _ = mci_send("stop aola_bgm");
                            let _ = mci_send("close aola_bgm");
                            let escaped = path.replace('"', "");
                            let open_cmd = format!(
                                "open \"{escaped}\" type mpegvideo alias aola_bgm"
                            );
                            let err = mci_send(&open_cmd);
                            if err != 0 {
                                // Fallback without explicit type (for some WAV codecs).
                                let fallback = format!("open \"{escaped}\" alias aola_bgm");
                                let err2 = mci_send(&fallback);
                                if err2 != 0 {
                                    if let Ok(mut st) = state().lock() {
                                        st.last_error = format!(
                                            "无法打开音频文件（MCI 错误码 {err2}），请使用标准 MP3 或 WAV"
                                        );
                                    }
                                    continue;
                                }
                            }
                            let vol = u32::from(volume.min(100)) * 10;
                            let _ = mci_send(&format!("setaudio aola_bgm volume to {vol}"));
                            let play_err = mci_send("play aola_bgm repeat");
                            if play_err != 0 {
                                // Some WAV drivers reject `repeat`; retry single play.
                                let _ = mci_send("play aola_bgm");
                            }
                            if let Ok(mut st) = state().lock() {
                                st.last_error.clear();
                            }
                        }
                        WorkerCmd::SetVolume(volume) => {
                            let vol = u32::from(volume.min(100)) * 10;
                            let _ = mci_send(&format!("setaudio aola_bgm volume to {vol}"));
                        }
                        WorkerCmd::Stop => {
                            let _ = mci_send("stop aola_bgm");
                            let _ = mci_send("close aola_bgm");
                        }
                        WorkerCmd::Shutdown => {
                            let _ = mci_send("stop aola_bgm");
                            let _ = mci_send("close aola_bgm");
                            break;
                        }
                    }
                }
            });
        tx
    })
}

pub fn current_config() -> (BgmConfig, bool, bool, String) {
    if let Ok(mut st) = state().lock() {
        ensure_loaded_locked(&mut st);
        (
            st.config.clone(),
            st.previewing,
            st.playing_active,
            st.last_error.clone(),
        )
    } else {
        (BgmConfig::default(), false, false, String::new())
    }
}

pub fn update_config(cfg: BgmConfig) {
    if let Ok(mut st) = state().lock() {
        ensure_loaded_locked(&mut st);
        st.config = cfg;
        if st.config.path.trim().is_empty() {
            st.previewing = false;
        }
        save_locked(&st);
    }
}

pub fn set_previewing(preview: bool) {
    if let Ok(mut st) = state().lock() {
        ensure_loaded_locked(&mut st);
        st.previewing = preview && !st.config.path.trim().is_empty();
    }
}

pub fn clear_path() {
    if let Ok(mut st) = state().lock() {
        ensure_loaded_locked(&mut st);
        st.config.path.clear();
        st.config.enabled = false;
        st.previewing = false;
        st.last_error.clear();
        save_locked(&st);
    }
}

/// Called from `app.rs::about_to_wait` to sync playback with battle state & volume.
pub fn tick(player: &crate::player::PlayerController, previous_volume: f32) {
    let in_battle = ruffle_core::aola_telemetry::is_in_battle();
    let user_muted = crate::aola_window::is_muted();

    let (cmd, duck_action) = {
        let Ok(mut st) = state().lock() else {
            return;
        };
        ensure_loaded_locked(&mut st);

        let has_file = !st.config.path.trim().is_empty()
            && std::path::Path::new(&st.config.path).is_file();
        let should_play = has_file
            && (st.previewing || (st.config.enabled && (st.config.mode == 1 || in_battle)));

        let cmd = if should_play {
            if !st.playing_active || st.active_path != st.config.path {
                st.playing_active = true;
                st.active_path = st.config.path.clone();
                st.active_volume = st.config.volume;
                Some(WorkerCmd::Play {
                    path: st.config.path.clone(),
                    volume: st.config.volume,
                })
            } else if st.active_volume != st.config.volume {
                st.active_volume = st.config.volume;
                Some(WorkerCmd::SetVolume(st.config.volume))
            } else {
                None
            }
        } else if st.playing_active {
            st.playing_active = false;
            st.active_path.clear();
            Some(WorkerCmd::Stop)
        } else {
            None
        };

        let should_duck = should_play && st.config.mute_game_while_playing && !st.previewing;
        let duck_action = if should_duck && !st.ducked_game_audio {
            st.ducked_game_audio = true;
            Some(true)
        } else if !should_duck && st.ducked_game_audio {
            st.ducked_game_audio = false;
            Some(false)
        } else {
            None
        };

        (cmd, duck_action)
    };

    if let Some(c) = cmd {
        let _ = worker().send(c);
    }
    if let Some(duck) = duck_action
        && let Some(mut p) = player.get()
    {
        if duck {
            p.set_volume(0.0);
        } else if !user_muted {
            p.set_volume(previous_volume.max(0.01));
        }
    }
}

pub fn shutdown() {
    if let Some(tx) = WORKER.get() {
        let _ = tx.send(WorkerCmd::Shutdown);
    }
}
