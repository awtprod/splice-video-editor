//! The bins, source monitor, program monitor and inspector panels.

use std::collections::BTreeSet;

use egui::{Align, Color32, Layout, RichText, Sense, Ui, vec2};
use splice_model::edit::Edge;
use splice_model::edit::ops::PlaceMode;
use splice_model::edit::project_ops::{ClipLook, takes_input, track_count};
use splice_model::schema::{ClipKind, Media, MediaKind, TrackKind};
use splice_model::{ClipId, MediaId, Time};

use crate::app::{Focus, SpliceApp};
use crate::commands::{Command, SoundTarget};
use crate::input_colour::Reading;
use crate::keymap::Action;
use crate::number::ByHand as _;
use crate::program::Drawn;
use crate::theme;

/// Columns the bin list sorts by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Name,
    Kind,
    Duration,
    Rate,
    Size,
    Codec,
}

/// The bins panel's state.
#[derive(Default)]
pub struct BinsView {
    /// The open bin (`None`: the top of the pool).
    pub current: Option<String>,
    pub filter: String,
    pub selected: BTreeSet<MediaId>,
    pub sort: SortBy,
    pub descending: bool,
    pub new_bin: String,
    pub renaming: Option<(MediaId, String)>,
    /// Scroll to this item.
    pub reveal: Option<MediaId>,
}

impl BinsView {
    /// The selected media items, in the pool's order.
    pub fn selected_media(&self, p: &splice_model::schema::Project) -> Vec<MediaId> {
        p.media.iter().filter(|m| self.selected.contains(&m.id)).map(|m| m.id.clone()).collect()
    }
}

/// The inspector's edit buffer for the selected clip.
#[derive(Default)]
pub struct InspectorState {
    /// The clip the buffer holds.
    pub clip: Option<ClipId>,
    /// That clip as the buffer was filled from it.
    from: Option<std::sync::Arc<splice_model::schema::Clip>>,
    pub name: String,
    pub opacity: f64,
    pub scale: f64,
    pub x: f64,
    pub y: f64,
    pub rotation: f64,
    pub speed: f64,
    /// A title's fields being edited.
    pub title: crate::title_ui::TitleBuffer,
}

fn duration_text(t: Time, rate: splice_model::FrameRate) -> String {
    splice_model::timecode::format(rate.frame_round(t), rate, rate.is_drop_frame_rate())
}

/// Fits an image of `aspect` into `avail`.
fn fit(avail: egui::Vec2, aspect: f32) -> egui::Vec2 {
    if avail.x / avail.y.max(1.0) > aspect { vec2(avail.y * aspect, avail.y) } else { vec2(avail.x, avail.x / aspect) }
}

/// Whether a media item is in bin `b` or in one inside it.
fn in_bin(m: &Media, b: &str) -> bool {
    m.bin.as_deref().and_then(|m| m.strip_prefix(b)).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl SpliceApp {
    fn visible_media(&self) -> Vec<std::sync::Arc<Media>> {
        let p = self.doc.project();
        let q = self.bins.filter.to_lowercase();
        let mut items: Vec<std::sync::Arc<Media>> = p
            .media
            .iter()
            .filter(|m| if q.is_empty() { m.bin == self.bins.current } else { m.name.to_lowercase().contains(&q) })
            .cloned()
            .collect();
        let probed = &self.probed;
        let key = |m: &Media| -> (String, f64) {
            let i = probed.get(&m.id);
            match self.bins.sort {
                SortBy::Name => (m.name.to_lowercase(), 0.0),
                SortBy::Kind => (m.kind.as_str().to_string(), 0.0),
                SortBy::Duration => (String::new(), m.duration.as_secs_f64()),
                SortBy::Rate => (String::new(), i.and_then(|i| i.fps()).or(m.fps).unwrap_or(0.0)),
                SortBy::Size => (String::new(), i.map_or(0.0, |i| f64::from(i.width) * f64::from(i.height))),
                SortBy::Codec => (i.map(|i| i.codec.clone()).unwrap_or_default(), 0.0),
            }
        };
        items.sort_by(|a, b| {
            let (ka, kb) = (key(a), key(b));
            ka.0.cmp(&kb.0).then(ka.1.total_cmp(&kb.1))
        });
        if self.bins.descending {
            items.reverse();
        }
        items
    }

    /// The thumbnail of an item in view: the one it had until one that reads it as it is read
    /// now has been made.
    fn thumbnail(&mut self, m: &std::sync::Arc<Media>) -> Option<egui::TextureHandle> {
        if splice_model::camera_raw::is_raw(m) {
            // (Where in the clip: as the probe looks at other films.)
            let at = splice_model::Time::from_secs_f64((m.duration.as_secs_f64() / 10.0).min(10.0));
            let (path, of) = self.raw_thumb_of(None, m)?;
            let reading = Reading::of(self.doc.project(), m);
            let made = self.strips.raw_thumb(&of, &path, &reading, at.unwrap_or_default(), None, false);
            if let Some(t) = made {
                self.thumbs.insert(m.id.clone(), t);
            }
            return self.thumbs.get(&m.id).cloned();
        }
        if let Some(info) = self.probed.get(&m.id)
            && let Some(picture) = &info.thumb
            && let Some(made) = self.strips.probed(&info.path, &Reading::of(self.doc.project(), m), picture)
        {
            self.thumbs.insert(m.id.clone(), made);
        }
        self.thumbs.get(&m.id).cloned()
    }

    /// The bins panel.
    pub fn bins_ui(&mut self, ui: &mut Ui) {
        self.media_files.set_repaint(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            if ui.button("Import…").on_hover_text("Import media files (Ctrl+I)").clicked() {
                self.pending.push(Command::Action(Action::Import));
            }
            if ui.button("Import folder…").clicked() {
                self.open_folder_dialog(crate::dialogs::Purpose::ImportFolder);
            }
            // Dragged onto a video track: a new adjustment clip there (clicked: at the playhead).
            let chip = ui
                .add(egui::Button::new("Adjustment clip"))
                .interact(Sense::click_and_drag())
                .on_hover_text("Drag onto a video track, or click, for a new adjustment clip (Ctrl+Alt+A): it grades every track beneath it");
            chip.dnd_set_drag_payload(crate::timeline::AdjustmentDrag);
            if chip.clicked() {
                self.pending.push(Command::Action(Action::NewAdjustmentClip));
            }
            if ui.button("Title").on_hover_text("A new title at the playhead (Ctrl+T)").clicked() {
                self.pending.push(Command::Action(Action::NewTitle));
            }
            ui.separator();
            let list = !self.prefs.bin_thumbnails;
            if ui.selectable_label(list, "List").clicked() {
                self.prefs.bin_thumbnails = false;
            }
            if ui.selectable_label(!list, "Thumbnails").clicked() {
                self.prefs.bin_thumbnails = true;
            }
        });
        ui.horizontal(|ui| {
            let l = ui.label("Search");
            ui.add(
                egui::TextEdit::singleline(&mut self.bins.filter)
                    .hint_text("names in every bin")
                    .desired_width(f32::INFINITY),
            )
            .labelled_by(l.id);
        });
        // Bins: a breadcrumb and the bins inside the current one.
        let bins: Vec<String> = self.doc.project().bins.clone().unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            if ui.selectable_label(self.bins.current.is_none(), "All media").clicked() {
                self.bins.current = None;
            }
            let mut path = String::new();
            if let Some(cur) = self.bins.current.clone() {
                for part in cur.split('/') {
                    if !path.is_empty() {
                        path.push('/');
                    }
                    path.push_str(part);
                    ui.label("›");
                    if ui.selectable_label(self.bins.current.as_deref() == Some(path.as_str()), part).clicked() {
                        self.bins.current = Some(path.clone());
                    }
                }
            }
        });
        let children: Vec<String> = bins
            .iter()
            .filter(|b| match &self.bins.current {
                None => !b.contains('/'),
                Some(c) => b.strip_prefix(&format!("{c}/")).is_some_and(|rest| !rest.contains('/')),
            })
            .cloned()
            .collect();
        ui.horizontal_wrapped(|ui| {
            for b in &children {
                let short = b.rsplit('/').next().unwrap_or(b);
                let r = ui.button(format!("[{short}]")).on_hover_text("Open this bin");
                self.drop_bin(ui, r.rect, b);
                if r.clicked() {
                    self.bins.current = Some(b.clone());
                }
                r.context_menu(|ui| {
                    if ui.button("Move selected media here").clicked() {
                        let ids: Vec<MediaId> = self.bins.selected.iter().cloned().collect();
                        self.pending.push(Command::FileMedia(ids, Some(b.clone())));
                        ui.close();
                    }
                    if ui
                        .button("Create proxies")
                        .on_hover_text("Of the video in this bin and those inside it")
                        .clicked()
                    {
                        let ids = self.media_in_bin(b);
                        self.pending.push(Command::Proxies(crate::proxies::Do::Make(ids)));
                        ui.close();
                    }
                    ui.menu_button("Input colour of its media", |ui| {
                        let ids: Vec<MediaId> =
                            self.doc.project().media.iter().filter(|m| in_bin(m, b)).map(|m| m.id.clone()).collect();
                        self.input_menu(ui, &ids);
                    });
                    if ui.button("Delete bin (its media go to the top)").clicked() {
                        self.pending.push(Command::RemoveBin(b.clone()));
                        ui.close();
                    }
                });
            }
            let r = ui.add(egui::TextEdit::singleline(&mut self.bins.new_bin).hint_text("New bin").desired_width(90.0));
            if (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) || ui.small_button("+").clicked())
                && !self.bins.new_bin.trim().is_empty()
            {
                self.pending.push(Command::AddBin(std::mem::take(&mut self.bins.new_bin)));
            }
        });
        ui.separator();
        let items = self.visible_media();
        if items.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                let drop = if self.drops.blind { "" } else { ", or drop them here" };
                ui.label(RichText::new(format!("No media here. Import files or a folder{drop}.")).color(theme::MUTED));
            });
            return;
        }
        if self.prefs.bin_thumbnails {
            self.bin_thumbnails(ui, &items);
        } else {
            self.bin_list(ui, &items);
        }
    }

    /// What a media item's menu acts on: the selection when the item is in it, else the item.
    fn menu_media(&self, m: &Media) -> Vec<MediaId> {
        if self.bins.selected.contains(&m.id) {
            self.bins.selected.iter().cloned().collect()
        } else {
            vec![m.id.clone()]
        }
    }

    fn media_menu(&mut self, ui: &mut Ui, m: &Media) {
        self.ask_about_media(ui, &self.menu_media(m));
        ui.separator();
        if ui.button("Open in source monitor").clicked() {
            self.pending.push(Command::OpenSource(m.id.clone()));
            ui.close();
        }
        if ui.button("Rename").clicked() {
            self.bins.renaming = Some((m.id.clone(), m.name.clone()));
            ui.close();
        }
        self.subclip_media_menu(ui, m);
        if ui.button("Relink…").clicked() {
            self.open_file_dialog(crate::dialogs::Purpose::Relink(m.id.clone()));
            ui.close();
        }
        if ui.button("Create proxies").on_hover_text("Small copies that play easily (Window > Proxies)").clicked() {
            let ids = if self.bins.selected.contains(&m.id) {
                self.bins.selected.iter().cloned().collect()
            } else {
                vec![m.id.clone()]
            };
            self.pending.push(Command::Proxies(crate::proxies::Do::Make(ids)));
            ui.close();
        }
        self.raw_proxy_menu(ui, m, &self.menu_media(m));
        ui.menu_button("Move to bin", |ui| {
            let ids = self.menu_media(m);
            if ui.button("Top of the pool").clicked() {
                self.pending.push(Command::FileMedia(ids.clone(), None));
                ui.close();
            }
            for b in self.doc.project().bins.clone().unwrap_or_default() {
                if ui.button(&b).clicked() {
                    self.pending.push(Command::FileMedia(ids.clone(), Some(b.clone())));
                    ui.close();
                }
            }
        });
        if takes_input(m) {
            ui.menu_button("Input colour", |ui| self.input_menu(ui, &self.menu_media(m)));
        }
        if ui.button("Remove from project").clicked() {
            let ids = self.menu_media(m);
            self.pending.push(Command::RemoveMedia(ids));
            ui.close();
        }
    }

    fn click_media(&mut self, ui: &Ui, m: &Media, r: &egui::Response) {
        if r.clicked() {
            let mods = ui.input(|i| i.modifiers);
            if mods.command || mods.ctrl {
                if !self.bins.selected.remove(&m.id) {
                    self.bins.selected.insert(m.id.clone());
                }
            } else {
                self.bins.selected.clear();
                self.bins.selected.insert(m.id.clone());
            }
        }
        if r.double_clicked() {
            // A nest opens for editing (`workspace.js`); anything else in the source monitor.
            if splice_model::edit::nest::is_nest(m) {
                self.pending.push(Command::EnterNest(m.id.clone()));
            } else {
                self.pending.push(Command::OpenSource(m.id.clone()));
            }
        }
    }

    /// The media list's scroll area, scrolled to the item to reveal if there is one.
    fn reveal_row(
        &mut self,
        ui: &Ui,
        items: &[std::sync::Arc<Media>],
        per_row: usize,
        height: f32,
    ) -> egui::ScrollArea {
        let area = egui::ScrollArea::vertical().auto_shrink(false);
        let row = self.bins.reveal.take().and_then(|id| items.iter().position(|m| m.id == id)).map(|i| i / per_row);
        match row {
            Some(r) => area.vertical_scroll_offset(r as f32 * (height + ui.spacing().item_spacing.y)),
            None => area,
        }
    }

    fn bin_list(&mut self, ui: &mut Ui, items: &[std::sync::Arc<Media>]) {
        let rate = self.doc.project().frame_rate;
        let row_h = 20.0;
        // Columns after the name, in the order they are dropped when the panel is narrow.
        let all: [(&str, SortBy, f32); 5] = [
            ("Duration", SortBy::Duration, 84.0),
            ("Type", SortBy::Kind, 46.0),
            ("Rate", SortBy::Rate, 52.0),
            ("Size", SortBy::Size, 80.0),
            ("Codec", SortBy::Codec, 72.0),
        ];
        let avail = ui.available_width() - 16.0;
        let mut cols: Vec<(&str, SortBy, f32)> = Vec::new();
        let mut used = 0.0;
        for c in all {
            if avail - used - c.2 >= 140.0 {
                used += c.2;
                cols.push(c);
            }
        }
        let name_w = avail - used;
        let header = std::iter::once(("Name", SortBy::Name, name_w)).chain(cols.iter().copied());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for (label, key, w) in header {
                let arrow =
                    if self.bins.sort == key { if self.bins.descending { " (desc)" } else { " (asc)" } } else { "" };
                let text = RichText::new(format!("{label}{arrow}")).small().color(theme::MUTED);
                let r = ui.add_sized([w, row_h], egui::Button::new(text).frame(false));
                if r.clicked() {
                    if self.bins.sort == key {
                        self.bins.descending = !self.bins.descending;
                    } else {
                        self.bins.sort = key;
                        self.bins.descending = false;
                    }
                }
            }
        });
        let area = self.reveal_row(ui, items, 1, row_h);
        area.show_rows(ui, row_h, items.len(), |ui, range| {
            for i in range {
                let m = items[i].clone();
                let info = self.probed.get(&m.id).cloned();
                // As the worker last found it (not known yet: neither offline nor a proxy).
                let base = self.doc.base_dir().map(std::path::Path::to_path_buf);
                let resolved = self.media_files.file(&m, base.as_deref());
                // Generated items (an adjustment clip's) have no file to miss.
                let generated = m.native_generator.is_some() || m.adjustment == Some(true);
                let offline =
                    matches!(resolved, Some(None)) && m.nested_project.is_none() && m.multicam.is_none() && !generated;
                let made = resolved.as_ref().and_then(|f| f.as_ref()).is_some_and(|f| f.has_proxy());
                let proxy = resolved.flatten().is_some_and(|f| f.proxy);
                let selected = self.bins.selected.contains(&m.id);
                let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                if selected {
                    ui.painter().rect_filled(rect, 2.0, theme::ACCENT_DARK);
                } else if r.hovered() {
                    ui.painter().rect_filled(rect, 2.0, theme::PANEL2);
                }
                let text = |ui: &Ui, x: f32, w: f32, s: String, c: Color32| {
                    let r = egui::Rect::from_min_size(egui::pos2(x, rect.min.y), vec2(w - 6.0, row_h));
                    ui.painter().with_clip_rect(r).text(
                        r.left_center(),
                        egui::Align2::LEFT_CENTER,
                        s,
                        egui::FontId::proportional(12.0),
                        c,
                    );
                };
                let mut x = rect.min.x + 4.0;
                let icon =
                    if m.kind == MediaKind::Audio { crate::icons::Icon::Sound } else { crate::icons::Icon::Picture };
                crate::icons::paint(
                    ui.painter(),
                    egui::Rect::from_min_size(egui::pos2(x, rect.min.y + 2.0), vec2(16.0, 16.0)),
                    icon,
                    theme::MUTED,
                );
                let name = if offline {
                    format!("{} (offline)", m.name)
                } else if proxy {
                    format!("{} (proxy: original missing)", m.name)
                } else if made {
                    // (Said as the monitors' switch is.)
                    format!("{} ({})", m.name, if self.prefs.use_proxies { "proxy" } else { "has a proxy" })
                } else {
                    m.name.clone()
                };
                // Its input colour, at the end of the name's column, in what room the name leaves.
                let (input, tag) = self.input_text(&m);
                let room = name_w - 24.0;
                if let Some(tag) = tag {
                    let color = if offline || proxy { theme::WARN } else { theme::TEXT };
                    let named =
                        ui.painter().layout_no_wrap(name.clone(), egui::FontId::proportional(12.0), color).size().x;
                    crate::input_colour::paint_tag(
                        ui,
                        tag,
                        egui::Rect::from_min_max(
                            egui::pos2(x + 20.0 + named + 10.0, rect.min.y),
                            egui::pos2(x + 20.0 + room - 8.0, rect.max.y),
                        ),
                    );
                }
                text(ui, x + 20.0, room, name, if offline || proxy { theme::WARN } else { theme::TEXT });
                x += name_w;
                for (_, key, w) in &cols {
                    let value = match key {
                        SortBy::Duration if m.still == Some(true) => "still".to_string(),
                        SortBy::Duration => duration_text(m.duration, rate),
                        SortBy::Kind => m.kind.as_str().to_string(),
                        SortBy::Rate => {
                            info.as_ref().and_then(|i| i.fps()).or(m.fps).map(|f| format!("{f:.3}")).unwrap_or_default()
                        }
                        SortBy::Size => info
                            .as_ref()
                            .filter(|i| i.width > 0)
                            .map(|i| format!("{}×{}", i.width, i.height))
                            .unwrap_or_default(),
                        SortBy::Codec => info.as_ref().map(|i| i.codec.clone()).unwrap_or_default(),
                        SortBy::Name => String::new(),
                    };
                    text(ui, x, *w, value, theme::MUTED);
                    x += w;
                }
                let label = format!("{} {}", m.kind.as_str(), m.name);
                r.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListItem, true, selected, &label));
                self.click_media(ui, &m, &r);
                let r = if takes_input(&m) { r.on_hover_text(format!("{}\nInput colour: {input}", m.name)) } else { r };
                r.context_menu(|ui| self.media_menu(ui, &m));
            }
        });
        self.rename_prompt(ui);
    }

    fn bin_thumbnails(&mut self, ui: &mut Ui, items: &[std::sync::Arc<Media>]) {
        let cell = vec2(150.0, 112.0);
        let per_row = ((ui.available_width() / (cell.x + 6.0)).floor() as usize).max(1);
        let rows = items.len().div_ceil(per_row);
        let area = self.reveal_row(ui, items, per_row, cell.y + 6.0);
        area.show_rows(ui, cell.y + 6.0, rows, |ui, range| {
            for row in range {
                ui.horizontal(|ui| {
                    for m in items.iter().skip(row * per_row).take(per_row) {
                        let (rect, r) = ui.allocate_exact_size(cell, Sense::click());
                        let selected = self.bins.selected.contains(&m.id);
                        ui.painter().rect_filled(rect, 3.0, if selected { theme::ACCENT_DARK } else { theme::PANEL2 });
                        let pic =
                            egui::Rect::from_min_size(rect.min + vec2(5.0, 5.0), vec2(cell.x - 10.0, cell.y - 30.0));
                        ui.painter().rect_filled(pic, 2.0, theme::BG);
                        if let Some(t) = self.thumbnail(m) {
                            let s = fit(pic.size(), t.aspect_ratio());
                            let r2 = egui::Rect::from_center_size(pic.center(), s);
                            ui.painter().image(
                                t.id(),
                                r2,
                                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        } else {
                            let icon = if m.kind == MediaKind::Audio {
                                crate::icons::Icon::Sound
                            } else {
                                crate::icons::Icon::Picture
                            };
                            crate::icons::paint(
                                ui.painter(),
                                egui::Rect::from_center_size(pic.center(), vec2(40.0, 40.0)),
                                icon,
                                theme::MUTED,
                            );
                        }
                        let base = self.doc.base_dir().map(std::path::Path::to_path_buf);
                        let resolved = self.media_files.file(m, base.as_deref());
                        let offline = (matches!(resolved, Some(None)) || resolved.flatten().is_some_and(|f| f.proxy))
                            && m.nested_project.is_none()
                            && m.multicam.is_none()
                            && m.native_generator.is_none()
                            && m.adjustment != Some(true);
                        let name_rect = egui::Rect::from_min_size(
                            egui::pos2(rect.min.x + 5.0, pic.max.y + 3.0),
                            vec2(cell.x - 10.0, 20.0),
                        );
                        ui.painter().with_clip_rect(name_rect).text(
                            name_rect.left_center(),
                            egui::Align2::LEFT_CENTER,
                            &m.name,
                            egui::FontId::proportional(12.0),
                            if offline { theme::WARN } else { theme::TEXT },
                        );
                        let (input, tag) = self.input_text(m);
                        if let Some(tag) = tag {
                            let font = egui::FontId::proportional(11.0);
                            let g = ui.painter().layout_no_wrap(tag, font, Color32::WHITE);
                            let at = pic.left_bottom() + vec2(3.0, -g.size().y - 2.0);
                            let back = egui::Rect::from_min_size(at, g.size()).expand(2.0).intersect(pic);
                            ui.painter().rect_filled(back, 2.0, Color32::from_black_alpha(150));
                            ui.painter().with_clip_rect(back).galley(at, g, Color32::WHITE);
                        }
                        let label = m.name.clone();
                        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListItem, true, selected, &label));
                        self.click_media(ui, m, &r);
                        let r = if takes_input(m) {
                            r.on_hover_text(format!("{}\nInput colour: {input}", m.name))
                        } else {
                            r
                        };
                        r.context_menu(|ui| self.media_menu(ui, m));
                    }
                });
            }
        });
        self.rename_prompt(ui);
    }

    fn rename_prompt(&mut self, ui: &mut Ui) {
        // (A dialog has the keyboard while it is open.)
        let Some((id, mut name)) = self.bins.renaming.take_if(|_| self.dialog.is_none()) else { return };
        let mut keep = true;
        egui::Window::new("Rename media").collapsible(false).resizable(false).show(ui.ctx(), |ui| {
            let r = ui.text_edit_singleline(&mut name);
            r.request_focus();
            ui.horizontal(|ui| {
                if ui.button("Rename").clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.pending.push(Command::RenameMedia(id.clone(), name.clone()));
                    keep = false;
                }
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    keep = false;
                }
            });
        });
        if keep {
            self.bins.renaming = Some((id, name));
        }
    }

    /// The monitor picture, sized to leave `rows` rows of controls (and a scrub bar) below it.
    fn monitor_image(&mut self, ui: &mut Ui, program: bool, aspect: f32, rows: f32) -> egui::Response {
        let row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y + 2.0;
        let reserve = 14.0 + ui.spacing().item_spacing.y + rows * row;
        let avail = ui.available_size() - vec2(0.0, reserve);
        let avail = vec2(avail.x.max(32.0), avail.y.max(32.0));
        let size = fit(avail, aspect);
        let ppp = ui.ctx().pixels_per_point();
        let (w, h) = ((size.x * ppp).round() as u32, (size.y * ppp).round() as u32);
        // Alone on a screen too: one picture, of the larger size.
        let full = self.full_screen.size().filter(|f| program && f.0 > w);
        let (w, h) = full.unwrap_or((w, h));
        if let Some(gpu) = self.gpu.clone() {
            let view = if program { &mut self.program.view } else { &mut self.source.view };
            match view.ensure(&gpu, w, h) {
                Ok(true) if program => self.program_resized(),
                Ok(true) => self.source.redraw = true,
                Ok(false) => {}
                Err(e) => self.notify_error(e),
            }
        }
        let view = if program { &self.program.view } else { &self.source.view };
        let sense = if program { Sense::click() } else { Sense::click_and_drag() };
        let (outer, r) = ui.allocate_exact_size(vec2(ui.available_width(), size.y), sense);
        if !program && let Some(id) = self.source.media.clone() {
            // Drag the source picture onto a timeline track to place it there.
            r.dnd_set_drag_payload(crate::timeline::SourceDrag(id));
        }
        let rect = egui::Rect::from_center_size(outer.center(), size);
        if program {
            self.program_rect = Some(rect);
        } else {
            self.source_rect = Some(rect);
        }
        ui.painter().rect_filled(outer, 0.0, Color32::BLACK);
        if let Some(id) = view.texture_id {
            ui.painter().image(
                id,
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        let focused = (self.focus == Focus::Program) == program;
        if focused {
            ui.painter().rect_stroke(outer, 0.0, egui::Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Inside);
        }
        r
    }

    fn program_resized(&mut self) {
        self.program_rerender();
    }

    /// Forces the program picture to be drawn again.
    pub fn program_rerender(&mut self) {
        // Dropping the record makes the next update render.
        self.program_force = true;
    }

    fn transport(&mut self, ui: &mut Ui, program: bool) {
        use crate::icons::{Icon, button};
        ui.horizontal(|ui| {
            let focus = if program { Focus::Program } else { Focus::Source };
            let playing = if program { self.transport.rate != 0.0 } else { self.source.rate != 0.0 };
            let buttons = [
                (Icon::GoIn, "Go to In (Shift+I)", Action::GoIn),
                (Icon::StepBack, "Step back one frame (Left)", Action::StepBack),
                (Icon::Reverse, "Play reverse, repeat to speed up (J)", Action::ShuttleReverse),
                (if playing { Icon::Pause } else { Icon::Play }, "Play / pause (Space)", Action::PlayPause),
                (Icon::Forward, "Play forward, repeat to speed up (L)", Action::ShuttleForward),
                (Icon::StepForward, "Step forward one frame (Right)", Action::StepForward),
                (Icon::GoOut, "Go to Out (Shift+O)", Action::GoOut),
            ];
            for (icon, tip, a) in buttons {
                if button(ui, icon, tip, false).clicked() {
                    self.focus = focus;
                    self.pending.push(Command::Action(a));
                }
            }
            ui.separator();
            for (icon, tip, a) in
                [(Icon::MarkIn, "Mark In (I)", Action::MarkIn), (Icon::MarkOut, "Mark Out (O)", Action::MarkOut)]
            {
                if button(ui, icon, tip, false).clicked() {
                    self.focus = focus;
                    self.pending.push(Command::Action(a));
                }
            }
        });
    }

    /// The source monitor.
    pub fn source_ui(&mut self, ui: &mut Ui) {
        let title = if self.source.media.is_some() && self.source.proxy {
            format!("{} (proxy: original missing)", self.source.name)
        } else if self.source.media.is_some() && self.source.made {
            format!("{} (proxy)", self.source.name)
        } else if self.source.media.is_some() {
            self.source.name.clone()
        } else {
            "No source: double-click a clip in a bin".into()
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let tc = self.source.timecode(self.source.pos);
                ui.label(RichText::new(tc).monospace().color(theme::ACCENT));
                if self.source.rate != 0.0 && self.source.rate != 1.0 {
                    ui.label(RichText::new(format!("{:+.0}×", self.source.rate)).color(theme::MUTED));
                }
            });
        });
        let aspect = self
            .source
            .media
            .as_ref()
            .and_then(|m| self.probed.get(m))
            .filter(|i| i.width > 0 && i.height > 0)
            .map_or(16.0 / 9.0, |i| i.width as f32 / i.height as f32);
        // Scrub bar, transport, marks, targets (which may wrap) and the edit buttons.
        let r = self.monitor_image(ui, false, aspect, 5.0);
        if r.clicked() {
            self.focus = Focus::Source;
        }
        if let (Some(rect), Some(why)) =
            (self.source_rect, self.source.engine.as_ref().and_then(|e| e.no_picture.as_deref()))
        {
            crate::notices::over_picture(ui, rect, why);
        }
        if !self.source.video && self.source.media.is_some() {
            ui.painter().text(
                r.rect.center(),
                egui::Align2::CENTER_CENTER,
                "Sound only",
                egui::FontId::proportional(18.0),
                theme::MUTED,
            );
        }
        // The scrub bar with the marked range.
        let (bar, br) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::click_and_drag());
        ui.painter().rect_filled(bar, 2.0, theme::PANEL2);
        let d = self.source.duration.as_secs_f64().max(1e-6);
        let x_of = |t: Time| bar.min.x + (t.as_secs_f64() / d) as f32 * bar.width();
        if self.source.mark_in.is_some() || self.source.mark_out.is_some() {
            let a = x_of(self.source.mark_in.unwrap_or(Time::ZERO));
            let b = x_of(self.source.mark_out.unwrap_or(self.source.duration));
            ui.painter().rect_filled(egui::Rect::from_x_y_ranges(a..=b, bar.y_range()), 2.0, theme::ACCENT_DARK);
        }
        let px = x_of(self.source.pos);
        ui.painter().line_segment(
            [egui::pos2(px, bar.min.y), egui::pos2(px, bar.max.y)],
            egui::Stroke::new(2.0, theme::ACCENT),
        );
        if (br.dragged() || br.clicked())
            && let Some(p) = br.interact_pointer_pos()
        {
            let f = ((p.x - bar.min.x) / bar.width()).clamp(0.0, 1.0) as f64;
            self.focus = Focus::Source;
            self.pending.push(Command::SourceSeek(Time::from_secs_f64(f * d).unwrap_or(Time::ZERO)));
        }
        self.transport(ui, false);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(self.source.marks_text()).small().color(theme::MUTED));
            self.source_input_ui(ui);
        });
        // Targets and the edit buttons.
        let p = self.doc.project().clone();
        let vcount = track_count(&p, TrackKind::Video) as u16;
        let acount = track_count(&p, TrackKind::Audio) as u16 + 1;
        let is_audio =
            self.source.media.as_ref().and_then(|m| p.media_by_id(m)).is_some_and(|m| m.kind == MediaKind::Audio);
        ui.horizontal_wrapped(|ui| {
            let mut picture = self.source.picture_target;
            let mut sound = self.source.sound_target;
            if !is_audio {
                let text = picture.map_or("None".to_string(), |n| format!("V{n}"));
                egui::ComboBox::from_label("Picture").selected_text(text).show_ui(ui, |ui| {
                    for n in 1..=vcount.max(1) + 1 {
                        ui.selectable_value(&mut picture, Some(n), format!("V{n}"));
                    }
                    ui.selectable_value(&mut picture, None, "None (sound only)");
                });
            }
            let text = match sound {
                SoundTarget::WithPicture if !is_audio => "With picture".to_string(),
                SoundTarget::WithPicture => "A1".to_string(),
                SoundTarget::Track(n) => format!("A{n}"),
                SoundTarget::None => "In picture clip".to_string(),
            };
            egui::ComboBox::from_label("Sound").selected_text(text).show_ui(ui, |ui| {
                if !is_audio {
                    ui.selectable_value(&mut sound, SoundTarget::WithPicture, "With picture (V2 to A2)");
                }
                for n in 1..=acount.max(1) {
                    ui.selectable_value(&mut sound, SoundTarget::Track(n), format!("A{n}"));
                }
                if !is_audio {
                    ui.selectable_value(&mut sound, SoundTarget::None, "In picture clip");
                }
            });
            if picture != self.source.picture_target || sound != self.source.sound_target {
                self.pending.push(Command::SetTargets { picture, sound });
            }
        });
        ui.horizontal(|ui| {
            for (label, tip, mode) in [
                ("Insert", "Insert at the playhead or timeline In (,)", PlaceMode::Insert),
                ("Overwrite", "Overwrite at the playhead or timeline In (.)", PlaceMode::Overwrite),
                ("Append", "Append after the last clip (Shift+.)", PlaceMode::Append),
            ] {
                if ui.add_enabled(self.source.media.is_some(), egui::Button::new(label)).on_hover_text(tip).clicked() {
                    self.pending.push(Command::Place(mode));
                }
            }
            if !self.source.status.is_empty() {
                let words = RichText::new(&self.source.status).small().color(theme::WARN);
                ui.add(egui::Label::new(words).truncate()).on_hover_text(&self.source.status);
            } else if let Some(wait) = self.source.preparing() {
                ui.label(RichText::new(wait).small().color(theme::WARN));
            }
        });
    }

    /// The program monitor.
    pub fn program_ui(&mut self, ui: &mut Ui) {
        let p = self.doc.project().clone();
        let tc = p.timecode();
        ui.horizontal(|ui| {
            ui.label(RichText::new(&p.name).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(tc.label(self.doc.editor.time)).monospace().color(theme::ACCENT));
                if self.transport.rate != 0.0 && self.transport.rate != 1.0 {
                    ui.label(RichText::new(format!("{:+.0}×", self.transport.rate)).color(theme::MUTED));
                }
            });
        });
        self.trim_bar(ui);
        let aspect = p.width as f32 / p.height.max(1) as f32;
        let r = self.monitor_image(ui, true, aspect, 2.0);
        if let Some(rect) = self.program_rect {
            self.draw_split(ui, rect);
            if let Some(why) = crate::notices::no_picture(self.program.renderer.notices()) {
                crate::notices::over_picture(ui, rect, why);
            }
            // (A click for a magic mask or a depth mask goes before everybody else's.)
            if !self.subject_overlay(ui, rect) && !self.depth_overlay(ui, rect) {
                self.effects_overlay(ui, rect);
                self.secondaries_overlay(ui, rect);
                self.camera_overlay(ui, rect);
                self.pin_overlay(ui, rect);
                self.title_overlay(ui, rect);
                self.raw_overlay(ui, rect);
            }
            self.safe_area_overlay(ui, rect);
        }
        if r.clicked() {
            self.focus = Focus::Program;
        }
        // A scrub bar over the sequence.
        let (bar, br) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::click_and_drag());
        ui.painter().rect_filled(bar, 2.0, theme::PANEL2);
        let d = p.timeline_end().as_secs_f64().max(1.0);
        let x_of = |t: Time| bar.min.x + (t.as_secs_f64() / d).min(1.0) as f32 * bar.width();
        if let Some((from, to)) = crate::timeline_io::marked_span(&p) {
            let (a, b) = (x_of(from), x_of(to));
            ui.painter().rect_filled(egui::Rect::from_x_y_ranges(a..=b, bar.y_range()), 2.0, theme::ACCENT_DARK);
        }
        let px = x_of(self.doc.editor.time);
        ui.painter().line_segment(
            [egui::pos2(px, bar.min.y), egui::pos2(px, bar.max.y)],
            egui::Stroke::new(2.0, theme::ACCENT),
        );
        if (br.dragged() || br.clicked())
            && let Some(pos) = br.interact_pointer_pos()
        {
            let f = ((pos.x - bar.min.x) / bar.width()).clamp(0.0, 1.0) as f64;
            self.focus = Focus::Program;
            self.pending.push(Command::Seek(Time::from_secs_f64(f * d).unwrap_or(Time::ZERO)));
        }
        self.transport(ui, true);
        let preparing = self.program.renderer.preparing();
        let state = match &self.program.last {
            Drawn::Unavailable(e) => e.clone(),
            Drawn::Waiting if preparing.is_none() => "decoding…".into(),
            _ => String::new(),
        };
        ui.horizontal(|ui| {
            self.resolution_ui(ui);
            self.proxies_switch(ui);
            self.dropped_ui(ui);
            // (Before what may be cut off in a narrow window.)
            if let Some(wait) = preparing {
                ui.label(RichText::new(wait).small().color(theme::WARN));
            }
            if !state.is_empty() {
                ui.add(egui::Label::new(RichText::new(&state).small().color(theme::WARN)).truncate())
                    .on_hover_text(&state);
            }
            let notices = self.program.renderer.notices().iter().map(|n| crate::notices::said(&p, n));
            let all: Vec<String> = self.raw_rests_words().into_iter().chain(notices).collect();
            if let Some(first) = all.first() {
                let more = if all.len() > 1 { format!(" (+{} more)", all.len() - 1) } else { String::new() };
                let words = RichText::new(format!("{first}{more}"));
                ui.add(egui::Label::new(words.small().color(theme::WARN)).truncate()).on_hover_text(all.join("\n"));
            }
            // What is of interest to nobody but us is what a narrow window cuts off.
            let ours = format!(
                "{} · {} · {:.1} ms",
                self.program.renderer.name(),
                self.program.audio.status(),
                self.program.view.last_ms
            );
            if ui.available_width() > 40.0 {
                ui.add(egui::Label::new(RichText::new(ours).small().color(theme::MUTED)).truncate());
            }
        });
    }

    /// The inspector: the selected clip's properties, edited through the model.
    pub fn inspector_ui(&mut self, ui: &mut Ui) {
        if self.transition_ui(ui) || self.automation_ui(ui) {
            return;
        }
        let p = self.doc.project().clone();
        // (While one of its fields is typed in it stays with its clip, whatever is selected
        // meanwhile: files dropped on the timeline that have been read.)
        let typed_in = self.inspector.clip.clone().filter(|i| self.typing.text && p.clip(i).is_some());
        let selected = self.doc.editor.selected.clone().filter(|i| self.selection.contains(i));
        let Some(id) = typed_in.or(selected) else {
            ui.label(RichText::new("Select a clip to see its properties.").color(theme::MUTED));
            return;
        };
        let Some(clip) = p.clip(&id).cloned() else { return };
        let media = p.media_of(&clip).cloned();
        let same = self.inspector.clip.as_ref() == Some(&id);
        // (Nor does it write back what an undo has taken away: filled again when the clip changes,
        // but for what is being typed.)
        let filled = self.inspector.from.as_ref().is_some_and(|f| std::sync::Arc::ptr_eq(f, &clip));
        if !same || !(filled || self.typing.text) {
            let t = clip.transform.clone();
            let title = std::mem::take(&mut self.inspector.title);
            self.inspector = InspectorState {
                clip: Some(id.clone()),
                from: Some(clip.clone()),
                name: clip.title.clone().unwrap_or_default(),
                opacity: clip.opacity.unwrap_or(100.0),
                scale: t.as_ref().and_then(|t| t.scale).unwrap_or(100.0),
                x: t.as_ref().and_then(|t| t.x).unwrap_or(0.0),
                y: t.as_ref().and_then(|t| t.y).unwrap_or(0.0),
                rotation: t.as_ref().and_then(|t| t.rotation).unwrap_or(0.0),
                speed: clip.speed() * 100.0,
                title: if same { title } else { Default::default() },
            };
        }
        let tc = p.timecode();
        let rate = p.frame_rate;
        ui.heading(crate::roll_ui::short_name(&clip).or(media.as_ref().map(|m| m.name.as_str())).unwrap_or("Clip"));
        let mut look = ClipLook::default();
        let mut speed_change = None;
        let mut enable_change = None;
        let local = self.clip_local(&clip);
        let mut keyed: Vec<(&'static str, f64)> = Vec::new();
        let mut key_rows: Vec<(&'static crate::grade::Prop, egui::Rect)> = Vec::new();
        // A title's text is its name: edited under Title (several lines), which comes first; and
        // it has no speed.
        let title = clip.kind == ClipKind::Title;
        if title {
            self.title_ui(ui, &clip);
            ui.add_space(6.0);
        }
        self.raw_ui(ui, &id, false);
        egui::Grid::new("inspector").num_columns(3).spacing([10.0, 6.0]).show(ui, |ui| {
            if !title {
                let l = ui.label("Name");
                let r = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.inspector.name)
                            .hint_text(media.as_ref().map_or("", |m| m.name.as_str())),
                    )
                    .labelled_by(l.id);
                if r.lost_focus() && self.inspector.name != clip.title.clone().unwrap_or_default() {
                    look.name = Some(self.inspector.name.clone());
                }
                ui.end_row();
            }
            ui.label("Source");
            ui.label(media.as_ref().map_or("—".to_string(), |m| m.name.clone()));
            ui.end_row();
            if let Some(m) = media.as_ref().filter(|m| clip.kind == ClipKind::Video && m.adjustment != Some(true)) {
                ui.label("Input colour");
                ui.vertical(|ui| self.input_row(ui, m));
                ui.end_row();
            }
            ui.label("Track");
            ui.label(format!("{}{}", if clip.track.is_audio() { "A" } else { "V" }, clip.track.index()));
            ui.end_row();
            ui.label("Start");
            ui.label(RichText::new(tc.label(clip.start)).monospace());
            ui.end_row();
            ui.label("Duration");
            ui.label(RichText::new(duration_text(clip.duration, rate)).monospace());
            ui.end_row();
            ui.label("Source In");
            ui.label(RichText::new(format!("{:.3} s", clip.source_in.as_secs_f64())).monospace());
            ui.end_row();
            ui.label("Source Out");
            let out = clip.source_in + splice_model::edit::curves::source_delta(&clip, Time::ZERO, clip.duration);
            ui.label(RichText::new(format!("{:.3} s", out.as_secs_f64())).monospace());
            ui.end_row();
            let l = ui.label("Enabled");
            let mut on = clip.is_enabled();
            if ui.checkbox(&mut on, "").labelled_by(l.id).changed() {
                enable_change = Some(on);
            }
            ui.end_row();
            let l = ui.label("Speed");
            if title {
                ui.label(RichText::new("—").color(theme::MUTED));
            } else if clip.ramp().is_some() {
                // `inspector.js`: a ramp sets the speed.
                let why = if splice_model::edit::curves::is_frozen(&clip) {
                    "A freeze frame: remove its speed ramp under Effects to play it."
                } else {
                    "A speed ramp sets this clip's speed: edit it under Effects."
                };
                ui.add(egui::Label::new(RichText::new(why).color(theme::MUTED)).wrap());
            } else {
                let r = ui
                    .horizontal(|ui| {
                        let speed = egui::DragValue::new(&mut self.inspector.speed);
                        let r = ui.add(speed.range(10.0..=1600.0).by_hand(ui, " %").speed(1.0)).labelled_by(l.id);
                        let mut back = clip.is_reverse();
                        if !splice_model::edit::is_still(&p, &clip) && ui.checkbox(&mut back, "Reverse").changed() {
                            self.pending.push(crate::clipboard::ClipEdit::Reverse(id.clone(), back).into());
                        }
                        r
                    })
                    .inner;
                if (r.drag_stopped() || r.lost_focus()) && (self.inspector.speed - clip.speed() * 100.0).abs() > 1e-6 {
                    speed_change = Some(self.inspector.speed / 100.0);
                }
            }
            ui.end_row();
            // Keyframeable properties: an animated one shows its value at the playhead and an
            // edit sets a keyframe there.
            let group =
                if clip.kind == ClipKind::Audio { crate::grade::Group::Sound } else { crate::grade::Group::Picture };
            for prop in crate::grade::PROPS.iter().filter(|p| p.group == group) {
                let animated = crate::grade::animated(&clip, prop);
                let l = ui.label(prop.label);
                let mut v = if animated {
                    crate::grade::value_at(&clip, prop, local)
                } else {
                    match prop.name {
                        "opacity" => self.inspector.opacity,
                        "scale" => self.inspector.scale,
                        "x" => self.inspector.x,
                        "y" => self.inspector.y,
                        "rotation" => self.inspector.rotation,
                        _ => crate::grade::static_value(&clip, prop),
                    }
                };
                let done = if prop.name == "volume" {
                    let f = crate::sound_fx::field(ui, ui.scope_id().with(&id), v, crate::mixer::percent_db);
                    f.response.labelled_by(l.id);
                    v = f.live;
                    if let Some(v) = f.held {
                        let edit = crate::commands::KeyEdit::Value(v);
                        self.hear(&Command::Key { clip: id.clone(), prop: prop.name, edit });
                    }
                    f.set.is_some()
                } else {
                    let r = ui
                        .add(
                            egui::DragValue::new(&mut v).range(prop.min..=prop.max).by_hand(ui, prop.suffix).speed(0.5),
                        )
                        .labelled_by(l.id);
                    // (Not when it is only left: at another time that would be another keyframe.)
                    r.drag_stopped() || (r.changed() && !r.dragged())
                };
                if !animated {
                    match prop.name {
                        "opacity" => self.inspector.opacity = v,
                        "scale" => self.inspector.scale = v,
                        "x" => self.inspector.x = v,
                        "y" => self.inspector.y = v,
                        "rotation" => self.inspector.rotation = v,
                        _ => {}
                    }
                }
                if done {
                    if animated || prop.name == "volume" {
                        keyed.push((prop.name, v));
                    } else {
                        match prop.name {
                            "opacity" => look.opacity = Some(v),
                            "scale" => look.scale = Some(v),
                            "x" => look.x = Some(v),
                            "y" => look.y = Some(v),
                            _ => look.rotation = Some(v),
                        }
                    }
                }
                let (cell, _) =
                    ui.allocate_exact_size(egui::vec2(170.0, ui.spacing().interact_size.y), egui::Sense::hover());
                key_rows.push((prop, cell));
                ui.end_row();
            }
        });
        for (prop, cell) in key_rows {
            let mut child =
                ui.new_child(egui::UiBuilder::new().max_rect(cell).layout(egui::Layout::left_to_right(Align::Center)));
            self.key_buttons(&mut child, &id, &clip, prop, local);
        }
        for (name, v) in keyed {
            self.pending.push(Command::Key { clip: id.clone(), prop: name, edit: crate::commands::KeyEdit::Value(v) });
            self.inspector.clip = None;
        }
        self.sound_ui(ui, &clip);
        self.follow_ui(ui, &id, None);
        self.scene_ui(ui, &id);
        if ui.button("Reset position").clicked() {
            self.pending.push(Command::ResetPosition(id.clone()));
            self.inspector.clip = None;
        }
        if look != ClipLook::default() {
            self.pending.push(Command::SetLook(id.clone(), look));
            self.inspector.clip = None;
        }
        if let Some(s) = speed_change {
            self.pending.push(Command::SetSpeed(id.clone(), s));
            self.inspector.clip = None;
        }
        if let Some(on) = enable_change {
            self.pending.push(Command::SetEnabled(id.clone(), on));
        }
        let _ = Edge::Start;
    }
}
