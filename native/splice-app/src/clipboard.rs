//! Cut, copy, paste and the other everyday edits of selected clips, as commands: every one is an
//! operation of `splice-model` run through [`SpliceApp::edit`], and the same call tells the
//! menus why it is not possible now ([`SpliceApp::why_not`]).
//!
//! The clip clipboard is the application's own: it outlives the project it was filled from, so
//! clips paste into another project with the media they use. A line of text ([`clips_line`]) goes
//! on the system clipboard with it, for other programs to paste. The timeline takes nothing but
//! clips, so a paste there pastes the copied ones whatever was copied since, with one exception:
//! that line from another Splice window, whose clips are the ones meant and cannot come over
//! ([`SpliceApp::paste`]).

use std::collections::HashMap;
use std::hash::{BuildHasher as _, Hasher as _, RandomState};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Event, Key, Modifiers};
use splice_model::edit::attributes::{Attributes, paste_what_fits, retime};
use splice_model::edit::clipboard::{ClipSet, PasteMode, Pasted, Target, copy_clips, duplicate_clips, paste_clips};
use splice_model::edit::ops::{self, ClipPatch, Ctx, Outcome};
use splice_model::edit::sequence::{Besides, Moved, SequenceSettings, besides, set_sequence};
use splice_model::edit::{Ids, replace};
use splice_model::schema::{ClipKind, Media};
use splice_model::{ClipId, MediaId, ModelError, Time, ValidProject};

use crate::app::SpliceApp;
use crate::commands::{Command, SelectMode};
use crate::keymap::Action;

/// How long an inserted freeze frame is.
pub const FREEZE_LENGTH: Time = Time::from_secs(2);

/// The copied clips.
#[derive(Default)]
pub struct ClipClipboard {
    pub set: Option<Arc<ClipSet>>,
    /// The document they came from ([`SpliceApp::generation`]).
    document: u64,
    /// Text on its way to the system clipboard.
    announce: Option<String>,
    /// Another window's clips ([`clips_id`]) that [`PASTE_AGAIN`] was last said about.
    refused: Option<u64>,
    /// The last message about a paste into a text field.
    told: Option<String>,
}

/// An edit of timeline clips or of the sequence itself.
#[derive(Clone, Debug, PartialEq)]
pub enum ClipEdit {
    Cut(Vec<ClipId>),
    Copy(Vec<ClipId>),
    /// The copied clips at the playhead.
    Paste(PasteMode),
    /// Copies right after the clips.
    Duplicate(Vec<ClipId>),
    /// The copied clip's attributes on these clips.
    Attributes(Vec<ClipId>, Attributes),
    /// This clip's attributes on those, whatever is copied.
    AttributesOf(ClipId, Vec<ClipId>, Attributes),
    /// Play backwards, or not.
    Reverse(ClipId, bool),
    /// A constant speed (1: normal) and direction.
    Speed(ClipId, f64, bool),
    /// Hold the frame at the playhead from there to the clip's end.
    Freeze(ClipId),
    /// Two seconds of the frame at the playhead, the rest moved along.
    InsertFreeze(ClipId),
    /// The source monitor's clip in place of this one's source.
    Replace(ClipId),
    /// This media item, from this time in it on (its In mark if not given), in place of the clip's
    /// source.
    ReplaceWith(ClipId, MediaId, Option<Time>),
    /// The sequence's size, rate and timecode.
    Sequence(Box<SequenceSettings>),
}

/// What an edit made, for the selection and the status bar.
#[derive(Default)]
struct Made {
    pasted: Pasted,
    held: Option<ClipId>,
    silent: bool,
    left_out: usize,
    moved: Vec<Moved>,
    besides: Besides,
}

/// What the edits read besides the project.
struct Surroundings {
    set: Option<Arc<ClipSet>>,
    same_document: bool,
    open: Vec<String>,
    source: Option<MediaId>,
}

/// What is said of masks made from the picture that were not pasted on a clip that has none.
pub(crate) fn left_out(n: usize) -> String {
    let what = match n {
        0 => return String::new(),
        1 => "A depth or subject mask was".to_string(),
        n => format!("{n} depth or subject masks were"),
    };
    format!(" {what} left out: an adjustment clip or a title has no picture of its own to make one from.")
}

impl Surroundings {
    fn copied(&self) -> splice_model::Result<&ClipSet> {
        self.set
            .as_deref()
            .ok_or_else(|| ModelError::new(splice_model::Code::InvalidArgument, "Copy clips on the timeline first."))
    }

    /// Runs `edit` on `p`.
    fn apply(&self, edit: &ClipEdit, p: &ValidProject, ctx: Ctx, ids: &mut Ids, made: &mut Made) -> Outcome {
        let target = Target { same_document: self.same_document, open: &self.open };
        let now = ctx.time;
        match edit {
            ClipEdit::Copy(clips) => copy_clips(p, clips, ctx.linking).map(|_| None),
            ClipEdit::Cut(clips) => {
                let set = copy_clips(p, clips, ctx.linking)?;
                let all: Vec<ClipId> = set.clips.iter().map(|c| c.id.clone()).collect();
                ops::delete_clips(p, &all, false, ctx, ids)
            }
            ClipEdit::Paste(mode) => paste_clips(p, self.copied()?, *mode, target, ctx, ids, &mut made.pasted),
            ClipEdit::Duplicate(clips) => duplicate_clips(p, clips, target, ctx, ids, &mut made.pasted),
            ClipEdit::Attributes(clips, what) if self.same_document => {
                paste_what_fits(p, self.copied()?, clips, *what, ctx, &mut made.left_out)
            }
            ClipEdit::Attributes(clips, what) => {
                paste_what_fits(p, &self.copied()?.elsewhere(), clips, *what, ctx, &mut made.left_out)
            }
            ClipEdit::AttributesOf(from, to, what) => {
                let set = copy_clips(p, std::slice::from_ref(from), false)?;
                paste_what_fits(p, &set, to, *what, ctx, &mut made.left_out)
            }
            ClipEdit::Reverse(id, on) => {
                ops::update_clip(p, id, &ClipPatch { reverse: Some(*on), ..Default::default() }, ctx)
            }
            ClipEdit::Speed(id, speed, back) => retime(p, id, *speed, *back, ctx),
            ClipEdit::Freeze(id) => replace::freeze_from(p, id, now, ctx, ids, &mut made.held),
            ClipEdit::InsertFreeze(id) => replace::insert_freeze(p, id, now, FREEZE_LENGTH, ctx, ids, &mut made.held),
            ClipEdit::Replace(id) => match &self.source {
                Some(media) => replace::replace_clip(p, id, media, ctx, &mut made.silent),
                None => splice_model::error::fail(
                    splice_model::Code::InvalidArgument,
                    "Open the new clip in the source monitor first.",
                ),
            },
            ClipEdit::ReplaceWith(id, media, from) => {
                replace::replace_clip_from(p, id, media, *from, ctx, &mut made.silent)
            }
            ClipEdit::Sequence(s) => {
                let next = set_sequence(p, s, ctx, &mut made.moved)?;
                made.besides = next.as_ref().map(|n| besides(p, n)).unwrap_or_default();
                Ok(next)
            }
        }
    }
}

const OTHER_WINDOW: &str = "Clips cannot be pasted between two Splice windows; these were copied in the other one.";
/// The same where there are clips to paste.
const PASTE_AGAIN: &str = "Clips cannot be pasted between two Splice windows; these were copied in the other one. Paste again to paste this window's own.";

/// What the system clipboard says of copied clips: "2 clips from Splice: a.mov [clips 0f…]". The
/// number is this copy's own: it tells the line from another window's, and from ordinary text.
fn clips_line(set: &ClipSet) -> String {
    let id = RandomState::new().build_hasher().finish();
    format!("{} from Splice: {} [clips {id:016x}]", count(set.clips.len()), names(set)).replace(char::is_control, " ")
}

/// The number of a [`clips_line`]; `None`: `text` is any other.
pub(crate) fn clips_id(text: &str) -> Option<u64> {
    let (count, rest) = text.split_once(" from Splice: ")?;
    count.strip_suffix(" clips").or(count.strip_suffix(" clip"))?.parse::<usize>().ok()?;
    let id = rest.strip_suffix(']')?.rsplit_once(" [clips ")?.1;
    let ours = id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) && !text.contains(char::is_control);
    u64::from_str_radix(id, 16).ok().filter(|_| ours)
}

fn names(set: &ClipSet) -> String {
    let mut all: Vec<&str> = Vec::new();
    for c in &set.clips {
        let media = set.media.iter().find(|m| Some(&m.id) == c.media_id.as_ref());
        if let Some(name) = media.map(|m| m.name.as_str()).or(crate::roll_ui::short_name(c))
            && !all.contains(&name)
        {
            all.push(name);
        }
    }
    let more = if all.len() > 3 { ", …" } else { "" };
    all.truncate(3);
    all.join(", ") + more
}

fn count(n: usize) -> String {
    format!("{n} clip{}", if n == 1 { "" } else { "s" })
}

/// What a new rate changes besides clips, in a line.
pub(crate) fn also_changed(b: &Besides) -> Option<String> {
    let some =
        |n: usize, one: &str, what: &str| (n > 0).then(|| format!("{n} {one}{} {what}", if n == 1 { "" } else { "s" }));
    let marks = match (b.marks_dropped, b.marks_moved) {
        (true, _) => Some("In and Out dropped".to_string()),
        (_, true) => Some("In and Out moved".to_string()),
        _ => None,
    };
    let list: Vec<String> = [some(b.transitions, "transition", "shorter"), some(b.markers, "marker", "moved"), marks]
        .into_iter()
        .flatten()
        .collect();
    (!list.is_empty()).then(|| format!("Also: {}.", list.join(", ")))
}

impl SpliceApp {
    /// `set` with the files this project has already named as it names them (relative to its
    /// folder, say), so that they are found to be the same.
    fn named_as_here(&self, set: &Arc<ClipSet>) -> Arc<ClipSet> {
        let Some(base) = self.doc.base_dir().map(crate::document::resolved) else { return set.clone() };
        let mut here: HashMap<PathBuf, &Arc<Media>> = HashMap::new();
        for m in &self.doc.project().media {
            if let Some(file) = crate::document::relative_file(&m.src, &base) {
                here.entry(file).or_insert(m);
            }
        }
        let mut set = set.clone();
        if !here.is_empty() {
            for m in &mut Arc::make_mut(&mut set).media {
                if let Some(o) = here.get(Path::new(&m.src)) {
                    let m = Arc::make_mut(m);
                    (m.src, m.path, m.original_src) = (o.src.clone(), o.path.clone(), o.original_src.clone());
                }
            }
        }
        set
    }

    fn surroundings(&self) -> Surroundings {
        let same_document = self.clips.document == self.generation;
        Surroundings {
            set: self.clips.set.as_ref().map(|s| if same_document { s.clone() } else { self.named_as_here(s) }),
            same_document,
            open: self.doc.nests.iter().filter_map(|f| f.sequence.clone()).collect(),
            source: self.source.media.clone(),
        }
    }

    /// Runs one of the clip edits.
    pub fn clip_edit(&mut self, edit: ClipEdit) -> Result<(), String> {
        let around = self.surroundings();
        // Copied first: a cut deletes what it copies.
        let copied = match &edit {
            ClipEdit::Copy(ids) | ClipEdit::Cut(ids) => {
                Some(copy_clips(self.doc.project(), ids, self.prefs.linked_selection).map_err(|e| e.message)?)
            }
            _ => None,
        };
        let mut made = Made::default();
        let before = self.doc.project().clone();
        let changed = self.edit(|p, ctx, ids| around.apply(&edit, p, ctx, ids, &mut made))?;
        if let Some(mut set) = copied {
            let base = self.doc.base_dir().map(crate::document::resolved);
            for m in &mut set.media {
                name_files_in_full(Arc::make_mut(m), base.as_deref());
            }
            let n = count(set.clips.len());
            self.clips = ClipClipboard {
                announce: Some(clips_line(&set)),
                set: Some(Arc::new(set)),
                document: self.generation,
                refused: None,
                told: self.clips.told.take(),
            };
            self.notify(format!("{} {n}.", if changed { "Cut" } else { "Copied" }));
            self.note_untitled(&before);
            return Ok(());
        }
        let frame = self.doc.project().frame_rate;
        // (With a clip of this sequence, all it follows is here.)
        let of_elsewhere = matches!(edit, ClipEdit::Attributes(..)) && !around.same_document;
        match edit {
            ClipEdit::Paste(_) | ClipEdit::Duplicate(_) => {
                let n = count(made.pasted.clips.len());
                // Ready for the next one, as after an insert from the source monitor.
                if matches!(edit, ClipEdit::Paste(_)) {
                    self.doc.editor.time = frame.frames(frame.frame_ceil(made.pasted.end));
                    self.timeline.reveal(self.doc.editor.time);
                }
                self.select(made.pasted.clips, SelectMode::Replace);
                self.probe_new_media();
                self.ask_in_nests(&|m| before.media_by_id(&m.id).is_none());
                let brought = match made.pasted.media.len() {
                    0 => String::new(),
                    1 => format!(" {} came along into the bins.", made.pasted.media[0]),
                    k => format!(" {k} media items came along into the bins."),
                };
                let verb = if matches!(edit, ClipEdit::Paste(_)) { "Pasted" } else { "Duplicated" };
                let kept: String = made.pasted.read_otherwise.iter().map(|k| format!(" {k}")).collect();
                let p = self.doc.project();
                let names = made.pasted.let_go.iter().filter_map(|id| p.clip(id));
                let names: Vec<String> = names.map(|c| crate::agent::tools::clip_name(p, c)).collect();
                let why = "what it followed was not copied with it, and is not in this sequence";
                let gone = crate::following::said_let_go(&names, why).map(|s| format!(" {s}")).unwrap_or_default();
                self.notify(format!("{verb} {n}.{brought}{kept}{gone}"));
            }
            ClipEdit::Attributes(ids, what) | ClipEdit::AttributesOf(_, ids, what) => {
                let n = count(ids.len());
                let from = around.set.as_deref().filter(|_| of_elsewhere);
                let from = from.and_then(|s| splice_model::edit::attributes::sources(s).0);
                let gone = from.filter(|c| {
                    what.motion && c.follow.is_some()
                        || what.effects && splice_model::follow::any(c) && c.follow.is_none()
                });
                let said = if changed {
                    let gone = gone.map_or(
                        "",
                        |_| " What the copied clip follows is not in this project: nothing follows it here.",
                    );
                    format!("Pasted attributes on {n}.{gone}")
                } else {
                    "These clips have those attributes already.".into()
                };
                self.notify(format!("{said}{}", left_out(made.left_out)));
                self.note_uncovered(&before);
                self.note_unclicked(&before);
            }
            ClipEdit::Freeze(_) | ClipEdit::InsertFreeze(_) => {
                self.select(made.held.into_iter().collect(), SelectMode::Replace);
                self.notify("Froze the frame at the playhead. Remove the speed ramp under Effects to play it again.");
            }
            ClipEdit::Replace(_) | ClipEdit::ReplaceWith(..) => {
                let with = if let ClipEdit::ReplaceWith(_, m, _) = edit { Some(m) } else { around.source };
                let name =
                    with.and_then(|m| self.doc.project().media_by_id(&m).map(|m| m.name.clone())).unwrap_or_default();
                let sound = if made.silent { " It has no sound: the old sound stays, unlinked." } else { "" };
                self.notify(format!("Replaced the clip with {name}.{sound}"));
                self.note_unclicked(&before);
            }
            ClipEdit::Sequence(_) if changed => {
                self.program_rerender();
                let moved = match made.moved.len() {
                    0 => String::new(),
                    n => format!(" {} moved to the nearest new frame.", count(n)),
                };
                let also = also_changed(&made.besides).map(|s| format!(" {s}")).unwrap_or_default();
                self.notify(format!("Changed the sequence settings.{moved}{also}"));
            }
            _ => {}
        }
        self.inspector.clip = None;
        Ok(())
    }

    /// Why `edit` would be refused now (`None`: it would not).
    pub fn why_not(&self, edit: &ClipEdit) -> Option<String> {
        self.dry_run(|p, ctx, ids| self.surroundings().apply(edit, p, ctx, ids, &mut Made::default()))
    }

    /// Runs an operation without keeping its result: why it would be refused.
    pub(crate) fn dry_run(&self, f: impl FnOnce(&ValidProject, Ctx, &mut Ids) -> Outcome) -> Option<String> {
        let e = &self.doc.editor;
        let ctx = Ctx {
            time: e.time,
            selected: e.selected.as_deref(),
            linking: self.prefs.linked_selection,
            block: e.edit_block.as_deref(),
        };
        f(self.doc.project(), ctx, &mut e.ids.clone()).err().map(ModelError::shown)
    }

    /// Which clips new sequence settings would move and what else they change, or why they are
    /// refused.
    pub(crate) fn sequence_check(&self, s: &SequenceSettings) -> Result<(Vec<Moved>, Besides), String> {
        let mut made = Made::default();
        let edit = ClipEdit::Sequence(Box::new(s.clone()));
        match self.dry_run(|p, ctx, ids| self.surroundings().apply(&edit, p, ctx, ids, &mut made)) {
            Some(why) => Err(why),
            None => Ok((made.moved, made.besides)),
        }
    }

    /// The picture clip an edit "at the playhead" is about: a selected one there, else the top
    /// one there, else the selected one.
    pub(crate) fn picture_at_playhead(&self) -> Option<ClipId> {
        let (p, t) = (self.doc.project(), self.doc.editor.time);
        let picture = |id: &&ClipId| p.clip(id).is_some_and(|c| c.kind == ClipKind::Video);
        let here = |id: &&ClipId| p.clip(id).is_some_and(|c| c.start <= t && t < c.end());
        let selected = || self.selection.iter().filter(picture);
        selected()
            .find(here)
            .cloned()
            .or_else(|| splice_model::edit::clip_at(p, &ClipKind::Video, t).map(|c| c.id.clone()))
            .or_else(|| selected().next().cloned())
    }

    /// The selected clip a replace is about: the picture of a linked pair.
    pub(crate) fn clip_to_replace(&self) -> Option<ClipId> {
        let p = self.doc.project();
        let kind = |id: &&ClipId| p.clip(id).is_some_and(|c| c.kind == ClipKind::Video);
        self.selection.iter().find(kind).or_else(|| self.selection.iter().next()).cloned()
    }

    /// Runs the clip edits' keyboard actions.
    pub(crate) fn clip_action(&mut self, a: Action) -> Result<(), String> {
        let selected: Vec<ClipId> = self.selection.iter().cloned().collect();
        let edit = match a {
            a if a.pastes_clips() => {
                return match &self.system {
                    Some(s) => {
                        s.ask(a);
                        Ok(())
                    }
                    None => self.paste(a, None),
                };
            }
            Action::Cut => ClipEdit::Cut(selected),
            Action::Copy => ClipEdit::Copy(selected),
            Action::Duplicate => ClipEdit::Duplicate(selected),
            Action::FreezeFrame => {
                ClipEdit::Freeze(self.picture_at_playhead().ok_or("Move the playhead over a picture clip.")?)
            }
            Action::InsertFreezeFrame => {
                ClipEdit::InsertFreeze(self.picture_at_playhead().ok_or("Move the playhead over a picture clip.")?)
            }
            Action::ReplaceClip => {
                ClipEdit::Replace(self.clip_to_replace().ok_or("Select the clip on the timeline to replace.")?)
            }
            Action::SequenceSettings => {
                self.ask_sequence_settings();
                return Ok(());
            }
            _ => return Ok(()),
        };
        self.clip_edit(edit)
    }

    /// Runs one of the pastes of copied clips. Clips copied since in another window (their
    /// [`clips_id`]) stop it, until it is asked for again while the message shows.
    pub(crate) fn paste(&mut self, a: Action, others: Option<u64>) -> Result<(), String> {
        if others.is_some() && self.clips.set.is_none() {
            return Err(OTHER_WINDOW.into());
        }
        if others.is_some() {
            let told = self.status.as_ref().is_some_and(|s| s.text == PASTE_AGAIN);
            if !told || self.clips.refused != others {
                self.clips.refused = others;
                return Err(PASTE_AGAIN.into());
            }
        }
        match a {
            Action::PasteInsert => self.clip_edit(ClipEdit::Paste(PasteMode::Insert)),
            Action::PasteAttributes => self.ask_attributes(),
            _ => self.clip_edit(ClipEdit::Paste(PasteMode::Overwrite)),
        }
    }

    /// Takes what the system clipboard answered to pastes chosen from a menu.
    pub(crate) fn take_clipboard_answers(&mut self) {
        let Some(s) = &self.system else { return };
        let (answers, notice) = (s.answers(), s.notice());
        self.pending.extend(answers.into_iter().map(|(a, text)| Command::Paste(a, clips_id(&text))));
        match notice {
            // One that pasted takes away what the last one could not do.
            Some(n) if n.is_empty() => drop(self.status.take_if(|s| self.clips.told.as_ref() == Some(&s.text))),
            Some(n) => {
                self.clips.told = Some(n.clone());
                self.notify_error(n);
            }
            None => {}
        }
    }

    /// Probes media that came with pasted clips.
    fn probe_new_media(&mut self) {
        let new: Vec<_> = self
            .doc
            .project()
            .media
            .iter()
            .filter(|m| !self.probed.contains_key(&m.id))
            .filter_map(|m| self.resolve_media(m).map(|f| (m.id.clone(), f.path)))
            .collect();
        for (id, path) in new {
            self.prober.probe(path, Some(id));
        }
    }

    /// Puts the copied clips' line of text on the system clipboard, and tells it which keys
    /// paste clips in the next frame.
    pub(crate) fn announce_copy(&mut self, ctx: &egui::Context) {
        if let Some(s) = &self.system {
            s.keys_are(self.dialog.is_none().then(|| self.keymap.clone()));
        }
        if let Some(text) = self.clips.announce.take() {
            if let Some(s) = &self.system {
                s.clips_are(&text);
            }
            ctx.copy_text(text);
        }
        if self.system.as_ref().is_some_and(|s| s.asking()) {
            ctx.request_repaint();
        }
    }
}

/// The key press behind a clipboard event: the window system reports Ctrl+C, Ctrl+X and Ctrl+V
/// (and Shift+Delete on Windows) as copy, cut and paste, not as keys.
pub fn as_key(e: &Event, held: Modifiers) -> Option<(Key, Option<Key>, Modifiers)> {
    Some(match e {
        Event::Copy => (Key::C, None, Modifiers::COMMAND),
        Event::Cut if held.shift && !held.command => (Key::Delete, None, Modifiers::SHIFT),
        Event::Cut => (Key::X, None, Modifiers::COMMAND),
        Event::Paste(_) => (Key::V, None, Modifiers::COMMAND),
        _ => return None,
    })
}

/// Names `m`'s files (and those of a sequence nested in it) by their whole paths, so they are the
/// same files from any project's folder.
fn name_files_in_full(m: &mut Media, base: Option<&Path>) {
    if let Some(base) = base {
        let full = |v: &str| Some(crate::document::relative_file(v, base)?.to_string_lossy().into_owned());
        if let Some(r) = splice_model::edit::session::renamed(m, &full) {
            *m = r;
        }
    }
    for inner in m.nested_project.iter_mut().flat_map(|n| &mut n.media) {
        name_files_in_full(Arc::make_mut(inner), base);
    }
}

impl From<ClipEdit> for Command {
    fn from(e: ClipEdit) -> Command {
        Command::Clip(e)
    }
}
