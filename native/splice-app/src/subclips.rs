//! Subclips in the interface: Ctrl+U on the source monitor's marks or on a timeline clip, the
//! bins' menu, and one dialog for making one and for changing it. The rules are
//! [`splice_model::edit::subclips`]'s.

use egui::{Button, Id, RichText, Ui};
use splice_model::edit::subclips::{self, Subclip, SubclipPatch, is_subclip};
use splice_model::schema::Media;
use splice_model::{ClipId, FrameRate, MediaId, Time, timecode};

use crate::app::{Focus, SpliceApp, Tab};
use crate::commands::Command;
use crate::dialogs::Dialog;
use crate::theme;

/// What is done with subclips.
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    Make(Subclip),
    Change(MediaId, SubclipPatch),
    /// A timeline clip (and what is linked to it) becomes one of the original: it can be trimmed
    /// past its subclip's edges.
    Free(ClipId),
}

/// The subclip being made or changed.
pub struct SubclipForm {
    /// The subclip changed (`None`: a new one).
    change: Option<MediaId>,
    /// What it is a part of, that one's name and length.
    of: MediaId,
    original: String,
    length: Time,
    rate: FrameRate,
    name: String,
    /// The edges, as typed: timecode from the start of `of`. The second is its last frame's.
    edges: [String; 2],
    /// What they were filled with, and the times that stood for: not typed over, not rounded.
    was: ([String; 2], (Time, Time)),
    restricted: bool,
    error: Option<String>,
}

impl SubclipForm {
    /// The edges chosen.
    fn range(&self) -> Result<(Time, Time), String> {
        let at = |i: usize, was: Time| {
            if self.edges[i].trim() == self.was.0[i] {
                return Ok(was);
            }
            let frames = timecode::parse(&self.edges[i], self.rate, self.rate.is_drop_frame_rate());
            let frames = frames.map_err(|e| format!("{}: {e}", ["Start", "End"][i]))?;
            Ok::<_, String>(self.rate.frames(frames + i as i64))
        };
        Ok((at(0, self.was.1.0)?, at(1, self.was.1.1)?))
    }
}

impl SpliceApp {
    pub(crate) fn subclip_do(&mut self, what: Do) -> Result<(), String> {
        match what {
            Do::Make(s) => {
                let mut made = None;
                self.edit(|p, c, ids| {
                    let id: MediaId = ids.fresh();
                    made = Some(id.clone());
                    subclips::add_subclip(p, id, &s, c)
                })?;
                let item = made.and_then(|id| self.doc.project().media_by_id(&id).cloned());
                if let Some(m) = item {
                    self.show_new_subclip(&m);
                }
            }
            Do::Change(id, patch) => {
                self.edit(|p, c, _| subclips::change_subclip(p, &id, &patch, c))?;
                // The monitor keeps to the subclip's own marks and place.
                if self.source.media.as_ref() == Some(&id) {
                    self.open_source(&id, None)?;
                }
            }
            Do::Free(id) => {
                self.edit(|p, c, _| subclips::free_clip(p, &id, c))?;
                self.notify("This clip can be trimmed past its subclip's edges now.");
            }
        }
        Ok(())
    }

    /// The bins show the new item, selected, and it has what is known of its file.
    fn show_new_subclip(&mut self, m: &Media) {
        let known = m.parent_media_id.as_ref().and_then(|f| self.probed.get(f)).cloned();
        if let Some(info) = known {
            self.probed.insert(m.id.clone(), info);
        }
        self.bins.selected = [m.id.clone()].into();
        self.bins.current = m.bin.clone();
        self.bins.filter.clear();
        self.bins.reveal = Some(m.id.clone());
        self.notify(format!("Made the subclip {}.", m.name));
    }

    /// Ctrl+U: of the source monitor's marks, or, with the timeline in use, of the selected clip.
    pub(crate) fn ask_subclip(&mut self) -> Result<(), String> {
        let clip = self.doc.editor.selected.clone().filter(|id| self.selection.contains(id));
        match clip.filter(|_| self.focus != Focus::Source || self.source.media.is_none()) {
            Some(id) => self.ask_subclip_of_clip(&id),
            None => {
                let id = self.source.media.clone();
                let id = id.ok_or("Open a clip in the source monitor, or select one on the timeline.")?;
                self.ask_subclip_of(&id)
            }
        }
    }

    /// The dialog for a part of a media item: between its marks, or all of it.
    pub(crate) fn ask_subclip_of(&mut self, id: &MediaId) -> Result<(), String> {
        let m = self.doc.project().media_by_id(id).cloned().ok_or("Media is unavailable.")?;
        let marks = m.source_marks.clone().unwrap_or_default();
        let range = (marks.mark_in.unwrap_or(Time::ZERO), marks.mark_out.unwrap_or(m.duration));
        self.open_subclip_form(&m, range)
    }

    /// The dialog for the part of its source that a timeline clip shows.
    pub(crate) fn ask_subclip_of_clip(&mut self, id: &ClipId) -> Result<(), String> {
        let (of, range) = self.shown_by(id)?;
        let m = self.doc.project().media_by_id(&of).cloned().ok_or("Media is unavailable.")?;
        self.open_subclip_form(&m, range)
    }

    /// The item timeline clip `id` shows (a multicam clip: its angle's), and which part of it.
    pub(crate) fn shown_by(&self, id: &ClipId) -> Result<(MediaId, (Time, Time)), String> {
        let p = self.doc.project();
        let clip = p.clip(id).ok_or("That clip is gone.")?;
        let m = p.media_of(clip).ok_or("Titles have no source.")?;
        let plays = splice_model::edit::curves::source_delta(clip, Time::ZERO, clip.duration);
        let (mut of, mut from) = (m, clip.source_in);
        if splice_model::editorial::is_multicam(m) {
            let angles = splice_model::editorial::angles_of(clip, m)?;
            let heard = angles.sound.first().filter(|_| clip.track.is_audio());
            let (item, span) = splice_model::editorial::angle(p, m, heard.copied().unwrap_or(angles.picture))?;
            (of, from) = (item, from + span.source_in - span.offset);
        }
        let to = from + plays.max(p.frame_rate.frame());
        Ok((of.id.clone(), (from.max(Time::ZERO), if of.duration > Time::ZERO { to.min(of.duration) } else { to })))
    }

    fn open_subclip_form(&mut self, m: &Media, range: (Time, Time)) -> Result<(), String> {
        if let Some(why) = subclips::why_not(m) {
            return Err(why.into());
        }
        let name = subclips::next_name(self.doc.project(), &m.name);
        self.dialog = Some(self.subclip_form(None, m, range, name, true));
        Ok(())
    }

    /// The dialog that changes a subclip.
    pub(crate) fn ask_change_subclip(&mut self, id: &MediaId) -> Result<(), String> {
        let p = self.doc.project().clone();
        let m = p.media_by_id(id).ok_or("Media is unavailable.")?;
        let file = splice_model::edit::resolve_subclip(&p, Some(m)).0.ok_or("Media is unavailable.")?;
        let range = subclips::range_of(&p, m);
        let restricted = m.subclip_limits != Some(false);
        self.dialog = Some(self.subclip_form(Some(id.clone()), file, range, m.name.clone(), restricted));
        Ok(())
    }

    fn subclip_form(
        &self,
        change: Option<MediaId>,
        of: &Media,
        range: (Time, Time),
        name: String,
        restricted: bool,
    ) -> Dialog {
        let probed = self.probed.get(&of.id).and_then(|i| i.rate());
        let rate = probed.or_else(|| of.fps.and_then(FrameRate::from_fps)).unwrap_or(self.doc.project().frame_rate);
        let label = |frames: i64| timecode::format(frames, rate, rate.is_drop_frame_rate());
        let (from, to) = (rate.frame_floor(range.0 + Time::TICK), rate.frame_round(range.1) - 1);
        let edges = [label(from), label(to.max(from))];
        Dialog::Subclip(Box::new(SubclipForm {
            change,
            of: of.id.clone(),
            original: of.name.clone(),
            length: of.duration,
            rate,
            name,
            was: (edges.clone(), range),
            edges,
            restricted,
            error: None,
        }))
    }

    pub(crate) fn subclip_dialog(&mut self, ctx: &egui::Context, mut f: Box<SubclipForm>, keep: &mut bool) -> Dialog {
        let enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
        let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        egui::Modal::new(Id::unique("subclip")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading(if f.change.is_some() { "Edit subclip" } else { "Make subclip" });
            ui.label(RichText::new(format!("Part of {}", f.original)).color(theme::MUTED));
            egui::Grid::new("subclip-grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                let l = ui.label("Name");
                let length = f.name.chars().count();
                let mut o = egui::TextEdit::singleline(&mut f.name).desired_width(260.0).show(ui);
                let r = o.response.response.labelled_by(l.id);
                if ui.memory(|m| m.focused().is_none()) && !enter {
                    // (All of it is selected: what is typed takes the suggested name's place.)
                    let all = egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(length),
                    );
                    o.state.cursor.set_char_range(Some(all));
                    o.state.store(ui.ctx(), r.id);
                    r.request_focus();
                }
                ui.end_row();
                for (i, name) in ["Start", "End"].into_iter().enumerate() {
                    let l = ui.label(name);
                    ui.add(egui::TextEdit::singleline(&mut f.edges[i]).desired_width(110.0)).labelled_by(l.id);
                    ui.end_row();
                }
            });
            let range = f.range();
            let last = f.rate.frame_round(f.length) - 1;
            let whole = timecode::format(last.max(0), f.rate, f.rate.is_drop_frame_rate());
            let said = match &range {
                Ok((a, b)) if b > a => {
                    let long = timecode::format(f.rate.frame_round(*b - *a), f.rate, f.rate.is_drop_frame_rate());
                    format!("Length {long}. The original's last frame is {whole}; its first is 00:00:00:00.")
                }
                Ok(_) => "The end must come after the start.".into(),
                Err(e) => e.clone(),
            };
            ui.label(RichText::new(said).small().color(theme::MUTED));
            ui.checkbox(&mut f.restricted, "Restrict trims to the subclip's edges").on_hover_text(
                "Off: what is placed from it is a clip of the original with its name, and both of its ends can be pulled out",
            );
            if let Some(e) = &f.error {
                ui.colored_label(theme::WARN, e);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let ok = if f.change.is_some() { "Save" } else { "Make subclip" };
                if ui.add_enabled(range.is_ok(), Button::new(ok)).clicked() || (enter && range.is_ok()) {
                    let (range, name) = (range.clone().unwrap_or_default(), Some(f.name.clone()));
                    let what = match f.change.clone() {
                        Some(id) => {
                            let range = (range != f.was.1).then_some(range);
                            let was = self.doc.project().media_by_id(&id).map(|m| m.subclip_limits != Some(false));
                            let restricted = Some(f.restricted).filter(|r| was != Some(*r));
                            Do::Change(id, SubclipPatch { name, range, restricted })
                        }
                        None => Do::Make(Subclip { of: f.of.clone(), range, name, bin: None, restricted: f.restricted }),
                    };
                    match self.run(Command::Subclip(what)) {
                        Ok(()) => *keep = false,
                        Err(e) => f.error = Some(e),
                    }
                }
                if ui.button("Cancel").clicked() || escape {
                    *keep = false;
                }
            });
        });
        Dialog::Subclip(f)
    }

    /// The bins' menu for an item.
    pub(crate) fn subclip_media_menu(&mut self, ui: &mut Ui, m: &Media) {
        let r = if is_subclip(m) {
            if ui.button("Edit subclip…").clicked() {
                ui.close();
                self.ask_change_subclip(&m.id)
            } else {
                Ok(())
            }
        } else {
            Ok(())
        };
        let why = subclips::why_not(m);
        let b = ui.add_enabled(why.is_none(), Button::new("Make subclip…"));
        let r = match why {
            Some(w) => {
                b.on_disabled_hover_text(w);
                r
            }
            None if b.on_hover_text("Between its In and Out marks, or all of it").clicked() => {
                ui.close();
                r.and(self.ask_subclip_of(&m.id))
            }
            None => r,
        };
        if let Err(e) = r {
            self.notify_error(e);
        }
    }

    /// The timeline menu's items for a clip.
    pub(crate) fn subclip_section(&mut self, ui: &mut Ui, target: &crate::clip_menu::MenuTarget) {
        let Some(id) = &target.clip else { return };
        let p = self.doc.project();
        let Some(media) = p.clip(id).and_then(|c| p.media_of(c)).cloned() else { return };
        ui.separator();
        let why = self.shown_by(id).err();
        let b = ui.add_enabled(why.is_none(), Button::new("Make subclip…"));
        if let Some(w) = why {
            b.on_disabled_hover_text(w);
        } else if b.clicked() {
            ui.close();
            if let Err(e) = self.ask_subclip_of_clip(id) {
                self.notify_error(e);
            }
        }
        if is_subclip(&media) {
            if ui.button("Edit its subclip…").clicked() {
                ui.close();
                self.show_tab(Tab::Bins);
                if let Err(e) = self.ask_change_subclip(&media.id) {
                    self.notify_error(e);
                }
            }
            let tip = "It becomes a clip of the original, on the same frames";
            if ui.button("Let trims go past the subclip").on_hover_text(tip).clicked() {
                ui.close();
                self.pending.push(Command::Subclip(Do::Free(id.clone())));
            }
        }
    }
}
