//! The windows of speech to text: the model that is fetched once, the lists of what is taken out,
//! ticked first, and the captions' shape.

use std::ops::Range;
use std::sync::Arc;

use egui::{ComboBox, DragValue, ProgressBar, RichText, Ui};
use splice_model::schema::TrackRef;
use splice_model::{Time, ValidProject};
use splice_speech::captions::{LETTERS, LINES, SPEED, Shape};
use splice_speech::find::{self, Pause};
use splice_speech::models::{MODELS, PLACE};

use super::heard::{Doubt, Gone, Said, cuts_of, time};
use super::panel::long;
use super::{Do, LANGUAGES, Window, found, from_to};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::number::ByHand as _;
use crate::theme;

/// Something that can be taken out, or be made shorter.
struct Row {
    words: Range<usize>,
    text: String,
    /// What is said before and after it.
    before: String,
    after: String,
    /// Why it is not ticked by itself, whatever else is.
    own: Option<Doubt>,
    /// Why it is to be looked at first, as things are ticked now.
    doubt: Option<Doubt>,
    pause: Option<Pause>,
    /// What goes with it, from when to when.
    cuts: Vec<Gone>,
    /// The clips that go entirely.
    removes: Vec<String>,
}

/// What the ticks were when it was worked out what goes, and how much of a pause stays.
type Planned = (Vec<bool>, u32);

pub(super) struct Lists {
    of: Option<(Arc<Said>, Window, u32)>,
    rows: Vec<Row>,
    ticks: Vec<bool>,
    planned: Option<Planned>,
    /// What is cut out, and which tracks it is about.
    ranges: Vec<(Time, Time)>,
    about: Vec<TrackRef>,
    longer: f64,
    left: f64,
    shape: Shape,
    replace: bool,
    marked: bool,
    pub model: usize,
    /// The transcripts on the disk when the window was opened.
    pub kept: splice_speech::store::Kept,
}

impl Default for Lists {
    fn default() -> Lists {
        Lists {
            of: None,
            rows: Vec::new(),
            ticks: Vec::new(),
            planned: None,
            ranges: Vec::new(),
            about: Vec::new(),
            longer: 1.0,
            left: 0.5,
            shape: Shape::default(),
            replace: true,
            marked: false,
            model: 0,
            kept: Default::default(),
        }
    }
}

impl Lists {
    pub fn anew(&mut self) {
        self.of = None;
    }

    fn make(&mut self, said: &Arc<Said>, p: &ValidProject, what: Window) {
        let least = (self.longer * 1000.0).round() as u32;
        if self.of.as_ref().is_some_and(|(s, w, l)| Arc::ptr_eq(s, said) && *w == what && *l == least) {
            return;
        }
        let near = |r: Range<usize>| theme::shown(&find::text(&said.words[r]));
        let row = |words: Range<usize>, text: String, doubt: Option<Doubt>, pause: Option<Pause>| Row {
            before: near(words.start.saturating_sub(3)..words.start),
            after: near(words.end..(words.end + 5).min(said.words.len())),
            words,
            text,
            own: doubt.clone().filter(|d| pause.is_some() || *d == Doubt::Meant),
            doubt,
            pause,
            cuts: Vec::new(),
            removes: Vec::new(),
        };
        self.rows = if what == Window::Pauses {
            let all = said.pauses(p, least).into_iter();
            all.map(|(p, doubt)| row(p.before..p.before, long(time(p.length())), doubt, Some(p))).collect()
        } else {
            let all = said.judged(p, found(said, what)).into_iter();
            all.map(|(words, doubt)| row(words.clone(), near(words), doubt, None)).collect()
        };
        self.ticks = self.rows.iter().map(|r| r.doubt.is_none()).collect();
        self.planned = None;
        self.of = Some((said.clone(), what, least));
    }

    /// What goes with each row, as they are ticked: two hesitations on end go in one cut. And what is
    /// to be looked at first: with each that is ticked its tracks go along, and more may be cut there.
    fn plan(&mut self, said: &Said, p: &ValidProject, keep: u32) {
        if self.planned.as_ref().is_some_and(|(t, k)| *t == self.ticks && *k == keep) {
            return;
        }
        let rate = p.frame_rate;
        // (A pause is about the words on both sides of it.)
        let words = |r: &Row| if r.pause.is_some() { r.words.start - 1..r.words.start + 1 } else { r.words.clone() };
        self.about = said.lanes(self.ticked().map(words));
        let gone: Vec<Gone> = if self.of.as_ref().is_some_and(|o| o.1 == Window::Pauses) {
            said.shorter(self.ticked().filter_map(|r| r.pause.as_ref()), keep, rate)
        } else {
            let ticked: Vec<Range<usize>> = self.ticked().map(|r| r.words.clone()).collect();
            said.cuts(&ticked, rate)
        };
        let going: Vec<Range<usize>> = self.ticked().map(|r| r.words.clone()).collect();
        let going = |i: usize| going.iter().any(|r| r.contains(&i));
        for (r, ticked) in self.rows.iter_mut().zip(&self.ticks) {
            r.cuts = match (&r.pause, ticked) {
                (Some(p), _) => said.shorter([p], keep, rate),
                (None, false) => said.cuts(std::slice::from_ref(&r.words), rate),
                (None, true) => cuts_of(&gone, &r.words).to_vec(),
            };
            let mut lanes = self.about.clone();
            if !ticked {
                lanes.extend(said.lanes([words(r)]));
            }
            if r.pause.is_none() {
                let goes = |i: usize| r.words.contains(&i) || going(i);
                r.doubt = said.doubt(p, &r.words, &r.cuts, &goes, &lanes).or(r.own.clone());
            }
            let all = r.cuts.iter().map(|g| (g.from, g.to)).collect::<Vec<_>>();
            r.removes = super::heard::removed_by(p, &all, &lanes);
        }
        self.ranges = gone.into_iter().map(|g| (g.from, g.to)).collect();
        self.planned = Some((self.ticks.clone(), keep));
    }

    fn ticked(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().zip(&self.ticks).filter(|(_, t)| **t).map(|(r, _)| r)
    }
}

fn muted(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).small().color(theme::MUTED));
}

impl SpliceApp {
    pub(super) fn speech_windows(&mut self, ctx: &egui::Context) {
        let Some(what) = self.speech.window else { return };
        // (It asks for the file in a dialog of its own.)
        if self.dialog.is_some() {
            return;
        }
        let title = match what {
            Window::Model => "Speech model",
            Window::Fillers => "Remove fillers",
            Window::Repeats => "Remove repeats",
            Window::Pauses => "Shorten pauses",
            Window::Captions => "Captions from speech",
            Window::Delete => "Delete this transcript",
            Window::DeleteAll => "Delete all transcripts",
        };
        let mut open = true;
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .open(&mut open)
            .show(ctx, |ui| {
                let list = matches!(what, Window::Fillers | Window::Repeats | Window::Pauses);
                ui.set_width(if list { 620.0 } else { 460.0 });
                match what {
                    Window::Model => self.model_ui(ui),
                    Window::Captions => self.speech_captions_ui(ui),
                    Window::Delete | Window::DeleteAll => self.delete_ui(ui, what == Window::DeleteAll),
                    w => self.list_ui(ui, w),
                }
            });
        if !open {
            self.pending.push(Command::Speech(Do::Close));
        }
    }

    fn close_button(&mut self, ui: &mut Ui) {
        if ui.button("Close").clicked() {
            self.pending.push(Command::Speech(Do::Close));
        }
    }

    fn model_ui(&mut self, ui: &mut Ui) {
        ui.label(
            "Splice turns speech into text on this computer; no sound leaves it. For that it needs a model, \
             which is fetched once, checked, and kept in Splice's settings folder.",
        );
        ui.add_space(6.0);
        let there = self.speech.there;
        let used = self.prefs.speech.file.is_none().then(|| self.prefs.speech.model().id);
        for (i, m) in MODELS.iter().enumerate() {
            let state = match (there[i], used == Some(m.id)) {
                (true, true) => "in use",
                (true, false) => "is there",
                _ => "",
            };
            let name = format!("{} ({} MB)", m.name, m.megabytes());
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.speech.lists.model, i, name);
                ui.label(RichText::new(state).small().color(theme::ACCENT));
            });
            ui.indent(("about", i), |ui| muted(ui, m.about));
        }
        if let Some(f) = &self.prefs.speech.file {
            let name = theme::shown(&f.file_name().unwrap_or_default().to_string_lossy());
            ui.label(format!("In use is the file {name}."));
        }
        ui.add_space(6.0);
        let i = self.speech.lists.model;
        let m = &MODELS[i];
        if let Some(p) = self.speech.progress() {
            ui.horizontal(|ui| {
                ui.add(ProgressBar::new(p.done as f32).desired_width(260.0).show_percentage());
                if ui.button("Cancel").clicked() {
                    self.pending.push(Command::Speech(Do::Cancel));
                }
            });
            muted(ui, theme::shown(&p.what));
        } else {
            if !there[i] {
                muted(ui, format!("It comes from {PLACE}: {} MB, once.", m.megabytes()));
            }
            ui.horizontal(|ui| {
                if there[i] {
                    let use_it = egui::Button::new(format!("Use “{}”", m.name));
                    if ui.add_enabled(used != Some(m.id) || self.speech.then.is_some(), use_it).clicked() {
                        self.pending.push(Command::Speech(Do::Use(m.id)));
                    }
                } else if ui.button(format!("Fetch “{}”", m.name)).clicked() {
                    self.pending.push(Command::Speech(Do::Fetch(m.id)));
                }
                if ui
                    .button("Choose a file…")
                    .on_hover_text("One of the official models of whisper.cpp that you have already, for a computer without internet")
                    .clicked()
                {
                    self.open_file_dialog(crate::dialogs::Purpose::SpeechModel);
                }
                self.close_button(ui);
            });
        }
        ui.separator();
        ui.horizontal(|ui| {
            let l = ui.label("Language spoken");
            let now = self.prefs.speech.language.clone();
            let name = |id: &str| LANGUAGES.iter().find(|l| l.0 == id).map_or("…", |l| l.1);
            let mut new = now.clone();
            ComboBox::from_id_salt("speech-language")
                .selected_text(now.as_deref().map_or("Find out", name))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut new, None, "Find out");
                    for (id, name) in LANGUAGES {
                        ui.selectable_value(&mut new, Some(id.into()), name);
                    }
                })
                .response
                .labelled_by(l.id);
            if new != now {
                self.pending.push(Command::Speech(Do::Language(new)));
            }
        });
    }

    fn delete_ui(&mut self, ui: &mut Ui, all: bool) {
        let media = self.source.media.clone();
        let what = if all {
            let k = self.speech.lists.kept;
            let n = if k.transcripts == 1 {
                "the one transcript".into()
            } else {
                format!("all {} transcripts", k.transcripts)
            };
            let kb = k.bytes.div_ceil(1000);
            format!("Delete {n} on this computer ({kb} kB), of every project, and the note of where their files were?")
        } else {
            let name = media.as_ref().and_then(|m| self.doc.project().media_by_id(m)).map(|m| theme::shown(&m.name));
            format!("Delete the transcript of {}?", name.unwrap_or_else(|| "this clip".into()))
        };
        ui.label(what);
        ui.label("Words you have corrected go with it. The media files stay, and can be transcribed again.");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let busy = self.speech.busy();
            let any = if all { self.speech.lists.kept.transcripts > 0 } else { media.is_some() };
            if ui.add_enabled(any && !busy, egui::Button::new("Delete")).clicked() {
                let what = if all { Some(Do::DeleteAll) } else { media.map(Do::Delete) };
                self.pending.extend(what.into_iter().chain([Do::Close]).map(Command::Speech));
            }
            self.close_button(ui);
        });
    }

    fn list_ui(&mut self, ui: &mut Ui, what: Window) {
        let said = self.said();
        let project = self.doc.project().clone();
        self.speech.lists.make(&said, &project, what);
        let tc = self.doc.project().timecode();
        let l = &mut self.speech.lists;
        if what == Window::Pauses {
            ui.horizontal(|ui| {
                let a = ui.label("Pauses longer than");
                ui.add(DragValue::new(&mut l.longer).range(0.2..=60.0).speed(0.02).max_decimals(2).by_hand(ui, " s"))
                    .labelled_by(a.id);
                let b = ui.label("become");
                ui.add(DragValue::new(&mut l.left).range(0.0..=10.0).speed(0.02).max_decimals(2).by_hand(ui, " s"))
                    .labelled_by(b.id);
            });
        }
        l.plan(&said, &project, (l.left.min(l.longer) * 1000.0).round() as u32);
        if l.rows.is_empty() {
            let none = match (said.words.is_empty(), what) {
                (true, _) => "The sequence has no text yet: transcribe it first.",
                (_, Window::Fillers) => "No “um” or “uh” is said.",
                (_, Window::Repeats) => "Nothing is said twice in a row.",
                _ => "There is no pause that long.",
            };
            ui.label(none);
            return self.close_button(ui);
        }
        ui.horizontal(|ui| {
            if ui.small_button("Tick all").clicked() {
                l.ticks.fill(true);
            }
            if ui.small_button("Tick none").clicked() {
                l.ticks.fill(false);
            }
            muted(ui, "Click a time to go there.");
        });
        let height = ui.spacing().interact_size.y;
        let mut go = None;
        let show = |ui: &mut Ui, range: Range<usize>| {
            for i in range {
                let r = &l.rows[i];
                ui.horizontal(|ui| {
                    let from = r.pause.map_or_else(|| said.words[r.words.start].from, |p| p.from);
                    let label = match r.cuts.is_empty() {
                        true => tc.label(time(from)),
                        false => r.cuts.iter().map(|g| from_to(&tc, g)).collect::<Vec<_>>().join(", "),
                    };
                    let tick = ui.checkbox(&mut l.ticks[i], "");
                    let name = format!("{} at {label}", r.text);
                    tick.widget_info(|| {
                        egui::WidgetInfo::selected(egui::accesskit::Role::CheckBox, true, l.ticks[i], &name)
                    });
                    if ui.link(RichText::new(label).monospace().small()).clicked() {
                        go = Some(time(from));
                    }
                    let mut job = egui::text::LayoutJob::default();
                    let font = egui::TextStyle::Body.resolve(ui.style());
                    let mut add = |t: &str, c| job.append(t, 0.0, egui::TextFormat::simple(font.clone(), c));
                    add(&format!("{} ", r.before), theme::MUTED);
                    add(&if r.pause.is_some() { format!("[{}]", r.text) } else { r.text.clone() }, theme::WARN);
                    let doubt = r.doubt.as_ref().map(|d| theme::shown(&d.why(&said)));
                    if let Some(d) = doubt.as_ref().filter(|_| l.ticks[i] && harms(r)) {
                        add(&format!(" ({d})"), theme::WARN);
                    }
                    if !r.removes.is_empty() {
                        add(&format!(" (removes {})", theme::shown(&r.removes.join(", "))), theme::WARN);
                    }
                    add(&format!(" {}", r.after), theme::MUTED);
                    let text = ui.add(egui::Label::new(job).truncate());
                    if let Some(d) = doubt {
                        text.on_hover_text(d);
                    }
                });
            }
        };
        egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show_rows(
            ui,
            height,
            l.rows.len(),
            show,
        );
        let ticked = l.ticked().count();
        // (As they were ticked just now.)
        l.plan(&said, &project, (l.left.min(l.longer) * 1000.0).round() as u32);
        let words: Vec<Range<usize>> = l.ticked().map(|r| r.words.clone()).collect();
        let locked = said.locked(&words);
        let harm: Vec<String> = l
            .ticked()
            .filter(|r| harms(r))
            .filter_map(|r| Some(format!("{}: {}", r.text, theme::shown(&r.doubt.as_ref()?.why(&said)))))
            .collect();
        let (ranges, about) = (l.ranges.clone(), l.about.clone());
        if let Some(t) = go {
            self.pending.push(Command::Seek(t));
        }
        ui.separator();
        let gone = ranges.iter().fold(Time::ZERO, |sum, r| sum + (r.1 - r.0));
        match &locked {
            Err(e) => ui.label(RichText::new(e).color(theme::WARN)),
            Ok(_) => ui.label(format!("{ticked} of {} ticked: {} shorter.", l_len(&self.speech.lists), long(gone))),
        };
        if let Some(first) = harm.first() {
            let more = if harm.len() > 1 { format!(" And {} more.", harm.len() - 1) } else { String::new() };
            ui.label(RichText::new(format!("Look at what is ticked: {first}.{more}")).color(theme::WARN));
        }
        if self.speech.lists.rows.iter().any(|r| r.doubt.is_some()) {
            muted(ui, "What is better looked at first is not ticked: hover over its words to see why.");
        }
        ui.horizontal(|ui| {
            let name = if what == Window::Pauses { "Shorten" } else { "Remove" };
            if ui.add_enabled(!ranges.is_empty() && locked.is_ok(), egui::Button::new(name)).clicked() {
                self.pending.push(Command::Speech(Do::Cut { ranges, about }));
                self.pending.push(Command::Speech(Do::Close));
            }
            self.close_button(ui);
        });
    }

    fn speech_captions_ui(&mut self, ui: &mut Ui) {
        let marks = self.doc.project().marks.clone().unwrap_or_default();
        let between = marks.mark_in.zip(marks.mark_out).filter(|m| m.0 < m.1);
        let l = &mut self.speech.lists;
        muted(ui, "Writes captions of what is said, broken where the sentences are.");
        ui.horizontal(|ui| {
            let a = ui.label("Letters in a line");
            ui.add(DragValue::new(&mut l.shape.letters).range(LETTERS.0..=LETTERS.1).by_hand(ui, "")).labelled_by(a.id);
            let b = ui.label("Lines");
            ui.add(DragValue::new(&mut l.shape.lines).range(LINES.0..=LINES.1).by_hand(ui, "")).labelled_by(b.id);
        });
        ui.horizontal(|ui| {
            let a = ui.label("Read at most");
            let speed = DragValue::new(&mut l.shape.speed).range(SPEED.0..=SPEED.1).max_decimals(0);
            ui.add(speed.by_hand(ui, " letters a second")).labelled_by(a.id);
        });
        ui.checkbox(&mut l.shape.hesitations, "Write “um” and “uh” too");
        ui.checkbox(&mut l.replace, "Replace the captions that are there");
        l.marked &= between.is_some();
        ui.add_enabled(between.is_some(), egui::Checkbox::new(&mut l.marked, "Only between In and Out"));
        let (shape, replace) = (l.shape, l.replace);
        let between = between.filter(|_| l.marked);
        ui.horizontal(|ui| {
            if ui.button("Write captions").clicked() {
                self.pending.push(Command::Speech(Do::Captions { shape, replace, between }));
                self.pending.push(Command::Speech(Do::Close));
            }
            self.close_button(ui);
        });
    }
}

/// Whether a row takes a part of what somebody else says.
fn harms(r: &Row) -> bool {
    matches!(r.doubt, Some(Doubt::Over(_) | Doubt::Unheard(_)))
}

fn l_len(l: &Lists) -> usize {
    l.rows.len()
}
