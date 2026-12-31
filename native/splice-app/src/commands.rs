//! The command layer: every change the interface makes (keys, mouse, menus, panels) is a
//! [`Command`], run by [`SpliceApp::run`]. Edits go through `splice-model`'s session, so each is
//! validated and is one undo step; a refused edit leaves the project unchanged and says why in
//! the status bar. Tests and the edit fuzzer drive the application through this same layer.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use splice_model::edit::ops::{self, Ctx, Move, Outcome, PlaceMode, Placement, TrackPatch};
use splice_model::edit::project_ops::{self as po, ClipLook, MediaPatch, MixPatch};
use splice_model::edit::{Edge, Ids};
use splice_model::editorial;
use splice_model::schema::{ClipKind, Media, MediaKind, SourceMarks, TrackKind, TrackRef};
use splice_model::track;
use splice_model::{ClipId, FrameRate, MediaId, ModelError, Time, ValidProject};

use crate::app::{Focus, SpliceApp, Tool};
use crate::document::Document;
use crate::keymap::Action;
use crate::subject::SubjectEdit;

/// How a click changes the clip selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectMode {
    /// Only these.
    Replace,
    /// These as well.
    Add,
    /// Flip each.
    Toggle,
    /// Keep the selection if these are in it (pressing on a selected clip to drag it).
    Keep,
}

/// Where the source's sound goes on insert and overwrite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundTarget {
    /// The audio track with the picture's number (V2 → A2).
    WithPicture,
    /// This audio track.
    Track(u16),
    /// No separate sound clip.
    None,
}

/// A keyframe change at the playhead (see [`crate::grade`]).
#[derive(Clone, Debug, PartialEq)]
pub enum KeyEdit {
    /// Set the value: a keyframe if the property is animated, the clip's own value otherwise.
    Value(f64),
    /// A keyframe with the current value.
    Add,
    /// Remove the keyframe here.
    Remove,
    /// Animation on or off (the stopwatch).
    Animate(bool),
    /// The easing of the key here (`None`: linear).
    Easing(Option<String>),
}

/// Everything the interface can ask for.
#[derive(Clone, Debug)]
pub enum Command {
    /// A keyboard action (also used by menus and buttons).
    Action(Action),
    NewProject {
        name: String,
        width: u32,
        height: u32,
        rate: FrameRate,
    },
    Open(PathBuf),
    Save,
    SaveAs(PathBuf),
    /// How much of the program picture is drawn while playing, and while paused.
    PlaybackResolution(crate::resolution::Resolution),
    PausedResolution(crate::resolution::Resolution),
    /// Proxies: which one the monitors show, making them, their folder.
    Proxies(crate::proxies::Do),
    /// Files dropped on the window.
    Files(crate::drops::Do),
    ShowDropped(bool),
    /// Show the program picture alone on this screen of the desktop.
    FullScreenOn(usize),
    /// Open the autosave at this index of the recovery list.
    Recover(usize),
    DiscardRecoveries,
    Import(Vec<PathBuf>),
    ImportFolder(PathBuf),
    AddBin(String),
    RemoveBin(String),
    FileMedia(Vec<MediaId>, Option<String>),
    RenameMedia(MediaId, String),
    Relink(MediaId, PathBuf),
    /// Relink every offline item to a file of the same name in a folder (searched recursively).
    RelinkFolder(PathBuf),
    RemoveMedia(Vec<MediaId>),
    OpenSource(MediaId),
    SourceSeek(Time),
    SourceMark(Edge, Option<Time>),
    SetTargets {
        picture: Option<u16>,
        sound: SoundTarget,
    },
    Place(PlaceMode),
    /// The source monitor's picture dropped on a timeline track at a time (overwrite; `insert`
    /// with Ctrl).
    PlaceAt {
        lane: TrackRef,
        at: Time,
        insert: bool,
    },
    /// A new adjustment clip at `at` (the playhead), on `lane` when one is given (dropped on it),
    /// else above every picture clip it overlaps; it is selected.
    NewAdjustment {
        lane: Option<TrackRef>,
        at: Time,
    },
    /// A new title at `at` (the playhead), above every video track; it is selected.
    NewTitle {
        at: Time,
    },
    /// Closing the program: asks about unsaved work first.
    Quit,
    /// A title's text and style changed.
    SetTitle(ClipId, Box<splice_model::edit::titles::TitlePatch>),
    /// The text of a file put in a title.
    TitleText(ClipId, PathBuf),
    /// Puts the look of that name ([`crate::title_looks`]) on a title; the text stays.
    TitleLook(ClipId, String),
    /// Keeps a title's look in the preferences (over the one of that name), or takes one away.
    SaveTitleLook(ClipId, String),
    DeleteTitleLook(String),
    /// A title made this many frames long.
    TitleLength(ClipId, i64),
    /// A picture's position, percent from the frame's middle (a keyframe at the playhead for what
    /// is animated).
    MovePicture(ClipId, (f64, f64)),
    /// Nest the selected clips as a sequence of this name (blank: the next free name).
    Nest(String),
    /// Step into the nested sequence held by this media item.
    EnterNest(MediaId),
    /// Step out of open nests until this many are open.
    ExitNest(usize),
    /// A new caption at the playhead.
    AddCaption,
    /// A caption changed, or (`None`) removed.
    EditCaption(String, Option<Box<splice_model::edit::captions::CaptionPatch>>),
    /// Add the cues of a SubRip file.
    ImportCaptions(PathBuf),
    /// The captions' look changed, or (`None`) is the plain one again.
    CaptionStyle(Option<Box<splice_model::edit::titles::TitlePatch>>),
    /// Write the captions to a file (SubRip, or WebVTT for `.vtt`); `replace` names the existing
    /// file the user agreed to replace.
    ExportCaptions(PathBuf, Option<PathBuf>),
    Seek(Time),
    Select(Vec<ClipId>, SelectMode),
    MoveClips(Vec<Move>),
    Trim {
        id: ClipId,
        edge: Edge,
        at: Time,
        ripple: bool,
        linked: bool,
    },
    Roll {
        left: ClipId,
        right: ClipId,
        at: Time,
    },
    Slip {
        id: ClipId,
        delta: Time,
    },
    Slide {
        id: ClipId,
        delta: Time,
    },
    Razor {
        id: ClipId,
        at: Time,
        linked: bool,
    },
    Delete {
        ids: Vec<ClipId>,
        ripple: bool,
    },
    TrackLock(TrackRef, bool),
    TrackSync(TrackRef, bool),
    TrackHide(TrackRef, bool),
    TrackMute(u16, bool),
    TrackSolo(u16, bool),
    /// An audio track's fader gain in percent (0-200).
    TrackGain(u16, f64),
    /// An audio track's pan (-100 to 100).
    TrackPan(u16, f64),
    AddTrack(TrackKind),
    RemoveTrack(TrackKind),
    SetLook(ClipId, ClipLook),
    /// Scale, position and rotation back to neutral, their keyframes removed (opacity stays).
    ResetPosition(ClipId),
    SetSpeed(ClipId, f64),
    /// A clip's speed ramp keys on it and its link group (`None`: the ramp removed); its length
    /// follows (rippling the clips after it when ripple mode is on).
    SetRamp(ClipId, Option<Vec<splice_model::edit::curves::Point>>),
    /// The sound of a clip's speed ramp (`pitch`, `varispeed`, `mute`), on its link group.
    SetSpeedAudio(ClipId, String),
    SetEnabled(ClipId, bool),
    MatchFrameOf(ClipId),
    /// Open sequence or timeline `index` of a Premiere or Resolve project (read only).
    OpenForeign(PathBuf, i64),
    /// File > Save back to Premiere (asks first).
    SavePremiere,
    /// Save back to Premiere without asking (the confirmation's button, tests).
    SavePremiereNow,
    /// Start an export.
    Export(Box<crate::export::ExportSettings>),
    /// Start an AAF turnover.
    Turnover(Box<crate::interchange::AafSettings>),
    /// A clip's whole grade (`None`: no grade).
    SetColour(ClipId, Option<Box<splice_model::schema::ClipColor>>),
    /// Takes a clip's grade off, with its keyframes.
    ResetGrade(ClipId),
    /// A clip's colour with its keyframes (one edit: a change of its secondary corrections).
    SetGrade(ClipId, Box<crate::grade::GradeCopy>),
    /// The secondary corrections' eyedropper: the colour at fractions of the frame, for the
    /// ranges of one of the clip's corrections.
    PickSecondary(ClipId, u8, crate::secondary_monitor::Pick, [f32; 2]),
    /// A clip's effects and keyframes (one edit: the effect controls, a dragged mask handle).
    SetFx(ClipId, Box<crate::effects::ClipFx>),
    /// A clip's noise reduction on (its noise is measured) or off.
    SwitchDenoise(ClipId, bool),
    MeasureNoise(ClipId),
    /// The eyedropper's click, at fractions of the frame: the clip's key colour.
    PickKey {
        clip: ClipId,
        at: [f32; 2],
    },
    /// Analyse a clip's motion for its stabilisation (in the background).
    Analyse(ClipId),
    /// Stop a clip's motion analysis.
    CancelAnalysis(ClipId),
    /// A keyframeable property of a clip, at the playhead.
    Key {
        clip: ClipId,
        prop: &'static str,
        edit: KeyEdit,
    },
    /// Track what a mask or a correction's window is on, or change its track.
    Track(crate::tracking::TrackEdit),
    /// Work out what a mask made from the picture reads, stop that, or delete all of it.
    Map(crate::maps_ui::MapEdit),
    /// Set a depth mask to the distance of what was clicked on.
    Depth(crate::depth::DepthEdit),
    /// The magic mask: its clicks, and what is made of it.
    Subject(SubjectEdit),
    /// Go along with a track of another clip, or no more.
    Follow(crate::following::FollowEdit),
    /// Track a clip's camera, or put something in the scene it saw.
    Camera(crate::camera::CameraEdit),
    /// Put a clip's corners somewhere, or have them go along with something.
    Pin(crate::pin_ui::PinEdit),
    CopyGrade(ClipId),
    /// One of the pastes of copied clips, and which clips another window copied since.
    Paste(Action, Option<u64>),
    /// Paste the copied grade on these clips (one undo step).
    PasteGrade(Vec<ClipId>),
    /// Finds values of a clip's Basic controls that balance its picture ([`crate::balance_ui`]).
    AutoColour(ClipId),
    /// Finds values that bring `clip` near to how `to` looks.
    MatchColour {
        clip: ClipId,
        to: ClipId,
    },
    /// Stops either.
    StopBalance,
    /// Keeps a clip's grade under a name ([`crate::grade_looks`]); `replace`: over the look of that name.
    SaveLook {
        clip: ClipId,
        name: String,
        replace: bool,
    },
    /// Puts a saved look on these clips (one undo step).
    ApplyLook(Vec<ClipId>, String),
    RenameLook {
        from: String,
        to: String,
    },
    DeleteLook(String),
    /// Writes a clip's grade as it is at the playhead as a `.cube`; the second path is the file whose
    /// replacement was confirmed.
    ExportCube(ClipId, PathBuf, Option<PathBuf>),
    /// Read a `.cube` file as a clip's look.
    LoadLut(ClipId, PathBuf),
    /// A change of these clips' camera RAW settings (one undo step).
    Raw(Vec<ClipId>, splice_model::camera_raw::Change),
    /// These clips are right as they stand ([`crate::upright`]).
    Upright(Vec<ClipId>),
    /// The RAW white balance picker's click, at fractions of the frame.
    PickNeutral(ClipId, [f32; 2]),
    /// The input colour (or input LUT) of media items, in one step.
    SetInput(Vec<MediaId>, crate::input_colour::InputChoice),
    /// List a folder's `.cube` files in the colour page.
    BrowseLuts(PathBuf),
    /// Make a multicam clip from 2 to 9 sources.
    CreateMulticam {
        media: Vec<MediaId>,
        sync: crate::multicam::SyncBy,
        audio: splice_model::schema::AudioMode,
        name: Option<String>,
    },
    /// Make a multicam clip synced by sound, listening on a thread of its own (the window's
    /// Create; [`Command::CreateMulticam`] waits for it).
    ListenForMulticam {
        media: Vec<MediaId>,
        audio: splice_model::schema::AudioMode,
        name: Option<String>,
    },
    /// The multicam clip at the playhead to `angle`: a cut there, or (`cut == false`) the
    /// whole clip.
    SwitchAngle {
        angle: usize,
        cut: bool,
    },
    /// A multicam item's sound.
    MulticamAudio {
        media: MediaId,
        mode: splice_model::schema::AudioMode,
        angle: Option<u8>,
    },
    /// A marker (sequence or clip) changed, or (`None`) removed.
    EditMarker(String, Option<Box<splice_model::edit::ops::MarkerPatch>>),
    /// Write the markers list to a file (CSV, or text for `.txt`); `replace` names the existing
    /// file the user agreed to replace.
    ExportMarkers(PathBuf, Option<PathBuf>),
    /// Import a timeline file (FCPXML, FCP 7 XML, EDL, OTIO) as a new project.
    ImportTimeline(PathBuf),
    /// Export the timeline (FCPXML, FCP 7 XML, EDL, OTIO).
    ExportTimeline(Box<crate::timeline_io::TimelineExport>),
    /// Select a transition on the timeline by the clip that comes in with it (`None`: none).
    SelectTransition(Option<ClipId>),
    /// Change or remove a transition.
    EditTransition(ClipId, crate::transitions::TransitionEdit),
    /// Add a transition of a type at the cut a clip starts on.
    AddTransition(ClipId, splice_model::schema::Transition),
    /// Makes a type and a look what the default key adds.
    SetDefaultTransition(splice_model::schema::Transition, splice_model::transition::TransitionStyle),
    /// A clip's fades, channels and volume.
    SetSound(ClipId, Box<po::ClipSound>),
    /// Show the sound effects panel, for a track or the master (`None`: the selected clip).
    OpenSoundFx(Option<crate::sound_fx::FxTarget>),
    /// Show or hide a sound track's automation on the timeline.
    ShowAutomation(u16, Option<crate::automation::Curve>),
    /// A sound track's automation points.
    SetAutomation(u16, crate::automation::Curve, Vec<splice_model::schema::AutomationPoint>),
    /// The sound effects of a clip, a track or the master bus (`None`: none).
    SoundFx(crate::sound_fx::FxTarget, Option<Box<splice_model::schema::AudioFx>>),
    /// Bringing clips to a level, and music ducked under speech.
    Sound(crate::sound_jobs::Do),
    /// Speech to text, and what is done with words.
    Speech(crate::speech::Do),
    /// The models that nets are in.
    Models(crate::models_ui::Do),
    /// Working in one project with others.
    Together(crate::together::Do),
    /// Taking clips' sound apart, and the levels of its parts.
    Separate(crate::separate::Do),
    /// Recording a voice-over.
    Voice(crate::voice::Do),
    /// Trim mode on (at the cut nearest the playhead) or off.
    TrimMode(bool),
    /// Trim mode's next trim type.
    TrimCycle,
    /// Trim the cut by frames.
    TrimBy(i64),
    /// Trim mode to the next (`true`) or previous cut on its track.
    TrimNext(bool),
    /// Subclips made, changed and trimmed past.
    Subclip(crate::subclips::Do),
    /// Cut, copy, paste and the other everyday clip edits, and the sequence's settings.
    Clip(crate::clipboard::ClipEdit),
}

/// Notes the files and folders a command names ([`splice_media::redact::remember`]).
fn remember_command_paths(c: &Command) {
    use splice_media::redact::remember;
    match c {
        Command::Proxies(crate::proxies::Do::Folder(Some(p))) => splice_media::redact::remember_folder(p),
        Command::Proxies(crate::proxies::Do::Attach(to)) => to.iter().for_each(|(_, p)| remember(p)),
        // Folders: their whole path, and their own name, are folder names.
        Command::ImportFolder(p) | Command::RelinkFolder(p) | Command::BrowseLuts(p) => {
            splice_media::redact::remember_folder(p)
        }
        Command::Voice(crate::voice::Do::Folder(Some(p))) => splice_media::redact::remember_folder(p),
        Command::Open(p)
        | Command::SaveAs(p)
        | Command::Relink(_, p)
        | Command::OpenForeign(p, _)
        | Command::LoadLut(_, p)
        | Command::SetInput(_, crate::input_colour::InputChoice::Lut(p))
        | Command::ImportTimeline(p)
        | Command::TitleText(_, p)
        | Command::Speech(crate::speech::Do::UseFile(p))
        | Command::ImportCaptions(p) => remember(p),
        Command::ExportCaptions(p, q) => {
            remember(p);
            if let Some(q) = q {
                remember(q);
            }
        }
        Command::ExportMarkers(p, q) | Command::ExportCube(_, p, q) => {
            remember(p);
            if let Some(q) = q {
                remember(q);
            }
        }
        Command::Import(ps) | Command::Files(crate::drops::Do::Drop(ps, _)) => ps.iter().for_each(|p| remember(p)),
        Command::Export(s) => remember(&s.path),
        Command::Turnover(s) => remember(&s.path),
        _ => {}
    }
}

/// The dialog title for a command whose failure is a failed operation on files (shown in a
/// dialog); `None` for edits, whose refusals stay in the status bar.
fn failure_title(c: &Command) -> Option<&'static str> {
    Some(match c {
        Command::Open(_) | Command::OpenForeign(..) => "Could not open the project",
        Command::Save | Command::SaveAs(_) => "Could not save the project",
        Command::Recover(_) => "Could not recover the autosave",
        Command::Import(_) | Command::ImportFolder(_) => "Could not import",
        Command::Relink(..) | Command::RelinkFolder(_) => "Could not relink",
        Command::SavePremiere | Command::SavePremiereNow => "Could not save the Premiere project",
        Command::Export(_) => "Could not export",
        Command::Turnover(_) => "Could not write the turnover",
        // Stepping out of a nest that cannot be written back: the work is kept in recovery, and
        // the reason says so.
        Command::ExitNest(_) => "Could not step out of the nested sequence",
        _ => return None,
    })
}

impl SpliceApp {
    /// Runs the commands queued by this frame's panels.
    pub fn run_pending(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        for c in pending {
            let Some(c) = self.offer_match(c) else { continue };
            // Its arguments as file names only (folders and a user's text not at all); its error
            // is scrubbed of the paths Splice knows when it is logged.
            let shown = splice_media::redact::redacted_debug(&format!("{c:?}"));
            let failure = failure_title(&c);
            self.doc.editor.typing(self.typed_by(&c));
            let ran = self.run_waiting(c);
            self.together_send("");
            self.doc.editor.typing(None);
            if let Err(e) = ran {
                log::info!("refused {shown}: {e}");
                match failure {
                    // An operation on files failed: a dialog says why.
                    Some(title) => self.show_error(title, e),
                    // An edit was refused (nothing selected, a locked track): the status bar.
                    None => self.notify_error(e),
                }
            }
        }
    }

    /// The number field a command comes from, if one is typed in: this visit to it and what it
    /// sets. (`150` typed is an edit with each digit, seen at once, and one step to undo.)
    fn typed_by(&self, c: &Command) -> Option<String> {
        let what = match c {
            Command::Key { clip, prop, edit: KeyEdit::Value(_) } => format!("{prop} {clip}"),
            Command::SetLook(clip, _) => format!("look {clip}"),
            Command::SetColour(clip, _) => format!("colour {clip}"),
            Command::SetFx(clip, _) => format!("effects {clip}"),
            Command::SetGrade(clip, _) => format!("corrections {clip}"),
            Command::TrackGain(track, _) => format!("gain {track}"),
            Command::TrackPan(track, _) => format!("pan {track}"),
            Command::EditMarker(id, Some(patch)) if patch.duration.is_some() => format!("length {id}"),
            _ => return None,
        };
        self.typing.visit().map(|n| format!("{n} {what}"))
    }

    /// A new title (`engine.js` `addTitle`), selected once made.
    pub fn new_title(&mut self, at: Time) -> Result<(), String> {
        let mut made: Option<splice_model::ClipId> = None;
        self.edit(|p, ctx, ids| {
            let clip: splice_model::ClipId = ids.fresh();
            made = Some(clip.clone());
            splice_model::edit::titles::add_title(p, clip, at, ctx)
        })?;
        if let Some(id) = made.filter(|id| self.doc.project().clip(id).is_some()) {
            self.run(Command::Select(vec![id], SelectMode::Replace))?;
        }
        Ok(())
    }

    /// Runs an edit through the session: one undo step when it changes the project.
    /// A new adjustment clip (`color-wheels.js` `addAdjustmentClip`), selected once made.
    pub fn new_adjustment(&mut self, lane: Option<TrackRef>, at: Time) -> Result<(), String> {
        let mut made: Option<splice_model::ClipId> = None;
        self.edit(|p, ctx, ids| {
            let clip: splice_model::ClipId = ids.fresh();
            let media = splice_model::MediaId::from(format!("{}-media", clip.as_str()));
            made = Some(clip.clone());
            splice_model::edit::project_ops::add_adjustment_clip(p, (clip, media), at, lane, ctx)
        })?;
        if let Some(id) = made.filter(|id| self.doc.project().clip(id).is_some()) {
            self.run(Command::Select(vec![id], SelectMode::Replace))?;
        }
        Ok(())
    }

    pub fn edit(&mut self, f: impl FnOnce(&ValidProject, Ctx, &mut Ids) -> Outcome) -> Result<bool, String> {
        self.doc.editor.linked_selection = self.prefs.linked_selection;
        let changed = self.doc.editor.apply(f).map_err(ModelError::shown)?;
        if changed {
            self.after_change();
            // Work inside nests that no longer write back into the project is kept at once, every
            // open sequence as its own recovery file (Save and Back refuse it until it is fixed).
            self.keep_unmergeable_work();
        }
        Ok(changed)
    }

    /// Drops selected clips that no longer exist, and what an earlier refusal said.
    pub fn after_change(&mut self) {
        self.status = self.status.take().filter(|s| !s.refusal);
        let p = self.doc.project().clone();
        self.selection.retain(|id| p.clip(id).is_some());
        // (An edit, or its undo, may have changed the frame rate.)
        self.doc.editor.time = p.frame_rate.snap(self.doc.editor.time);
        if self.doc.editor.selected.as_deref().is_some_and(|id| !self.selection.contains(id)) {
            self.doc.editor.selected = self.selection.iter().next().cloned();
        }
        self.check_transition();
    }

    fn selected_ids(&self) -> Vec<ClipId> {
        self.selection.iter().cloned().collect()
    }

    fn primary(&self) -> Option<ClipId> {
        self.doc
            .editor
            .selected
            .clone()
            .filter(|id| self.selection.contains(id))
            .or_else(|| self.selection.iter().next().cloned())
    }

    /// Runs one command.
    pub fn run(&mut self, cmd: Command) -> Result<(), String> {
        self.raw_settle();
        // The paths it names: logged from now on by their file names only.
        remember_command_paths(&cmd);
        // For crash reports: the kind of command only (an action's name), nothing of the project.
        match &cmd {
            Command::Action(a) => crate::crashlog::note_command(&format!("Action {a:?}")),
            c => crate::crashlog::note_command(crate::crashlog::command_kind(&format!("{c:?}"))),
        }
        // (Undo and redo bring back what was; stopping to follow is what was asked for.)
        let asked =
            matches!(&cmd, Command::Follow(_) | Command::Camera(_) | Command::Action(Action::Undo | Action::Redo));
        let (was, generation, nests) = (self.doc.project().clone(), self.generation, self.doc.nests.len());
        let r = self.run_command(cmd);
        if (generation, nests) != (self.generation, self.doc.nests.len()) {
            self.timeline.marks.noted.clear();
        }
        self.correct_notes();
        if r.is_ok() && !asked && (generation, nests) == (self.generation, self.doc.nests.len()) {
            self.tell_let_go(&was);
        }
        // Whatever the command did (an undo or redo, stepping in or out, a recovery), the state
        // now is checked: unmergeable nest work is kept in recovery.
        self.keep_unmergeable_work();
        r
    }

    /// Says what follows nothing any more since the project was `was`, after what the status line
    /// says already.
    fn tell_let_go(&mut self, was: &ValidProject) {
        let now = self.doc.project();
        if ValidProject::ptr_eq(was, now) {
            return;
        }
        let status = self.status.as_mut().filter(|s| !s.error && s.at.elapsed().as_secs() < 1);
        // (What a line that stays says of a clip has been put right already.)
        let notes = &mut self.timeline.marks.noted;
        let stays = |n: &crate::standing::Noted| status.as_ref().is_some_and(|s| s.text.contains(&n.line));
        let said = |id: &ClipId| notes.iter().any(|n| stays(n) && n.clips.contains(id));
        let (line, clips) = crate::standing::let_go_since(was, now, &|id| !said(id));
        if line.is_empty() {
            return;
        }
        notes.retain(stays);
        notes.push(crate::standing::Noted { was: was.clone(), clips, line: line.clone() });
        self.timeline.marks.noted_in = Some(now.clone());
        match status {
            Some(s) if s.text.contains(&line) => {}
            Some(s) => s.text = format!("{} {line}", s.text),
            None => self.notify(line),
        }
    }

    /// What the status line says that an edit lost is taken back, or put right, when a later edit has made it
    /// untrue (corners that crossed on the way to their places).
    pub(crate) fn correct_notes(&mut self) {
        let (now, status) = (self.doc.project(), &mut self.status);
        let marks = &mut self.timeline.marks;
        if marks.noted_in.as_ref().is_some_and(|seen| ValidProject::ptr_eq(seen, now)) {
            return;
        }
        marks.noted_in = (!marks.noted.is_empty()).then(|| now.clone());
        marks.noted.retain_mut(|n| {
            // (Something else is said since.)
            let Some(s) = status.as_mut().filter(|s| s.text.contains(&n.line)) else { return false };
            let (line, _) = crate::standing::let_go_since(&n.was, now, &|id| n.clips.contains(id));
            if line.is_empty() {
                s.text = s.text.replace(&format!("{} ", n.line), "").replace(&n.line, "").trim().to_string();
            } else if line != n.line {
                s.text = s.text.replace(&n.line, &line);
            }
            n.line = line;
            !n.line.is_empty()
        });
        self.status = self.status.take().filter(|s| !s.text.is_empty());
    }

    fn run_command(&mut self, cmd: Command) -> Result<(), String> {
        let frame = self.doc.project().frame_rate.frame();
        if let Command::NewProject { .. }
        | Command::Open(_)
        | Command::OpenForeign(..)
        | Command::ImportTimeline(_)
        | Command::Recover(_) = cmd
        {
            self.voice_lets_go()?;
        }
        match cmd {
            Command::Action(a) => return self.action(a),
            Command::NewProject { name, width, height, rate } => {
                self.replace_document(Document::new(&name, width, height, rate));
            }
            Command::Open(path) => {
                let path = crate::document::in_full(&path);
                // Open takes every kind of project: another application's is read through its
                // reader (a timeline chosen first), a timeline file is imported.
                match crate::interchange::OpenAs::for_path(&path) {
                    crate::interchange::OpenAs::Foreign => {
                        if self.interchange.is_some() {
                            return Err("A turnover or project conversion is already running.".into());
                        }
                        self.inspect_foreign(path);
                        return Ok(());
                    }
                    crate::interchange::OpenAs::Timeline => return self.import_timeline(path),
                    crate::interchange::OpenAs::Splice => {}
                }
                let d = Document::open(&path)?;
                let reference = d.origin == crate::document::Origin::Reference;
                if !reference {
                    self.prefs.add_recent(&path);
                    self.save_prefs();
                }
                let notes = d.notes.clone();
                self.replace_document(d);
                let elsewhere = self.mark_open();
                self.notify(if reference {
                    format!(
                        "Opened {} from the reference application; Save As writes it in the native format.",
                        path.display()
                    )
                } else {
                    format!("Opened {}", path.display())
                });
                if !notes.is_empty() {
                    self.notify(notes.join(" "));
                }
                if elsewhere {
                    self.notify_too(format!(
                        "{} is open in another window too: only one of them can save without being asked.",
                        path.display()
                    ));
                }
            }
            Command::PlaybackResolution(r) => {
                self.prefs.playback_resolution = r;
                self.save_prefs();
            }
            Command::PausedResolution(r) => {
                self.prefs.paused_resolution = r;
                self.program_rerender();
                self.save_prefs();
            }
            Command::Proxies(what) => self.proxies_do(what)?,
            Command::Files(what) => self.files_do(what)?,
            Command::ShowDropped(on) => {
                self.prefs.show_dropped = on;
                self.save_prefs();
            }
            Command::FullScreenOn(n) => self.full_screen_on(n),
            Command::Save if self.doc.is_shared() => self.ask_to_save(),
            Command::SaveAs(_) if self.doc.is_shared() => {
                return Err("This project belongs to who shares it: Save has it saved there. For a copy of your own, leave it first (Window, Work together).".into());
            }
            Command::Save => {
                // A new or migrated project has no native file yet: ask where (never the
                // reference project it came from).
                if self.doc.path.is_none() {
                    self.open_save_dialog();
                    return Ok(());
                }
                self.start_save(None, None)?;
            }
            Command::SaveAs(path) => {
                // The open document takes the new folder's media paths: from the main sequence.
                if self.doc.path.as_deref().and_then(Path::parent) != path.parent() {
                    self.exit_to_depth(0)?;
                }
                self.start_save(Some(path), None)?
            }
            Command::Recover(i) => {
                let entry = self.recoveries.get(i).cloned().ok_or("That autosave is gone.")?;
                let d = Document::recover(&entry)?;
                self.replace_document(d);
                self.mark_open();
                self.recoveries.clear();
                self.notify("Recovered the autosaved project. Save it to keep it.");
            }
            Command::DiscardRecoveries => {
                for r in std::mem::take(&mut self.recoveries) {
                    crate::document::remove_recovery(&r);
                }
            }
            Command::Import(paths) => self.import(paths),
            Command::ImportFolder(dir) => {
                self.notify(format!("Looking for media in {}…", dir.display()));
                self.list_folder(dir, crate::background::Listing::Import);
            }
            Command::AddBin(name) => {
                let full = match &self.bins.current {
                    Some(parent) if !name.contains('/') => format!("{parent}/{name}"),
                    _ => name,
                };
                self.edit(|p, c, _| po::add_bin(p, &full, c))?;
            }
            Command::RemoveBin(name) => {
                self.edit(|p, c, _| po::remove_bin(p, &name, c))?;
                if self.bins.current.as_deref().is_some_and(|b| b == name || b.starts_with(&format!("{name}/"))) {
                    self.bins.current = None;
                }
            }
            Command::FileMedia(ids, bin) => {
                let patch = MediaPatch { bin: Some(bin), ..Default::default() };
                self.edit(|p, c, _| po::update_media(p, &ids, &patch, c))?;
            }
            Command::RenameMedia(id, name) => {
                let patch = MediaPatch { name: Some(name), ..Default::default() };
                self.edit(|p, c, _| po::update_media(p, std::slice::from_ref(&id), &patch, c))?;
            }
            Command::Relink(id, path) => {
                if !path.is_file() {
                    return Err(format!("{} is not a file.", path.display()));
                }
                let src = path.to_string_lossy().into_owned();
                let patch = MediaPatch { src: Some(src), ..Default::default() };
                // (An attached proxy goes along once a thread has looked whether this is the same clip.)
                self.edit(|p, c, _| po::update_media(p, std::slice::from_ref(&id), &patch, c))?;
                // (The copies in the sequences around an open nest follow when it is stepped out of.)
                self.forget_media(&path);
                self.prober.probe(path, Some(id));
            }
            Command::RelinkFolder(dir) => {
                self.notify(format!("Looking for offline media in {}…", dir.display()));
                self.list_folder(dir, crate::background::Listing::Relink);
            }
            Command::RemoveMedia(ids) => {
                self.edit(|p, c, _| po::remove_media(p, &ids, c))?;
                if self.source.media.as_ref().is_some_and(|m| ids.contains(m)) {
                    self.source.close();
                }
            }
            Command::OpenSource(id) => {
                self.open_source(&id, None)?;
                self.focus = Focus::Source;
            }
            Command::SourceSeek(t) => self.source.seek(t),
            Command::SourceMark(edge, at) => self.set_source_mark(edge, at)?,
            Command::PlaceAt { lane, at, insert } => self.place_at(lane, at, insert)?,
            Command::NewAdjustment { lane, at } => self.new_adjustment(lane, at)?,
            Command::Subclip(what) => self.subclip_do(what)?,
            Command::Quit => self.request_quit(),
            Command::NewTitle { at } => self.new_title(at)?,
            Command::SetTitle(id, patch) => {
                let done = self.edit(|p, c, _| splice_model::edit::titles::set_title(p, id.as_str(), &patch, c));
                if done.is_err() && patch.text.is_some() && self.inspector.clip.as_ref() == Some(&id) {
                    // What was typed stays in the field.
                    self.inspector.title.text = patch.text;
                }
                done?;
            }
            Command::TitleText(id, path) => self.load_title_text(&id, &path)?,
            Command::TitleLook(id, name) => self.put_title_look(id, &name)?,
            Command::SaveTitleLook(id, name) => {
                let clip = self.doc.project().clip(&id).cloned().ok_or("That clip is gone.")?;
                self.save_title_look(&clip, &name)?;
            }
            Command::DeleteTitleLook(name) => self.delete_title_look(&name)?,
            Command::TitleLength(id, frames) => self.title_length(&id, frames)?,
            Command::MovePicture(id, at) => {
                let clip = self.doc.project().clip(&id).cloned().ok_or("That clip is gone.")?;
                let (local, frame) = (self.clip_local(&clip), self.doc.project().frame_rate.frame());
                self.edit(|p, c, _| {
                    crate::grade::edit_clip(p, &id, c, |c| crate::title_drag::put_at(c, at, local, frame))
                })?;
                self.inspector.clip = None;
            }
            Command::Nest(name) => self.nest_selection(&name)?,
            Command::EnterNest(media) => self.enter_nest(&media)?,
            Command::ExitNest(depth) => self.exit_to_depth(depth)?,
            Command::AddCaption => {
                let at = self.doc.editor.time;
                self.edit(|p, c, ids| splice_model::edit::captions::add_caption(p, ids.fresh(), at, c))?;
            }
            Command::EditCaption(id, patch) => {
                let done = self.edit(|p, c, _| match &patch {
                    Some(patch) => splice_model::edit::captions::update_caption(p, &id, patch, c),
                    None => splice_model::edit::captions::remove_caption(p, &id, c),
                });
                // (Not over what is being typed in another caption by now.)
                let free = self.captions.text.as_ref().is_none_or(|t| t.0 == id);
                if let (Err(_), Some(text), true) = (&done, patch.and_then(|p| p.text), free) {
                    self.captions.text = Some((id, text));
                }
                done?;
            }
            Command::CaptionStyle(patch) => {
                self.edit(|p, c, _| splice_model::edit::caption_style::set_caption_style(p, patch.as_deref(), c))?;
            }
            Command::ImportCaptions(path) => {
                self.import_captions(&path)?;
            }
            Command::ExportCaptions(path, replace) => {
                self.export_captions(&path, replace.as_deref())?;
            }
            Command::SetTargets { picture, sound } => {
                self.source.picture_target = picture;
                self.source.sound_target = sound;
            }
            Command::Place(mode) => self.place(mode)?,
            Command::Seek(t) => self.seek(t),
            Command::Select(ids, mode) => self.select(ids, mode),
            Command::MoveClips(moves) => {
                self.edit(|p, c, _| ops::move_clips(p, &moves, c))?;
            }
            Command::Trim { id, edge, at, ripple, linked } => {
                self.edit(|p, c, _| {
                    ops::trim_edge(p, &id, edge, at, ripple, if linked { c } else { c.without_links() })
                })?;
            }
            Command::Roll { left, right, at } => {
                self.edit(|p, c, _| ops::roll_edit(p, &left, &right, at, c))?;
            }
            Command::Slip { id, delta } => {
                self.edit(|p, c, _| ops::slip_clip(p, &id, delta, c))?;
            }
            Command::Slide { id, delta } => {
                self.edit(|p, c, _| ops::slide_clip(p, &id, delta, c))?;
            }
            Command::Razor { id, at, linked } => {
                let (time, selected) = (self.doc.editor.time, self.doc.editor.selected.clone());
                self.doc.editor.time = at;
                self.doc.editor.selected = Some(id);
                let r = self.edit(|p, c, ids| ops::split(p, if linked { c } else { c.without_links() }, ids));
                self.doc.editor.time = time;
                self.doc.editor.selected = selected;
                r?;
            }
            Command::Delete { ids, ripple } => {
                if ids.is_empty() {
                    return Err("Select clips to delete.".into());
                }
                let before = self.doc.project().clone();
                self.edit(|p, c, i| ops::delete_clips(p, &ids, ripple, c, i))?;
                self.note_untitled(&before);
            }
            Command::TrackLock(t, on) => self.track_state(t, TrackPatch { locked: Some(on), ..Default::default() })?,
            Command::TrackSync(t, on) => {
                self.track_state(t, TrackPatch { sync_locked: Some(on), ..Default::default() })?
            }
            Command::TrackHide(t, on) => self.track_state(t, TrackPatch { hidden: Some(on), ..Default::default() })?,
            Command::TrackMute(n, on) => {
                self.edit(|p, c, _| po::set_track_mix(p, n, MixPatch { mute: Some(on), ..Default::default() }, c))?;
            }
            Command::TrackSolo(n, on) => {
                self.edit(|p, c, _| po::set_track_mix(p, n, MixPatch { solo: Some(on), ..Default::default() }, c))?;
            }
            Command::TrackGain(n, g) => {
                self.mix_preview = None;
                self.edit(|p, c, _| po::set_track_mix(p, n, MixPatch { gain: Some(g), ..Default::default() }, c))?;
            }
            Command::TrackPan(n, x) => {
                self.mix_preview = None;
                self.edit(|p, c, _| po::set_track_mix(p, n, MixPatch { pan: Some(x), ..Default::default() }, c))?;
            }
            Command::OpenForeign(path, index) => self.open_foreign(path, index)?,
            Command::SavePremiere => {
                let foreign = self.doc.foreign.clone().filter(|_| self.doc.premiere_original().is_some());
                let f = foreign.ok_or("This project was not opened from a Premiere project.")?;
                self.dialog = Some(crate::dialogs::Dialog::ConfirmPremiereSave(f.path));
            }
            Command::SavePremiereNow => self.save_premiere_now()?,
            Command::Export(s) => self.start_export(*s)?,
            Command::Turnover(s) => self.start_turnover(*s)?,
            Command::AddTrack(kind) => {
                let n = po::track_count(self.doc.project(), kind) + 1;
                self.edit(|p, c, _| po::set_track_count(p, kind, n, c))?;
            }
            Command::RemoveTrack(kind) => {
                let n = po::track_count(self.doc.project(), kind).saturating_sub(1);
                self.edit(|p, c, _| po::set_track_count(p, kind, n, c))?;
            }
            Command::SetLook(id, look) => {
                self.edit(|p, c, _| po::set_clip_look(p, &id, &look, c))?;
            }
            Command::ResetPosition(id) => {
                if self.doc.project().clip(&id).is_some_and(|c| c.kind == ClipKind::Audio) {
                    return Err("Sound clips have no picture to position.".into());
                }
                self.edit(|p, c, _| crate::grade::edit_clip(p, &id, c, crate::grade::reset_position))?;
            }
            Command::SetSpeed(id, speed) => {
                self.edit(|p, c, _| ops::set_clip_speed(p, &id, speed, c))?;
            }
            Command::SetRamp(id, keys) => {
                let ripple = self.prefs.ripple;
                self.edit(|p, c, _| splice_model::edit::ramp::set_speed_ramp(p, &id, keys, ripple, c))?;
            }
            Command::SetSpeedAudio(id, mode) => {
                self.edit(|p, c, _| splice_model::edit::ramp::set_speed_audio(p, &id, &mode, c))?;
            }
            Command::SetEnabled(id, on) => {
                let enabled = self.doc.project().clip(&id).is_some_and(|c| c.is_enabled());
                if enabled != on {
                    self.edit(|p, c, _| ops::toggle_enabled(p, std::slice::from_ref(&id), Some(&id), c))?;
                }
            }
            Command::MatchFrameOf(id) => self.match_frame(Some(id))?,
            Command::SetColour(id, colour) => {
                let colour = colour.map(|c| *c);
                let before = self.doc.project().clone();
                self.edit(|p, c, _| {
                    crate::grade::edit_clip(p, &id, c, |clip| {
                        clip.color = crate::grade::tidy(colour);
                        splice_model::secondary::prune(clip);
                    })
                })?;
                self.note_uncovered(&before);
            }
            Command::ResetGrade(id) => {
                let before = self.doc.project().clone();
                let none = crate::grade::GradeCopy { color: None, keys: Vec::new() };
                self.edit(|p, c, _| crate::grade::edit_clip(p, &id, c, |clip| crate::grade::paste_grade(clip, &none)))?;
                self.secondaries.let_go();
                self.note_uncovered(&before);
            }
            Command::SetGrade(id, g) => {
                self.refuse_keys_off_clip(&id, |clip| crate::grade::paste_grade(clip, &g))?;
                let at = self.moving_at(&id);
                self.edit(|p, c, _| {
                    crate::grade::edit_clip(p, &id, c, |clip| {
                        let was = clip.clone();
                        crate::grade::paste_grade(clip, &g);
                        track::note_moved(&was, clip, at);
                    })
                })?;
            }
            Command::PickSecondary(id, correction, pick, at) => self.pick_secondary(&id, correction, pick, at)?,
            Command::Key { clip, prop, edit } => self.key_edit(&clip, prop, edit)?,
            Command::SetFx(id, fx) => {
                self.refuse_keys_off_clip(&id, |clip| fx.apply(clip))?;
                let at = self.moving_at(&id);
                self.edit(|p, c, _| {
                    crate::grade::edit_clip(p, &id, c, |clip| {
                        let was = clip.clone();
                        fx.apply(clip);
                        track::note_moved(&was, clip, at);
                    })
                })?;
            }
            Command::SwitchDenoise(id, on) => self.switch_denoise(&id, on)?,
            Command::MeasureNoise(id) => self.measure_noise(&id)?,
            Command::PickKey { clip, at } => self.pick_key(&clip, at)?,
            Command::Upright(ids) => self.right_upright(&ids)?,
            Command::Raw(ids, change) => self.raw_edit(&ids, &change)?,
            Command::PickNeutral(id, at) => self.pick_neutral(&id, at)?,
            Command::Analyse(id) => self.analyse(&id)?,
            Command::CancelAnalysis(id) => self.cancel_analysis(&id)?,
            Command::Track(e) => self.track_edit(e)?,
            Command::Map(e) => self.map_edit(e)?,
            Command::Depth(e) => self.depth_edit(e)?,
            Command::Subject(e) => self.subject_edit(e)?,
            Command::Follow(e) => self.follow_edit(e)?,
            Command::Camera(e) => self.camera_edit(e)?,
            Command::Pin(e) => self.pin_edit(e)?,
            Command::AutoColour(id) => self.auto_colour(&id)?,
            Command::MatchColour { clip, to } => self.match_colour(&clip, &to)?,
            Command::StopBalance => self.stop_balance(),
            Command::SaveLook { clip, name, replace } => self.save_look(&clip, &name, replace)?,
            Command::ApplyLook(ids, name) => self.apply_look(ids, &name)?,
            Command::RenameLook { from, to } => self.rename_look(&from, &to)?,
            Command::DeleteLook(name) => self.delete_look(&name)?,
            Command::ExportCube(id, path, replace) => self.export_cube(&id, &path, replace.as_deref())?,
            Command::CopyGrade(id) => {
                let p = self.doc.project();
                let c = p.clip(&id).cloned().ok_or("That clip is gone.")?;
                self.colour.clipboard = Some((crate::grade::copy_grade(&c), track::footage(p, &c)));
                self.notify("Copied the grade.");
            }
            Command::Paste(a, others) => self.paste(a, others)?,
            Command::PasteGrade(ids) => {
                let (g, footage) = self.colour.clipboard.clone().ok_or("Copy a grade first.")?;
                let before = self.doc.project().clone();
                let _ = self.put_grade(ids, &g, footage)?;
                self.note_unclicked(&before);
            }
            Command::LoadLut(id, path) => {
                let lut = crate::grade::shared(crate::grade::read_cube(&path)?);
                let name = crate::grade::lut_title(&lut);
                let before = self.doc.project().clone();
                self.edit(|p, c, _| {
                    crate::grade::edit_clip(p, &id, c, |clip| {
                        let mut col = clip.color.clone().unwrap_or_default();
                        col.lut = Some(lut);
                        clip.color = Some(col);
                    })
                })?;
                self.notify(format!("Look LUT {name} applied."));
                self.note_uncovered(&before);
            }
            Command::SetInput(ids, choice) => self.set_input(&ids, &choice)?,
            Command::BrowseLuts(dir) => self.colour.browse(dir)?,
            Command::CreateMulticam { media, sync, audio, name } => {
                self.create_multicam(&media, sync, audio, name)?;
            }
            Command::ListenForMulticam { media, audio, name } => self.listen_for_multicam(&media, audio, name)?,
            Command::SwitchAngle { angle, cut } => self.switch_angle(angle, cut)?,
            Command::MulticamAudio { media, mode, angle } => self.set_multicam_audio(&media, mode, angle)?,
            Command::SelectTransition(id) => self.select_transition(id),
            Command::EditTransition(id, edit) => self.edit_transition(&id, &edit)?,
            Command::AddTransition(id, kind) => self.add_transition(&id, &kind)?,
            Command::SetDefaultTransition(kind, style) => self.set_default_transition(kind, style)?,
            Command::SetSound(id, sound) => {
                self.edit_sound(|p, c, _| po::set_clip_sound(p, &id, &sound, c))?;
            }
            Command::OpenSoundFx(target) => self.open_sound_fx(target),
            Command::ShowAutomation(track, curve) => self.show_automation(track, curve),
            Command::SetAutomation(track, curve, points) => {
                self.edit_sound(|p, c, _| po::set_track_automation(p, track, curve.is_pan(), points, c))?;
            }
            Command::SoundFx(target, fx) => self.set_sound_fx(&target, fx.map(|f| *f))?,
            Command::Sound(what) => self.sound_job(what)?,
            Command::Speech(what) => self.speech_do(what)?,
            Command::Models(what) => self.models_do(what)?,
            Command::Together(what) => self.together_do(what)?,
            Command::Separate(what) => self.separate_do(what)?,
            Command::Voice(what) => self.voice(what)?,
            Command::TrimMode(on) => {
                if on {
                    self.enter_trim()?;
                } else {
                    self.trim = None;
                }
            }
            Command::TrimCycle => self.cycle_trim(),
            Command::ImportTimeline(path) => self.import_timeline(path)?,
            Command::ExportTimeline(s) => self.start_timeline_export(*s)?,
            Command::EditMarker(id, patch) => {
                if let Some(c) = patch.as_ref().and_then(|p| p.color.as_deref())
                    && !splice_model::schema::MARKER_COLORS.contains(&c)
                {
                    return Err(format!("Marker colours are {}.", splice_model::schema::MARKER_COLORS.join(", ")));
                }
                self.edit(|p, c, _| ops::update_marker(p, &id, patch.as_deref(), c))?;
                if patch.is_some_and(|p| p.name.is_some() || p.note.is_some()) {
                    self.markers.editing.take_if(|e| e.0 == id);
                }
            }
            Command::ExportMarkers(path, replace) => {
                self.export_markers(&path, replace.as_deref())?;
            }
            Command::TrimBy(n) => self.trim_by(n)?,
            Command::TrimNext(forward) => self.trim_move(forward),
            Command::Clip(e) => self.clip_edit(e)?,
        }
        let _ = frame;
        Ok(())
    }

    /// A keyframe change at the playhead on one clip.
    fn key_edit(&mut self, id: &ClipId, prop: &'static str, edit: KeyEdit) -> Result<(), String> {
        use crate::grade;
        let p = grade::prop_named(prop).ok_or("Unknown property.")?;
        let clip = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        if (p.group == grade::Group::Sound) != (clip.kind == ClipKind::Audio) && p.group != grade::Group::Grade {
            return Err(format!("This clip has no {}.", p.label.to_lowercase()));
        }
        if p.group == grade::Group::Secondary
            && !splice_model::secondary::parse_key(prop)
                .is_some_and(|(id, _)| splice_model::secondary::find(&clip, id).is_some())
        {
            return Err("That correction is gone.".into());
        }
        let frame = self.doc.project().frame_rate.frame();
        let local = self.clip_local(&clip);
        let keying = matches!(edit, KeyEdit::Add | KeyEdit::Animate(true))
            || (matches!(edit, KeyEdit::Value(_)) && grade::animated(&clip, p));
        if keying && !self.playhead_over(&clip) {
            return Err(grade::KEY_OFF_CLIP.into());
        }
        let mut missing = false;
        self.edit(|pr, c, _| {
            grade::edit_clip(pr, id, c, |clip| match &edit {
                KeyEdit::Value(v) => grade::set_value(clip, p, local, *v, frame),
                KeyEdit::Add => {
                    for p in grade::together(p) {
                        let v = grade::value_at(clip, p, local);
                        grade::set_key(clip, p, local, v, frame);
                    }
                }
                KeyEdit::Remove => {
                    let gone = grade::together(p).into_iter().filter(|p| grade::remove_key(clip, p, local, frame));
                    missing = gone.count() == 0;
                }
                KeyEdit::Animate(on) => {
                    grade::together(p).into_iter().for_each(|p| grade::set_animated(clip, p, *on, local, frame));
                }
                KeyEdit::Easing(e) => {
                    let e = e.as_deref();
                    let set = grade::together(p).into_iter().filter(|p| grade::set_easing(clip, p, local, frame, e));
                    missing = set.count() == 0;
                }
            })
        })?;
        if missing {
            return Err("There is no keyframe at the playhead.".into());
        }
        Ok(())
    }

    fn track_state(&mut self, t: TrackRef, patch: TrackPatch) -> Result<(), String> {
        let kind = if t.is_audio() { ClipKind::Audio } else { ClipKind::Video };
        self.edit(|p, c, _| ops::set_track_state(p, t, &kind, patch, c))?;
        Ok(())
    }

    /// Changes the clip selection.
    pub fn select(&mut self, ids: Vec<ClipId>, mode: SelectMode) {
        self.joins.selected = None;
        self.automation.selected = None;
        match mode {
            SelectMode::Replace => {
                self.selection.clear();
                self.selection.extend(ids.iter().cloned());
            }
            SelectMode::Add => self.selection.extend(ids.iter().cloned()),
            SelectMode::Toggle => {
                for id in &ids {
                    if !self.selection.remove(id) {
                        self.selection.insert(id.clone());
                    }
                }
            }
            SelectMode::Keep => {
                if !ids.iter().all(|i| self.selection.contains(i)) {
                    self.selection.clear();
                    self.selection.extend(ids.iter().cloned());
                }
            }
        }
        if self.prefs.linked_selection && mode != SelectMode::Toggle {
            let p = self.doc.project().clone();
            let groups: Vec<_> = ids.iter().filter_map(|i| p.clip(i)).filter_map(|c| c.link_group.clone()).collect();
            for g in groups {
                self.selection.extend(p.clips.in_group(&g).map(|c| c.id.clone()));
            }
        }
        self.doc.editor.selected = ids
            .first()
            .filter(|i| self.selection.contains(*i))
            .cloned()
            .or_else(|| self.selection.iter().next().cloned());
        if !self.typing.text {
            // (Else what is being typed in it is still to be taken.)
            self.inspector.clip = None;
        }
    }

    /// Moves the playhead (stops playback).
    pub fn seek(&mut self, t: Time) {
        self.stop_program();
        let p = self.doc.project();
        let end = p.timeline_end().max(Time::ZERO);
        self.doc.editor.time = p.frame_rate.snap(t.clamp_to(Time::ZERO, end.max(t.min(end + Time::from_secs(3600)))));
        self.timeline.reveal(self.doc.editor.time);
    }

    fn step(&mut self, frames: i64) {
        match self.focus {
            Focus::Source if self.source.media.is_some() => self.source.step(frames),
            _ => {
                let p = self.doc.project();
                let t = self.doc.editor.time + p.frame_rate.frames(frames);
                self.seek(t.max(Time::ZERO));
            }
        }
    }

    fn shuttle(&mut self, dir: i32) {
        match self.focus {
            Focus::Source if self.source.media.is_some() => self.source.shuttle(dir),
            _ => {
                let rate = self.transport.rate;
                let next = match dir {
                    0 => 0.0,
                    d if (d > 0) == (rate > 0.0) && rate != 0.0 => (rate * 2.0).clamp(-4.0, 4.0),
                    d => d as f64,
                };
                self.play_program(next);
            }
        }
    }

    fn toggle_play(&mut self) {
        match self.focus {
            Focus::Source if self.source.media.is_some() => {
                let r = if self.source.rate == 0.0 { 1.0 } else { 0.0 };
                self.source.set_rate(r);
            }
            _ => {
                let r = if self.transport.rate == 0.0 { 1.0 } else { 0.0 };
                self.play_program(r);
            }
        }
    }

    /// Runs a keyboard action.
    pub fn action(&mut self, a: Action) -> Result<(), String> {
        let p = self.doc.project().clone();
        let rate = p.frame_rate;
        let source_focus = self.focus == Focus::Source && self.source.media.is_some();
        match a {
            Action::PlayPause => self.toggle_play(),
            Action::ShuttleReverse => self.shuttle(-1),
            Action::ShuttleStop => self.shuttle(0),
            Action::ShuttleForward => self.shuttle(1),
            Action::StepBack => self.step(-1),
            Action::StepForward => self.step(1),
            Action::StepBack5 => self.step(-5),
            Action::StepForward5 => self.step(5),
            Action::PrevEdit | Action::NextEdit => {
                let base = self.doc.base_dir().map(Path::to_path_buf);
                self.timeline.refresh(&p, base.as_deref());
                if let Some(t) = self.timeline.index.edit_from(self.doc.editor.time, a == Action::NextEdit) {
                    self.seek(t);
                }
            }
            Action::GoStart if source_focus => self.source.seek(Time::ZERO),
            Action::GoEnd if source_focus => self.source.seek(self.source.duration),
            Action::GoStart => self.seek(Time::ZERO),
            Action::GoEnd => self.seek(p.timeline_end()),
            Action::MarkIn | Action::MarkOut if source_focus => {
                let edge = if a == Action::MarkIn { Edge::Start } else { Edge::End };
                let at = if a == Action::MarkIn { self.source.position() } else { self.source.out_point() };
                self.run(Command::SourceMark(edge, Some(at)))?;
            }
            Action::MarkIn | Action::MarkOut => {
                let edge = if a == Action::MarkIn { Edge::Start } else { Edge::End };
                let t = self.doc.editor.time;
                self.edit(|p, c, _| ops::set_mark(p, edge, Some(t), c))?;
            }
            Action::GoIn | Action::GoOut if source_focus => {
                let t = if a == Action::GoIn {
                    self.source.mark_in
                } else {
                    self.source.mark_out.map(|o| o - self.source.frame())
                };
                if let Some(t) = t {
                    self.source.seek(t);
                }
            }
            Action::GoIn | Action::GoOut => {
                if let Some(m) = &p.marks {
                    // (The Out mark is the end of its frame: the playhead goes to that frame.)
                    let t = if a == Action::GoIn {
                        m.mark_in
                    } else {
                        m.mark_out.map(|o| (o - rate.frame()).max(Time::ZERO))
                    };
                    if let Some(t) = t {
                        self.seek(t);
                    }
                }
            }
            Action::MarkClip => {
                self.edit(|p, c, _| ops::mark_clip(p, c))?;
            }
            Action::ClearMarks if source_focus => self.store_source_marks(None)?,
            Action::ClearMarks => {
                self.edit(|p, c, _| ops::clear_marks(p, c))?;
            }
            Action::Lift | Action::Extract => {
                let extract = a == Action::Extract;
                self.edit(|p, c, i| ops::lift_range(p, extract, c, i))?;
            }
            Action::Insert => self.place(PlaceMode::Insert)?,
            Action::Overwrite => self.place(PlaceMode::Overwrite)?,
            Action::Append => self.place(PlaceMode::Append)?,
            Action::AddEdit => {
                self.edit(ops::split)?;
            }
            Action::AddEditAll => {
                self.edit(ops::add_edit_all)?;
            }
            Action::RippleTrimStart | Action::RippleTrimEnd => {
                let t = self.doc.editor.time;
                let id = self
                    .primary()
                    .or_else(|| splice_model::edit::clip_at(&p, &ClipKind::Video, t).map(|c| c.id.clone()))
                    .ok_or("Select a clip to trim.")?;
                let edge = if a == Action::RippleTrimStart { Edge::Start } else { Edge::End };
                self.edit(|p, c, _| ops::trim_edge(p, &id, edge, t, true, c))?;
                if edge == Edge::Start
                    && let Some(c) = self.doc.project().clip(&id)
                {
                    let start = c.start;
                    self.seek(start);
                }
            }
            Action::Nudge1Back | Action::Nudge1Forward | Action::Nudge5Back | Action::Nudge5Forward => {
                let n = match a {
                    Action::Nudge1Back => -1,
                    Action::Nudge1Forward => 1,
                    Action::Nudge5Back => -5,
                    _ => 5,
                };
                let ids = self.selected_ids();
                self.edit(|p, c, _| ops::nudge(p, &ids, n, c))?;
            }
            Action::SlipBack | Action::SlipForward => {
                let id = self.primary().ok_or("Select a clip to slip.")?;
                let speed = p.clip(&id).map_or(1.0, |c| crate::timeline::slip_way(c) * c.speed());
                let sign = if a == Action::SlipForward { 1.0 } else { -1.0 };
                let delta = Time::from_secs_f64(sign * speed / rate.as_f64()).unwrap_or(Time::ZERO);
                self.edit(|p, c, _| ops::slip_clip(p, &id, delta, c))?;
            }
            Action::SlideBack | Action::SlideForward => {
                let id = self.primary().ok_or("Select a clip to slide.")?;
                let delta = if a == Action::SlideForward { rate.frame() } else { -rate.frame() };
                self.edit(|p, c, _| ops::slide_clip(p, &id, delta, c))?;
            }
            Action::SelectForward | Action::SelectBackward => {
                let forward = a == Action::SelectForward;
                let anchor = self.primary().and_then(|id| p.clip(&id).cloned());
                let (lane, t) = match &anchor {
                    Some(c) => (Some(c.track), if forward { c.start } else { c.end() }),
                    None => (None, self.doc.editor.time),
                };
                let ids: Vec<ClipId> = p
                    .clips
                    .iter()
                    .filter(|c| lane.is_none_or(|l| c.track == l))
                    .filter(|c| if forward { c.start >= t } else { c.end() <= t })
                    .map(|c| c.id.clone())
                    .collect();
                self.select(ids, SelectMode::Replace);
            }
            Action::SelectAll => {
                let ids = p.clips.iter().map(|c| c.id.clone()).collect();
                self.select(ids, SelectMode::Replace);
            }
            // (Escape puts an eyedropper away before anything else.)
            Action::Deselect if self.effects.picking => self.effects.picking = false,
            Action::Deselect if self.depth_picking() => self.depth.picking = false,
            Action::Deselect if self.subject.in_hand().is_some() => {
                self.run(Command::Subject(SubjectEdit::Tool(None)))?
            }
            Action::Deselect if self.secondary_picking().is_some() => self.secondaries.picking = None,
            Action::Deselect if self.raw_picking().is_some() => self.raw.picking = None,
            Action::Deselect if self.camera.let_go() => {}
            Action::Deselect => self.select(Vec::new(), SelectMode::Replace),
            Action::Delete | Action::RippleDelete if self.joins.selected.is_some() => {
                let id = self.joins.selected.clone().expect("checked");
                self.edit_transition(&id, &crate::transitions::TransitionEdit::Remove)?;
            }
            Action::Delete | Action::RippleDelete if self.automation_point().is_some() => self.delete_automation()?,
            Action::Delete | Action::RippleDelete => {
                let ripple = a == Action::RippleDelete || self.prefs.ripple;
                self.run(Command::Delete { ids: self.selected_ids(), ripple })?;
            }
            Action::ToggleEnabled => {
                let ids = self.selected_ids();
                if ids.is_empty() {
                    return Err("Select clips to enable or disable.".into());
                }
                let lead = self.primary();
                self.edit(|p, c, _| ops::toggle_enabled(p, &ids, lead.as_deref(), c))?;
            }
            Action::ToggleLink => {
                let ids = self.selected_ids();
                if ids.is_empty() {
                    return Err("Select clips to link or unlink.".into());
                }
                self.edit(|p, c, i| ops::toggle_link(p, &ids, c, i).map(|r| r.map(|(p, _)| p)))?;
            }
            Action::ToggleLinkedSelection => {
                self.prefs.linked_selection = !self.prefs.linked_selection;
                self.notify(format!("Linked selection {}", if self.prefs.linked_selection { "on" } else { "off" }));
            }
            Action::ZoomIn | Action::ZoomOut => {
                let x = self.timeline.x_of(self.doc.editor.time);
                self.timeline.zoom_around(x, if a == Action::ZoomIn { 1.5 } else { 1.0 / 1.5 });
            }
            Action::ZoomFit => self.timeline.zoom_to_fit(p.timeline_end()),
            Action::AddMarker => {
                self.edit(ops::add_marker)?;
            }
            Action::AddClipMarker => {
                let rates: std::collections::HashMap<MediaId, FrameRate> =
                    self.probed.iter().filter_map(|(id, i)| Some((id.clone(), i.rate()?))).collect();
                self.edit(|p, ctx, ids| ops::add_clip_marker_probed(p, ctx, ids, |m| rates.get(m).copied()))?;
            }
            Action::PrevMarker | Action::NextMarker => {
                let now = self.doc.editor.time;
                let times = crate::markers::stops(&p, self.doc.editor.selected.as_ref()).into_iter();
                let t = if a == Action::NextMarker {
                    times.filter(|t| *t > now).min()
                } else {
                    times.filter(|t| *t < now).max()
                };
                if let Some(t) = t {
                    self.seek(t);
                }
            }
            Action::Nest => {
                if self.selection.is_empty() && self.doc.editor.selected.is_none() {
                    return Err("Select one or more clips on the timeline to nest.".into());
                }
                let name = splice_model::edit::nest::next_nest_name(self.doc.project());
                self.dialog = Some(crate::dialogs::Dialog::Nest { name, error: None });
            }
            Action::MakeSubclip => self.ask_subclip()?,
            Action::Transitions => self.ask_transition(None)?,
            Action::NewTitle => {
                let at = self.doc.editor.time;
                self.new_title(at)?;
            }
            Action::NewAdjustmentClip => {
                let at = self.doc.editor.time;
                self.new_adjustment(None, at)?;
            }
            Action::DefaultTransition => self.default_transition(false)?,
            Action::DefaultAudioTransition => self.default_transition(true)?,
            Action::FullScreen => self.toggle_full_screen(),
            Action::Assistant => self.show_assistant(),
            Action::ToggleSnap => self.prefs.snapping = !self.prefs.snapping,
            Action::ToggleRipple => self.prefs.ripple = !self.prefs.ripple,
            Action::ToolSelect => self.tool = Tool::Select,
            Action::ToolRazor => self.tool = Tool::Razor,
            Action::MatchFrame => self.match_frame(None)?,
            Action::Undo => {
                // (Text that was refused is not left in its field.)
                self.inspector.title = Default::default();
                let before = self.doc.project().clone();
                if self.doc.editor.try_undo().map_err(|e| e.message)? {
                    self.after_change();
                    self.probe_moved(&before);
                } else {
                    return Err("Nothing to undo.".into());
                }
            }
            Action::Redo => {
                self.inspector.title = Default::default();
                let before = self.doc.project().clone();
                if self.doc.editor.try_redo().map_err(|e| e.message)? {
                    self.after_change();
                    self.probe_moved(&before);
                } else {
                    return Err("Nothing to redo.".into());
                }
            }
            Action::NewProject => self.ask_new_project(),
            Action::OpenProject => self.open_open_dialog(),
            Action::SaveProject => self.run(Command::Save)?,
            Action::SaveProjectAs => self.open_save_dialog(),
            Action::Import => self.open_import_dialog(),
            Action::FocusSource => self.focus = Focus::Source,
            Action::FocusProgram => self.focus = Focus::Program,
            Action::Cut
            | Action::Copy
            | Action::Paste
            | Action::PasteInsert
            | Action::PasteAttributes
            | Action::Duplicate
            | Action::FreezeFrame
            | Action::InsertFreezeFrame
            | Action::ReplaceClip
            | Action::SequenceSettings => self.clip_action(a)?,
        }
        Ok(())
    }

    /// Insert, overwrite or append from the source monitor with its marks and track targets.
    pub fn place(&mut self, mode: PlaceMode) -> Result<(), String> {
        let id = self.source.media.clone().ok_or("Open a clip in the source monitor first.")?;
        let p = self.doc.project().clone();
        let item = p.media_by_id(&id).ok_or("Media is unavailable.")?;
        let (track, audio_track) = match item.kind {
            MediaKind::Audio => {
                let a = match self.source.sound_target {
                    SoundTarget::Track(n) => n,
                    _ => 1,
                };
                (Some(-i64::from(a)), None)
            }
            _ => {
                let picture = self.source.picture_target.map(i64::from);
                let sound = match self.source.sound_target {
                    SoundTarget::WithPicture => Some(-picture.unwrap_or(1).max(1)),
                    SoundTarget::Track(n) => Some(-i64::from(n)),
                    SoundTarget::None => None,
                };
                (picture, sound)
            }
        };
        // The marks are the item's own (`sourceMarks`, written by the monitor): the model reads
        // them, as the reference does.
        let how = Placement { mode, track, audio_track, marks: None, at: None };
        self.place_with(&id, mode, &how)
    }

    /// Runs a placement and selects what it made: the clips whose ids were not in the project
    /// before (an overwrite can remove as many clips as it adds).
    fn place_with(&mut self, id: &MediaId, mode: PlaceMode, how: &Placement) -> Result<(), String> {
        let p = self.doc.project().clone();
        let item = p.media_by_id(id).ok_or("Media is unavailable.")?.clone();
        let before: std::collections::HashSet<ClipId> = p.clips.iter().map(|c| c.id.clone()).collect();
        self.edit(|p, c, i| ops::place_source(p, id, how, c, i))?;
        let after = self.doc.project().clone();
        // Select what was placed and move the playhead to its end, ready for the next edit.
        let new: Vec<ClipId> = after.clips.iter().filter(|c| !before.contains(&c.id)).map(|c| c.id.clone()).collect();
        if let Some(end) = new.iter().filter_map(|i| after.clip(i)).map(|c| c.end()).max()
            && mode != PlaceMode::Append
        {
            self.doc.editor.time = end;
        }
        self.select(new, SelectMode::Replace);
        let verb = match mode {
            PlaceMode::Insert => "Inserted",
            PlaceMode::Overwrite => "Overwrote",
            PlaceMode::Append => "Appended",
        };
        self.notify(format!("{verb} {}", item.name));
        Ok(())
    }

    /// Opens a clip's source in the source monitor on the frame under the playhead, with In and
    /// Out around the clip's source range (`F`): of a multicam clip its active angle's. A nest is
    /// stepped into, on that frame.
    pub fn match_frame(&mut self, id: Option<ClipId>) -> Result<(), String> {
        let p = self.doc.project().clone();
        let t = self.doc.editor.time;
        let clip = match id.or_else(|| self.primary()) {
            Some(id) => p.clip(&id).cloned(),
            None => splice_model::edit::clip_at(&p, &ClipKind::Video, t).cloned(),
        }
        .ok_or("Select a clip or park the playhead on one.")?;
        let id = clip.media_id.as_ref().ok_or("Titles have no source.")?;
        let mut media = p.media_by_id(id).ok_or("Media is unavailable.")?;
        let local = (t - clip.start).clamp_to(Time::ZERO, clip.duration);
        let at = ops::source_at(&clip, local);
        let (mut from, mut length, mut angle) = (Time::ZERO, None, None);
        if editorial::is_multicam(media) {
            let plays = editorial::angles_of(&clip, media)?;
            let heard = plays.sound.first().filter(|_| clip.kind == ClipKind::Audio);
            let n = heard.copied().unwrap_or(plays.picture);
            let (item, span) = editorial::angle(&p, media, n)?;
            (media, from) = (item, span.source_in - span.offset);
            length = (media.duration > Time::ZERO).then_some(media.duration);
            angle = Some(n + 1);
        }
        let name = media.name.clone();
        if splice_model::edit::nest::is_nest(media) {
            return self.match_into_nest(&media.id.clone(), at + from);
        }
        if media.nested_project.is_some() {
            return Err("Open this nested Premiere sequence from its own project to match into it.".into());
        }
        // An angle need not cover the whole multicam clip.
        let inside = |t: Time| length.map_or(t + from, |l| (t + from).clamp_to(Time::ZERO, l));
        // What it plays, through its ramp; of a freeze frame, that frame.
        let plays = splice_model::edit::curves::source_delta(&clip, Time::ZERO, clip.duration);
        let marks = SourceMarks {
            mark_in: Some(inside(clip.source_in)),
            mark_out: Some(inside(clip.source_in + plays.max(p.frame_rate.frame()))),
            extra: Default::default(),
        };
        if marks.mark_out <= marks.mark_in {
            return Err(format!("This clip's frames lie outside {name}."));
        }
        self.open_source_from(&media.id, Some(inside(at)), Some(&clip))?;
        self.store_source_marks(Some(marks))?;
        self.focus = Focus::Source;
        match angle {
            Some(n) if self.source.file.is_none() => self.notify_error(format!("{name} (angle {n}) is offline.")),
            Some(n) => self.notify(format!("Matched {name} (angle {n}).")),
            None => {}
        }
        Ok(())
    }

    /// Steps into nest `media` with the playhead on the frame that shows its time `at`, and the
    /// clip there selected.
    fn match_into_nest(&mut self, media: &MediaId, at: Time) -> Result<(), String> {
        self.enter_nest(media)?;
        let p = self.doc.project().clone();
        let rate = p.frame_rate;
        let last = (p.timeline_end() - rate.frame()).max(Time::ZERO);
        // (Backwards `at` is just before the end of the frame shown.)
        let at = rate.frames(rate.frame_floor(at + splice_engine::plan::SAMPLE_TOLERANCE));
        let at = at.clamp_to(Time::ZERO, last);
        self.seek(at);
        let there = splice_model::edit::clip_at(&p, &ClipKind::Video, at)
            .or_else(|| splice_model::edit::clip_at(&p, &ClipKind::Audio, at));
        if let Some(c) = there {
            self.select(vec![c.id.clone()], SelectMode::Replace);
        }
        self.focus = Focus::Program;
        let name = self.doc.nests.last().map(|f| f.name.clone()).unwrap_or_default();
        self.notify(format!("Stepped into {name} at {}.", p.timecode().label(at)));
        Ok(())
    }

    /// Sets the source monitor's In or Out (`at` in the monitor's time; `None` clears it) with
    /// the reference's rules: an In after the Out (or an Out before the In) drops the other.
    /// Stored on the media item (`sourceMarks`), one undo step, as the reference does.
    pub fn set_source_mark(&mut self, edge: Edge, at: Option<Time>) -> Result<(), String> {
        let id = self.source.media.clone().ok_or("Open a clip in the source monitor first.")?;
        let p = self.doc.project().clone();
        let item = p.media_by_id(&id).ok_or("Media is unavailable.")?;
        let mut marks = item.source_marks.clone().unwrap_or_default();
        let shift = self.source.shift;
        let frame = self.source.frame();
        let limit = (item.duration > Time::ZERO).then_some(item.duration);
        let at = at.map(|t| (t - shift).max(Time::ZERO)).map(|t| limit.map_or(t, |l| t.min(l)));
        match edge {
            Edge::Start => {
                marks.mark_in = at;
                if let (Some(i), Some(o)) = (marks.mark_in, marks.mark_out)
                    && o < i + frame
                {
                    marks.mark_out = None;
                }
            }
            Edge::End => {
                marks.mark_out = at;
                if let (Some(i), Some(o)) = (marks.mark_in, marks.mark_out)
                    && i > o - frame
                {
                    marks.mark_in = None;
                }
            }
        }
        self.store_source_marks(Some(marks))
    }

    /// Writes the source monitor's item marks (`None` clears them).
    pub fn store_source_marks(&mut self, marks: Option<SourceMarks>) -> Result<(), String> {
        let Some(id) = self.source.media.clone() else { return Ok(()) };
        let marks = marks.filter(|m| m.mark_in.is_some() || m.mark_out.is_some());
        let patch = MediaPatch { source_marks: Some(marks), ..Default::default() };
        self.edit(|p, c, _| po::update_media(p, std::slice::from_ref(&id), &patch, c))?;
        self.frame_sync();
        Ok(())
    }

    /// The source dropped on a timeline track: overwrite there (Ctrl: insert), as the reference's
    /// drop does. On a picture track the sound follows the audio target; on a sound track only
    /// the sound is placed.
    pub fn place_at(&mut self, lane: TrackRef, at: Time, insert: bool) -> Result<(), String> {
        let id = self.source.media.clone().ok_or("Open a clip in the source monitor first.")?;
        let p = self.doc.project().clone();
        let item = p.media_by_id(&id).ok_or("Media is unavailable.")?;
        let (track, audio_track) = drop_tracks(item, lane, self.source.sound_target)?;
        let mode = if insert { PlaceMode::Insert } else { PlaceMode::Overwrite };
        let how = Placement { mode, track, audio_track, marks: None, at: Some(at) };
        self.place_with(&id, mode, &how)
    }

    /// Relinks offline media to files found in a folder. A candidate must have the item's file
    /// name; among those, the one sharing the most trailing folders with the item's old path
    /// wins (`A/C0001.mp4` over `B/C0001.mp4` for an item that was in `A`). Items whose best
    /// candidates tie are not guessed: they are offered for a choice.
    pub fn relink_from(&mut self, files: &[PathBuf]) {
        let p = self.doc.project().clone();
        let mut relinked = 0;
        let mut ask = Vec::new();
        // Every item of the pool, and those that only a nest holds (made while it was open): the
        // first copy of each id speaks for the others that name the same file.
        let mut items: Vec<Arc<Media>> = p.media.to_vec();
        let mut at = 0;
        while at < items.len() {
            if let Some(nest) = items[at].nested_project.clone() {
                for m in &nest.media {
                    if !items.iter().any(|i| i.id == m.id) {
                        items.push(m.clone());
                    }
                }
            }
            at += 1;
        }
        for m in &items {
            if self.resolve_media(m).is_some_and(|f| !f.proxy) || m.nested_project.is_some() || m.multicam.is_some() {
                continue;
            }
            let old = old_path_of(m);
            let name = old.last().cloned().unwrap_or_else(|| m.name.clone());
            let mut scored: Vec<(usize, &PathBuf)> = files
                .iter()
                .filter(|f| f.file_name().is_some_and(|n| n.to_string_lossy() == name))
                .map(|f| (trailing_match(&old, f), f))
                .collect();
            if scored.is_empty() {
                continue;
            }
            scored.sort_by_key(|s| std::cmp::Reverse(s.0));
            let best = scored[0].0;
            let top: Vec<PathBuf> = scored.iter().filter(|(s, _)| *s == best).map(|(_, f)| (*f).clone()).collect();
            if top.len() == 1 {
                if self.run(Command::Relink(m.id.clone(), top[0].clone())).is_ok() {
                    relinked += 1;
                }
            } else {
                ask.push(crate::dialogs::RelinkChoice {
                    media: m.id.clone(),
                    name: m.name.clone(),
                    candidates: top,
                    chosen: 0,
                });
            }
        }
        let mut text = format!("Relinked {relinked} item{}.", if relinked == 1 { "" } else { "s" });
        if !ask.is_empty() {
            text.push_str(&format!(" {} need a choice.", ask.len()));
            self.dialog = Some(crate::dialogs::Dialog::RelinkChoices(ask));
        }
        self.notify(text);
    }

    pub(crate) fn import(&mut self, paths: Vec<PathBuf>) {
        let mut queued = 0;
        for path in paths {
            if !path.is_file() {
                self.show_error("Could not import", format!("{} is not a file.", path.display()));
                continue;
            }
            self.prober.probe(path, None);
            queued += 1;
        }
        if queued > 0 {
            self.notify(format!("Importing {queued} file{}…", if queued == 1 { "" } else { "s" }));
        }
    }
}

/// The tracks an item's picture (or a sound file) and a clip's sound go to, dropped on `lane`.
pub(crate) fn drop_tracks(
    item: &splice_model::schema::Media,
    lane: TrackRef,
    sound: SoundTarget,
) -> Result<(Option<i64>, Option<i64>), String> {
    let n = i64::from(lane.index());
    Ok(match (item.kind == MediaKind::Audio, lane.is_audio()) {
        (true, false) => return Err("Drop sound on an audio track.".into()),
        (true, true) => (Some(-n), None),
        (false, true) => (None, Some(-n)),
        (false, false) => {
            let sound = match sound {
                SoundTarget::WithPicture => Some(-n),
                SoundTarget::Track(a) => Some(-i64::from(a)),
                SoundTarget::None => None,
            };
            (Some(n), sound)
        }
    })
}

/// The components of an offline item's last known path (the original's first).
fn old_path_of(m: &splice_model::schema::Media) -> Vec<String> {
    let s = [m.original_src.as_deref(), m.path.as_deref(), Some(m.src.as_str())]
        .into_iter()
        .flatten()
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let s = s.strip_prefix("file://").unwrap_or(s);
    s.split(['/', '\\']).filter(|c| !c.is_empty()).map(str::to_string).collect()
}

/// How many trailing path components `candidate` shares with `old` (the file name included).
fn trailing_match(old: &[String], candidate: &Path) -> usize {
    let cand: Vec<String> = candidate.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    old.iter().rev().zip(cand.iter().rev()).take_while(|(a, b)| a == b).count()
}
