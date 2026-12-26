//! Official-only in-game appearance modding UI for Android.
//!
//! Strictly limited to official game resources:
//! - `Form` (官方形态)
//! - `Skin` (官方皮肤)
//! - `OfficialPoster` (官方海报)
//! - `ActiveRules` (已生效规则：查看、撤销、清空)
//!
//! CustomAppearance, CustomPoster, Workshop, ZIP/Spine/Image/GIF/Blender imports,
//! external file pickers, and external process launchers are completely omitted.

use crate::catalog;
use ruffle_core::aola_h5_pet::{self, PosterMod};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

const MAX_MOD_THUMB_CACHE: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModTab {
    Form,
    Skin,
    OfficialPoster,
    ActiveRules,
}

pub struct OfficialModUi {
    pub open: bool,
    tab: ModTab,
    src_id: String,
    selected_target_id: String,
    search: String,
    page: usize,
    status: String,
    catalog_rx: Option<std::sync::mpsc::Receiver<anyhow::Result<(catalog::Catalog, bool)>>>,
    catalog_ready: bool,
    catalog_error: Option<String>,
    pet_catalog: BTreeMap<String, String>,
    skin_catalog: BTreeMap<String, String>,
    poster_catalog: BTreeMap<String, String>,
    poster_versions: BTreeMap<String, String>,
    thumbs: HashMap<String, egui::TextureHandle>,
    thumb_order: VecDeque<String>,
    thumb_pending: HashSet<String>,
    thumb_rx: std::sync::mpsc::Receiver<(String, Vec<u8>)>,
    thumb_tx: std::sync::mpsc::Sender<(String, Vec<u8>)>,
}

impl Default for OfficialModUi {
    fn default() -> Self {
        let (thumb_tx, thumb_rx) = std::sync::mpsc::channel();
        Self {
            open: false,
            tab: ModTab::Form,
            src_id: String::new(),
            selected_target_id: String::new(),
            search: String::new(),
            page: 0,
            status: String::new(),
            catalog_rx: None,
            catalog_ready: false,
            catalog_error: None,
            pet_catalog: BTreeMap::new(),
            skin_catalog: BTreeMap::new(),
            poster_catalog: BTreeMap::new(),
            poster_versions: BTreeMap::new(),
            thumbs: HashMap::new(),
            thumb_order: VecDeque::with_capacity(MAX_MOD_THUMB_CACHE),
            thumb_pending: HashSet::new(),
            thumb_rx,
            thumb_tx,
        }
    }
}

impl OfficialModUi {
    fn ensure_catalog(&mut self, ctx: &egui::Context) {
        if self.catalog_ready || self.catalog_error.is_some() {
            return;
        }
        if let Some(rx) = &self.catalog_rx {
            match rx.try_recv() {
                Ok(Ok((cat, stale))) => {
                    self.pet_catalog = cat.forms;
                    self.skin_catalog = cat.skins;
                    self.poster_catalog = cat.posters;
                    aola_h5_pet::set_poster_versions(cat.poster_versions.clone());
                    self.poster_versions = cat.poster_versions;
                    self.catalog_ready = true;
                    self.catalog_rx = None;
                    if stale {
                        self.catalog_error = Some("已加载本地缓存的官方目录，暂时无法联网刷新。".into());
                    }
                }
                Ok(Err(e)) => {
                    self.catalog_error = Some(format!("加载官方目录失败：{e:#}"));
                    self.catalog_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.catalog_error = Some("目录加载线程已退出".into());
                    self.catalog_rx = None;
                }
            }
            return;
        }

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let repaint = ctx.clone();
        if std::thread::Builder::new()
            .name("xingqi-android-catalog".into())
            .spawn(move || {
                let _ = tx.send(catalog::load());
                repaint.request_repaint();
            })
            .is_ok()
        {
            self.catalog_rx = Some(rx);
        }
    }

    pub fn clear_thumbs(&mut self) {
        self.thumbs.clear();
        self.thumb_order.clear();
        self.thumb_pending.clear();
    }

    fn poll_thumbs(&mut self, ctx: &egui::Context) {
        while let Ok((key, bytes)) = self.thumb_rx.try_recv() {
            if let Ok(img) = image::load_from_memory(&bytes) {
                let rgba = img.to_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                let tex = ctx.load_texture(key.clone(), color, egui::TextureOptions::LINEAR);
                if !self.thumbs.contains_key(&key) {
                    while self.thumb_order.len() >= MAX_MOD_THUMB_CACHE {
                        if let Some(evicted) = self.thumb_order.pop_front() {
                            self.thumbs.remove(&evicted);
                            self.thumb_pending.remove(&evicted);
                        }
                    }
                    self.thumb_order.push_back(key.clone());
                }
                self.thumbs.insert(key, tex);
            }
        }
    }

    fn request_thumb(&mut self, ctx: &egui::Context, key: String, url: String) {
        if self.thumbs.contains_key(&key) || !self.thumb_pending.insert(key.clone()) {
            return;
        }
        let tx = self.thumb_tx.clone();
        let repaint = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("xingqi-thumb".into())
            .spawn(move || {
                if let Ok(bytes) = catalog::fetch_url(&url, 2 * 1024 * 1024) {
                    let _ = tx.send((key, bytes));
                    repaint.request_repaint();
                }
            });
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        self.ensure_catalog(ctx);
        self.poll_thumbs(ctx);

        let mut keep_open = self.open;
        let screen = ctx.content_rect();
        let mut close_clicked = false;
        egui::Window::new("官方形象改模（仅本地官方资源）")
            .open(&mut keep_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .fixed_size([
                (screen.width() * 0.86).clamp(300.0, 600.0),
                (screen.height() * 0.86).clamp(240.0, 420.0),
            ])
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong("源亚比编号：");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.src_id)
                            .desired_width(90.0)
                            .hint_text("如 6000"),
                    );
                    if ui.button("✕ 关闭").clicked() {
                        close_clicked = true;
                    }
                    if let Some(err) = &self.catalog_error {
                        ui.colored_label(egui::Color32::YELLOW, err);
                    } else if !self.catalog_ready {
                        ui.weak("正在读取官方目录…");
                    }
                });

                ui.add_space(4.0);
                let active_count =
                    aola_h5_pet::list_pet_mods().len() + aola_h5_pet::list_poster_mods().len();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(
                            self.tab == ModTab::Form,
                            format!("形态 ({})", self.pet_catalog.len()),
                        )
                        .clicked()
                    {
                        self.tab = ModTab::Form;
                        self.page = 0;
                    }
                    if ui
                        .selectable_label(
                            self.tab == ModTab::Skin,
                            format!("皮肤 ({})", self.skin_catalog.len()),
                        )
                        .clicked()
                    {
                        self.tab = ModTab::Skin;
                        self.page = 0;
                    }
                    if ui
                        .selectable_label(
                            self.tab == ModTab::OfficialPoster,
                            format!("官方海报 ({})", self.poster_catalog.len()),
                        )
                        .clicked()
                    {
                        self.tab = ModTab::OfficialPoster;
                        self.page = 0;
                    }
                    if ui
                        .selectable_label(
                            self.tab == ModTab::ActiveRules,
                            format!("已生效 ({active_count})"),
                        )
                        .clicked()
                    {
                        self.tab = ModTab::ActiveRules;
                    }
                });
                ui.separator();

                match self.tab {
                    ModTab::Form => self.show_catalog_list(ui, false, false),
                    ModTab::Skin => self.show_catalog_list(ui, true, false),
                    ModTab::OfficialPoster => self.show_catalog_list(ui, false, true),
                    ModTab::ActiveRules => self.show_active_rules(ui),
                }

                if !self.status.is_empty() {
                    ui.separator();
                    ui.colored_label(egui::Color32::from_rgb(122, 224, 166), &self.status);
                }
            });
        self.open = keep_open && !close_clicked;
    }

    fn show_catalog_list(&mut self, ui: &mut egui::Ui, is_skin: bool, is_poster: bool) {
        ui.horizontal(|ui| {
            ui.label("搜索：");
            if ui
                .add(
                    egui::TextEdit::singleline(&mut self.search)
                        .desired_width(180.0)
                        .hint_text("输入名称或编号"),
                )
                .changed()
            {
                self.page = 0;
            }
            if !self.selected_target_id.is_empty() {
                ui.separator();
                ui.label(format!("已选目标：{}", self.selected_target_id));
                if ui.button("应用替换").clicked() {
                    let src = self.src_id.trim().to_string();
                    if src.is_empty() || !src.bytes().all(|b| b.is_ascii_digit()) {
                        self.status = "请先输入有效的数字源亚比编号".into();
                    } else if is_poster {
                        aola_h5_pet::set_poster_mod(
                            src.clone(),
                            PosterMod::Official(self.selected_target_id.clone()),
                        );
                        self.status = format!(
                            "已将 {src} 的官方海报替换为 #{}（切宠/重进背包生效）",
                            self.selected_target_id
                        );
                    } else {
                        aola_h5_pet::set_pet_mod(src.clone(), self.selected_target_id.clone());
                        self.status = format!(
                            "已将 {src} 的官方外观替换为 #{}（切宠/进战斗生效）",
                            self.selected_target_id
                        );
                    }
                }
            }
        });

        let query = self.search.trim().to_lowercase();
        let source_map = if is_poster {
            &self.poster_catalog
        } else if is_skin {
            &self.skin_catalog
        } else {
            &self.pet_catalog
        };

        let items: Vec<(String, String)> = source_map
            .iter()
            .filter(|(id, name)| {
                query.is_empty()
                    || id.to_lowercase().contains(&query)
                    || name.to_lowercase().contains(&query)
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        const PER_PAGE: usize = 18;
        let total_pages = items.len().div_ceil(PER_PAGE).max(1);
        if self.page >= total_pages {
            self.page = total_pages - 1;
        }
        let start = self.page * PER_PAGE;
        let end = (start + PER_PAGE).min(items.len());

        let mut preview_requests: Vec<(String, String)> = Vec::new();
        egui::ScrollArea::vertical().max_height(250.0).show(ui, |ui| {
            for (id, name) in &items[start..end] {
                let selected = self.selected_target_id == *id;
                let key = if is_poster {
                    format!("poster:{id}")
                } else {
                    format!("pet:{id}")
                };
                if !self.thumbs.contains_key(&key) {
                    if is_poster {
                        if let Some(ver) = self.poster_versions.get(id)
                            && let Some(url) = catalog::poster_url(id, ver)
                        {
                            preview_requests.push((key.clone(), url));
                        }
                    } else {
                        preview_requests.push((
                            key.clone(),
                            format!("https://aola.100bt.com/h5/pet/pethead/pethead{id}.png"),
                        ));
                    }
                }
                ui.horizontal(|ui| {
                    if let Some(tex) = self.thumbs.get(&key) {
                        let sz = if is_poster { [56.0, 32.0] } else { [32.0, 32.0] };
                        ui.image((tex.id(), egui::vec2(sz[0], sz[1])));
                    }
                    if ui
                        .selectable_label(selected, format!("#{id}  {name}"))
                        .clicked()
                    {
                        self.selected_target_id = id.clone();
                    }
                });
            }
        });
        for (k, u) in preview_requests {
            self.request_thumb(ui.ctx(), k, u);
        }

        ui.horizontal(|ui| {
            if ui.add_enabled(self.page > 0, egui::Button::new("上一页")).clicked() {
                self.page -= 1;
            }
            ui.label(format!("第 {}/{} 页（共 {} 项）", self.page + 1, total_pages, items.len()));
            if ui
                .add_enabled(self.page + 1 < total_pages, egui::Button::new("下一页"))
                .clicked()
            {
                self.page += 1;
            }
        });
    }

    fn show_active_rules(&mut self, ui: &mut egui::Ui) {
        let pet_mods = aola_h5_pet::list_pet_mods();
        let poster_mods = aola_h5_pet::list_poster_mods();

        if ui.button("清空全部官方改模规则").clicked() {
            for (src, _) in &pet_mods {
                aola_h5_pet::remove_pet_mod(src);
            }
            for (src, _) in &poster_mods {
                aola_h5_pet::remove_poster_mod(src);
            }
            self.status = "已清空全部官方改模规则".into();
        }
        ui.separator();

        egui::ScrollArea::vertical().max_height(270.0).show(ui, |ui| {
            if pet_mods.is_empty() && poster_mods.is_empty() {
                ui.weak("当前暂无已生效的官方改模规则。");
                return;
            }
            for (src, dst) in pet_mods {
                ui.horizontal(|ui| {
                    ui.label(format!("外观：#{src} → #{dst}"));
                    if ui.button("撤销").clicked() {
                        aola_h5_pet::remove_pet_mod(&src);
                        self.status = format!("已撤销 #{src} 的外观替换");
                    }
                });
            }
            for (src, dst) in poster_mods {
                let PosterMod::Official(target_id) = dst;
                ui.horizontal(|ui| {
                    ui.label(format!("官方海报：#{src} → #{target_id}"));
                    if ui.button("撤销").clicked() {
                        aola_h5_pet::remove_poster_mod(&src);
                        self.status = format!("已撤销 #{src} 的海报替换");
                    }
                });
            }
        });
    }
}
