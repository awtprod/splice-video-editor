//! The Text panel: what is said in the open sequence, or in the clip in the source monitor, as
//! running text. The word that plays is marked; a click goes to a word; words are selected and cut
//! out of the sequence, or put into it from the source; a double-click corrects one.
//!
//! An hour is ten thousand words, so only the paragraphs in view are laid out.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use egui::text::{CCursor, LayoutJob, TextFormat};
use egui::{Color32, Galley, Key, Modifiers, Pos2, Rect, RichText, Sense, Ui, Vec2, pos2, vec2};
use splice_model::{MediaId, Time};
use splice_speech::Word;
use splice_speech::find;

use super::heard::{Said, time};
use super::jobs::Source;
use super::{Do, Quote, Window, quoted};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::theme;

/// A pause this long is written into the text, ms.
const SHOWN: u32 = 1000;
/// Where the text begins, after the times.
const INDENT: f32 = 70.0;
const BETWEEN: f32 = 8.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Of {
    #[default]
    Sequence,
    Source,
}

/// The words that are shown, and whose they are.
#[derive(Clone)]
enum Text {
    Sequence(Arc<Said>),
    /// `first`: the number of the first of them in the transcript (a subclip has only some).
    Source {
        media: MediaId,
        source: Source,
        words: Arc<Vec<Word>>,
        first: usize,
    },
}

impl Text {
    fn words(&self) -> &[Word] {
        match self {
            Text::Sequence(s) => &s.words,
            Text::Source { words, .. } => words,
        }
    }

    /// The same text, not only the same words.
    fn is(&self, o: &Text) -> bool {
        match (self, o) {
            (Text::Sequence(a), Text::Sequence(b)) => Arc::ptr_eq(a, b),
            (Text::Source { words: a, .. }, Text::Source { words: b, .. }) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

struct Paragraph {
    words: Range<usize>,
    /// Laid out, once it has been in view: with where each word begins and ends in it.
    laid: Option<(Arc<Galley>, Vec<Range<usize>>)>,
    height: f32,
}

/// Where a clip begins in its file, and how long it is.
type Part = (Time, Time);

#[derive(Default)]
pub(super) struct Panel {
    pub of: Of,
    shown: Option<Text>,
    /// The transcript of the source, as it is shown.
    from: Option<(Arc<splice_speech::store::Transcript>, MediaId, Part, Text)>,
    width: f32,
    paragraphs: Vec<Paragraph>,
    /// The word a selection began at, and the one it goes to.
    selected: Option<(usize, usize)>,
    /// Keys are for the panel.
    active: bool,
    find: String,
    /// What was looked for, and where it is.
    matches: (String, Vec<Range<usize>>),
    at: usize,
    /// A word that is written differently.
    edits: Option<(usize, String)>,
    /// Where the text begins on the screen.
    origin: Pos2,
    /// A word that is to come into view.
    reveal: Option<usize>,
}

impl Panel {
    pub fn selection(&self) -> Option<Range<usize>> {
        self.selected.map(|(a, b)| a.min(b)..a.max(b) + 1)
    }

    fn show(&mut self, t: Text, width: f32) {
        let same = self.shown.as_ref().is_some_and(|s| s.is(&t));
        if same && self.width == width {
            return;
        }
        let words = t.words();
        if !same {
            (self.selected, self.edits, self.matches) = (None, None, Default::default());
            self.paragraphs =
                find::paragraphs(words).into_iter().map(|words| Paragraph { words, laid: None, height: 0.0 }).collect();
        }
        for p in &mut self.paragraphs {
            // (About; the ones in view are measured.)
            let letters: usize = words[p.words.clone()].iter().map(|w| w.text.len() + 1).sum();
            let rows = (letters as f32 * 7.0 / (width - INDENT).max(40.0)).ceil().max(1.0);
            (p.laid, p.height) = (None, rows * 18.0);
        }
        (self.shown, self.width) = (Some(t), width);
    }

    fn look(&mut self) {
        let words = self.shown.as_ref().map_or(&[][..], Text::words);
        if self.matches.0 != self.find {
            self.matches = (self.find.clone(), find::phrase(words, &self.find));
            self.at = 0;
        }
    }
}

fn lay(ui: &Ui, words: &[Word], r: &Range<usize>, width: f32) -> (Arc<Galley>, Vec<Range<usize>>) {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let format = |c: Color32| TextFormat { font_id: font.clone(), color: c, ..Default::default() };
    let mut job = LayoutJob::default();
    job.wrap.max_width = width;
    let (mut places, mut n) = (Vec::with_capacity(r.len()), 0);
    for i in r.clone() {
        let w = &words[i];
        let mut before = String::new();
        if i > r.start && !w.glued {
            before.push(' ');
        }
        let gap = i.checked_sub(1).map_or(0, |b| w.from.saturating_sub(words[b].to));
        if gap >= SHOWN {
            before.push_str(&format!("[{:.1} s] ", f64::from(gap) / 1000.0));
        }
        n += before.chars().count();
        job.append(&before, 0.0, format(theme::MUTED));
        let text = theme::shown(&w.text);
        let from = n;
        n += text.chars().count();
        places.push(from..n);
        // (What it is not sure of is worth a look.)
        job.append(&text, 0.0, format(if w.confidence < 0.4 { theme::WARN } else { theme::TEXT }));
    }
    (ui.fonts_mut(|f| f.layout_job(job)), places)
}

fn place_of(galley: &Galley, letters: &Range<usize>) -> Rect {
    let a = galley.pos_from_cursor(CCursor { index: letters.start.into(), prefer_next_row: true });
    let b = galley.pos_from_cursor(CCursor { index: letters.end.into(), prefer_next_row: false });
    if b.min.y > a.min.y + 1.0 {
        // (Longer than a line.)
        return Rect::from_min_max(a.min, pos2(galley.size().x, a.max.y));
    }
    Rect::from_min_max(a.min, pos2(b.max.x.max(a.min.x + 2.0), a.max.y))
}

impl SpliceApp {
    /// Whether keys are for words selected in the Text panel, which was clicked in last.
    pub(crate) fn words_selected(&self) -> bool {
        let p = &self.speech.panel;
        p.active && p.selected.is_some() && self.visible.contains(&crate::app::Tab::Text)
    }

    /// The keys that are for the Text panel while it was clicked in last.
    pub(crate) fn text_key(&mut self, key: Key, mods: Modifiers) -> Option<Command> {
        if !self.words_selected() || mods.any() {
            return None;
        }
        let p = &mut self.speech.panel;
        match key {
            Key::Delete | Key::Backspace if p.of == Of::Sequence => Some(Command::Speech(Do::CutSelected)),
            Key::Escape => {
                p.selected = None;
                Some(Command::Speech(Do::Close))
            }
            _ => None,
        }
    }

    pub(super) fn cut_selected(&mut self) -> Result<(), String> {
        let p = &self.speech.panel;
        let (Some(Text::Sequence(said)), Some(r)) = (p.shown.clone(), p.selection()) else {
            return Err("Select words in the Text panel first.".into());
        };
        // (Something else may have changed the sequence in this very frame.)
        if !Arc::ptr_eq(&said, &self.said()) {
            return Err("The text has changed. Select the words again.".into());
        }
        let goes = [r];
        said.locked(&goes)?;
        // (With the pauses in it: they are seen to be selected.)
        let cuts = said.cuts_whole(&goes, self.doc.project().frame_rate);
        let about = said.lanes(goes.clone());
        if let Some(i) = cuts.iter().find_map(|g| said.harmed(g, &|i| goes[0].contains(&i), &about)) {
            let (word, track) = (&said.words[i].text, said.track(i));
            return Err(format!("“{word}” is said on {track} meanwhile and would lose a part. Select it too."));
        }
        let ranges: Vec<(Time, Time)> = cuts.iter().map(|g| (g.from, g.to)).collect();
        self.cut_out(&ranges, &about)
    }

    /// What is shown, or why nothing is.
    fn text(&mut self) -> Result<Text, String> {
        if self.speech.panel.of == Of::Sequence {
            let said = self.said();
            return match said.words.is_empty() {
                false => Ok(Text::Sequence(said)),
                true if said.looking => Err("Looking for the transcripts…".into()),
                true if said.missing.is_empty() && said.media.is_empty() => {
                    Err("Nothing is heard in the sequence. Put clips with sound on the timeline.".into())
                }
                true => Err(self.nothing_said(&said)),
            };
        }
        let media = self.source.media.clone().ok_or("Open a clip in the source monitor to see what is said in it.")?;
        let (source, entry, shift) = self.transcript_of(&media)?;
        let Some(e) = entry else { return Err("Looking for the transcript…".into()) };
        let Some(t) = e.transcript else {
            return Err(match (e.trouble.clone(), e.changed()) {
                (Some(e), _) => e,
                (_, true) => "The file has changed since it was transcribed. Transcribe it again.".into(),
                _ if e.file.is_none() => "The file is not there. Relink it.".into(),
                _ => "This clip has no transcript yet.".into(),
            });
        };
        // (Of a subclip its part, by its own times; its edges can be changed.)
        let long = self.doc.project().media_by_id(&media).map_or(Time::ZERO, |m| m.duration);
        if let Some((from, of, part, text)) = &self.speech.panel.from
            && Arc::ptr_eq(from, &t)
            && *of == media
            && *part == (shift, long)
        {
            return Ok(text.clone());
        }
        let (words, first) = super::part(&t.words, shift, long);
        let text = Text::Source { media: media.clone(), source, words: Arc::new(words), first };
        if text.words().is_empty() {
            return Err("Nobody says anything in this clip.".into());
        }
        self.speech.panel.from = Some((t, media, (shift, long), text.clone()));
        Ok(text)
    }

    pub fn text_ui(&mut self, ui: &mut Ui) {
        let panel = ui.max_rect();
        if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|at| !panel.contains(at))) {
            self.speech.panel.active = false;
        }
        self.text_buttons(ui);
        if let Some(p) = self.speech.progress() {
            ui.horizontal(|ui| {
                ui.add(egui::ProgressBar::new(p.done as f32).desired_width(140.0).show_percentage());
                if ui.button("Cancel").clicked() {
                    self.pending.push(Command::Speech(Do::Cancel));
                }
                ui.add(egui::Label::new(RichText::new(theme::shown(&p.what)).small().color(theme::MUTED)).truncate());
            });
        }
        let text = match self.text() {
            Ok(t) => t,
            Err(why) => {
                self.speech.panel.shown = None;
                (self.speech.panel.selected, self.speech.panel.edits) = (None, None);
                ui.add_space(6.0);
                ui.label(RichText::new(why).color(theme::MUTED));
                return self.transcribe_button(ui, true);
            }
        };
        if let Text::Sequence(s) = &text
            && !s.missing.is_empty()
        {
            let n = s.missing.len();
            let files = if n == 1 { "1 file has".into() } else { format!("{n} files have") };
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{files} no transcript yet.")).small().color(theme::WARN));
                self.transcribe_button(ui, false);
            });
        }
        self.find_row(ui, text.clone());
        ui.separator();
        self.running_text(ui, &text);
    }

    fn anything_heard(&mut self) -> bool {
        let s = self.said();
        !s.missing.is_empty() || !s.media.is_empty()
    }

    fn transcribe_button(&mut self, ui: &mut Ui, large: bool) {
        let media = match self.speech.panel.of {
            Of::Sequence => Vec::new(),
            Of::Source => match &self.source.media {
                Some(m) => vec![m.clone()],
                None => return,
            },
        };
        let button = egui::Button::new("Transcribe");
        let button = if large { button.min_size(vec2(110.0, 26.0)) } else { button.small() };
        let any = self.speech.panel.of == Of::Source || self.anything_heard();
        if ui
            .add_enabled(any && !self.speech.busy(), button)
            .on_hover_text("Turn what is said into text, on this computer")
            .clicked()
        {
            self.pending.push(Command::Speech(Do::Transcribe { media, again: false }));
        }
    }

    fn text_buttons(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            let of = &mut self.speech.panel.of;
            ui.selectable_value(of, Of::Sequence, "Sequence").on_hover_text("What is said in the open sequence");
            ui.selectable_value(of, Of::Source, "Source").on_hover_text("What is said in the source monitor's clip");
            let of = *of;
            ui.separator();
            if of == Of::Sequence {
                let any = !self.said().words.is_empty();
                let mut item = |ui: &mut Ui, name: &str, hint: &str, w| {
                    let b = ui.add_enabled(any, egui::Button::new(name)).on_hover_text(hint).clicked();
                    if b {
                        self.pending.push(Command::Speech(Do::Show(w)));
                    }
                    b
                };
                ui.menu_button("Clean up", |ui| {
                    for (name, hint, w) in [
                        ("Remove fillers…", "Take out “um” and “uh”, after a look at the list", Window::Fillers),
                        ("Remove repeats…", "Take out what was said twice, after a look at the list", Window::Repeats),
                        ("Shorten pauses…", "Make long pauses shorter, after a look at the list", Window::Pauses),
                    ] {
                        if item(ui, name, hint, w) {
                            ui.close();
                        }
                    }
                });
                item(ui, "Captions…", "Write captions of what is said", Window::Captions);
            }
            ui.menu_button("More", |ui| {
                let media = match of {
                    Of::Sequence => Some(Vec::new()),
                    Of::Source => self.source.media.clone().map(|m| vec![m]),
                };
                let again = media.is_some() && !self.speech.busy();
                let button = ui.add_enabled(again, egui::Button::new("Transcribe again"));
                if button.on_hover_text("Words you have corrected stay as you wrote them").clicked() {
                    let media = media.unwrap_or_default();
                    self.pending.push(Command::Speech(Do::Transcribe { media, again: true }));
                    ui.close();
                }
                let mut show = |ui: &mut Ui, on: bool, name: &str, w| {
                    if ui.add_enabled(on, egui::Button::new(name)).clicked() {
                        self.pending.push(Command::Speech(Do::Show(w)));
                        ui.close();
                    }
                };
                show(ui, true, "Speech model and language…", Window::Model);
                ui.separator();
                let idle = !self.speech.busy();
                if of == Of::Source {
                    let one = idle && self.speech.panel.shown.is_some();
                    show(ui, one, "Delete this transcript…", Window::Delete);
                }
                show(ui, idle, "Delete all transcripts…", Window::DeleteAll);
            });
        });
    }

    fn find_row(&mut self, ui: &mut Ui, text: Text) {
        ui.horizontal_wrapped(|ui| {
            let l = ui.label("Find");
            let p = &mut self.speech.panel;
            let field = egui::TextEdit::singleline(&mut p.find).desired_width(110.0).char_limit(200);
            let r = ui.add(field).labelled_by(l.id);
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            p.look();
            let n = p.matches.1.len();
            let mut go = (r.changed() && n > 0).then_some(0);
            if !p.find.trim().is_empty() {
                let back = ui.add_enabled(n > 0, egui::Button::new("Previous").small()).clicked();
                let on = ui.add_enabled(n > 0, egui::Button::new("Next").small()).clicked() || (enter && n > 0);
                if on {
                    go = Some((p.at + 1) % n);
                } else if back {
                    go = Some((p.at + n - 1) % n);
                }
                let said = if n == 0 { "not said".into() } else { format!("{} of {n}", go.unwrap_or(p.at) + 1) };
                ui.add(egui::Label::new(RichText::new(said).small().color(theme::MUTED)).extend());
                if enter {
                    // (Enter again finds the next.)
                    r.request_focus();
                }
            }
            if let Some(i) = go {
                p.at = i;
                let found = p.matches.1[i].clone();
                (p.selected, p.reveal) = (Some((found.start, found.end - 1)), Some(found.start));
                self.go_to_word(&text, found.start);
            }
            ui.separator();
            let selected = self.speech.panel.selection();
            let n = selected.as_ref().map_or(0, Range::len);
            match &text {
                Text::Sequence(_) => {
                    let cut = ui.add_enabled(n > 0, egui::Button::new("Cut out").small());
                    let hint = "Take the selected words out and close the gap, as Extract does (Delete)";
                    if cut.on_hover_text(hint).on_disabled_hover_text("Select words first").clicked() {
                        self.pending.push(Command::Speech(Do::CutSelected));
                    }
                }
                Text::Source { media, words, .. } => {
                    let at = Some(self.doc.editor.time);
                    for (name, hint, at) in [
                        ("Insert words", "Put the selected words in at the playhead", at),
                        ("Append words", "Put the selected words at the end of the sequence", None),
                    ] {
                        let b = ui.add_enabled(n > 0, egui::Button::new(name).small()).on_hover_text(hint);
                        if let (true, Some(r)) = (b.clicked(), &selected) {
                            let (from, to) = quoted(words, r);
                            let quotes = vec![Quote { media: media.clone(), from: time(from), to: time(to) }];
                            self.pending.push(Command::Speech(Do::Quotes { quotes, at }));
                        }
                    }
                }
            }
            if n > 0 {
                let of = if n == 1 { "1 word".into() } else { format!("{n} words") };
                ui.add(egui::Label::new(RichText::new(of).small().color(theme::MUTED)).extend());
            }
        });
    }

    fn go_to_word(&mut self, text: &Text, word: usize) {
        let Some(w) = text.words().get(word) else { return };
        self.pending.push(match text {
            // (On the first frame that is all of the word's.)
            Text::Sequence(_) => {
                let rate = self.doc.project().frame_rate;
                Command::Seek(rate.frames(rate.frame_ceil(time(w.from))))
            }
            // (The monitor shows a subclip in its file's own time.)
            Text::Source { .. } => Command::SourceSeek(time(w.from) + self.source.shift),
        });
    }

    fn running_text(&mut self, ui: &mut Ui, text: &Text) {
        let width = (ui.available_width() - 14.0).max(120.0);
        self.speech.panel.show(text.clone(), width);
        let (now, plays) = match text {
            Text::Sequence(_) => (self.doc.editor.time, self.transport.rate != 0.0),
            Text::Source { .. } => (self.source.position() - self.source.shift, false),
        };
        let words = text.words();
        let now = (now.as_secs_f64() * 1000.0).round() as u32;
        let next = words.partition_point(|w| w.to <= now);
        let playing = words.get(next).filter(|w| w.from <= now).map(|_| next);
        let tc = self.doc.project().timecode();
        let source = &self.source;
        let stamp =
            |t: Time| if matches!(text, Text::Source { .. }) { source.timecode(t + source.shift) } else { tc.label(t) };
        // (Whose words they are is worth saying where more than one track speaks.)
        let tracks = match text {
            Text::Sequence(s) => {
                let all: std::collections::BTreeSet<_> = s.of.iter().map(|o| s.clips[o.clip as usize].track).collect();
                (all.len() > 1).then_some(s)
            }
            Text::Source { .. } => None,
        };
        let p = &mut self.speech.panel;
        if plays && p.reveal.is_none() {
            p.reveal = playing;
        }
        let selection = p.selection();
        let found: HashMap<usize, ()> =
            p.matches.1.iter().take(2000).flat_map(|r| r.clone()).map(|i| (i, ())).collect();
        // Which word is under the pointer.
        let mut under: Option<usize> = None;
        let mut commands = Vec::new();
        let out =
            egui::ScrollArea::vertical().id_salt("text").auto_shrink([false, false]).show_viewport(ui, |ui, view| {
                let total: f32 = p.paragraphs.iter().map(|q| q.height + BETWEEN).sum();
                let (area, _) = ui.allocate_exact_size(vec2(width, total.max(1.0)), Sense::hover());
                let response =
                    ui.interact(area.intersect(ui.clip_rect()), ui.scope_id().with("words"), Sense::click_and_drag());
                let pointer = ui.input(|i| i.pointer.interact_pos());
                p.origin = area.min;
                let mut y = area.min.y;
                for q in &mut p.paragraphs {
                    let top = y - area.min.y;
                    let wanted = p.reveal.filter(|w| q.words.contains(w));
                    if wanted.is_none() && (top + q.height < view.min.y - 200.0 || top > view.max.y + 200.0) {
                        y += q.height + BETWEEN;
                        continue;
                    }
                    if q.laid.is_none() {
                        let laid = lay(ui, words, &q.words, width - INDENT);
                        q.height = laid.0.size().y;
                        q.laid = Some(laid);
                    }
                    let (galley, places) = q.laid.as_ref().expect("laid out");
                    let at = pos2(area.min.x + INDENT, y);
                    let place = |i: usize| place_of(galley, &places[i - q.words.start]).translate(at.to_vec2());
                    for i in q.words.clone() {
                        let selected = selection.as_ref().is_some_and(|s| s.contains(&i));
                        let color = if Some(i) == playing {
                            theme::ACCENT.gamma_multiply(0.6)
                        } else if selected {
                            theme::ACCENT.gamma_multiply(0.28)
                        } else if found.contains_key(&i) {
                            theme::MARK_RANGE
                        } else {
                            continue;
                        };
                        ui.painter().rect_filled(place(i).expand2(vec2(1.0, 0.0)), 2.0, color);
                    }
                    let own = Rect::from_min_size(at, galley.size());
                    let first = &words[q.words.start];
                    let mut label = stamp(time(first.from));
                    if let Some(s) = tracks {
                        label = format!("{}\n{label}", s.clips[s.of[q.words.start].clip as usize].track);
                    }
                    ui.painter().text(
                        pos2(area.min.x, y + 2.0),
                        egui::Align2::LEFT_TOP,
                        label,
                        egui::FontId::monospace(9.0),
                        theme::MUTED,
                    );
                    ui.painter().galley(at, galley.clone(), theme::TEXT);
                    let id = ui.scope_id().with(("paragraph", q.words.start));
                    let said = || egui::WidgetInfo::labeled(egui::accesskit::Role::Label, true, galley.text());
                    ui.interact(own, id, Sense::hover()).widget_info(said);
                    if let Some(at) =
                        pointer.filter(|at| at.y >= y - BETWEEN / 2.0 && at.y < y + q.height + BETWEEN / 2.0)
                    {
                        under = nearest(galley, places, at - own.min).map(|i| q.words.start + i);
                    }
                    if let Some(w) = wanted {
                        p.reveal = None;
                        let r = place(w);
                        if !ui.clip_rect().shrink(12.0).contains_rect(r) {
                            ui.scroll_to_rect(r.expand2(vec2(0.0, 60.0)), None);
                        }
                    }
                    if let Some((w, new)) = p.edits.as_mut().filter(|e| q.words.contains(&e.0)) {
                        let r = place(*w);
                        let r = Rect::from_min_size(
                            r.min - vec2(4.0, 2.0),
                            Vec2::new((r.width() + 60.0).max(110.0), r.height() + 4.0),
                        );
                        let field = egui::TextEdit::singleline(new).char_limit(splice_speech::words::LONGEST);
                        let r = ui.put(r, field.id_salt("correct-word"));
                        r.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::accesskit::Role::TextInput, true, "Correct the word")
                        });
                        if ui.input(|i| i.key_pressed(Key::Escape)) {
                            p.edits = None;
                        } else if r.lost_focus() {
                            let (w, new) = p.edits.take().expect("it is there");
                            if new != words[w].text {
                                commands.push((w, new));
                            }
                        } else {
                            r.request_focus();
                        }
                    }
                    y += q.height + BETWEEN;
                }
                response
            });
        let r = out.inner;
        if let Some(i) = under.filter(|_| r.hovered()) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
            let w = &words[i];
            if w.confidence < 0.4 {
                r.clone().on_hover_text_at_pointer(format!(
                    "Heard with {:.0}% certainty. Double-click to correct it.",
                    w.confidence * 100.0
                ));
            }
        }
        let pressed = r.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed());
        if pressed || r.clicked() || r.dragged() {
            let p = &mut self.speech.panel;
            p.active = true;
            if let Some(i) = under {
                let extends = ui.input(|i| i.modifiers.shift) || (!pressed && p.selected.is_some());
                p.selected = Some(match p.selected.filter(|_| extends) {
                    Some((from, _)) => (from, i),
                    None => (i, i),
                });
            }
        }
        // (egui counts clicks by time alone: a double click soon after "Next" is a triple one.)
        if (r.double_clicked() || r.triple_clicked())
            && let Some(i) = under
        {
            self.speech.panel.edits = Some((i, words[i].text.clone()));
        } else if r.clicked()
            && let Some(i) = under
        {
            self.go_to_word(text, i);
        }
        for (i, new) in commands {
            let (source, word) = match text {
                Text::Sequence(s) => (s.sources[s.of[i].source as usize].clone(), s.of[i].word as usize),
                Text::Source { source, first, .. } => (source.clone(), first + i),
            };
            self.pending.push(Command::Speech(Do::Correct { source, word, text: new }));
        }
    }

    /// Where a word is on the screen, once its paragraph has been in view (tests).
    pub fn text_word_at(&self, word: usize) -> Option<Pos2> {
        let mut at = self.speech.panel.origin + vec2(INDENT, 0.0);
        for q in &self.speech.panel.paragraphs {
            if q.words.contains(&word) {
                let (galley, places) = q.laid.as_ref()?;
                return Some(at + place_of(galley, &places[word - q.words.start]).center().to_vec2());
            }
            at.y += q.height + BETWEEN;
        }
        None
    }

    /// The selected words (tests).
    pub fn text_selection(&self) -> Option<Range<usize>> {
        self.speech.panel.selection()
    }
}

/// The word nearest to a place in a paragraph.
fn nearest(galley: &Galley, places: &[Range<usize>], at: Vec2) -> Option<usize> {
    let c: usize = galley.cursor_from_pos(at).index.into();
    let i = places.partition_point(|p| p.end < c).min(places.len().checked_sub(1)?);
    // (Between two words it is the one it is over.)
    let next = (i + 1).min(places.len() - 1);
    Some(if place_of(galley, &places[next]).contains(at.to_pos2()) { next } else { i })
}

/// How long a stretch of a text is, for a person.
pub(super) fn long(t: Time) -> String {
    let s = t.as_secs_f64();
    if s >= 90.0 { format!("{:.0} min {:02.0} s", (s / 60.0).floor(), s % 60.0) } else { format!("{s:.1} s") }
}
