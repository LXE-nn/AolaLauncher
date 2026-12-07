#[path = "aola_catalog.rs"]
mod catalog;

use ruffle_core::aola_h5_pet::{self, PosterMod};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModTab {
    Form,
    Skin,
    OfficialPoster,
    CustomPoster,
    ActiveRules,
}

struct ModUiState {
    tab: ModTab,
    src_id: String,
    selected_target_id: String,
    custom_poster_path: String,
    search: String,
    page: usize,
    status: String,
    catalog_request: Option<std::sync::mpsc::Receiver<anyhow::Result<(catalog::Catalog, bool)>>>,
    catalog_ready: bool,
    catalog_error: Option<String>,
    poster_versions: BTreeMap<String, String>,
    pet_catalog: BTreeMap<String, String>,
    skin_catalog: BTreeMap<String, String>,
    poster_catalog: BTreeMap<String, String>,
}

impl Default for ModUiState {
    fn default() -> Self {
        Self {
            tab: ModTab::Form,
            src_id: String::new(),
            selected_target_id: String::new(),
            custom_poster_path: String::new(),
            search: String::new(),
            page: 0,
            status: String::new(),
            catalog_request: None,
            catalog_ready: false,
            catalog_error: None,
            poster_versions: BTreeMap::new(),
            pet_catalog: BTreeMap::new(),
            skin_catalog: BTreeMap::new(),
            poster_catalog: BTreeMap::new(),
        }
    }
}

thread_local! {
    static OPEN: Cell<bool> = const { Cell::new(false) };
    static UI_STATE: RefCell<ModUiState> = RefCell::new(ModUiState::default());
    static THUMB_CACHE: RefCell<HashMap<String, egui::TextureHandle>> = RefCell::new(HashMap::new());
    static THUMB_FETCHED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    static LOCAL_PREVIEW: RefCell<Option<(String, egui::TextureHandle)>> = const { RefCell::new(None) };
}

pub fn toggle() {
    OPEN.set(!OPEN.get());
}

pub fn set_open(open: bool) {
    OPEN.set(open);
}

fn ensure_catalog_loaded(ctx: &egui::Context, st: &mut ModUiState) {
    if st.catalog_ready || st.catalog_error.is_some() {
        return;
    }
    if let Some(receiver) = &st.catalog_request {
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err(anyhow::anyhow!("目录加载线程已退出"))
            }
        };
        st.catalog_request = None;
        match result {
            Ok((catalog, stale)) => {
                st.pet_catalog = catalog.forms;
                st.skin_catalog = catalog.skins;
                st.poster_catalog = catalog.posters;
                aola_h5_pet::set_poster_versions(catalog.poster_versions.clone());
                st.poster_versions = catalog.poster_versions;
                st.catalog_ready = true;
                if stale {
                    st.catalog_error = Some("已显示上次保存的目录，暂时无法更新。".into());
                }
            }
            Err(error) => st.catalog_error = Some(format!("目录加载失败，{error:#}")),
        }
        return;
    }

    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let repaint = ctx.clone();
    match std::thread::Builder::new().name("xingqi-mod-catalog".into()).spawn(move || {
        let _ = sender.send(catalog::load());
        repaint.request_repaint();
    }) {
        Ok(_) => st.catalog_request = Some(receiver),
        Err(error) => st.catalog_error = Some(format!("无法启动目录加载，{error}")),
    }
}

fn load_pet_thumb(ctx: &egui::Context, id: &str) -> Option<egui::TextureHandle> {
    let key = format!("pet:{id}");
    if let Some(tex) = THUMB_CACHE.with_borrow(|c| c.get(&key).cloned()) {
        return Some(tex);
    }
    let disk_keys = [
        format!("pet_face_{id}.png"),
        format!("pet_fight_{id}.png"),
        format!("pet_newlarge_{id}.png"),
    ];
    for dk in disk_keys {
        if let Some(bytes) = aola_h5_pet::disk_cache_get(&dk)
            && let Ok(img) = image::load_from_memory(&bytes)
        {
            let rgba = img
                .resize_exact(112, 112, image::imageops::FilterType::Triangle)
                .to_rgba8();
            let color_img = egui::ColorImage::from_rgba_unmultiplied([112, 112], rgba.as_raw());
            let tex = ctx.load_texture(format!("mod-thumb-{id}"), color_img, egui::TextureOptions::LINEAR);
            THUMB_CACHE.with_borrow_mut(|c| {
                if c.len() > 240 {
                    c.clear();
                }
                c.insert(key.clone(), tex.clone());
            });
            return Some(tex);
        }
    }
    if THUMB_FETCHED.with_borrow_mut(|s| s.insert(key)) {
        let id_owned = id.to_string();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("xingqi-mod-thumb".to_string())
            .spawn(move || {
                let urls = [
                    format!("https://aola.100bt.com/h5/peticon/newlarge/type1/peticon{id_owned}.png"),
                    format!("https://aola.100bt.com/h5/peticon/newlarge/type0/peticon{id_owned}.png"),
                    format!("https://aola.100bt.com/h5/peticon/fight/peticon{id_owned}.png"),
                    format!("https://aola.100bt.com/h5/peticon/peticon{id_owned}.png"),
                ];
                for url in urls {
                    let mut cmd = std::process::Command::new("curl.exe");
                    cmd.args(["-fsSL", "--max-time", "4", &url]);
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        cmd.creation_flags(0x0800_0000);
                    }
                    if let Ok(out) = cmd.output()
                        && out.status.success()
                        && out.stdout.starts_with(b"\x89PNG\r\n\x1a\n")
                    {
                        aola_h5_pet::disk_cache_put(&format!("pet_face_{id_owned}.png"), &out.stdout);
                        repaint.request_repaint();
                        break;
                    }
                }
            })
            .ok();
    }
    None
}

fn load_poster_thumb(ctx: &egui::Context, bg_id: &str, version: Option<&str>) -> Option<egui::TextureHandle> {
    let key = format!("bg:{bg_id}:{}", version.unwrap_or_default());
    if let Some(tex) = THUMB_CACHE.with_borrow(|c| c.get(&key).cloned()) {
        return Some(tex);
    }
    let dk = format!("skin_bg_{bg_id}.png");
    let url = version.and_then(|v| catalog::poster_url(bg_id, v));
    if let Some(bytes) = aola_h5_pet::disk_cache_get(&dk)
        && let Ok(img) = image::load_from_memory(&bytes)
    {
        let rgba = img
            .resize_exact(260, 148, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let color_img = egui::ColorImage::from_rgba_unmultiplied([260, 148], rgba.as_raw());
        let tex = ctx.load_texture(format!("mod-bg-{bg_id}"), color_img, egui::TextureOptions::LINEAR);
        THUMB_CACHE.with_borrow_mut(|c| {
            if c.len() > 240 {
                c.clear();
            }
            c.insert(key, tex.clone());
        });
        return Some(tex);
    }
    if THUMB_FETCHED.with_borrow_mut(|s| s.insert(key)) {
        let id_owned = bg_id.to_string();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("xingqi-mod-poster".to_string())
            .spawn(move || {
                let fallback = aola_h5_pet::h5_skin_bg_url(&id_owned);
                for url in url.into_iter().chain(std::iter::once(fallback)) {
                    let mut cmd = std::process::Command::new("curl.exe");
                    cmd.args(["-fsSL", "--max-time", "8", "--max-filesize", "16777216", &url]);
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        cmd.creation_flags(0x0800_0000);
                    }
                    if let Ok(out) = cmd.output()
                        && out.status.success()
                        && out.stdout.starts_with(b"\x89PNG\r\n\x1a\n")
                    {
                        aola_h5_pet::disk_cache_put(&format!("skin_bg_{id_owned}.png"), &out.stdout);
                        break;
                    }
                }
                repaint.request_repaint();
            })
            .ok();
    }
    None
}

fn load_local_preview(ctx: &egui::Context, path: &str) -> Option<egui::TextureHandle> {
    if let Some((p, tex)) = LOCAL_PREVIEW.with_borrow(|c| c.clone())
        && p == path
    {
        return Some(tex);
    }
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let rgba = img
        .resize_exact(360, 210, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let color_img = egui::ColorImage::from_rgba_unmultiplied([360, 210], rgba.as_raw());
    let tex = ctx.load_texture(format!("mod-local-{path}"), color_img, egui::TextureOptions::LINEAR);
    LOCAL_PREVIEW.with_borrow_mut(|c| *c = Some((path.to_string(), tex.clone())));
    Some(tex)
}

fn dark_glass_visuals() -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    v.override_text_color = Some(egui::Color32::from_rgb(236, 243, 255));
    v.window_fill = egui::Color32::from_rgba_unmultiplied(15, 22, 38, 238);
    v.panel_fill = egui::Color32::TRANSPARENT;
    v.extreme_bg_color = egui::Color32::from_rgba_unmultiplied(10, 15, 28, 230);
    v.faint_bg_color = egui::Color32::from_rgba_unmultiplied(28, 40, 66, 175);
    v.selection.bg_fill = egui::Color32::from_rgb(54, 122, 224);
    v.selection.stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(148, 206, 255));
    v.widgets.inactive.bg_fill = egui::Color32::from_rgba_unmultiplied(30, 42, 68, 210);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(228, 238, 255));
    v.widgets.hovered.bg_fill = egui::Color32::from_rgba_unmultiplied(46, 66, 104, 235);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    v.widgets.active.bg_fill = egui::Color32::from_rgb(58, 124, 220);
    v.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    v
}

pub fn show(ctx: &egui::Context) {
    if !OPEN.get() {
        return;
    }

    let glass_window = egui::Frame::new()
        .fill(egui::Color32::from_rgba_unmultiplied(14, 20, 36, 236))
        .stroke(egui::Stroke::new(
            1.2,
            egui::Color32::from_rgba_unmultiplied(135, 198, 255, 110),
        ))
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(egui::Margin::same(14));

    let mut close_clicked = false;
    egui::Window::new("xingqi_appearance_mod_window")
        .title_bar(false)
        .frame(glass_window)
        .default_pos(egui::pos2(90.0, 56.0))
        .default_size(egui::vec2(860.0, 560.0))
        .min_size(egui::vec2(560.0, 400.0))
        .resizable(true)
        .movable(true)
        .show(ctx, |ui| {
            ui.style_mut().visuals = dark_glass_visuals();

            // Custom dark-glass header bar
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("✦ 星启 · 形象改模")
                        .strong()
                        .size(16.0)
                        .color(egui::Color32::from_rgb(142, 204, 255)),
                );
                ui.weak("（拖动空白处移动 · 拖动四边自由缩放）");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(" ✕ ").color(egui::Color32::WHITE),
                            )
                            .fill(egui::Color32::from_rgba_unmultiplied(190, 58, 62, 210))
                            .corner_radius(egui::CornerRadius::same(6)),
                        )
                        .clicked()
                    {
                        close_clicked = true;
                    }
                });
            });
            ui.add_space(4.0);
            ui.separator();

            UI_STATE.with_borrow_mut(|st| {
                ensure_catalog_loaded(ui.ctx(), st);
                if let Some(error) = st.catalog_error.clone() {
                    ui.horizontal(|ui| {
                        ui.label(error);
                        if ui.button("重试").clicked() {
                            st.catalog_error = None;
                            st.catalog_ready = false;
                            ui.ctx().request_repaint();
                        }
                    });
                } else if st.catalog_request.is_some() {
                    ui.weak("正在读取官方目录…");
                }

                ui.horizontal_wrapped(|ui| {
                    ui.strong("源编号：");
                    ui.add(
                        egui::TextEdit::singleline(&mut st.src_id)
                            .desired_width(92.0)
                            .hint_text("如 6000"),
                    );
                    ui.separator();
                    let active_count =
                        aola_h5_pet::list_pet_mods().len() + aola_h5_pet::list_poster_mods().len();
                    let form_cnt = st.pet_catalog.len();
                    let skin_cnt = st.skin_catalog.len();
                    let poster_cnt = st.poster_catalog.len();
                    if ui
                        .selectable_label(st.tab == ModTab::Form, format!("形态 ({form_cnt})"))
                        .clicked()
                    {
                        st.tab = ModTab::Form;
                        st.page = 0;
                    }
                    if ui
                        .selectable_label(st.tab == ModTab::Skin, format!("皮肤 ({skin_cnt})"))
                        .clicked()
                    {
                        st.tab = ModTab::Skin;
                        st.page = 0;
                    }
                    if ui
                        .selectable_label(
                            st.tab == ModTab::OfficialPoster,
                            format!("官方海报 ({poster_cnt})"),
                        )
                        .clicked()
                    {
                        st.tab = ModTab::OfficialPoster;
                        st.page = 0;
                    }
                    if ui
                        .selectable_label(st.tab == ModTab::CustomPoster, "自定义海报")
                        .clicked()
                    {
                        st.tab = ModTab::CustomPoster;
                    }
                    if ui
                        .selectable_label(
                            st.tab == ModTab::ActiveRules,
                            format!("已生效规则 ({active_count})"),
                        )
                        .clicked()
                    {
                        st.tab = ModTab::ActiveRules;
                    }
                });
                ui.add_space(4.0);
                ui.separator();

                match st.tab {
                    ModTab::Form => show_catalog_grid(ui, st, false),
                    ModTab::Skin => show_catalog_grid(ui, st, true),
                    ModTab::OfficialPoster => show_official_poster_tab(ui, st),
                    ModTab::CustomPoster => show_custom_poster_tab(ui, st),
                    ModTab::ActiveRules => show_rules_tab(ui, st),
                }

                if !st.status.is_empty() {
                    ui.add_space(4.0);
                    ui.colored_label(egui::Color32::from_rgb(122, 224, 166), &st.status);
                }
            });
        });

    if close_clicked {
        OPEN.set(false);
    }
}

fn show_catalog_grid(ui: &mut egui::Ui, st: &mut ModUiState, is_skin: bool) {
    let q = st.search.trim().to_ascii_lowercase();
    let source_map = if is_skin {
        &st.skin_catalog
    } else {
        &st.pet_catalog
    };
    let mut items: Vec<(String, String)> = source_map
        .iter()
        .filter(|(id, name)| {
            q.is_empty() || id.contains(&q) || name.to_ascii_lowercase().contains(&q)
        })
        .map(|(id, name)| (id.clone(), name.clone()))
        .collect();
    items.sort_by(|a, b| {
        b.0.parse::<u64>()
            .unwrap_or(0)
            .cmp(&a.0.parse::<u64>().unwrap_or(0))
    });

    // Responsive grid columns & rows based on current window size
    let avail_w = ui.available_width();
    let avail_h = (ui.available_height() - 62.0).max(180.0);
    let cols = ((avail_w + 10.0) / 158.0).floor().clamp(3.0, 10.0) as usize;
    let rows = ((avail_h + 10.0) / 156.0).floor().clamp(2.0, 5.0) as usize;
    let per_page = (cols * rows).max(6);
    let total_pages = items.len().div_ceil(per_page).max(1);
    if st.page >= total_pages {
        st.page = total_pages - 1;
    }
    let slice_start = st.page * per_page;
    let page_items = &items[slice_start..(slice_start + per_page).min(items.len())];
    let card_w = ((avail_w - (cols as f32 - 1.0) * 10.0) / cols as f32 - 16.0).max(120.0);

    egui::ScrollArea::vertical()
        .max_height(avail_h)
        .show(ui, |ui| {
            if page_items.is_empty() {
                ui.add_space(24.0);
                ui.weak("暂无匹配项，可尝试其他名称或编号。");
            } else {
                egui::Grid::new(if is_skin {
                    "xingqi-skin-grid"
                } else {
                    "xingqi-form-grid"
                })
                .spacing(egui::vec2(10.0, 10.0))
                .show(ui, |ui| {
                    for (idx, (id, name)) in page_items.iter().enumerate() {
                        let selected = st.selected_target_id == *id;
                        let border = if selected {
                            egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 206, 74))
                        } else {
                            egui::Stroke::new(
                                1.0,
                                egui::Color32::from_rgba_unmultiplied(180, 212, 255, 48),
                            )
                        };
                        let fill = if selected {
                            egui::Color32::from_rgba_unmultiplied(48, 76, 128, 225)
                        } else {
                            egui::Color32::from_rgba_unmultiplied(24, 34, 58, 195)
                        };
                        let resp = egui::Frame::new()
                            .fill(fill)
                            .stroke(border)
                            .corner_radius(egui::CornerRadius::same(10))
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| {
                                ui.set_width(card_w);
                                ui.set_height(138.0);
                                ui.vertical_centered(|ui| {
                                    if let Some(tex) = load_pet_thumb(ui.ctx(), id) {
                                        ui.add(
                                            egui::Image::new(&tex)
                                                .fit_to_exact_size(egui::vec2(92.0, 92.0))
                                                .corner_radius(8.0),
                                        );
                                    } else {
                                        ui.add_space(34.0);
                                        ui.label(
                                            egui::RichText::new(format!("#{id}"))
                                                .color(egui::Color32::from_rgb(150, 178, 215)),
                                        );
                                        ui.add_space(36.0);
                                    }
                                    ui.add_space(4.0);
                                    let label = if name.is_empty() {
                                        format!("亚比 #{id}")
                                    } else {
                                        name.clone()
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(label)
                                                .strong()
                                                .size(12.5)
                                                .color(egui::Color32::from_rgb(240, 246, 255)),
                                        )
                                        .truncate(),
                                    );
                                    ui.label(
                                        egui::RichText::new(format!("ID {id}"))
                                            .size(11.0)
                                            .color(egui::Color32::from_rgb(160, 186, 222)),
                                    );
                                });
                            })
                            .response
                            .interact(egui::Sense::click());
                        if resp.clicked() {
                            st.selected_target_id = id.clone();
                        }
                        if idx % cols == cols - 1 {
                            ui.end_row();
                        }
                    }
                });
            }
        });

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        if ui.button("◀").clicked() && st.page > 0 {
            st.page -= 1;
        }
        ui.label(format!("{} / {}", st.page + 1, total_pages));
        if ui.button("▶").clicked() && st.page + 1 < total_pages {
            st.page += 1;
        }
        ui.separator();
        ui.label("搜索：");
        if ui
            .add(
                egui::TextEdit::singleline(&mut st.search)
                    .desired_width(140.0)
                    .hint_text("名字或编号"),
            )
            .changed()
        {
            st.page = 0;
        }
        ui.label("目标编号：");
        ui.add(
            egui::TextEdit::singleline(&mut st.selected_target_id)
                .desired_width(76.0)
                .hint_text("如 6044"),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let apply_btn = egui::Button::new(
                egui::RichText::new("确定应用")
                    .strong()
                    .color(egui::Color32::from_rgb(24, 20, 12)),
            )
            .fill(egui::Color32::from_rgb(245, 198, 66))
            .corner_radius(egui::CornerRadius::same(8));
            if ui.add(apply_btn).clicked() {
                let src = st.src_id.trim().to_string();
                let dst = st.selected_target_id.trim().to_string();
                if src.is_empty() || dst.is_empty() {
                    st.status = "请先填写源编号并选择目标形态/皮肤编号".to_string();
                } else {
                    aola_h5_pet::set_pet_mod(src.clone(), dst.clone());
                    ruffle_frontend_utils::backends::navigator::preload_pet_mod(&src);
                    st.status = format!("已保存：{src} → {dst}。重新打开背包或进战查看。");
                }
            }
            if ui.button("恢复原样").clicked() {
                let src = st.src_id.trim().to_string();
                if !src.is_empty() {
                    aola_h5_pet::remove_pet_mod(&src);
                    st.status = format!("已恢复 {src} 的原始形态");
                }
            }
        });
    });
}

fn show_official_poster_tab(ui: &mut egui::Ui, st: &mut ModUiState) {
    let q = st.search.trim().to_ascii_lowercase();
    let mut posters: Vec<(String, String)> = st
        .poster_catalog
        .iter()
        .filter(|(id, name)| {
            q.is_empty() || id.contains(&q) || name.to_ascii_lowercase().contains(&q)
        })
        .map(|(id, name)| (id.clone(), name.clone()))
        .collect();
    posters.sort_by(|a, b| {
        b.0.parse::<u64>()
            .unwrap_or(0)
            .cmp(&a.0.parse::<u64>().unwrap_or(0))
    });

    let avail_w = ui.available_width();
    let avail_h = (ui.available_height() - 62.0).max(180.0);
    let cols = ((avail_w + 12.0) / 280.0).floor().clamp(2.0, 5.0) as usize;
    let per_page = cols * 2;
    let total_pages = posters.len().div_ceil(per_page).max(1);
    if st.page >= total_pages {
        st.page = total_pages - 1;
    }
    let slice_start = st.page * per_page;
    let page_items = &posters[slice_start..(slice_start + per_page).min(posters.len())];
    let card_w = ((avail_w - (cols as f32 - 1.0) * 12.0) / cols as f32 - 16.0).max(220.0);

    egui::ScrollArea::vertical()
        .max_height(avail_h)
        .show(ui, |ui| {
            if page_items.is_empty() {
                ui.add_space(20.0);
                ui.weak("暂无官方海报列表，可直接在下方输入目标海报编号应用。");
            } else {
                egui::Grid::new("xingqi-poster-grid")
                    .spacing(egui::vec2(12.0, 12.0))
                    .show(ui, |ui| {
                        for (idx, (bg_id, name)) in page_items.iter().enumerate() {
                            let selected = st.selected_target_id == *bg_id;
                            let border = if selected {
                                egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 206, 74))
                            } else {
                                egui::Stroke::new(
                                    1.0,
                                    egui::Color32::from_rgba_unmultiplied(180, 212, 255, 48),
                                )
                            };
                            let resp = egui::Frame::new()
                                .fill(egui::Color32::from_rgba_unmultiplied(24, 34, 58, 200))
                                .stroke(border)
                                .corner_radius(egui::CornerRadius::same(10))
                                .inner_margin(egui::Margin::same(8))
                                .show(ui, |ui| {
                                    ui.set_width(card_w);
                                    ui.vertical_centered(|ui| {
                                        if let Some(tex) = load_poster_thumb(ui.ctx(), bg_id, st.poster_versions.get(bg_id).map(String::as_str)) {
                                            ui.add(
                                                egui::Image::new(&tex)
                                                    .fit_to_exact_size(egui::vec2(card_w - 8.0, 134.0))
                                                    .corner_radius(8.0),
                                            );
                                        } else {
                                            ui.add_space(54.0);
                                            ui.weak(format!("海报 #{bg_id} · 预览未就绪"));
                                            ui.add_space(56.0);
                                        }
                                        ui.add_space(4.0);
                                        let title = if name.is_empty() {
                                            format!("官方海报 #{bg_id}")
                                        } else {
                                            format!("{name} (#{bg_id})")
                                        };
                                        ui.add(egui::Label::new(egui::RichText::new(title).strong()).truncate());
                                    });
                                })
                                .response
                                .interact(egui::Sense::click());
                            if resp.clicked() {
                                st.selected_target_id = bg_id.clone();
                            }
                            if idx % cols == cols - 1 {
                                ui.end_row();
                            }
                        }
                    });
            }
        });

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        if ui.button("◀").clicked() && st.page > 0 {
            st.page -= 1;
        }
        ui.label(format!("{} / {}", st.page + 1, total_pages));
        if ui.button("▶").clicked() && st.page + 1 < total_pages {
            st.page += 1;
        }
        ui.separator();
        ui.label("搜索：");
        if ui
            .add(
                egui::TextEdit::singleline(&mut st.search)
                    .desired_width(120.0)
                    .hint_text("名字或编号"),
            )
            .changed()
        {
            st.page = 0;
        }
        ui.label("目标海报编号：");
        ui.add(
            egui::TextEdit::singleline(&mut st.selected_target_id)
                .desired_width(84.0)
                .hint_text("如 1048"),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let apply_btn = egui::Button::new(
                egui::RichText::new("应用官方海报")
                    .strong()
                    .color(egui::Color32::from_rgb(24, 20, 12)),
            )
            .fill(egui::Color32::from_rgb(245, 198, 66))
            .corner_radius(egui::CornerRadius::same(8));
            if ui.add(apply_btn).clicked() {
                let src = st.src_id.trim().to_string();
                let dst = st.selected_target_id.trim().to_string();
                if src.is_empty() || dst.is_empty() {
                    st.status = "请先填写源海报编号与目标海报编号".to_string();
                } else if !src.bytes().all(|b| b.is_ascii_digit())
                    || !dst.bytes().all(|b| b.is_ascii_digit())
                {
                    st.status = "海报编号只能包含数字".to_string();
                } else if aola_h5_pet::disk_cache_get(&format!("skin_bg_{dst}.png")).is_none() {
                    let version = st.poster_versions.get(&dst).map(String::as_str);
                    load_poster_thumb(ui.ctx(), &dst, version);
                    st.status = format!("海报 #{dst} 的预览未就绪，加载成功后可应用。");
                } else {
                    aola_h5_pet::set_poster_mod(src.clone(), PosterMod::Official(dst.clone()));
                    st.status = format!("已生效：海报 {src} → 官方海报 #{dst}");
                }
            }
            if ui.button("恢复原海报").clicked() {
                let src = st.src_id.trim().to_string();
                if !src.is_empty() {
                    aola_h5_pet::remove_poster_mod(&src);
                    st.status = format!("已恢复海报 {src} 为原版");
                }
            }
        });
    });
}

fn show_custom_poster_tab(ui: &mut egui::Ui, st: &mut ModUiState) {
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if ui.button("🖼 选择本地图片 (PNG)").clicked()
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("PNG 图片", &["png"])
                .pick_file()
        {
            st.custom_poster_path = path.display().to_string();
        }
        if !st.custom_poster_path.is_empty() {
            ui.weak(&st.custom_poster_path);
        }
    });
    ui.add_space(10.0);
    if !st.custom_poster_path.is_empty()
        && let Some(tex) = load_local_preview(ui.ctx(), &st.custom_poster_path)
    {
        ui.add(
            egui::Image::new(&tex)
                .fit_to_exact_size(egui::vec2(440.0, 256.0))
                .corner_radius(10.0),
        );
    }
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        let apply_btn = egui::Button::new(
            egui::RichText::new("应用自定义海报")
                .strong()
                .color(egui::Color32::from_rgb(24, 20, 12)),
        )
        .fill(egui::Color32::from_rgb(245, 198, 66))
        .corner_radius(egui::CornerRadius::same(8));
        if ui.add(apply_btn).clicked() {
            let src = st.src_id.trim().to_string();
            let path = st.custom_poster_path.trim().to_string();
            if src.is_empty() || path.is_empty() {
                st.status = "请先填写源海报编号并选择本地 PNG 图片".to_string();
            } else {
                aola_h5_pet::set_poster_mod(src.clone(), PosterMod::LocalFile(path));
                st.status = format!("已为海报 #{src} 绑定本地自定义图片");
            }
        }
    });
}

fn show_rules_tab(ui: &mut egui::Ui, st: &mut ModUiState) {
    ui.horizontal_wrapped(|ui| {
        if ui.button("导出方案").clicked()
            && let Some(path) = rfd::FileDialog::new()
                .set_file_name("xingqi-mods.json")
                .add_filter("星启改模方案", &["json"])
                .save_file()
        {
            match std::fs::write(&path, aola_h5_pet::export_mods_json()) {
                Ok(()) => st.status = format!("已导出方案：{}", path.display()),
                Err(e) => st.status = format!("导出失败：{e}"),
            }
        }
        if ui.button("导入方案").clicked()
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("星启改模方案", &["json"])
                .pick_file()
        {
            match std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|raw| aola_h5_pet::import_mods_json(&raw))
            {
                Ok(n) => st.status = format!("已导入 {n} 条改模规则"),
                Err(e) => st.status = format!("导入失败：{e}"),
            }
        }
        if ui.button("全部恢复原样").clicked() {
            aola_h5_pet::clear_all_mods();
            st.status = "已清空全部改模规则".to_string();
        }
    });
    ui.add_space(8.0);

    let pet_mods = aola_h5_pet::list_pet_mods();
    let poster_mods = aola_h5_pet::list_poster_mods();
    if pet_mods.is_empty() && poster_mods.is_empty() {
        ui.weak("当前暂无已生效的改模规则。");
        return;
    }

    egui::ScrollArea::vertical()
        .max_height((ui.available_height() - 40.0).max(160.0))
        .show(ui, |ui| {
            for (src, dst) in pet_mods {
                ui.horizontal(|ui| {
                    ui.strong(format!("形态/皮肤：{src} → {dst}"));
                    if ui.button("恢复").clicked() {
                        aola_h5_pet::remove_pet_mod(&src);
                    }
                });
            }
            for (src, target) in poster_mods {
                ui.horizontal(|ui| {
                    let desc = match target {
                        PosterMod::Official(id) => format!("官方海报 #{id}"),
                        PosterMod::LocalFile(p) => format!("自定义图片 {p}"),
                    };
                    ui.strong(format!("海报：{src} → {desc}"));
                    if ui.button("恢复").clicked() {
                        aola_h5_pet::remove_poster_mod(&src);
                    }
                });
            }
        });
}
