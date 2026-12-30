//! The timeline's right-click menu, on a clip and on empty track, and its small dialogs: paste
//! attributes, rename and speed. An item that is not possible now is greyed out and says why
//! when the pointer rests on it; the reasons come from running the same edits without keeping
//! their result, once, when the menu opens.
//!
//! Another module adds its items by putting a function in [`SECTIONS`]: it is called with the
//! place that was clicked, after the clip's own items.

use egui::{Button, Id, RichText, Ui};
use splice_model::edit::attributes::{Attributes, sources};
use splice_model::edit::clipboard::PasteMode;
use splice_model::edit::nest::is_nest;
use splice_model::edit::ops;
use splice_model::edit::project_ops::ClipLook;
use splice_model::schema::{ClipKind, TrackRef};
use splice_model::{ClipId, Time};

use crate::app::{SpliceApp, Tab};
use crate::clipboard::ClipEdit;
use crate::commands::{Command, SelectMode};
use crate::dialogs::Dialog;
use crate::keymap::Action;
use crate::theme;
use crate::timeline::{EDGE_PX, Entry, TimelineView};

/// Where the timeline was right-clicked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuTarget {
    /// The clip there.
    pub clip: Option<ClipId>,
    /// The track there.
    pub lane: Option<TrackRef>,
    /// The time there.
    pub at: Time,
    /// The two clips of the cut there, when the pointer was on one.
    pub cut: Option<(ClipId, ClipId)>,
}

/// A module's own items: draws them for the target (nothing when it has none there).
pub type Section = fn(&mut SpliceApp, &mut Ui, &MenuTarget);

/// Items other modules add, in order.
pub const SECTIONS: &[Section] = &[
    SpliceApp::subclip_section,
    SpliceApp::follow_section,
    SpliceApp::scene_section,
    SpliceApp::transition_section,
    SpliceApp::normalise_section,
    SpliceApp::separate_section,
    SpliceApp::input_section,
    SpliceApp::subject_section,
];

/// The open menu: where, and why each edit is not possible.
#[derive(Default)]
pub struct ClipMenu {
    pub target: MenuTarget,
    refused: Vec<(Item, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Copy,
    Cut,
    Paste,
    PasteInsert,
    Attributes,
    Duplicate,
    Split,
    Delete,
    RippleDelete,
    Enable,
    Link,
    Speed,
    Freeze,
    InsertFreeze,
    Replace,
    MatchFrame,
}

/// The clip dialogs.
pub enum ClipDialog {
    Attributes { what: Attributes, picture: bool, title: bool, raw: bool, sound: bool, error: Option<String> },
    Rename { clip: ClipId, name: String },
    Speed { clip: ClipId, percent: f64, reverse: bool, error: Option<String> },
}

/// What is at `x` in the timeline panel, `hit` being the row and the clip there.
pub(crate) fn target_at(
    view: &TimelineView,
    x: f32,
    hit: Option<(usize, Option<Entry>)>,
    rows: &[TrackRef],
    p: &splice_model::Project,
) -> MenuTarget {
    let Some((row, entry)) = hit else { return MenuTarget::default() };
    let lane = rows[row];
    let id = |e: &Entry| p.clips.get(e.index).map(|c| c.id.clone());
    let near = |t: Time| (view.x_of(t) - x).abs() < EDGE_PX;
    let cut = view
        .index
        .lanes
        .get(&lane)
        .and_then(|l| l.windows(2).find(|w| w[0].end == w[1].start && near(w[0].end)))
        .and_then(|w| Some((id(&w[0])?, id(&w[1])?)));
    MenuTarget { clip: entry.as_ref().and_then(id), lane: Some(lane), at: view.time_at(x), cut }
}

impl SpliceApp {
    /// The timeline was right-clicked at `target`: its clip is selected (with its linked
    /// partners) unless it was in the selection already.
    pub(crate) fn open_clip_menu(&mut self, target: MenuTarget) {
        if let Some(id) = &target.clip {
            self.select(vec![id.clone()], SelectMode::Keep);
        }
        let ids: Vec<ClipId> = self.selection.iter().cloned().collect();
        let mut refused = Vec::new();
        let mut check = |item: Item, why: Option<String>| {
            if let Some(w) = why {
                refused.push((item, w));
            }
        };
        check(Item::Paste, self.why_not(&ClipEdit::Paste(PasteMode::Overwrite)));
        check(Item::PasteInsert, self.why_not(&ClipEdit::Paste(PasteMode::Insert)));
        if let Some(id) = &target.clip {
            check(Item::Copy, self.why_not(&ClipEdit::Copy(ids.clone())));
            check(Item::Cut, self.why_not(&ClipEdit::Cut(ids.clone())));
            check(Item::Duplicate, self.why_not(&ClipEdit::Duplicate(ids.clone())));
            check(Item::Attributes, self.why_not_attributes());
            for (item, ripple) in [(Item::Delete, false), (Item::RippleDelete, true)] {
                check(item, self.dry_run(|p, c, i| ops::delete_clips(p, &ids, ripple, c, i)));
            }
            check(Item::Enable, self.dry_run(|p, c, _| ops::toggle_enabled(p, &ids, Some(id), c)));
            check(Item::Link, self.dry_run(|p, c, i| ops::toggle_link(p, &ids, c, i).map(|r| r.map(|(next, _)| next))));
            let p = self.doc.project();
            let clip = p.clip(id);
            let t = self.doc.editor.time;
            let over = clip.is_some_and(|c| c.start < t && t < c.end());
            check(
                Item::Split,
                (!over).then(|| "Move the playhead inside the clip.".into()).or_else(|| self.dry_run(ops::split)),
            );
            let picture = self.picture_of(id);
            check(Item::Freeze, self.why_not(&ClipEdit::Freeze(picture.clone())));
            check(Item::InsertFreeze, self.why_not(&ClipEdit::InsertFreeze(picture.clone())));
            check(Item::Replace, self.why_not(&ClipEdit::Replace(picture)));
            check(Item::Speed, self.why_no_speed(id));
            check(
                Item::MatchFrame,
                clip.is_some_and(|c| c.media_id.is_none()).then(|| "Titles have no source.".into()),
            );
        }
        self.open_transition_menu(&target);
        self.clip_menu = ClipMenu { target, refused };
    }

    /// The picture linked to clip `id`, when it is a sound clip selected with one.
    fn picture_of(&self, id: &ClipId) -> ClipId {
        let p = self.doc.project();
        let Some(c) = p.clip(id).filter(|c| c.kind == ClipKind::Audio) else { return id.clone() };
        splice_model::edit::linked_clips(p, c, self.prefs.linked_selection)
            .into_iter()
            .find(|o| o.kind == ClipKind::Video)
            .map_or_else(|| id.clone(), |o| o.id.clone())
    }

    fn why_not_attributes(&self) -> Option<String> {
        if self.clips.set.is_none() {
            return Some("Copy a clip on the timeline first.".into());
        }
        self.selection.is_empty().then(|| "Select the clips to paste attributes on.".into())
    }

    fn why_no_speed(&self, id: &ClipId) -> Option<String> {
        let p = self.doc.project();
        let c = p.clip(id)?;
        if c.kind == ClipKind::Title {
            return Some("Titles have no speed.".into());
        }
        c.ramp().map(|_| "A speed ramp sets this clip's speed: edit it under Effects.".into())
    }

    fn menu_edit(&mut self, ui: &mut Ui, item: Item, label: &str, action: Option<Action>, cmd: Command) {
        let why = self.clip_menu.refused.iter().find(|(i, _)| *i == item).map(|(_, w)| w.clone());
        let keys = action.map(|a| self.keymap.keys_of(a)).unwrap_or_default();
        let r = ui.add_enabled(why.is_none(), Button::new(label).shortcut_text(keys));
        let r = match why {
            Some(w) => r.on_disabled_hover_text(w),
            None => r,
        };
        if r.clicked() {
            self.pending.push(cmd);
            ui.close();
        }
    }

    /// Draws the menu.
    pub(crate) fn clip_menu_ui(&mut self, ui: &mut Ui) {
        ui.set_min_width(230.0);
        let target = self.clip_menu.target.clone();
        self.ask_section(ui, &target);
        let act = |a: Action| (Some(a), Command::Action(a));
        let paste = |app: &mut Self, ui: &mut Ui| {
            let (k, c) = act(Action::Paste);
            app.menu_edit(ui, Item::Paste, "Paste", k, c);
            let (k, c) = act(Action::PasteInsert);
            app.menu_edit(ui, Item::PasteInsert, "Paste insert", k, c);
        };
        let clip = target.clip.as_ref().and_then(|id| self.doc.project().clip(id).cloned());
        let Some(clip) = clip else {
            paste(self, ui);
            ui.separator();
            self.menu_item(ui, "Select all", Action::SelectAll);
            self.menu_item(ui, "Sequence settings…", Action::SequenceSettings);
            self.menu_sections(ui, &target);
            return;
        };
        let id = clip.id.clone();
        let picture = self.picture_of(&id);
        let (k, c) = act(Action::Cut);
        self.menu_edit(ui, Item::Cut, "Cut", k, c);
        let (k, c) = act(Action::Copy);
        self.menu_edit(ui, Item::Copy, "Copy", k, c);
        paste(self, ui);
        let (k, c) = act(Action::PasteAttributes);
        self.menu_edit(ui, Item::Attributes, "Paste attributes…", k, c);
        let (k, c) = act(Action::Duplicate);
        self.menu_edit(ui, Item::Duplicate, "Duplicate", k, c);
        ui.separator();
        let (k, c) = act(Action::AddEdit);
        self.menu_edit(ui, Item::Split, "Split at playhead", k, c);
        let all: Vec<ClipId> = self.selection.iter().cloned().collect();
        self.menu_edit(
            ui,
            Item::Delete,
            "Delete",
            Some(Action::Delete),
            Command::Delete { ids: all.clone(), ripple: false },
        );
        self.menu_edit(
            ui,
            Item::RippleDelete,
            "Ripple delete",
            Some(Action::RippleDelete),
            Command::Delete { ids: all, ripple: true },
        );
        ui.separator();
        let (k, c) = act(Action::ToggleEnabled);
        self.menu_edit(ui, Item::Enable, if clip.is_enabled() { "Disable" } else { "Enable" }, k, c);
        let (k, c) = act(Action::ToggleLink);
        self.menu_edit(ui, Item::Link, if clip.link_group.is_some() { "Unlink" } else { "Link" }, k, c);
        self.menu_item(ui, "Nest…", Action::Nest);
        ui.separator();
        // These open a dialog or panel: nothing to refuse beforehand but the speed.
        let why = self.clip_menu.refused.iter().find(|(i, _)| *i == Item::Speed).map(|(_, w)| w.clone());
        let r = ui.add_enabled(why.is_none(), Button::new("Speed…"));
        if let Some(w) = why {
            r.on_disabled_hover_text(w);
        } else if r.clicked() {
            self.dialog = Some(Dialog::Clip(ClipDialog::Speed {
                clip: id.clone(),
                percent: clip.speed() * 100.0,
                reverse: clip.is_reverse(),
                error: None,
            }));
            ui.close();
        }
        let freeze = [
            (Item::Freeze, "Freeze frame from playhead", Action::FreezeFrame, ClipEdit::Freeze(picture.clone())),
            (
                Item::InsertFreeze,
                "Insert 2 s freeze frame",
                Action::InsertFreezeFrame,
                ClipEdit::InsertFreeze(picture.clone()),
            ),
            (Item::Replace, "Replace with source clip", Action::ReplaceClip, ClipEdit::Replace(picture)),
        ];
        for (item, label, action, edit) in freeze {
            self.menu_edit(ui, item, label, Some(action), edit.into());
        }
        ui.separator();
        self.menu_edit(
            ui,
            Item::MatchFrame,
            "Match frame",
            Some(Action::MatchFrame),
            Command::MatchFrameOf(id.clone()),
        );
        let media = self.doc.project().media_of(&clip).cloned();
        if ui
            .add_enabled(media.is_some(), Button::new("Reveal in bin"))
            .on_disabled_hover_text("Titles are not in the bins.")
            .clicked()
            && let Some(m) = &media
        {
            self.bins.current = m.bin.clone();
            self.bins.filter.clear();
            self.bins.selected = [m.id.clone()].into();
            self.bins.reveal = Some(m.id.clone());
            self.show_tab(Tab::Bins);
            ui.close();
        }
        if media.as_ref().is_some_and(|m| is_nest(m))
            && ui.button("Open nested sequence").clicked()
            && let Some(m) = &media
        {
            self.pending.push(Command::EnterNest(m.id.clone()));
            ui.close();
        }
        let stand = self.stands_now(self.selection.iter().cloned());
        if !stand.is_empty()
            && ui
                .button(crate::upright::RIGHT)
                .on_hover_text("You have looked at it since films stand upright: it is not asked about again")
                .clicked()
        {
            self.pending.push(Command::Upright(stand));
            ui.close();
        }
        // A title's name is its text.
        if ui
            .add_enabled(clip.kind != ClipKind::Title, Button::new("Rename…"))
            .on_disabled_hover_text("A title's name is its text: edit it in the inspector.")
            .clicked()
        {
            let name = clip.title.clone().filter(|t| !t.is_empty()).or(media.map(|m| m.name.clone()));
            self.dialog = Some(Dialog::Clip(ClipDialog::Rename { clip: id, name: name.unwrap_or_default() }));
            ui.close();
        }
        self.menu_sections(ui, &target);
    }

    fn menu_sections(&mut self, ui: &mut Ui, target: &MenuTarget) {
        for section in SECTIONS {
            section(self, ui, target);
        }
    }

    /// Opens the paste attributes dialog for the selected clips.
    pub(crate) fn ask_attributes(&mut self) -> Result<(), String> {
        if let Some(why) = self.why_not_attributes() {
            return Err(why);
        }
        let set = self.clips.set.clone().ok_or("Copy a clip on the timeline first.")?;
        let (from_picture, from_sound) = sources(&set);
        let p = self.doc.project();
        let kinds: Vec<_> = self.selection.iter().filter_map(|i| p.clip(i)).collect();
        let picture = from_picture.is_some() && kinds.iter().any(|c| c.kind != ClipKind::Audio);
        let sound = from_sound.is_some()
            && kinds
                .iter()
                .any(|c| c.kind == ClipKind::Audio || (c.kind == ClipKind::Video && c.embedded_audio != Some(false)));
        if !picture && !sound {
            return Err("The copied clip has nothing the selected clips can take.".into());
        }
        let title =
            from_picture.is_some_and(|c| c.kind == ClipKind::Title) && kinds.iter().any(|c| c.kind == ClipKind::Title);
        let theirs = |id: &_| set.media.iter().find(|m| m.id == *id).map(|m| &**m);
        let raw = from_picture.is_some_and(|c| splice_model::camera_raw::of_clip(c, theirs).is_some())
            && kinds.iter().any(|c| crate::raw_ui::original(p, c).is_some());
        let what = Attributes {
            title,
            motion: picture,
            opacity: picture,
            effects: picture,
            colour: picture,
            raw,
            sound,
            // It changes lengths: only when asked for.
            speed: false,
        };
        self.dialog = Some(Dialog::Clip(ClipDialog::Attributes { what, picture, title, raw, sound, error: None }));
        Ok(())
    }

    /// Draws a clip dialog; `keep` goes false when it closes.
    pub(crate) fn clip_dialog(&mut self, ctx: &egui::Context, d: ClipDialog, keep: &mut bool) -> Dialog {
        let enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
        let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut buttons = |ui: &mut Ui, label: &str, enabled: bool| -> bool {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let ok = ui.add_enabled(enabled, Button::new(label)).clicked() || (enter && enabled);
                if ui.button("Cancel").clicked() || escape {
                    *keep = false;
                }
                ok
            })
            .inner
        };
        let mut done = false;
        let d = match d {
            ClipDialog::Attributes { mut what, picture, title, raw, sound, mut error } => {
                egui::Modal::new(Id::unique("paste-attributes")).show(ctx, |ui| {
                    ui.heading("Paste attributes");
                    ui.label(
                        RichText::new(format!(
                            "On {} selected clip{}. Keyframes come along, fitted to each clip's length.",
                            self.selection.len(),
                            if self.selection.len() == 1 { "" } else { "s" }
                        ))
                        .color(theme::MUTED),
                    );
                    for (on, label, able) in [
                        (&mut what.title, "Title style (typeface, colours, outline, shadow, box)", title),
                        (&mut what.motion, "Motion (position, scale, rotation)", picture),
                        (&mut what.opacity, "Opacity", picture),
                        (
                            &mut what.effects,
                            "Crop, masks, chroma key, blend mode, blur, sharpening, grain, noise reduction",
                            picture,
                        ),
                        (&mut what.colour, "Colour", picture),
                        (&mut what.raw, "Camera RAW settings (ISO, exposure, white balance, colour space)", raw),
                        (&mut what.speed, "Speed (changes the clips' lengths)", true),
                        (&mut what.sound, "Volume, pan and sound effects", sound),
                    ] {
                        ui.add_enabled(able, egui::Checkbox::new(on, label))
                            .on_disabled_hover_text("The copied clip and the selected clips do not both have this.");
                    }
                    if let Some(e) = &error {
                        ui.colored_label(theme::WARN, e);
                    }
                    if buttons(ui, "Paste", !what.none()) {
                        let ids = self.selection.iter().cloned().collect();
                        match self.run(ClipEdit::Attributes(ids, what).into()) {
                            Ok(()) => done = true,
                            Err(e) => error = Some(e),
                        }
                    }
                });
                ClipDialog::Attributes { what, picture, title, raw, sound, error }
            }
            ClipDialog::Rename { clip, mut name } => {
                egui::Modal::new(Id::unique("rename-clip")).show(ctx, |ui| {
                    ui.heading("Rename clip");
                    ui.horizontal(|ui| {
                        let l = ui.label("Name");
                        let r = ui.text_edit_singleline(&mut name).labelled_by(l.id);
                        if ui.memory(|m| m.focused().is_none()) && !enter {
                            r.request_focus();
                        }
                    });
                    ui.label(RichText::new("Leave it empty to show the source's name.").color(theme::MUTED));
                    if buttons(ui, "Rename", true) {
                        let look = ClipLook { name: Some(name.clone()), ..Default::default() };
                        self.pending.push(Command::SetLook(clip.clone(), look));
                        self.inspector.clip = None;
                        done = true;
                    }
                });
                ClipDialog::Rename { clip, name }
            }
            ClipDialog::Speed { clip, mut percent, mut reverse, mut error } => {
                egui::Modal::new(Id::unique("clip-speed")).show(ctx, |ui| {
                    ui.heading("Clip speed");
                    ui.horizontal(|ui| {
                        let l = ui.label("Speed");
                        ui.add(egui::DragValue::new(&mut percent).range(10.0..=1600.0).suffix(" %").speed(1.0))
                            .labelled_by(l.id);
                        ui.checkbox(&mut reverse, "Reverse");
                    });
                    ui.label(
                        RichText::new("The clip keeps its source In and Out: its length changes.").color(theme::MUTED),
                    );
                    if let Some(e) = &error {
                        ui.colored_label(theme::WARN, e);
                    }
                    if buttons(ui, "Apply", true) {
                        match self.run(ClipEdit::Speed(clip.clone(), percent / 100.0, reverse).into()) {
                            Ok(()) => done = true,
                            Err(e) => error = Some(e),
                        }
                    }
                });
                ClipDialog::Speed { clip, percent, reverse, error }
            }
        };
        if done {
            *keep = false;
        }
        Dialog::Clip(d)
    }
}
