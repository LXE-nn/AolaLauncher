//! Android backends for Ruffle: Navigator, Async Future Spawner, Storage, UI (Soft IME + Fonts).

use ruffle_core::backend::navigator::OwnedFuture;
use ruffle_core::backend::ui::{
    DialogResultFuture, FileFilter, FontDefinition, FullscreenError, LanguageIdentifier,
    MouseCursor, MultiDialogResultFuture, UiBackend,
};
use ruffle_core::font::{FontFileData, FontQuery};
use ruffle_frontend_utils::backends::navigator::{FutureSpawner, NavigatorInterface};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use url::Url;
use winit::event_loop::EventLoopProxy;

#[derive(Debug)]
pub enum AndroidUserEvent {
    PollTasks,
    VsyncTick(i64),
    DisplayRefreshChanged {
        current_hz: f32,
        max_hz: f32,
        supported_csv: String,
    },
    LoadSwf {
        url: String,
        callback_href: String,
        cookie: Option<String>,
        referer: Option<String>,
        flashvars: Vec<(String, String)>,
    },
    NewSession,
    ReloadCurrent,
    GameLogin(i64, String, i32),
    OpenLogin,
    SwitchAccount,
    ShowSoftKeyboard(bool),
    CommitText {
        text: String,
        press_enter: bool,
    },
    ImePreedit(String),
    KeyControl(u8),
    SetPaused(bool),
    SetBackground(bool),
    SetOverlayOccluded(bool),
    MemoryPressure(i32),
    ThermalState(i32),
    NetworkChanged(bool),
    ProbeNetwork,
    QuickAction {
        key: String,
        value: String,
    },
}

struct EventLoopWaker(EventLoopProxy<AndroidUserEvent>);

impl Wake for EventLoopWaker {
    fn wake(self: Arc<Self>) {
        let _ = self.0.send_event(AndroidUserEvent::PollTasks);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        let _ = self.0.send_event(AndroidUserEvent::PollTasks);
    }
}

#[derive(Clone)]
pub struct LocalTaskQueue {
    tasks: Rc<RefCell<VecDeque<Pin<Box<dyn std::future::Future<Output = ()> + 'static>>>>>,
    proxy: EventLoopProxy<AndroidUserEvent>,
}

impl LocalTaskQueue {
    pub fn new(proxy: EventLoopProxy<AndroidUserEvent>) -> Self {
        Self {
            tasks: Rc::new(RefCell::new(VecDeque::new())),
            proxy,
        }
    }

    pub fn poll_all(&self) {
        let waker = Waker::from(Arc::new(EventLoopWaker(self.proxy.clone())));
        let mut cx = Context::from_waker(&waker);
        let count = self.tasks.borrow().len();
        for _ in 0..count {
            let Some(mut fut) = self.tasks.borrow_mut().pop_front() else {
                break;
            };
            if fut.as_mut().poll(&mut cx) == Poll::Pending {
                self.tasks.borrow_mut().push_back(fut);
            }
        }
    }
}

#[derive(Clone)]
pub struct AndroidFutureSpawner {
    queue: LocalTaskQueue,
}

impl AndroidFutureSpawner {
    pub fn new(queue: LocalTaskQueue) -> Self {
        Self { queue }
    }
}

impl<E: 'static> FutureSpawner<E> for AndroidFutureSpawner {
    fn spawn(&self, future: OwnedFuture<(), E>) {
        self.queue.tasks.borrow_mut().push_back(Box::pin(async move {
            let _ = future.await;
        }));
        let _ = self.queue.proxy.send_event(AndroidUserEvent::PollTasks);
    }
}

#[derive(Clone)]
pub struct AndroidNavigatorInterface;

impl NavigatorInterface for AndroidNavigatorInterface {
    fn navigate_to_website(&self, url: Url) {
        tracing::info!("Android navigate_to_website: {url}");
    }

    async fn open_file(&self, path: &Path) -> io::Result<File> {
        File::open(path)
    }

    async fn confirm_socket(&self, host: &str, port: u16) -> bool {
        let allowed = host.ends_with(".100bt.com")
            || host == "100bt.com"
            || host == "127.0.0.1"
            || host == "localhost";
        tracing::info!("Android confirm_socket {host}:{port} -> {allowed}");
        allowed
    }
}

pub struct AndroidUiBackend {
    proxy: EventLoopProxy<AndroidUserEvent>,
    font_db: Arc<fontdb::Database>,
    font_file_cache: RefCell<HashMap<PathBuf, Arc<Vec<u8>>>>,
    clipboard: String,
    mouse_visible: bool,
}

impl AndroidUiBackend {
    pub fn new(proxy: EventLoopProxy<AndroidUserEvent>, font_db: Arc<fontdb::Database>) -> Self {
        Self {
            proxy,
            font_db,
            font_file_cache: RefCell::new(HashMap::new()),
            clipboard: String::new(),
            mouse_visible: true,
        }
    }

    fn read_cached_font_file(&self, path: &Path) -> Option<Arc<Vec<u8>>> {
        if let Some(cached) = self.font_file_cache.borrow().get(path) {
            return Some(cached.clone());
        }
        let bytes = std::fs::read(path).ok()?;
        let arc = Arc::new(bytes);
        self.font_file_cache
            .borrow_mut()
            .insert(path.to_path_buf(), arc.clone());
        Some(arc)
    }
}

impl UiBackend for AndroidUiBackend {
    fn mouse_visible(&self) -> bool {
        self.mouse_visible
    }

    fn set_mouse_visible(&mut self, visible: bool) {
        self.mouse_visible = visible;
    }

    fn set_mouse_cursor(&mut self, _cursor: MouseCursor) {}

    fn clipboard_content(&mut self) -> String {
        self.clipboard.clone()
    }

    fn set_clipboard_content(&mut self, content: String) {
        self.clipboard = content;
    }

    fn set_fullscreen(&mut self, _is_full: bool) -> Result<(), FullscreenError> {
        Ok(())
    }

    fn display_root_movie_download_failed_message(&self, invalid_swf: bool, fetched_error: String) {
        tracing::error!("Root SWF load failed (invalid_swf={invalid_swf}): {fetched_error}");
    }

    fn message(&self, message: &str) {
        tracing::info!("Ruffle UI message: {message}");
    }

    fn open_virtual_keyboard(&self) {
        let _ = self.proxy.send_event(AndroidUserEvent::ShowSoftKeyboard(true));
    }

    fn close_virtual_keyboard(&self) {
        let _ = self.proxy.send_event(AndroidUserEvent::ShowSoftKeyboard(false));
    }

    fn language(&self) -> LanguageIdentifier {
        "zh-CN".parse().unwrap_or_default()
    }

    fn display_unsupported_video(&self, url: Url) {
        tracing::warn!("Unsupported video URL: {url}");
    }

    fn load_device_font(&self, query: &FontQuery, register: &mut dyn FnMut(FontDefinition)) {
        // Load Android system CJK/Latin fonts from fontdb (/system/fonts).
        let families = [
            fontdb::Family::Name(&query.name),
            fontdb::Family::SansSerif,
        ];
        let q = fontdb::Query {
            families: &families,
            weight: if query.is_bold {
                fontdb::Weight::BOLD
            } else {
                fontdb::Weight::NORMAL
            },
            style: if query.is_italic {
                fontdb::Style::Italic
            } else {
                fontdb::Style::Normal
            },
            stretch: fontdb::Stretch::Normal,
        };
        if let Some(id) = self.font_db.query(&q)
            && let Some(face) = self.font_db.face(id)
        {
            match &face.source {
                fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => {
                    if let Some(shared) = self.read_cached_font_file(path) {
                        register(FontDefinition::FontFile {
                            name: query.name.clone(),
                            is_bold: query.is_bold,
                            is_italic: query.is_italic,
                            data: FontFileData::new_shared(shared),
                            index: face.index,
                        });
                    }
                }
                fontdb::Source::Binary(data) => {
                    register(FontDefinition::FontFile {
                        name: query.name.clone(),
                        is_bold: query.is_bold,
                        is_italic: query.is_italic,
                        data: FontFileData::new_shared(data.clone()),
                        index: face.index,
                    });
                }
            }
        }
    }

    fn sort_device_fonts(
        &self,
        query: &FontQuery,
        _register: &mut dyn FnMut(FontDefinition),
    ) -> Vec<FontQuery> {
        vec![query.clone()]
    }

    fn display_file_open_dialog(&mut self, _filters: Vec<FileFilter>) -> Option<DialogResultFuture> {
        None
    }

    fn display_file_open_dialog_multiple(
        &mut self,
        _filters: Vec<FileFilter>,
    ) -> Option<MultiDialogResultFuture> {
        None
    }

    fn display_file_save_dialog(
        &mut self,
        _file_name: String,
        _title: String,
    ) -> Option<DialogResultFuture> {
        None
    }

    fn close_file_dialog(&mut self) {}
}

pub fn load_android_font_db() -> Arc<fontdb::Database> {
    let mut db = fontdb::Database::new();
    db.load_fonts_dir("/system/fonts");
    db.load_fonts_dir("/product/fonts");
    // Prefer Noto Sans CJK / DroidSansFallback for Chinese glyphs on Android
    for name in [
        "Noto Sans CJK SC",
        "Noto Sans SC",
        "Droid Sans Fallback",
        "Roboto",
    ] {
        if db
            .query(&fontdb::Query {
                families: &[fontdb::Family::Name(name)],
                ..Default::default()
            })
            .is_some()
        {
            db.set_sans_serif_family(name);
            break;
        }
    }
    Arc::new(db)
}

pub fn load_egui_cjk_fonts(ctx: &egui::Context) {
    let candidates = [
        "/system/fonts/NotoSansCJK-Regular.ttc",
        "/system/fonts/NotoSansSC-Regular.otf",
        "/system/fonts/DroidSansFallback.ttf",
        "/system/fonts/MiSans-Regular.ttf",
        "/system/fonts/HarmonyOS_Sans_SC_Regular.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "android_cjk".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "android_cjk".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("android_cjk".to_owned());
            ctx.set_fonts(fonts);
            tracing::info!("Loaded Android CJK UI font: {path}");
            return;
        }
    }
}
