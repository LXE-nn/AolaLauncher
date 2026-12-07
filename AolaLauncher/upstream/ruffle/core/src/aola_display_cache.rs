//! Limits rebuildable GPU copies. Original pixel buffers remain owned by
//! ActionScript, and pending GPU writes keep their copy pinned.

use ruffle_render::bitmap::BitmapInfo;
use std::cell::RefCell;
use std::sync::{Arc, LazyLock, Mutex, Weak};

const DEFAULT_BUDGET_MB: u64 = 384;
const EXPIRY_FRAMES: u64 = 360;
const RECENT_FRAMES: u64 = 180;
const SWEEP_EVERY: u64 = 16;

static BUDGET: LazyLock<u64> = LazyLock::new(|| {
    let mb = std::env::var("AOLA_DISPLAY_CACHE_MB")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&mb| mb > 0)
        .unwrap_or(DEFAULT_BUDGET_MB);
    mb.saturating_mul(1024 * 1024)
});

static ENABLED: LazyLock<bool> = LazyLock::new(|| {
    std::env::var_os("AOLA_DISPLAY_CACHE").is_none_or(|value| value != "0")
});

#[derive(Clone, Debug)]
pub(crate) enum CachedImage {
    Unmanaged(BitmapInfo),
    Managed(Arc<Mutex<Entry>>),
}

#[derive(Debug)]
pub(crate) struct Entry {
    image: Option<BitmapInfo>,
    used_at: u64,
    cpu_backed: bool,
    pinned: bool,
}

#[derive(Default)]
struct Cache {
    frame: u64,
    entries: Vec<Weak<Mutex<Entry>>>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

pub(crate) fn current_frame() -> u64 {
    CACHE.with_borrow(|cache| cache.frame)
}

impl CachedImage {
    pub(crate) fn new(image: BitmapInfo) -> Self {
        Self::register(image, false)
    }

    pub(crate) fn new_cpu_backed(image: BitmapInfo) -> Self {
        Self::register(image, true)
    }

    fn register(image: BitmapInfo, cpu_backed: bool) -> Self {
        if !*ENABLED {
            return Self::Unmanaged(image);
        }
        CACHE.with_borrow_mut(|cache| {
            let entry = Arc::new(Mutex::new(Entry {
                image: Some(image),
                used_at: cache.frame,
                cpu_backed,
                pinned: false,
            }));
            cache.entries.push(Arc::downgrade(&entry));
            Self::Managed(entry)
        })
    }

    pub(crate) fn set_gpu_authoritative(&self, pinned: bool) {
        if let Self::Managed(entry) = self
            && let Ok(mut entry) = entry.lock()
        {
            entry.pinned = pinned;
        }
    }

    pub(crate) fn is_available(&self) -> bool {
        match self {
            Self::Unmanaged(_) => true,
            Self::Managed(entry) => entry.lock().is_ok_and(|entry| entry.image.is_some()),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn matches_dimensions(&self, width: u32, height: u32) -> bool {
        let matches = |image: &BitmapInfo| image.width == width && image.height == height;
        match self {
            Self::Unmanaged(image) => matches(image),
            Self::Managed(entry) => entry.lock().is_ok_and(|entry| entry.image.as_ref().is_some_and(matches)),
        }
    }

    pub(crate) fn get(&self) -> Option<BitmapInfo> {
        match self {
            Self::Unmanaged(image) => Some(image.clone()),
            Self::Managed(entry) => {
                let frame = CACHE.with_borrow(|cache| cache.frame);
                let mut entry = entry.lock().ok()?;
                entry.used_at = frame;
                entry.image.clone()
            }
        }
    }
}

pub(crate) struct Frame(bool);

impl Frame {
    pub(crate) fn start(drawing: bool) -> Self {
        let enabled = drawing && *ENABLED;
        if enabled {
            CACHE.with_borrow_mut(|cache| cache.frame = cache.frame.saturating_add(1));
        }
        Self(enabled)
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        if self.0 {
            CACHE.with_borrow_mut(|cache| {
                if cache.frame % SWEEP_EVERY == 0 {
                    cache.sweep();
                }
            });
        }
    }
}

impl Cache {
    fn sweep(&mut self) {
        let mut live_bytes = 0;
        let mut released_bytes = 0;
        let mut released_cpu_backed_bytes = 0;
        let mut older = Vec::new();
        self.entries.retain(|weak| {
            let Some(entry) = weak.upgrade() else { return false };
            let Ok(mut state) = entry.lock() else { return false };
            let Some(image) = &state.image else { return false };
            let bytes = u64::from(image.width) * u64::from(image.height) * 4;
            let age = self.frame.saturating_sub(state.used_at);
            // Shapes and other callers can retain BitmapHandle independently.
            // Such callers must continue seeing later updates to this handle.
            let evictable = !state.pinned
                && (!state.cpu_backed || Arc::strong_count(&image.handle.0) == 1);
            if evictable && age >= EXPIRY_FRAMES {
                state.image = None;
                released_bytes += bytes;
                if state.cpu_backed {
                    released_cpu_backed_bytes += bytes;
                }
                return false;
            }
            live_bytes += bytes;
            if evictable && age >= RECENT_FRAMES {
                older.push((state.used_at, bytes, entry.clone()));
            }
            true
        });
        let budget = *BUDGET;
        if live_bytes > budget {
            older.sort_unstable_by_key(|(last_used, _, _)| *last_used);
            for (_, bytes, entry) in older {
                if live_bytes <= budget {
                    break;
                }
                if let Ok(mut entry) = entry.lock() {
                    entry.image = None;
                    live_bytes -= bytes;
                    released_bytes += bytes;
                    if entry.cpu_backed {
                        released_cpu_backed_bytes += bytes;
                    }
                }
            }
        }
        if released_bytes > 0 {
            tracing::info!(
                target: "aola_memory", kind = "display_cache_evict",
                released_bytes, released_cpu_backed_bytes, live_bytes, "released rebuildable GPU caches"
            );
        }
    }
}
