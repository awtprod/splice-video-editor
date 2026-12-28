//! The tools: what a model can look at and do. Every change is one of the interface's own
//! commands ([`Command`]), so it is checked, refused and undone as if it had been made by hand.
//! [`offered`] says of every command which tool has it, or why none has: one added later does
//! not compile until that is said.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::mpsc::Receiver;

use serde_json::{Value, json};
use splice_model::schema::{Clip, ClipKind, MediaKind, TrackKind, TrackRef};
use splice_model::{ClipId, MediaId, Time, ValidProject};

use super::eyes::Seen;
use super::schema;
use super::wire::Offered;
use crate::app::SpliceApp;
use crate::clipboard::ClipEdit;
use crate::commands::Command;
use crate::keymap::Action;

/// The most a tool answers, in characters.
const LONGEST: usize = 24_000;

/// What a tool does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Reads the project.
    Look,
    /// Shows the model a picture: only with the user's consent.
    Picture,
    /// Moves the playhead or the selection.
    Place,
    /// Changes the project. Undone with the rest of the request.
    Change,
    /// Reads or writes files on the computer: asked about every time.
    Files,
}

/// What came of a call.
pub enum Did {
    Said(String),
    /// It comes in later.
    Soon(Receiver<Result<Seen, String>>),
    /// Files on their way into the project ([`Coming`]).
    Importing,
    /// Something is measured first.
    Measuring(Measure),
    /// It waits for the exports until then.
    Exporting(std::time::Instant),
}

/// Files that a tool brings in: their items are its doing, and one step with what else it did.
#[derive(Default)]
pub struct Coming {
    /// What is still being read.
    pub paths: Vec<PathBuf>,
    pub items: Vec<MediaId>,
    /// Those that could not be read, and why.
    pub failed: Vec<String>,
}

impl Coming {
    /// Whether this file was waited for (once: the same file may come in twice).
    pub fn take(&mut self, path: &Path) -> bool {
        let at = self.paths.iter().position(|p| p == path);
        at.map(|i| self.paths.swap_remove(i)).is_some()
    }
}

/// What is measured on a thread of its own before the change is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    /// A clip's colour ([`crate::balance_ui`]).
    Colour,
    /// Clips' loudness, or where there is speech ([`crate::sound_jobs`]).
    Sound,
    /// Where cameras' sounds match ([`crate::multicam`]).
    Multicam,
}

pub struct Tool {
    pub name: &'static str,
    pub kind: Kind,
    pub about: &'static str,
    pub schema: Value,
    pub run: fn(&mut SpliceApp, &Value) -> Result<Did, String>,
    /// What the user is told it will do.
    pub says: fn(&ValidProject, &Value) -> String,
}

static TOOLS: LazyLock<Vec<Tool>> = LazyLock::new(|| {
    let mut all = super::look::tools();
    all.extend(super::change::tools());
    all.extend(super::gaps::tools());
    all.extend(super::files::tools());
    all
});

pub fn tools() -> &'static [Tool] {
    &TOOLS
}

pub fn named(name: &str) -> Option<&'static Tool> {
    tools().iter().find(|t| t.name == name)
}

/// The tools as they are told to a model, always the same and in the same order.
pub fn told() -> Vec<Offered> {
    tools().iter().map(|t| Offered { name: t.name, about: t.about.into(), schema: t.schema.clone() }).collect()
}

/// The arguments as they are to be used, or what is wrong with them.
pub fn checked(tool: &Tool, args: &Value) -> Result<Value, String> {
    let mut args = args.clone();
    schema::tidy(&tool.schema, &mut args);
    schema::check(&tool.schema, &args)?;
    Ok(args)
}

/// The longest question, in characters: what is asked about more than that cannot be read.
const QUESTION: usize = 4000;

/// What a call will do, as the user is asked about it: on one line, so that no name in it looks
/// like another question, and all of it.
pub fn question(p: &ValidProject, tool: &Tool, args: &Value) -> Result<String, String> {
    let says = one_line(&(tool.says)(p, args));
    if says.chars().count() > QUESTION {
        return Err("That is too much to ask the user about at once. Give fewer or shorter names at a time.".into());
    }
    Ok(says)
}

/// Characters that are not seen, or turn round what stands beside them. (Not the joiner that
/// emoji are made with.)
pub fn unseen(c: char) -> bool {
    matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// `text` on one line, without what cannot be seen.
pub fn one_line(text: &str) -> String {
    let clean: String = text
        .chars()
        .map(|c| {
            if c.is_control() {
                ' '
            } else if unseen(c) {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect();
    clean.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` with the files Splice has opened by their names alone: where they are on this
/// computer is nothing a model needs.
pub fn without_folders(text: &str) -> String {
    splice_media::redact::scrub_person(&splice_media::redact::scrub_known(text))
}

/// Runs a tool (its arguments are [`checked`]). Changes are one undo step with those the same
/// request made before; a refused one leaves nothing half done. The playhead and the selection
/// stay the user's, but for the tools that are there to move them.
pub fn run(app: &mut SpliceApp, tool: &Tool, args: &Value) -> Result<Did, String> {
    // (A click of the user's that waits to become an edit is a step of their own.)
    app.raw_settle();
    let before = app.doc.project().clone();
    let open = app.doc.nests.len();
    let (time, selected, selection) = (app.doc.editor.time, app.doc.editor.selected.clone(), app.selection.clone());
    let status = app.status.take();
    app.doc.editor.join(true);
    let mut did = (tool.run)(app, args);
    app.doc.editor.join(false);
    // (Saving under a new name may have stepped out of a nest before it failed.)
    if did.is_err() && matches!(tool.kind, Kind::Change | Kind::Files) && app.doc.nests.len() == open {
        app.doc.editor.take_back(&before);
        app.after_change();
    }
    if tool.kind != Kind::Change {
        app.status = app.status.take().or(status);
        return did.map(bounded);
    }
    let now = app.doc.project().clone();
    app.doc.editor.time = time.clamp_to(Time::ZERO, now.timeline_end().max(Time::ZERO));
    app.selection = selection;
    app.selection.retain(|id| now.clip(id).is_some());
    app.doc.editor.selected = selected.filter(|id| app.selection.contains(id));
    if let Ok(Did::Said(said)) = &mut did {
        let note = app.status.as_ref().map(|s| without_folders(&s.text));
        *said = outcome(&before, &now, std::mem::take(said), note);
    }
    app.status = app.status.take().or(status);
    did.map(bounded)
}

fn bounded(did: Did) -> Did {
    match did {
        Did::Said(t) => Did::Said(cut(t)),
        d => d,
    }
}

/// `text`, cut where it gets too long to read.
pub fn cut(mut text: String) -> String {
    if text.len() > LONGEST {
        let at = (0..=LONGEST).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0);
        text.truncate(at);
        text.push_str("… (cut here: ask for less at a time)");
    }
    text
}

/// What a change did, from the two states: the clips it made and changed as they are now, and
/// those that are gone. (The model finds new clips' ids here.)
pub(super) fn outcome(before: &ValidProject, now: &ValidProject, said: String, note: Option<String>) -> String {
    let mut out = json!({ "done": true });
    if ValidProject::ptr_eq(before, now) {
        out = json!({ "done": true, "changed": "nothing: it was like that already" });
    } else {
        let (gone, made) = before_and_after(before, now);
        let rows: Vec<Value> = made.iter().take(40).map(|c| clip_row(now, c)).collect();
        if !rows.is_empty() {
            out["clips"] = rows.into();
        }
        if made.len() > 40 {
            out["moreClipsChanged"] = json!(made.len() - 40);
        }
        if !gone.is_empty() {
            out["removed"] = json!(gone.iter().take(40).collect::<Vec<_>>());
        }
        if before.timeline_end() != now.timeline_end() {
            out["timelineEnd"] = json!(secs(now.timeline_end()));
        }
    }
    if !said.is_empty() {
        out["about"] = said.into();
    }
    if let Some(n) = note {
        out["note"] = n.into();
    }
    out.to_string()
}

fn before_and_after<'a>(before: &ValidProject, now: &'a ValidProject) -> (Vec<ClipId>, Vec<&'a Clip>) {
    let gone = before.clips.iter().filter(|c| now.clip(&c.id).is_none()).map(|c| c.id.clone()).collect();
    let mut made: Vec<&Clip> = now
        .clips
        .iter()
        .filter(|c| before.clip(&c.id).is_none_or(|b| !std::sync::Arc::ptr_eq(b, c) && b != *c))
        .map(|c| &**c)
        .collect();
    made.sort_by_key(|c| (c.start, c.track));
    (gone, made)
}

/// Seconds, to the millisecond.
pub fn secs(t: Time) -> f64 {
    (t.as_secs_f64() * 1000.0).round() / 1000.0
}

/// What a clip is called.
pub fn clip_name(p: &ValidProject, c: &Clip) -> String {
    let title = c.title.clone().filter(|t| !t.trim().is_empty());
    let name = title.or_else(|| p.media_of(c).map(|m| m.name.clone())).unwrap_or_else(|| "clip".into());
    let line = one_line(&name);
    if line.chars().count() > 60 { line.chars().take(59).chain(['…']).collect() } else { line }
}

/// A clip in a line.
pub fn clip_row(p: &ValidProject, c: &Clip) -> Value {
    let mut v = json!({
        "id": c.id.as_str(),
        "track": c.track.to_string(),
        "name": clip_name(p, c),
        "start": secs(c.start),
        "end": secs(c.end()),
    });
    if c.kind == ClipKind::Title {
        v["title"] = json!(true);
    } else {
        v["sourceIn"] = json!(secs(c.source_in));
    }
    if let Some(m) = &c.media_id {
        v["media"] = m.as_str().into();
    }
    if c.speed() != 1.0 {
        v["speed"] = json!(c.speed());
    }
    if c.is_reverse() {
        v["reversed"] = json!(true);
    }
    if !c.is_enabled() {
        v["off"] = json!(true);
    }
    if let Some(g) = &c.link_group {
        let with: Vec<&str> = p.clips.in_group(g).filter(|o| o.id != c.id).map(|o| o.id.as_str()).collect();
        if !with.is_empty() {
            v["linkedTo"] = json!(with);
        }
    }
    if let Some(t) = c.transition.as_ref().filter(|t| t.as_str() != "none") {
        // (A push and a slide are wipes with a motion; set_transition names them so too.)
        let motion = c.transition_style.clone().and_then(|s| s.tidy(t)?.motion);
        v["transitionIn"] = motion.unwrap_or_else(|| t.as_str().into()).into();
    }
    let mut has = Vec::new();
    has.extend(c.color.as_ref().map(|_| "color"));
    has.extend(c.effects.as_ref().map(|_| "effects"));
    has.extend(c.finish.as_ref().map(|_| "finish"));
    has.extend(c.denoise.as_ref().map(|_| "noise reduction"));
    has.extend(c.audio_fx.as_ref().map(|_| "sound effects"));
    if !has.is_empty() {
        v["has"] = json!(has);
    }
    let moving: Vec<&String> = c.keyframes.iter().flat_map(|k| k.keys()).collect();
    if !moving.is_empty() {
        v["keyframed"] = json!(moving);
    }
    v
}

/// The clips an argument names, all of them there.
pub fn clips_of(p: &ValidProject, v: &Value) -> Result<Vec<ClipId>, String> {
    let ids: Vec<ClipId> = match v {
        Value::Array(list) => list.iter().filter_map(Value::as_str).map(ClipId::from).collect(),
        Value::String(id) => vec![ClipId::from(id.as_str())],
        _ => Vec::new(),
    };
    match ids.iter().find(|id| p.clip(id).is_none()) {
        Some(id) => Err(format!("There is no clip {id}. list_clips says which there are.")),
        None => Ok(ids),
    }
}

pub fn clip_of(p: &ValidProject, v: &Value) -> Result<ClipId, String> {
    clips_of(p, v)?.pop().ok_or_else(|| "Name a clip.".into())
}

pub fn media_of(p: &ValidProject, v: &Value) -> Result<Vec<MediaId>, String> {
    let ids: Vec<MediaId> = match v {
        Value::Array(list) => list.iter().filter_map(Value::as_str).map(MediaId::from).collect(),
        Value::String(id) => vec![MediaId::from(id.as_str())],
        _ => Vec::new(),
    };
    match ids.iter().find(|id| p.media_by_id(id).is_none()) {
        Some(id) => Err(format!("There is no media item {id}. list_media says which there are.")),
        None => Ok(ids),
    }
}

/// A time on a frame of the sequence.
pub fn time_of(p: &ValidProject, v: &Value) -> Result<Option<Time>, String> {
    let Some(s) = v.as_f64() else { return Ok(None) };
    let t = Time::from_secs_f64(s).ok_or("That time is too far away.")?;
    Ok(Some(p.frame_rate.snap(t)))
}

/// `V1` or `A2`.
pub fn track_of(v: &Value) -> Result<Option<TrackRef>, String> {
    let Some(t) = v.as_str() else { return Ok(None) };
    let kind = match t.as_bytes().first() {
        Some(b'V' | b'v') => TrackKind::Video,
        Some(b'A' | b'a') => TrackKind::Audio,
        _ => return Err(format!("\"{t}\" is no track: write V1 or A1.")),
    };
    let n = t[1..].parse().ok().and_then(|n| TrackRef::new(kind, n));
    n.map(Some).ok_or_else(|| format!("\"{t}\" is no track: write V1 or A1."))
}

/// The clips of an argument in words: a name, or how many.
pub fn these(p: &ValidProject, v: &Value) -> String {
    let ids = clips_of(p, v).unwrap_or_default();
    match ids.as_slice() {
        [] => "a clip".into(),
        [id] => p.clip(id).map_or("a clip".into(), |c| format!("“{}”", clip_name(p, c))),
        ids => format!("{} clips", ids.len()),
    }
}

/// A time as the timeline labels it.
pub fn at(p: &ValidProject, v: &Value) -> String {
    time_of(p, v).ok().flatten().map_or_else(|| "the playhead".into(), |t| p.timecode().label(t))
}

/// The kinds of media in words.
pub fn media_kind(m: &splice_model::schema::Media) -> &'static str {
    match m.kind {
        MediaKind::Audio => "sound",
        _ if m.multicam.is_some() => "multicam",
        _ if m.nested_project.is_some() => "nested sequence",
        _ if m.adjustment == Some(true) => "adjustment layer",
        _ if m.still == Some(true) => "still",
        _ => "video",
    }
}

/// Where a command is among the tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    Tool(&'static str),
    /// It is not, and why.
    No(&'static str),
}

const VIEW: Offer = Offer::No("how the window shows things is the user's");
const ASKS: Offer = Offer::No("a dialog for the user; its answer has a tool of its own");
const PICKS: Offer = Offer::No("a click on the picture; the tools take the values");

/// The tool that does what a command does.
pub fn offered(c: &Command) -> Offer {
    use Offer::{No, Tool};
    match c {
        Command::Action(a) => offered_action(*a),
        Command::Clip(e) => match e {
            ClipEdit::Cut(_) | ClipEdit::Copy(_) | ClipEdit::Paste(_) => {
                No("the clipboard is the user's: duplicate_clips and move_clips do it")
            }
            ClipEdit::Duplicate(_) => Tool("duplicate_clips"),
            ClipEdit::Attributes(..) => No("the values are set with set_picture, set_color, set_effects and set_sound"),
            ClipEdit::Reverse(..) | ClipEdit::Speed(..) => Tool("set_speed"),
            ClipEdit::Freeze(_) | ClipEdit::InsertFreeze(_) => Tool("freeze_frame"),
            ClipEdit::Replace(_) => No("delete_clips and add_clip do it"),
            ClipEdit::Sequence(_) => Tool("set_sequence"),
        },
        Command::NewProject { .. } | Command::Open(_) | Command::OpenForeign(..) | Command::ImportTimeline(_) => {
            No("which project is open is the user's to say")
        }
        Command::Recover(_) | Command::DiscardRecoveries | Command::Quit => No("the user's own work to keep or leave"),
        Command::Save | Command::SaveAs(_) => Tool("save_project"),
        Command::SavePremiere | Command::SavePremiereNow => No("it changes a project of another program"),
        Command::PlaybackResolution(_) | Command::PausedResolution(_) | Command::ShowDropped(_) => VIEW,
        Command::FullScreenOn(_) | Command::ShowAutomation(..) | Command::OpenSoundFx(_) => VIEW,
        Command::Proxies(_) => No("stand-in files are a matter of the computer, not of the edit"),
        Command::Files(_) => No("files dropped by hand"),
        Command::Import(_) => Tool("import_files"),
        Command::ImportFolder(_) => Tool("find_files"),
        Command::Relink(..) | Command::RelinkFolder(_) => Tool("relink_media"),
        Command::AddBin(_) | Command::RemoveBin(_) | Command::FileMedia(..) | Command::RenameMedia(..) => {
            Tool("organize_media")
        }
        Command::Subclip(_) => Tool("set_subclip"),
        Command::RemoveMedia(_) => Tool("remove_media"),
        Command::OpenSource(_) | Command::SourceSeek(_) | Command::SourceMark(..) | Command::SetTargets { .. } => {
            No("the source monitor is the user's: add_clip takes the source times and the tracks")
        }
        Command::Place(_) | Command::PlaceAt { .. } => Tool("add_clip"),
        Command::NewAdjustment { .. } => Tool("add_adjustment"),
        Command::NewTitle { .. } => Tool("add_title"),
        Command::SetTitle(..) | Command::TitleLength(..) => Tool("set_title"),
        Command::TitleText(..) => No("the text goes in with set_title"),
        Command::MovePicture(..) | Command::SetLook(..) | Command::ResetPosition(_) => Tool("set_picture"),
        Command::Nest(_) => Tool("nest_clips"),
        Command::EnterNest(_) | Command::ExitNest(_) => No("which sequence is open is the user's to say"),
        Command::AddCaption => Tool("add_captions"),
        Command::EditCaption(..) => Tool("change_caption"),
        Command::ImportCaptions(_) => Tool("import_captions"),
        Command::CaptionStyle(_) => Tool("set_caption_style"),
        Command::ExportCaptions(..) => Tool("export_captions"),
        Command::Seek(_) => Tool("go_to"),
        Command::Select(..) => Tool("select_clips"),
        Command::MoveClips(_) => Tool("move_clips"),
        Command::Trim { .. } => Tool("trim_clip"),
        Command::Roll { .. } => Tool("roll_cut"),
        Command::Slip { .. } | Command::Slide { .. } => Tool("slip_clip"),
        Command::Razor { .. } => Tool("split"),
        Command::Delete { .. } => Tool("delete_clips"),
        Command::TrackLock(..)
        | Command::TrackSync(..)
        | Command::TrackHide(..)
        | Command::TrackMute(..)
        | Command::TrackSolo(..)
        | Command::TrackGain(..)
        | Command::TrackPan(..) => Tool("set_track"),
        Command::AddTrack(_) | Command::RemoveTrack(_) => Tool("set_track_count"),
        Command::SetSpeed(..) => Tool("set_speed"),
        Command::SetRamp(..) | Command::SetSpeedAudio(..) => Tool("set_speed_ramp"),
        Command::SetEnabled(..) => Tool("set_enabled"),
        Command::MatchFrameOf(_) => VIEW,
        Command::Export(_) => Tool("export_video"),
        Command::Turnover(_) | Command::ExportTimeline(_) => {
            No("a hand-over to another program has a dialog with its choices")
        }
        Command::SetColour(..) | Command::SetGrade(..) | Command::ResetGrade(_) => Tool("set_color"),
        Command::PickSecondary(..) | Command::PickKey { .. } | Command::PickNeutral(..) => PICKS,
        Command::SetFx(..) => Tool("set_effects"),
        Command::SwitchDenoise(..) => Tool("reduce_noise"),
        Command::MeasureNoise(_) => No("switching noise reduction on measures it"),
        Command::Analyse(_) => Tool("stabilize"),
        Command::CancelAnalysis(_) => No("a progress bar's button"),
        Command::Key { .. } => Tool("set_keyframes"),
        Command::Follow(_) => Tool("follow_track"),
        Command::Track(_) => No("it begins with a point on the picture that the user gives"),
        Command::AutoColour(_) | Command::MatchColour { .. } => Tool("balance_color"),
        Command::StopBalance => No("a progress bar's button"),
        Command::SaveLook { .. } => Tool("save_look"),
        Command::ApplyLook(..) => Tool("apply_saved_look"),
        Command::RenameLook { .. } | Command::DeleteLook(_) => No("the user's looks are theirs to sort"),
        Command::ExportCube(..) => Tool("export_look"),
        Command::CopyGrade(_) | Command::Paste(..) | Command::PasteGrade(_) => Tool("copy_grade"),
        Command::LoadLut(..) => Tool("load_look"),
        Command::BrowseLuts(_) => Tool("find_files"),
        Command::Raw(..) => No("camera RAW settings depend on the camera: the RAW panel lists them"),
        Command::SetInput(..) => No("what a camera recorded in is for the user to say"),
        Command::CreateMulticam { .. } | Command::ListenForMulticam { .. } => Tool("create_multicam"),
        Command::SwitchAngle { .. } => Tool("switch_angle"),
        Command::MulticamAudio { .. } => No("set_track and set_sound do it on the timeline"),
        Command::EditMarker(..) => Tool("change_marker"),
        Command::ExportMarkers(..) => Tool("export_markers"),
        Command::SelectTransition(_) => VIEW,
        Command::EditTransition(..) | Command::AddTransition(..) => Tool("set_transition"),
        Command::SetDefaultTransition(..) => No("what a key adds is the user's to choose"),
        Command::SetSound(..) => Tool("set_sound"),
        Command::SetAutomation(..) => Tool("set_automation"),
        Command::SoundFx(..) => Tool("set_sound_effects"),
        Command::Sound(what) => {
            use crate::sound_jobs::Do;
            match what {
                Do::Normalise { .. } | Do::Levels(_) => Tool("normalize_sound"),
                Do::Duck { .. } | Do::RemoveDucking(_) => Tool("duck_music"),
                Do::Cancel | Do::Show(_) | Do::Close => VIEW,
            }
        }
        Command::Voice(_) => No("a recording of the user's own voice begins with the user"),
        Command::TrimMode(_) | Command::TrimCycle | Command::TrimBy(_) | Command::TrimNext(_) => {
            No("trimming by keys: trim_clip and roll_cut do it")
        }
    }
}

fn offered_action(a: Action) -> Offer {
    use Offer::{No, Tool};
    match a {
        Action::PlayPause
        | Action::ShuttleReverse
        | Action::ShuttleStop
        | Action::ShuttleForward
        | Action::StepBack
        | Action::StepForward
        | Action::StepBack5
        | Action::StepForward5
        | Action::PrevEdit
        | Action::NextEdit
        | Action::GoStart
        | Action::GoEnd
        | Action::GoIn
        | Action::GoOut
        | Action::PrevMarker
        | Action::NextMarker => Tool("go_to"),
        Action::MarkIn | Action::MarkOut | Action::MarkClip | Action::ClearMarks => Tool("set_marks"),
        Action::Lift | Action::Extract => Tool("remove_ranges"),
        Action::Insert | Action::Overwrite | Action::Append => Tool("add_clip"),
        Action::AddEdit | Action::AddEditAll => Tool("split"),
        Action::RippleTrimStart | Action::RippleTrimEnd => Tool("trim_clip"),
        Action::Nudge1Back | Action::Nudge1Forward | Action::Nudge5Back | Action::Nudge5Forward => Tool("move_clips"),
        Action::SlipBack | Action::SlipForward | Action::SlideBack | Action::SlideForward => Tool("slip_clip"),
        Action::SelectForward | Action::SelectBackward | Action::SelectAll | Action::Deselect => Tool("select_clips"),
        Action::Delete | Action::RippleDelete => Tool("delete_clips"),
        Action::ToggleEnabled => Tool("set_enabled"),
        Action::ToggleLink => Tool("link_clips"),
        Action::ToggleLinkedSelection
        | Action::ZoomIn
        | Action::ZoomOut
        | Action::ZoomFit
        | Action::ToggleSnap
        | Action::ToggleRipple
        | Action::ToolSelect
        | Action::ToolRazor
        | Action::MatchFrame
        | Action::FocusSource
        | Action::FocusProgram
        | Action::FullScreen
        | Action::Assistant => VIEW,
        Action::AddMarker | Action::AddClipMarker => Tool("add_marker"),
        Action::DefaultTransition | Action::DefaultAudioTransition | Action::Transitions => Tool("set_transition"),
        Action::MakeSubclip => Tool("set_subclip"),
        Action::NewTitle => Tool("add_title"),
        Action::Nest => Tool("nest_clips"),
        Action::NewAdjustmentClip => Tool("add_adjustment"),
        Action::Undo | Action::Redo => Tool("undo"),
        Action::NewProject | Action::OpenProject => No("which project is open is the user's to say"),
        Action::SaveProject => Tool("save_project"),
        Action::SaveProjectAs | Action::Import | Action::SequenceSettings => ASKS,
        Action::Cut | Action::Copy | Action::Paste | Action::PasteInsert | Action::PasteAttributes => {
            No("the clipboard is the user's: duplicate_clips and move_clips do it")
        }
        Action::Duplicate => Tool("duplicate_clips"),
        Action::FreezeFrame | Action::InsertFreezeFrame => Tool("freeze_frame"),
        Action::ReplaceClip => No("delete_clips and add_clip do it"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names in this file's `Tool("…")`: what [`offered`] can answer.
    fn answered() -> Vec<&'static str> {
        let source = include_str!("tools.rs").split("#[cfg(test)]").next().expect("the code");
        source.split("Tool(\"").skip(1).filter_map(|s| s.split('"').next()).collect()
    }

    #[test]
    fn every_command_has_a_tool_that_is_there() {
        let said = answered();
        assert!(said.len() > 50, "{}", said.len());
        for name in said {
            assert!(named(name).is_some(), "{name} is not among the tools");
        }
        assert_eq!(offered(&Command::Save), Offer::Tool("save_project"));
    }

    #[test]
    fn every_tool_is_well_described() {
        let mut names = std::collections::HashSet::new();
        for t in tools() {
            assert!(names.insert(t.name), "{} twice", t.name);
            assert!(t.name.len() <= 64 && t.name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'), "{}", t.name);
            assert!(t.about.len() > 20, "{}", t.name);
            described(t.name, &t.schema);
        }
    }

    /// Objects take no other fields, lists say what is in them, and what is required is there.
    fn described(at: &str, s: &Value) {
        let kind = s["type"].as_str().or_else(|| s["type"][0].as_str()).unwrap_or_else(|| panic!("{at}: no type"));
        match kind {
            "object" => {
                assert_eq!(s["additionalProperties"], false, "{at}");
                let fields = s["properties"].as_object().expect(at);
                for r in s["required"].as_array().expect(at) {
                    assert!(fields.contains_key(r.as_str().expect(at)), "{at}: {r}");
                }
                fields.iter().for_each(|(k, v)| described(&format!("{at}.{k}"), v));
            }
            "array" => described(&format!("{at}[]"), &s["items"]),
            _ => {}
        }
    }
}
