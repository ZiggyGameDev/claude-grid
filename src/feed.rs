use crate::session::{Entry, Img, Session};
use crate::view::{self, ACCENT, DIM};
use egui::{Color32, CornerRadius, Frame, Margin, RichText, Sense, Ui, Vec2};

const ARTIFACT: Color32 = Color32::from_rgb(0x6c, 0xb6, 0xff);
const THUMB: Vec2 = Vec2::new(220.0, 140.0);
const PROMPT_THUMB: Vec2 = Vec2::new(72.0, 54.0);

pub enum FeedItem {
    Prompt { entry: usize, text: String, images: Vec<Img> },
    Image { entry: usize, img: Img, label: String },
    Artifact { entry: usize, title: String, url: String },
}

impl FeedItem {
    fn kind(&self) -> Filter {
        match self {
            FeedItem::Prompt { .. } => Filter::Prompts,
            FeedItem::Image { .. } => Filter::Images,
            FeedItem::Artifact { .. } => Filter::Artifacts,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Prompts,
    Images,
    Artifacts,
}

pub fn collect(session: &Session) -> Vec<FeedItem> {
    let mut out = Vec::new();
    let mut seen_urls: Vec<String> = Vec::new();
    let mut artifact = |entry: usize, title: String, url: String, out: &mut Vec<FeedItem>| {
        if seen_urls.contains(&url) {
            return;
        }
        seen_urls.push(url.clone());
        out.push(FeedItem::Artifact { entry, title, url });
    };
    for (entry, e) in session.entries.iter().enumerate() {
        match e {
            Entry::User { text, images } => out.push(FeedItem::Prompt { entry, text: text.clone(), images: images.clone() }),
            Entry::Text { text, files } => {
                for (path, img) in files {
                    let label = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    out.push(FeedItem::Image { entry, img: img.clone(), label });
                }
                for url in view::find_urls(text).into_iter().filter(|u| u.contains("claude.ai") && u.contains("artifact")) {
                    artifact(entry, "Artifact".into(), url, &mut out);
                }
            }
            Entry::Tool { name, input, result: Some(r), .. } => {
                for img in &r.images {
                    out.push(FeedItem::Image { entry, img: img.clone(), label: format!("{name}({})", view::tool_summary(name, input)) });
                }
                if name.to_lowercase().contains("artifact") && !r.is_error {
                    let title = input.get("title").and_then(|v| v.as_str()).unwrap_or("Artifact").to_string();
                    for url in view::find_urls(&r.text).into_iter().filter(|u| u.contains("claude.ai")) {
                        artifact(entry, title.clone(), url, &mut out);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

pub fn list_ui(ui: &mut Ui, items: &[FeedItem], max_height: f32) -> Option<usize> {
    let filter_id = ui.scope_id().with("feed_filter");
    let mut filter = ui.data(|d| d.get_temp::<u8>(filter_id)).map(from_u8).unwrap_or(Filter::All);
    ui.horizontal(|ui| {
        for (f, name) in [(Filter::All, "All"), (Filter::Prompts, "Prompts"), (Filter::Images, "Images"), (Filter::Artifacts, "Artifacts")] {
            let n = items.iter().filter(|i| f == Filter::All || i.kind() == f).count();
            if ui.selectable_label(filter == f, format!("{name} {n}")).clicked() {
                filter = f;
            }
        }
    });
    ui.data_mut(|d| d.insert_temp(filter_id, filter as u8));
    ui.separator();

    let mut jump = None;
    egui::ScrollArea::vertical().max_height(max_height).stick_to_bottom(true).auto_shrink([false, true]).show(ui, |ui| {
        for (k, item) in items.iter().enumerate().filter(|(_, i)| filter == Filter::All || i.kind() == filter) {
            ui.push_id(k, |ui| match item {
                FeedItem::Prompt { entry, text, images } => {
                    let resp = row(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            ui.add(egui::Label::new(RichText::new("❯").color(ACCENT)).selectable(false));
                            ui.vertical(|ui| {
                                if !text.is_empty() {
                                    let shown: String = text.lines().take(3).collect::<Vec<_>>().join("\n");
                                    ui.add(egui::Label::new(RichText::new(shown).color(Color32::from_gray(0xe0))).wrap().selectable(false));
                                }
                                if !images.is_empty() {
                                    ui.horizontal_wrapped(|ui| {
                                        for img in images {
                                            let r = ui.add(egui::Image::from_bytes(img.uri.clone(), img.bytes.clone()).max_size(PROMPT_THUMB).corner_radius(3).sense(Sense::click()));
                                            view::image_menu(&r, img);
                                            view::play_badge(ui, &r, img);
                                            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                                jump = Some(*entry);
                                            }
                                        }
                                    });
                                }
                            });
                        });
                    });
                    if resp.clicked() {
                        jump = Some(*entry);
                    }
                }
                FeedItem::Image { entry, img, label } => {
                    let resp = row(ui, |ui| {
                        ui.vertical(|ui| {
                            let r = ui.add(egui::Image::from_bytes(img.uri.clone(), img.bytes.clone()).fit_to_original_size(1.0).max_size(THUMB).corner_radius(4));
                            view::play_badge(ui, &r, img);
                            ui.add(egui::Label::new(RichText::new(label).small().color(DIM)).truncate().selectable(false));
                        });
                    });
                    view::image_menu(&resp, img);
                    if resp.clicked() {
                        jump = Some(*entry);
                    }
                }
                FeedItem::Artifact { entry, title, url } => {
                    let resp = row(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.add(egui::Label::new(RichText::new("◈").color(ARTIFACT)).selectable(false));
                            ui.add(egui::Label::new(RichText::new(title).strong()).selectable(false));
                            if ui.link(RichText::new("open ↗").small()).on_hover_text(url).clicked() {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                            }
                        });
                    });
                    if resp.clicked() {
                        jump = Some(*entry);
                    }
                }
            });
        }
    });
    jump
}

fn row(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> egui::Response {
    let id = ui.scope_id().with("row");
    // Sensed on last frame's rect before the contents, so links inside the row still win their clicks.
    let last = ui.data(|d| d.get_temp::<egui::Rect>(id)).unwrap_or(egui::Rect::NOTHING);
    let resp = ui.interact(last, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let fill = if resp.hovered() { Color32::from_gray(0x2c) } else { Color32::TRANSPARENT };
    let inner = Frame::new().fill(fill).inner_margin(Margin::symmetric(6, 4)).corner_radius(CornerRadius::same(4)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
    ui.data_mut(|d| d.insert_temp(id, inner.response.rect));
    resp
}

fn from_u8(v: u8) -> Filter {
    match v {
        1 => Filter::Prompts,
        2 => Filter::Images,
        3 => Filter::Artifacts,
        _ => Filter::All,
    }
}
