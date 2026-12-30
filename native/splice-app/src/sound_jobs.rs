//! What has to listen to the sound first, off the interface's thread, with its progress and a
//! Cancel: bringing clips to a level (normalising) and turning music down under speech (ducking).
//!
//! Each is one command ([`Do`]) and, once it has listened, one edit. What was changed meanwhile is
//! not overwritten: a clip that is another by then is left as it is, and a ducking whose speech
//! was edited is refused. It listens to the originals, as an export does.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{ComboBox, DragValue, ProgressBar, RichText, Ui};
use splice_audio::duck::{self, BOUNDS, Ducking};
use splice_audio::level::{self, Level, Levelled, Target};
use splice_audio::loudness::{TARGET_RANGE, TARGETS};
use splice_audio::parts;
use splice_audio::source::SourceProvider;
use splice_model::edit::levels;
use splice_model::edit::project_ops::{set_track_automation, track_count};
use splice_model::schema::{Clip, TrackKind};
use splice_model::{ClipId, Project, ValidProject};

use crate::app::SpliceApp;
use crate::automation::Curve;
use crate::clip_menu::MenuTarget;
use crate::commands::Command;
use crate::number::ByHand as _;
use crate::theme;

/// The commands.
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    /// Bring each of the clips to a loudness or a peak by itself (its volume, then its boost).
    Normalise {
        clips: Vec<ClipId>,
        to: Target,
    },
    /// Set the volume and boost of clips (one edit).
    Levels(Vec<(ClipId, Level)>),
    /// Turn sound track `music` down while there is speech on sound track `speech`.
    Duck {
        music: u16,
        speech: u16,
        how: Ducking,
    },
    /// Take the points ducking made on a sound track away.
    RemoveDucking(u16),
    /// Stop listening: nothing is changed.
    Cancel,
    Show(Window),
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    Normalise,
    Duck,
}

impl Window {
    fn title(self) -> &'static str {
        match self {
            Window::Normalise => "Normalise volume",
            Window::Duck => "Duck music under speech",
        }
    }
}

/// What was asked for, for when it has been listened to.
enum Asked {
    Normalise { clips: Vec<ClipId>, to: Target },
    Duck { music: u16, speech: u16, how: Ducking },
}

enum Found {
    Levels(Vec<Levelled>),
    Speech(Vec<(f64, f64)>),
}

struct Job {
    asked: Asked,
    /// The sequence that is listened to.
    project: ValidProject,
    cancel: Arc<AtomicBool>,
    /// How much is done, from 0 to 1 (an `f64`'s bits).
    done: Arc<AtomicU64>,
    /// And what there is to say of how it was heard.
    found: Receiver<Result<(Found, Option<String>), String>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The state, and what the windows are set to.
pub struct State {
    window: Option<Window>,
    job: Option<Job>,
    peak: bool,
    loudness: f64,
    highest: f64,
    music: u16,
    speech: u16,
    how: Ducking,
}

impl Default for State {
    fn default() -> State {
        State {
            window: None,
            job: None,
            peak: false,
            loudness: -16.0,
            highest: -3.0,
            music: 2,
            speech: 1,
            how: Ducking::default(),
        }
    }
}

impl State {
    /// Stops listening; whether it was. What would be found is not of the sequence open now.
    pub(crate) fn forget(&mut self) -> bool {
        self.job.take().is_some()
    }

    /// The title of the window that is open, unless something is being listened to for it.
    pub(crate) fn title(&self) -> Option<&'static str> {
        self.window.filter(|_| self.job.is_none()).map(Window::title)
    }

    /// How much has been listened to, while something is.
    pub fn progress(&self) -> Option<f64> {
        self.job.as_ref().map(|j| f64::from_bits(j.done.load(Ordering::Relaxed)))
    }

    /// Listens no longer: nothing is changed.
    pub(crate) fn stop(&mut self) {
        self.job = None;
    }
}

/// The volume points and the fader of sound track `n`.
fn volume_of(p: &Project, n: u16) -> (&[splice_model::schema::AutomationPoint], f64) {
    let gain = p.track_mix.as_ref().and_then(|m| m.get(&format!("-{n}"))).and_then(|m| m.gain).unwrap_or(100.0);
    (Curve::Volume.points(p, n), gain)
}

/// Whether two clips make the same sound (wherever they lie).
fn same(a: &Clip, b: &Clip) -> bool {
    *a == Clip { start: a.start, track: a.track, link_group: a.link_group.clone(), ..b.clone() }
}

/// A clip over the threshold from end to end for at least this long is not taken for speech
/// without a word, seconds.
const NO_PAUSE: f64 = 10.0;

/// The file a clip's sound is read from.
fn file_of(p: &Project, c: &Clip) -> Option<String> {
    p.media_of(c).map(|m| m.src.clone())
}

/// Whether the sound of sound track `n` is the same in both.
fn same_track(a: &Project, b: &Project, n: u16) -> bool {
    let of = |p: &Project| -> Vec<(Arc<Clip>, Option<String>)> {
        let on = p.clips.iter().filter(|c| c.track.signed() == -i32::from(n));
        on.map(|c| (c.clone(), file_of(p, c))).collect()
    };
    let mix = |p: &Project| p.track_mix.as_ref().and_then(|m| m.get(&format!("-{n}"))).cloned();
    of(a) == of(b) && mix(a) == mix(b)
}

impl SpliceApp {
    pub(crate) fn sound_job(&mut self, what: Do) -> Result<(), String> {
        match what {
            Do::Normalise { clips, to } => {
                to.check()?;
                let p = self.doc.project().clone();
                let clips: Vec<ClipId> =
                    clips.into_iter().filter(|id| p.clip(id).is_some_and(|c| self.sounds(c))).collect();
                if clips.is_empty() {
                    return Err("Select one or more clips with sound first.".into());
                }
                // (A locked track is said now, not after listening.)
                let now: Vec<_> = clips.iter().filter_map(|id| Some((id.clone(), Level::of(p.clip(id)?)))).collect();
                self.edit(|p, c, _| levels::set_levels(p, &now, c))?;
                let ids = clips.clone();
                self.listen(Asked::Normalise { clips: clips.clone(), to }, clips, move |p, provider, cancel, tell| {
                    level::level_clips(p, &ids, to, provider, cancel, tell).map(Found::Levels)
                })
            }
            Do::Levels(to) => self.edit_sound(|p, c, _| levels::set_levels(p, &to, c)).map(|_| ()),
            Do::Duck { music, speech, how } => {
                how.check()?;
                let tracks = track_count(self.doc.project(), TrackKind::Audio) as u16;
                if [music, speech].iter().any(|t| !(1..=tracks).contains(t)) {
                    return Err(format!("The sound tracks are A1 to A{tracks}."));
                }
                if music == speech {
                    return Err("The music and the speech have to be on two tracks.".into());
                }
                let on = |c: &&Arc<Clip>| c.track.signed() == -i32::from(speech);
                let clips = self.doc.project().clips.iter().filter(on).map(|c| c.id.clone()).collect();
                self.listen(Asked::Duck { music, speech, how }, clips, move |p, provider, cancel, tell| {
                    duck::speech(p, speech, how.threshold, provider.clone(), cancel, tell).map(Found::Speech)
                })
            }
            Do::RemoveDucking(track) => {
                let (points, _) = volume_of(self.doc.project(), track);
                let own: Vec<_> = points.iter().filter(|k| k.duck != Some(true)).cloned().collect();
                if own.len() == points.len() {
                    return Err(format!("There is no ducking on A{track}."));
                }
                self.edit_sound(|p, c, _| set_track_automation(p, track, false, own, c)).map(|_| ())
            }
            Do::Cancel => {
                if self.sound_jobs.forget() {
                    self.notify("Cancelled: the sound is as it was.");
                }
                Ok(())
            }
            Do::Show(w) => {
                self.sound_jobs.window = Some(w);
                Ok(())
            }
            Do::Close => {
                self.sound_jobs.window = None;
                Ok(())
            }
        }
    }

    /// Listens to `clips` on a thread of its own.
    fn listen(
        &mut self,
        asked: Asked,
        clips: Vec<ClipId>,
        work: impl FnOnce(
            &Project,
            &Arc<dyn SourceProvider>,
            &AtomicBool,
            &(dyn Fn(f64) + Sync),
        ) -> Result<Found, splice_audio::Error>
        + Send
        + 'static,
    ) -> Result<(), String> {
        if self.sound_jobs.job.is_some() {
            return Err("The sound is being listened to already: wait for it, or cancel it.".into());
        }
        let project = self.doc.project().clone();
        let base = self.doc.base_dir().map(std::path::Path::to_path_buf);
        let find = crate::engine::resolver(Arc::new(std::sync::RwLock::new(base)));
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicU64::new(0));
        let (tx, found) = channel();
        let (p, stop, told) = (project.clone(), cancel.clone(), done.clone());
        let parts = self.proxies.view().parts.clone();
        std::thread::Builder::new()
            .name("splice-listen".into())
            .spawn(move || {
                let clips: Vec<Clip> = clips.iter().filter_map(|id| Some((**p.clip(id)?).clone())).collect();
                let (heard, store, file) =
                    (parts::heard_by(&p, &clips).unwrap_or_default(), parts.clone(), find.clone());
                let lacks = || store.as_ref().map(|s| parts::missing(s, &heard, &*file)).unwrap_or_default();
                let mut as_is = lacks();
                let provider = crate::proxies::provider(parts, move |m| find(m));
                let tell = move |f: f64| told.store(f.to_bits(), Ordering::Relaxed);
                let found = work(&p, &provider, &stop, &tell);
                as_is.extend(lacks());
                let as_is = parts::said_not_ready(&as_is);
                let as_is = as_is.map(|what| format!("{what} So it was measured: do this again once it is."));
                let found = found.map(|found| (found, as_is));
                let _ = tx.send(found.map_err(|e| e.to_string()));
            })
            .map_err(|e| e.to_string())?;
        self.sound_jobs.job = Some(Job { asked, project, cancel, done, found });
        Ok(())
    }

    /// Each frame: takes what was found up, and shows the windows.
    pub(crate) fn sound_jobs_frame(&mut self, ctx: &egui::Context) {
        // (What the assistant asked for, it takes: it is part of its undo step.)
        if !self.agent.measuring(crate::agent::tools::Measure::Sound) {
            match self.take_sound() {
                Some(Ok((said, true))) => self.notify(said),
                Some(Ok((why, false)) | Err(why)) => self.notify_failure(why),
                None => {}
            }
        }
        if self.sound_jobs.job.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.sound_windows(ctx);
    }

    /// What listening came to, once it is done: the edit made, what there is to say of it, and
    /// whether all came out as it was asked for; or why nothing was changed.
    pub(crate) fn take_sound(&mut self) -> Option<Result<(String, bool), String>> {
        let answer = match self.sound_jobs.job.as_ref()?.found.try_recv() {
            Err(TryRecvError::Empty) => return None,
            answer => answer,
        };
        let job = self.sound_jobs.job.take()?;
        let result = match answer {
            Ok(Ok((found, as_is))) => self.found_sound(&job, found).map(|(said, well)| match as_is {
                Some(what) => (format!("{said} {what}"), false),
                None => (said, well),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("it stopped without an answer".into()),
        };
        Some(result.map_err(|e| format!("The sound was left as it is: {e}")))
    }

    fn found_sound(&mut self, job: &Job, found: Found) -> Result<(String, bool), String> {
        let now = self.doc.project().clone();
        match (&job.asked, found) {
            (Asked::Normalise { clips, to }, Found::Levels(all)) => {
                let kept = |id: &ClipId| {
                    now.clip(id).zip(job.project.clip(id)).is_some_and(|(a, b)| {
                        same(a, b) && file_of(&now, a) == file_of(&job.project, b) && self.sounds(a)
                    })
                };
                let (all, other): (Vec<Levelled>, Vec<Levelled>) = all.into_iter().partition(|l| kept(&l.clip));
                let set: Vec<(ClipId, Level)> = all.iter().filter_map(|l| Some((l.clip.clone(), l.set?))).collect();
                if !set.is_empty() {
                    self.run(Command::Sound(Do::Levels(set)))?;
                }
                let name = |id: &ClipId| {
                    let c = now.clip(id);
                    let m = c.and_then(|c| now.media_of(c)).map(|m| m.name.clone());
                    c.and_then(|c| c.title.clone().filter(|t| !t.is_empty())).or(m).unwrap_or_else(|| "A clip".into())
                };
                let there = all.iter().filter(|l| l.note.is_none()).count();
                let level = to.text(match to {
                    Target::Loudness(v) | Target::Peak(v) => *v,
                });
                let mut text = match (there, clips.len()) {
                    (n, all) if n == all && n == 1 => format!("The clip is at {level}."),
                    (n, all) if n == all => format!("All {n} clips are at {level}."),
                    (n, all) => format!("{n} of {all} clips are at {level}."),
                };
                for l in &all {
                    if let Some(note) = &l.note {
                        text += &format!(" {} {note}.", name(&l.clip));
                    }
                }
                for l in &other {
                    text += &format!(" {} was changed meanwhile and left as it is.", name(&l.clip));
                }
                Ok((text, there == clips.len()))
            }
            (Asked::Duck { music, speech, how }, Found::Speech(words)) => {
                if !same_track(&now, &job.project, *speech) {
                    return Err(format!("A{speech} was changed while it was listened to. Duck again."));
                }
                if words.is_empty() {
                    return Err(format!("there is no speech over {:.0} dBFS on A{speech}.", how.threshold));
                }
                let (points, fader) = volume_of(&now, *music);
                let d = duck::duck(points, fader, &words, how, now.frame_rate)?;
                let track = *music;
                self.edit_sound(|p, c, _| set_track_automation(p, track, false, d.points, c))?;
                self.show_automation(track, Some(Curve::Volume));
                let times = if d.times == 1 { "once".into() } else { format!("{} times", d.times) };
                let own = match d.own {
                    0 => String::new(),
                    1 => " One of your own points is where it is down, and was left as it is.".into(),
                    n => format!(" {n} of your own points are where it is down, and were left as they are."),
                };
                // Nobody speaks for so long without a breath: that is its noise.
                let all_through = now.clips.iter().any(|c| {
                    let (from, to) = (c.start.as_secs_f64(), (c.start + c.duration).as_secs_f64());
                    c.track.signed() == -i32::from(*speech)
                        && c.is_enabled()
                        && to - from >= NO_PAUSE
                        && words.iter().any(|(a, b)| *a <= from + 0.1 && *b >= to - 0.1)
                });
                let noise = if all_through {
                    format!(
                        " A{speech} is never under {:.0} dBFS for a whole clip: if that is noise and not speech, \
                         raise \"Speech is over\" and duck again.",
                        how.threshold
                    )
                } else {
                    String::new()
                };
                Ok((format!("A{track} goes down {times} under the speech on A{speech}.{own}{noise}"), true))
            }
            _ => Err("it stopped without an answer".into()),
        }
    }

    /// The clip menu's item.
    pub(crate) fn normalise_section(&mut self, ui: &mut Ui, target: &MenuTarget) {
        let sound = target.clip.as_ref().is_some_and(|_| !self.clips_to_level().is_empty());
        if sound && ui.button("Normalise volume…").clicked() {
            self.pending.push(Command::Sound(Do::Show(Window::Normalise)));
            ui.close();
        }
    }

    /// The Sequence menu's items.
    pub(crate) fn sound_menu(&mut self, ui: &mut Ui) {
        for (name, window) in
            [("Normalise volume of clips…", Window::Normalise), ("Duck music under speech…", Window::Duck)]
        {
            if ui.button(name).clicked() {
                self.pending.push(Command::Sound(Do::Show(window)));
                ui.close();
            }
        }
        if ui.button("Record voice-over…").clicked() {
            self.pending.push(Command::Voice(crate::voice::Do::Show(true)));
            ui.close();
        }
    }

    /// The selected clips that make sound.
    fn clips_to_level(&self) -> Vec<ClipId> {
        let p = self.doc.project();
        let sounds = |id: &&ClipId| p.clip(id).is_some_and(|c| self.sounds(c));
        self.selection.iter().filter(sounds).cloned().collect()
    }

    fn sound_windows(&mut self, ctx: &egui::Context) {
        let centre = ctx.content_rect().center();
        let window = |title: &'static str| {
            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .pivot(egui::Align2::CENTER_CENTER)
                .default_pos(centre)
        };
        if let Some(done) = self.sound_jobs.progress() {
            window("Listening to the sound").show(ctx, |ui| {
                ui.add(ProgressBar::new(done as f32).desired_width(280.0).show_percentage());
                if ui.button("Cancel").clicked() {
                    self.pending.push(Command::Sound(Do::Cancel));
                }
            });
            return;
        }
        let mut open = true;
        match self.sound_jobs.window {
            None => return,
            Some(Window::Normalise) => {
                window(Window::Normalise.title()).open(&mut open).show(ctx, |ui| self.normalise_ui(ui));
            }
            Some(Window::Duck) => {
                window(Window::Duck.title()).open(&mut open).show(ctx, |ui| self.duck_ui(ui));
            }
        }
        if !open {
            self.pending.push(Command::Sound(Do::Close));
        }
    }

    fn normalise_ui(&mut self, ui: &mut Ui) {
        let clips = self.clips_to_level();
        let s = &mut self.sound_jobs;
        muted(
            ui,
            "Brings each selected clip to the same level by itself, with its volume and, where that is not enough, its boost.",
        );
        ui.horizontal(|ui| {
            ui.radio_value(&mut s.peak, false, "Loudness");
            ui.radio_value(&mut s.peak, true, "Highest peak");
        });
        ui.horizontal(|ui| {
            let l = ui.label("Level");
            let field = if s.peak {
                let (low, high) = level::PEAK_RANGE;
                DragValue::new(&mut s.highest).range(low..=high).by_hand(ui, " dBFS")
            } else {
                DragValue::new(&mut s.loudness).range(TARGET_RANGE.0..=TARGET_RANGE.1).by_hand(ui, " LUFS")
            };
            ui.add(field.speed(0.1).max_decimals(1)).labelled_by(l.id);
            if !s.peak {
                let l = ui.label("as for");
                let now = TARGETS.iter().find(|(_, v)| *v == s.loudness).map_or("…", |(n, _)| n);
                ComboBox::from_id_salt("normalise-for")
                    .selected_text(now)
                    .show_ui(ui, |ui| {
                        for (name, v) in TARGETS {
                            ui.selectable_value(&mut s.loudness, v, format!("{name} ({v} LUFS)"));
                        }
                    })
                    .response
                    .labelled_by(l.id);
            }
        });
        let to = if s.peak { Target::Peak(s.highest) } else { Target::Loudness(s.loudness) };
        let text = match clips.len() {
            0 => "Select one or more clips with sound on the timeline.".to_string(),
            1 => "1 clip is selected.".into(),
            n => format!("{n} clips are selected."),
        };
        muted(ui, &text);
        ui.horizontal(|ui| {
            if ui.add_enabled(!clips.is_empty(), egui::Button::new("Normalise")).clicked() {
                self.pending.push(Command::Sound(Do::Normalise { clips, to }));
            }
            if ui.button("Close").clicked() {
                self.pending.push(Command::Sound(Do::Close));
            }
        });
    }

    fn duck_ui(&mut self, ui: &mut Ui) {
        let p = self.doc.project().clone();
        let tracks = track_count(&p, TrackKind::Audio) as u16;
        let s = &mut self.sound_jobs;
        muted(ui, "Writes volume points on the music's track. Made again, they are replaced; your own points stay.");
        egui::Grid::new("duck").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            for (label, id, track) in
                [("Music on", "duck-music", &mut s.music), ("Speech on", "duck-speech", &mut s.speech)]
            {
                let l = ui.label(label);
                ComboBox::from_id_salt(id)
                    .selected_text(format!("A{track}"))
                    .show_ui(ui, |ui| {
                        (1..=tracks).for_each(|n| {
                            ui.selectable_value(track, n, format!("A{n}"));
                        });
                    })
                    .response
                    .labelled_by(l.id);
                ui.end_row();
            }
            let h = &mut s.how;
            let rows = [
                ("Turn down by", &mut h.amount, " dB", 0.1, "How much quieter the music is under speech."),
                ("Fade down", &mut h.down, " s", 0.01, "It ends where the speech begins."),
                ("Fade up", &mut h.up, " s", 0.01, "It begins where the speech ends."),
                (
                    "Speech is over",
                    &mut h.threshold,
                    " dBFS",
                    0.2,
                    "Room noise and breaths under this level are no speech.",
                ),
                ("Stay down in pauses under", &mut h.pause, " s", 0.01, "Shorter pauses do not bring the music back."),
            ];
            for ((label, value, unit, speed, tip), (_, _, low, high)) in rows.into_iter().zip(BOUNDS) {
                let l = ui.label(label);
                let field = DragValue::new(value).range(low..=high).speed(speed).max_decimals(2).by_hand(ui, unit);
                ui.add(field).labelled_by(l.id).on_hover_text(tip);
                ui.end_row();
            }
        });
        let (music, speech, how) = (s.music, s.speech, s.how);
        let made = Curve::Volume.points(&p, music).iter().filter(|k| k.duck == Some(true)).count();
        ui.horizontal(|ui| {
            let ready = music != speech && music.max(speech) <= tracks;
            let name = if made > 0 { "Duck again" } else { "Duck" };
            let why = "Choose two tracks this sequence has.";
            let duck = ui.add_enabled(ready, egui::Button::new(name)).on_disabled_hover_text(why);
            let again = "Makes the ducking's points anew, also those you have moved. Points you added stay.";
            if (if made > 0 { duck.on_hover_text(again) } else { duck }).clicked() {
                self.pending.push(Command::Sound(Do::Duck { music, speech, how }));
            }
            if ui.add_enabled(made > 0, egui::Button::new("Remove ducking")).clicked() {
                self.pending.push(Command::Sound(Do::RemoveDucking(music)));
            }
            if ui.button("Close").clicked() {
                self.pending.push(Command::Sound(Do::Close));
            }
        });
    }
}

fn muted(ui: &mut Ui, text: &str) {
    ui.set_max_width(340.0);
    ui.add(egui::Label::new(RichText::new(text).color(theme::MUTED).small()).wrap());
}
