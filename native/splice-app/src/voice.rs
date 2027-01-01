//! Recording a voice-over: an input is chosen, there is a count-in, the sequence plays from the
//! playhead while the voice is recorded, and what was said is a clip on a sound track where it was
//! said. `splice_audio::record` writes the file; this decides when, and where it goes.
//!
//! The input is open from the start of the count-in, so nothing is waited for when the sequence
//! starts, and the count-in is in the file as a handle before the clip. While both run, each frame
//! compares what is being heard ([`crate::program::AudioMonitor::clock`], the output's delay
//! included) with what is being taken (the input's delay included); the middle of those is where
//! the recording lies. A person who speaks with the picture's sound is therefore on it, whatever
//! the two devices' delays are.
//!
//! The recording goes on past the end of the sequence. It ends with Stop, with playback stopped,
//! or when the device or the disk gives out: what was taken until then is kept and placed.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use egui::{ComboBox, DragValue, ProgressBar, RichText, Ui};
use splice_audio::record::{Channels, Input, Recorded, Recorder, new_file};
use splice_model::edit::Ids;
use splice_model::edit::ops::{Ctx, PlaceMode, Placement, place_source};
use splice_model::edit::project_ops::{add_media, set_track_count, track_count};
use splice_model::schema::{Media, SourceMarks, TrackKind, TrackRef};
use splice_model::{Time, ValidProject};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::dialogs::{Dialog, Then};
use crate::number::ByHand as _;
use crate::probe::ProbeInfo;
use crate::theme;

/// The window's title.
pub(crate) const TITLE: &str = "Record voice-over";

/// The commands.
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    /// Show or hide the window.
    Show(bool),
    /// Record from the playhead on, after `count_in` seconds; on sound track `track`, or (`None`,
    /// or where that has clips already) a new one.
    Record {
        count_in: f64,
        track: Option<u16>,
    },
    Stop,
    /// The input device by name (`None`: the default).
    Input(Option<String>),
    /// Where the files go (`None`: beside the project).
    Folder(Option<PathBuf>),
}

/// The longest count-in, seconds.
pub const MAX_COUNT_IN: f64 = 10.0;
/// What the files are called, with a number.
const NAME: &str = "Voice-over";
/// How long an input may take to send its first sound.
const OPENING: Duration = Duration::from_secs(5);
/// Recorded on after a stop: what was said until then is still on its way.
const AFTER: Duration = Duration::from_millis(300);
/// The playhead was moved (or the input lost sound) when it is this far, in seconds, from where it
/// would have been.
const MOVED: f64 = 0.3;

/// Opens an input device by name (`None`: the default).
pub type InputOpener = Box<dyn Fn(Option<&str>) -> Result<Box<dyn Input>, String>>;

enum Phase {
    Opening(Instant),
    Counting(Instant),
    /// The sequence plays (`ended`: it has come to its end).
    Rolling {
        ended: bool,
    },
    /// Stopped; why, if it was not asked for.
    Ending(Instant, Option<&'static str>),
}

struct Session {
    recorder: Recorder,
    phase: Phase,
    /// Where the clip begins.
    start: Time,
    track: Option<u16>,
    /// The project it belongs to (`SpliceApp::generation`; its nests are not left meanwhile).
    of: u64,
    /// Where in the sequence the first sample lies, as each frame saw it, in seconds.
    at: Vec<f64>,
    level: f32,
}

/// A recording whose file is being read.
struct Closing {
    start: Time,
    track: Option<u16>,
    of: u64,
    /// Where the first sample lies.
    at: f64,
    done: Recorded,
    why: Option<&'static str>,
    file: Receiver<Result<ProbeInfo, String>>,
}

/// The window's state and the recording.
pub struct State {
    shown: bool,
    /// The inputs, and how many channels each has; those of the default one.
    inputs: Vec<(String, usize)>,
    default: usize,
    channels: Channels,
    count_in: f64,
    track: Option<u16>,
    session: Option<Session>,
    closing: Option<Closing>,
    /// What waits for the recording to be in its place.
    then: Option<Then>,
    #[doc(hidden)]
    pub open: InputOpener,
}

impl Default for State {
    fn default() -> State {
        State {
            shown: false,
            inputs: Vec::new(),
            default: 2,
            channels: Channels::Mono(0),
            count_in: 3.0,
            track: None,
            session: None,
            closing: None,
            then: None,
            open: Box::new(|name| {
                let device = splice_audio::record::CpalInput::open(name).map_err(|e| e.to_string())?;
                Ok(Box::new(device) as Box<dyn Input>)
            }),
        }
    }
}

impl State {
    /// How many channels the input of this name has (`None`: the default one).
    fn channels_of(&self, input: Option<&str>) -> usize {
        let of = |name| self.inputs.iter().find(|(n, _)| n == name).map(|(_, c)| *c);
        input.map_or(Some(self.default), of).unwrap_or(2).clamp(1, 32)
    }

    /// Keeps to channels that input has.
    fn fit(&mut self, input: Option<&str>) {
        let has = self.channels_of(input);
        let (Channels::Mono(last) | Channels::Stereo(last)) = self.channels;
        let last = usize::from(last) + usize::from(matches!(self.channels, Channels::Stereo(_)));
        if last >= has {
            self.channels = Channels::Mono(0);
        }
    }

    /// Whether the window is open and nothing is recorded in it.
    pub(crate) fn open(&self) -> bool {
        self.shown && !self.recording()
    }

    /// Whether something is recorded, or is being put in its place.
    pub fn recording(&self) -> bool {
        self.session.is_some() || self.closing.is_some()
    }

    /// The inputs' names, once the window has been shown.
    pub(crate) fn input_names(&self) -> Vec<String> {
        self.inputs.iter().map(|i| i.0.clone()).collect()
    }

    /// Sets the track (`None`: a new one) and the count-in, as in the window.
    pub(crate) fn prepare(&mut self, track: Option<u16>, count_in: Option<f64>) {
        self.track = track.or(self.track);
        self.count_in = count_in.unwrap_or(self.count_in).clamp(0.0, MAX_COUNT_IN);
    }

    pub(crate) fn prepared(&self) -> (Option<u16>, f64) {
        (self.track, self.count_in)
    }

    /// Whether the count-in is over.
    pub fn rolling(&self) -> bool {
        self.session.as_ref().is_some_and(|s| matches!(s.phase, Phase::Rolling { .. }))
    }
}

/// The middle of the values.
fn middle(values: &[f64]) -> Option<f64> {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

/// Whether sound track `n` can take a clip from `start` to `end`.
fn free(p: &ValidProject, n: u16, start: Time, end: Time) -> bool {
    let Some(track) = TrackRef::audio(n.into()) else { return false };
    let taken = p.clips.iter().any(|c| c.track == track && c.start < end && start < c.end());
    !taken && !p.track_locked(&splice_model::schema::ClipKind::Audio, track)
}

/// The recording in the media pool and as a clip from `start` on, of the file from `from` to `to`;
/// the project and the track it is on.
fn placed(
    p: &ValidProject,
    item: Media,
    (from, to): (Time, Time),
    start: Time,
    track: Option<u16>,
    c: Ctx,
    ids: &mut Ids,
) -> splice_model::error::Result<(ValidProject, u16)> {
    let id = item.id.clone();
    let mut p = add_media(p, vec![item], c)?.unwrap_or_else(|| p.clone());
    let track = match track.filter(|n| free(&p, *n, start, start + (to - from))) {
        Some(n) => n,
        None => {
            let n = track_count(&p, TrackKind::Audio) + 1;
            p = set_track_count(&p, TrackKind::Audio, n, c)?.unwrap_or(p);
            n as u16
        }
    };
    let how = Placement {
        mode: PlaceMode::Overwrite,
        track: Some(-i64::from(track)),
        audio_track: None,
        marks: Some(SourceMarks { mark_in: Some(from), mark_out: Some(to), extra: Default::default() }),
        at: Some(start),
    };
    let next = place_source(&p, &id, &how, c, ids)?.unwrap_or(p);
    Ok((next, track))
}

impl SpliceApp {
    pub(crate) fn voice(&mut self, what: Do) -> Result<(), String> {
        match what {
            Do::Show(on) => {
                if on && !self.voice.shown {
                    self.voice.inputs =
                        splice_audio::record::inputs().into_iter().map(|d| (d.name, d.max_channels)).collect();
                    self.voice.default = splice_audio::record::default_channels().unwrap_or(2);
                    self.voice.fit(self.prefs.voice_input.as_deref());
                }
                self.voice.shown = on;
                Ok(())
            }
            Do::Input(name) => {
                self.voice.fit(name.as_deref());
                self.prefs.voice_input = name;
                self.save_prefs();
                Ok(())
            }
            Do::Folder(dir) => {
                self.prefs.voice_folder = dir;
                self.save_prefs();
                Ok(())
            }
            Do::Record { count_in, track } => self.record_voice(count_in, track),
            Do::Stop => {
                self.stop_voice(None);
                Ok(())
            }
        }
    }

    /// Where recordings go: the folder chosen for them, or beside the project.
    pub(crate) fn voice_folder(&self) -> Option<PathBuf> {
        self.prefs.voice_folder.clone().or_else(|| self.doc.base_dir().map(Path::to_path_buf))
    }

    /// Whether the open sequence can be left: not while a voice-over is recorded on it.
    pub(crate) fn voice_lets_go(&self) -> Result<(), String> {
        if self.voice.recording() {
            return Err("A voice-over is being recorded. Stop it first.".into());
        }
        Ok(())
    }

    /// Goes on with `then` (which leaves the open project), after a voice-over being recorded is
    /// ended and in its place, and after asking about unsaved work.
    pub fn leave_for(&mut self, then: Then) {
        self.together_asks();
        self.ask_again(then);
    }

    /// The same when there is more unsaved work than when that was asked for: the question says what
    /// others have done of it.
    pub(crate) fn ask_again(&mut self, then: Then) {
        self.agent.called_off = None;
        self.raw_settle();
        self.stop_voice(None);
        if self.voice.recording() {
            self.voice.then = Some(then);
        } else if self.doc.dirty() {
            self.discard_on_exit = false;
            self.dialog = Some(Dialog::Unsaved(then));
        } else {
            self.continue_with(then);
        }
    }

    fn record_voice(&mut self, count_in: f64, track: Option<u16>) -> Result<(), String> {
        if self.voice.recording() {
            return Err("A voice-over is being recorded already.".into());
        }
        if let Some(why) = &self.doc.editor.edit_block {
            return Err(why.clone());
        }
        if !(0.0..=MAX_COUNT_IN).contains(&count_in) {
            return Err(format!("The count-in is 0 to {MAX_COUNT_IN} s."));
        }
        let tracks = track_count(self.doc.project(), TrackKind::Audio) as u16;
        if track.is_some_and(|t| !(1..=tracks).contains(&t)) {
            return Err(format!("The sound tracks are A1 to A{tracks}."));
        }
        let folder = self
            .voice_folder()
            .ok_or("Save the project first, or choose a folder: the recording goes beside the project.")?;
        let input = (self.voice.open)(self.prefs.voice_input.as_deref())?;
        self.stop_program();
        let file = new_file(&folder, NAME, self.voice.channels)
            .map_err(|e| format!("No recording can be written in the folder {}: {e}", folder.display()))?;
        let path = file.0.clone();
        let recorder = Recorder::start(input, self.voice.channels, file).map_err(|e| {
            // (The file made a moment ago, with nothing in it.)
            let _ = std::fs::remove_file(&path);
            e.to_string()
        })?;
        self.voice.count_in = count_in;
        self.voice.session = Some(Session {
            recorder,
            phase: Phase::Opening(Instant::now()),
            start: self.doc.editor.time,
            track,
            of: self.generation,
            at: Vec::new(),
            level: 0.0,
        });
        Ok(())
    }

    fn stop_voice(&mut self, why: Option<&'static str>) {
        let Some(s) = &mut self.voice.session else { return };
        match s.phase {
            Phase::Ending(..) => return,
            Phase::Rolling { .. } => s.phase = Phase::Ending(Instant::now() + AFTER, why),
            // Nothing was said yet: the file goes away again.
            _ => {
                let Some(s) = self.voice.session.take() else { return };
                let done = s.recorder.finish();
                let _ = std::fs::remove_file(&done.path);
                let say = done.note.as_deref().or(why);
                match say {
                    Some(why) => self.notify_failure(format!("Nothing was recorded: {why}.")),
                    None => self.notify("Nothing was recorded."),
                }
            }
        }
        self.stop_program();
    }

    /// The time being heard now, in seconds, while the program plays at normal speed.
    fn heard_seconds(&self) -> Option<f64> {
        let (at, from) = self.transport.anchor.filter(|_| self.transport.rate == 1.0)?;
        let by_wall = || from.as_secs_f64() + at.elapsed().as_secs_f64();
        Some(self.program.audio.clock().map_or_else(by_wall, |t| t.as_secs_f64()))
    }

    /// Each frame: the recording goes on, is ended, or is put in its place.
    pub(crate) fn voice_frame(&mut self, ctx: &egui::Context) {
        if self.voice.recording() {
            ctx.request_repaint();
        }
        let heard = self.heard_seconds();
        let (rate, now, end) = (self.transport.rate, self.doc.editor.time, self.doc.project().timeline_end());
        let count_in = self.voice.count_in;
        let mut stop = None;
        let mut roll = false;
        if let Some(s) = &mut self.voice.session {
            s.level = s.recorder.peak().max(s.level * 0.85);
            let taken = s.recorder.taken(Instant::now());
            let trouble = s.recorder.trouble();
            match &mut s.phase {
                Phase::Ending(..) => {}
                _ if trouble.is_some() => stop = Some(trouble),
                Phase::Opening(since) => {
                    if taken.is_some() {
                        s.phase = Phase::Counting(Instant::now() + Duration::from_secs_f64(count_in));
                    } else if since.elapsed() > OPENING {
                        stop = Some(Some("the input sends no sound"));
                    }
                }
                Phase::Counting(until) => {
                    if Instant::now() >= *until {
                        // (Until it is heard, and where nothing plays: what is taken now is said here.)
                        s.at.extend(taken.map(|t| s.start.as_secs_f64() - t));
                        s.phase = Phase::Rolling { ended: s.start >= end };
                        roll = s.start < end;
                    }
                }
                Phase::Rolling { ended } => {
                    if let (Some(h), Some(t), false) = (heard, taken, *ended) {
                        // (Until its sound is there, the picture waits where it began.)
                        if h > s.start.as_secs_f64() + 0.1 {
                            let first = s.at.len() < 2;
                            if !first && middle(&s.at[1..]).is_some_and(|m| (h - t - m).abs() > MOVED) {
                                stop = Some(Some("the playhead was moved, or the input skipped"));
                            } else if s.at.len() < 20_000 {
                                s.at.push(h - t);
                            }
                        }
                    } else if rate == 0.0 && now >= end {
                        *ended = true;
                    } else if !*ended {
                        // Playback was stopped, or goes at another speed.
                        stop = Some((rate != 0.0).then_some("the speed was changed"));
                    }
                }
            }
        }
        if let Some(why) = stop {
            self.stop_voice(why);
        }
        if roll && let Some(start) = self.voice.session.as_ref().map(|s| s.start) {
            self.doc.editor.time = start;
            self.play_program(1.0);
        }
        self.close_voice();
        self.voice_window(ctx);
    }

    /// Ends a recording that has stopped, and places one whose file has been read.
    fn close_voice(&mut self) {
        if let Some(Session { phase: Phase::Ending(until, why), .. }) = &self.voice.session
            && (Instant::now() >= *until || why.is_some())
        {
            let why = *why;
            let Some(s) = self.voice.session.take() else { return };
            // (The first is of the moment the count-in ended: only for where nothing was heard.)
            let at = middle(s.at.get(1..).unwrap_or_default()).or(s.at.first().copied()).unwrap_or(0.0);
            let done = s.recorder.finish();
            let (tx, file) = channel();
            let path = done.path.clone();
            let read = std::thread::Builder::new().name("splice-voice".into()).spawn(move || {
                let _ = tx.send(crate::probe::probe(&path));
            });
            if let Err(e) = read {
                log::warn!("the recording could not be read: {e}");
            }
            self.voice.closing = Some(Closing { start: s.start, track: s.track, of: s.of, at, done, why, file });
        }
        let answer = match self.voice.closing.as_ref().map(|c| c.file.try_recv()) {
            None | Some(Err(TryRecvError::Empty)) => return,
            Some(Ok(answer)) => answer,
            Some(Err(TryRecvError::Disconnected)) => Err("it could not be read".into()),
        };
        let Some(c) = self.voice.closing.take() else { return };
        let name = c.done.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let placed = answer.and_then(|info| self.place_voice(&c, &info));
        // (Not where the take is missing on the timeline: that has to be seen.)
        let then = self.voice.then.take().filter(|_| placed.is_ok());
        let (mut text, mut good) = match placed {
            Ok(track) => match c.track.filter(|t| *t != track) {
                Some(full) => {
                    (format!("{name} is on A{track}, a new track: A{full} is locked or has clips there."), true)
                }
                None => (format!("{name} is on A{track}."), true),
            },
            Err(e) => (format!("{name} was kept, and is not on the timeline: {e}"), false),
        };
        if let Some(why) = c.done.note.as_deref().or(c.why) {
            text += &format!(" It ended early: {why}.");
            good = false;
        }
        if c.done.lost > 0.0 {
            text += &format!(" {:.2} s did not reach the disk in time and are silent.", c.done.lost);
            good = false;
        }
        if good {
            self.notify(text)
        } else {
            self.notify_failure(text)
        }
        if let Some(then) = then {
            self.leave_for(then);
        }
    }

    /// Puts a finished recording on the timeline (one edit): the track it is on.
    fn place_voice(&mut self, c: &Closing, info: &ProbeInfo) -> Result<u16, String> {
        if c.of != self.generation {
            return Err("another project is open now.".into());
        }
        let rate = self.doc.project().frame_rate;
        let long = c.done.frames as f64 / f64::from(splice_audio::record::RATE);
        // The clip begins where the recording was started, that far into the file.
        let from = c.start.as_secs_f64() - c.at;
        let start = if from < 0.0 { rate.frames(rate.frame_ceil(time(c.at))) } else { c.start };
        let from = (start.as_secs_f64() - c.at).max(0.0);
        let length = rate.frames(rate.frame_floor(time((long - from).max(0.0))));
        if length <= Time::ZERO {
            return Err("there is less than a frame of it.".into());
        }
        let from = time(from);
        let id = self.doc.editor.ids.fresh();
        let item = crate::app::media_item(&id, info, self.bins.current.clone());
        let mut on = 0;
        self.edit(|p, ctx, ids| {
            let (next, track) = placed(p, item, (from, from + length), start, c.track, ctx, ids)?;
            on = track;
            Ok(Some(next))
        })?;
        self.probed.insert(id, info.clone());
        Ok(on)
    }

    fn voice_window(&mut self, ctx: &egui::Context) {
        if !self.voice.shown && !self.voice.recording() {
            return;
        }
        let mut open = true;
        egui::Window::new(TITLE)
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_max_width(360.0);
                if self.voice.recording() { self.recording_ui(ui) } else { self.voice_ui(ui) }
            });
        if !open {
            self.pending.push(Command::Voice(Do::Stop));
            self.pending.push(Command::Voice(Do::Show(false)));
        }
    }

    fn recording_ui(&mut self, ui: &mut Ui) {
        let Some(s) = &self.voice.session else {
            ui.label("Putting it on the timeline…");
            return;
        };
        let text = match &s.phase {
            Phase::Opening(_) => "Opening the input…".to_string(),
            Phase::Counting(until) => {
                format!("Starts in {}", until.saturating_duration_since(Instant::now()).as_secs_f64().ceil())
            }
            _ => {
                let t = s.recorder.taken(Instant::now()).unwrap_or(0.0) + s.at.first().copied().unwrap_or(0.0)
                    - s.start.as_secs_f64();
                format!("Recording {}:{:04.1}", (t / 60.0).floor().max(0.0), t.max(0.0) % 60.0)
            }
        };
        ui.label(RichText::new(text).size(22.0).color(theme::ACCENT));
        let db = 20.0 * f64::from(s.level.max(1e-6)).log10();
        let color = if s.level >= 0.999 { theme::WARN } else { theme::ACCENT };
        ui.add(ProgressBar::new(((db + 60.0) / 60.0).clamp(0.0, 1.0) as f32).desired_width(300.0).fill(color));
        ui.label(RichText::new(if db < -90.0 { "silent".into() } else { format!("{db:.0} dBFS") }).small());
        if ui.button("Stop").clicked() {
            self.pending.push(Command::Voice(Do::Stop));
        }
    }

    fn voice_ui(&mut self, ui: &mut Ui) {
        let small = |t: &str| egui::Label::new(RichText::new(t).color(theme::MUTED).small()).wrap();
        ui.add(small(
            "Records from the playhead on while the sequence plays. Wear headphones, or the sequence is recorded too.",
        ));
        let tracks = track_count(self.doc.project(), TrackKind::Audio) as u16;
        self.voice.track = self.voice.track.filter(|t| *t <= tracks);
        let folder = self.voice_folder();
        egui::Grid::new("voice").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            let l = ui.label("Input");
            let now = self.prefs.voice_input.clone();
            let mut to = now.clone();
            ComboBox::from_id_salt("voice-input")
                .selected_text(now.as_deref().unwrap_or("Default"))
                .width(220.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut to, None, "Default");
                    for (name, _) in &self.voice.inputs {
                        ui.selectable_value(&mut to, Some(name.clone()), name);
                    }
                })
                .response
                .labelled_by(l.id);
            if to != now {
                self.pending.push(Command::Voice(Do::Input(to)));
            }
            ui.end_row();
            let l = ui.label("Channels");
            let has = self.voice.channels_of(now.as_deref());
            let name = |c: Channels| match c {
                Channels::Mono(c) => format!("Channel {}, mono", c + 1),
                Channels::Stereo(c) => format!("Channels {} and {}, stereo", c + 1, c + 2),
            };
            ComboBox::from_id_salt("voice-channels")
                .selected_text(name(self.voice.channels))
                .width(220.0)
                .show_ui(ui, |ui| {
                    let mono = (0..has as u16).map(Channels::Mono);
                    let stereo = (0..(has / 2) as u16).map(|c| Channels::Stereo(c * 2));
                    for c in mono.chain(stereo) {
                        ui.selectable_value(&mut self.voice.channels, c, name(c));
                    }
                })
                .response
                .labelled_by(l.id);
            ui.end_row();
            let l = ui.label("Count-in");
            let field = DragValue::new(&mut self.voice.count_in).range(0.0..=MAX_COUNT_IN).speed(0.1).max_decimals(1);
            ui.add(field.by_hand(ui, " s")).labelled_by(l.id);
            ui.end_row();
            let l = ui.label("On");
            let name = |t: Option<u16>| t.map_or("A new track".to_string(), |t| format!("A{t}"));
            ComboBox::from_id_salt("voice-track")
                .selected_text(name(self.voice.track))
                .show_ui(ui, |ui| {
                    for t in std::iter::once(None).chain((1..=tracks).map(Some)) {
                        ui.selectable_value(&mut self.voice.track, t, name(t));
                    }
                })
                .response
                .labelled_by(l.id)
                .on_hover_text("Where the track has clips already, the recording goes on a new one.");
            ui.end_row();
            ui.label("Folder");
            ui.horizontal(|ui| {
                let own = self.prefs.voice_folder.is_some();
                let text = match &folder {
                    Some(f) if own => f.display().to_string(),
                    Some(_) => "Beside the project".into(),
                    None => "The project is not saved yet".into(),
                };
                ui.add(egui::Label::new(text).truncate());
                if ui.button("Choose…").clicked() {
                    self.open_folder_dialog(crate::dialogs::Purpose::VoiceFolder);
                }
                if own && ui.button("Beside the project").clicked() {
                    self.pending.push(Command::Voice(Do::Folder(None)));
                }
            });
            ui.end_row();
        });
        let why = "Save the project first, or choose a folder for the recordings.";
        let record = egui::Button::new(RichText::new("Record").strong());
        if ui.add_enabled(folder.is_some(), record).on_disabled_hover_text(why).clicked() {
            let (count_in, track) = (self.voice.count_in, self.voice.track);
            self.pending.push(Command::Voice(Do::Record { count_in, track }));
        }
    }
}

fn time(seconds: f64) -> Time {
    Time::from_secs_f64(seconds).unwrap_or(Time::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_channels_are_the_inputs() {
        let mut s = State { inputs: vec![("Four".into(), 4), ("One".into(), 1)], default: 1, ..Default::default() };
        assert_eq!((s.channels_of(None), s.channels_of(Some("Four")), s.channels_of(Some("gone"))), (1, 4, 2));
        s.channels = Channels::Mono(2);
        s.fit(Some("Four"));
        assert_eq!(s.channels, Channels::Mono(2));
        s.fit(Some("One"));
        assert_eq!(s.channels, Channels::Mono(0));
        s.channels = Channels::Stereo(0);
        s.fit(Some("One"));
        assert_eq!(s.channels, Channels::Mono(0));
        s.channels = Channels::Stereo(2);
        s.fit(Some("Four"));
        assert_eq!(s.channels, Channels::Stereo(2));
        s.fit(None);
        assert_eq!(s.channels, Channels::Mono(0));
    }
}
