//! The settings of camera RAW clips, in the inspector and on the Colour page: what develops a clip,
//! its look (the camera's own or the clip's), and a white balance picked from the picture.
//!
//! A control that is held shows its value on the monitor only ([`SpliceApp::raw_shown`]); let go, it
//! is one edit of every selected RAW clip that takes it. What a clip's decoder cannot do is asked
//! on a thread ([`splice_engine::camera_raw::facts`]) and off here, with why.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use egui::{Rect, RichText, Sense, Ui, vec2};
use splice_engine::camera_raw::{self as engine, Decoder, Facts, RawFormat, RawSettings};
use splice_model::camera_raw::{self as model, Change, EXPOSURE, ISO, KELVIN, TINT};
use splice_model::edit::ops::{Ctx, Outcome};
use splice_model::schema::{Clip, Media};
use splice_model::{ClipId, ValidProject};
use splice_raw::vendor;

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::theme;

/// How often a decoder that was not found is looked for again while a clip that needs it is shown.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// The most files of a selection whose decoders are asked for.
const ASKED: usize = 64;

/// What is known of a file (`None`: it is no camera RAW after all), and since when (`None`: it has
/// to be asked again).
struct Known {
    facts: Option<Facts>,
    at: Option<Instant>,
}

impl Known {
    /// Nothing reads it, as far as is known: that can change any time.
    fn unread(&self) -> bool {
        self.facts.as_ref().is_some_and(|f| matches!(f.decoder, Decoder::Missing(_) | Decoder::Failing(_)))
    }

    fn old(&self) -> bool {
        self.at.is_none_or(|at| self.unread() && at.elapsed() >= LOOK_AGAIN)
    }
}

/// A white balance being worked out: the clip it was picked for, and the answer.
type Picked = (ClipId, Receiver<Result<(f64, f64), String>>);

/// The section's state.
#[derive(Default)]
pub struct RawPanel {
    /// A control being held: whose, and its value so far.
    pub held: Option<(Vec<ClipId>, Change)>,
    /// The project the held value was applied to, and what it makes.
    cache: Option<(ValidProject, Vec<ClipId>, Change, ValidProject)>,
    /// The button was up a frame ago with a value still held: its control is gone.
    left: bool,
    known: HashMap<PathBuf, Known>,
    /// The files being looked at, answered one by one.
    asking: Option<Receiver<(PathBuf, Option<Facts>)>>,
    /// How often a decoder's path had been saved when the answers were asked for.
    saved: u64,
    /// The clip whose picture the white balance picker waits for a click on.
    pub picking: Option<ClipId>,
    picked: Option<Picked>,
    /// The interface to wake with the answer.
    ctx: Option<egui::Context>,
    /// Which values differ between the selected clips.
    several: Option<(ValidProject, Vec<ClipId>, HashSet<&'static str>)>,
}

impl RawPanel {
    /// Another document or sequence is shown.
    pub(crate) fn let_go(&mut self) {
        (self.held, self.cache, self.picking, self.picked, self.several) = (None, None, None, None, None);
    }

    /// Whether nothing is being looked for (tests).
    pub fn ready(&self) -> bool {
        self.asking.is_none() && self.picked.is_none()
    }

    /// What is known of the file `path`.
    pub fn facts(&self, path: &Path) -> Option<&Facts> {
        self.known.get(path)?.facts.as_ref()
    }
}

type Choices = &'static [(&'static str, &'static str)];

/// The colour spaces a format's clips are developed into, by id and name (`raw-inspector.js`).
pub fn spaces(format: RawFormat) -> Choices {
    match format {
        RawFormat::Cinemadng => &[
            ("rec709", "Rec.709"),
            ("linear", "Linear"),
            ("rec2020", "Rec.2020"),
            ("bmd_wide_gamut_gen5", "BMD Wide Gamut Gen 5"),
        ],
        RawFormat::ProresRaw => &[("rec709", "Rec.709"), ("linear", "Linear"), ("rec2020", "Rec.2020")],
        RawFormat::Braw => &[
            ("bmd_wide_gamut_gen5", "BMD Wide Gamut Gen 5"),
            ("rec709", "Rec.709"),
            ("rec2020", "Rec.2020"),
            ("linear", "Linear"),
        ],
        RawFormat::R3d => &[
            ("red_wide_gamut", "REDWideGamutRGB"),
            ("rec709", "Rec.709"),
            ("rec2020", "Rec.2020"),
            ("linear", "Linear"),
        ],
        RawFormat::Arriraw => &[
            ("arri_wide_gamut_4", "ARRI Wide Gamut 4"),
            ("arri_wide_gamut_3", "ARRI Wide Gamut 3"),
            ("rec709", "Rec.709"),
            ("linear", "Linear"),
        ],
        _ => &[
            ("rec709", "Rec.709"),
            ("linear", "Linear"),
            ("rec2020", "Rec.2020"),
            ("bmd_wide_gamut_gen5", "BMD Wide Gamut Gen 5"),
            ("red_wide_gamut", "REDWideGamutRGB"),
            ("arri_wide_gamut_4", "ARRI Wide Gamut 4"),
        ],
    }
}

/// The curves.
pub fn gammas(format: RawFormat) -> Choices {
    match format {
        RawFormat::Cinemadng => &[
            ("rec709", "Rec.709"),
            ("cinemadng_log", "CinemaDNG Log"),
            ("linear", "Linear"),
            ("bmd_film_gen5", "BMD Film Gen 5"),
        ],
        RawFormat::ProresRaw => &[("rec709", "Rec.709"), ("linear", "Linear"), ("cinemadng_log", "CinemaDNG Log")],
        RawFormat::Braw => &[
            ("bmd_film_gen5", "BMD Film Gen 5"),
            ("bmd_extended_video", "BMD Extended Video"),
            ("rec709", "Rec.709"),
            ("linear", "Linear"),
        ],
        RawFormat::R3d => &[("log3g10", "Log3G10"), ("rec709", "Rec.709"), ("linear", "Linear")],
        RawFormat::Arriraw => {
            &[("arri_logc4", "ARRI LogC4"), ("arri_logc3", "ARRI LogC3"), ("rec709", "Rec.709"), ("linear", "Linear")]
        }
        _ => &[
            ("rec709", "Rec.709"),
            ("cinemadng_log", "CinemaDNG Log"),
            ("linear", "Linear"),
            ("bmd_film_gen5", "BMD Film Gen 5"),
            ("log3g10", "Log3G10"),
            ("arri_logc4", "ARRI LogC4"),
        ],
    }
}

fn label_of(list: Choices, id: &str) -> &'static str {
    let all = [list, spaces(RawFormat::Braw), spaces(RawFormat::R3d), spaces(RawFormat::Arriraw)];
    let more =
        [gammas(RawFormat::Cinemadng), gammas(RawFormat::Braw), gammas(RawFormat::R3d), gammas(RawFormat::Arriraw)];
    let found = all.into_iter().chain(more).flatten().find(|(i, _)| *i == id);
    found.map_or("Another", |(_, l)| *l)
}

/// The settings' keys and their names in a sentence.
const NAMES: [(&str, &str); 8] = [
    ("iso", "ISO"),
    ("exposure", "exposure"),
    ("kelvin", "white balance"),
    ("tint", "tint"),
    ("colorSpace", "colour space"),
    ("gamma", "gamma"),
    ("highlightRecovery", "highlight recovery"),
    ("debayer", "debayer quality"),
];

fn sentence(keys: &[&str]) -> String {
    let names: Vec<&str> = NAMES.iter().filter(|(k, _)| keys.contains(k)).map(|(_, n)| *n).collect();
    match names.as_slice() {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// What a change needs of its decoder.
fn needs(change: &Change) -> &'static [&'static str] {
    match change {
        Change::Iso(_) => &["iso"],
        Change::Exposure(_) => &["exposure"],
        Change::Kelvin(_) => &["kelvin"],
        Change::Tint(_) => &["tint"],
        Change::Neutral(..) => &["kelvin", "tint"],
        Change::ColorSpace(_) => &["colorSpace"],
        Change::Gamma(_) => &["gamma"],
        Change::Colour(..) => &["colorSpace", "gamma"],
        Change::HighlightRecovery(_) => &["highlightRecovery"],
        Change::Debayer(_) => &["debayer"],
        Change::ByClip(_) | Change::Transform(_) | Change::Reset => &[],
    }
}

/// Whether a clip of this format with these settings takes `change`, or why not.
fn takes(change: &Change, format: RawFormat, now: &RawSettings, facts: Option<&Facts>) -> Result<(), String> {
    if let Some(why) = facts.and_then(|f| needs(change).iter().find_map(|k| f.off(k))) {
        return Err(why);
    }
    let (space, gamma) = match change {
        Change::ColorSpace(s) => (s.as_str(), now.gamma.as_str()),
        Change::Gamma(g) => (now.color_space.as_str(), g.as_str()),
        Change::Colour(s, g) => (s.as_str(), g.as_str()),
        _ => return Ok(()),
    };
    let has = |list: Choices, id: &str, now: &str| id == now || list.iter().any(|(i, _)| *i == id);
    if !has(spaces(format), space, &now.color_space) || !has(gammas(format), gamma, &now.gamma) {
        return Err(format!("{} has no such colour space or gamma.", format.label()));
    }
    if facts.is_some_and(|f| !f.takes_pair(space, gamma)) {
        return Err(format!(
            "Its decoder does not make {} in {}.",
            label_of(gammas(format), gamma),
            label_of(spaces(format), space)
        ));
    }
    Ok(())
}

/// What stands beside a value: a word, and what it means.
type Note = Option<(&'static str, String)>;

const LABEL_W: f32 = 88.0;
const VALUE_W: f32 = 58.0;
const NOTE_W: f32 = 58.0;

/// A row no wider than the panel: its name, a control (told how wide it may be, and its label's
/// id) and its note: a word where there is room, else a star at the name. The control has the same
/// place with a note and without one: dragged, it does not move under the pointer.
fn row<R>(ui: &mut Ui, label: &str, note: &Note, add: impl FnOnce(&mut Ui, f32, egui::Id) -> R) -> R {
    let gap = ui.spacing().item_spacing.x;
    let room = (ui.available_width() - 2.0).max(60.0);
    let cell = |ui: &mut Ui, w: f32, text: RichText| {
        let (rect, _) = ui.allocate_exact_size(vec2(w, ui.spacing().interact_size.y), Sense::hover());
        let layout = egui::Layout::left_to_right(egui::Align::Center);
        ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout)).add(egui::Label::new(text).truncate())
    };
    let wide = room >= LABEL_W + VALUE_W + 110.0 + NOTE_W + 3.0 * gap;
    ui.horizontal(|ui| {
        let star = if note.is_some() && !wide { " *" } else { "" };
        let l = cell(ui, LABEL_W, format!("{label}{star}").into());
        let id = l.id;
        if let Some((_, why)) = note {
            l.on_hover_text(why);
        }
        let beside = if wide { NOTE_W + gap } else { 0.0 };
        let r = add(ui, (room - LABEL_W - gap - beside).min(320.0), id);
        if let Some((word, why)) = note
            && wide
        {
            cell(ui, NOTE_W, RichText::new(*word).small().color(theme::MUTED)).on_hover_text(why);
        }
        r
    })
    .inner
}

/// A dragged ISO, on a value one would dial: two digits and noughts.
fn iso_step(v: f64) -> f64 {
    let step = 10f64.powf(v.log10().floor() - 1.0).max(1.0);
    (v / step).round() * step
}

/// A value's slider: where it goes, and how a dragged one is rounded.
struct Dial {
    range: (f64, f64, f64),
    suffix: &'static str,
    log: bool,
    round: fn(f64) -> f64,
    decimals: usize,
}

const ISO_DIAL: Dial = Dial { range: ISO, suffix: "", log: true, round: iso_step, decimals: 0 };
const EXPOSURE_DIAL: Dial =
    Dial { range: EXPOSURE, suffix: " EV", log: false, round: |v| (v * 10.0).round() / 10.0, decimals: 2 };
const KELVIN_DIAL: Dial =
    Dial { range: KELVIN, suffix: " K", log: true, round: |v| (v / 50.0).round() * 50.0, decimals: 0 };
const TINT_DIAL: Dial = Dial { range: TINT, suffix: "", log: false, round: f64::round, decimals: 1 };

/// The slider with its value to type in: what was set, and whether it stays (it is no longer held).
fn dial(ui: &mut Ui, width: f32, label: egui::Id, now: f64, back: f64, d: &Dial) -> Option<(f64, bool)> {
    let mut v = now;
    ui.spacing_mut().slider_width = (width - VALUE_W - ui.spacing().item_spacing.x).max(24.0);
    let slider = egui::Slider::new(&mut v, d.range.0..=d.range.1)
        .logarithmic(d.log)
        .smallest_positive(d.range.0.max(0.01))
        .smart_aim(false)
        .max_decimals(d.decimals)
        .suffix(d.suffix)
        .update_while_editing(false);
    let r = ui.add(slider).labelled_by(label);
    if r.double_clicked() {
        return Some((back, true));
    }
    let held = r.dragged();
    if r.changed() && held {
        v = (d.round)(v).clamp(d.range.0, d.range.1);
    }
    (r.changed() || r.drag_stopped()).then_some((v, !held))
}

/// The camera RAW original clip `c` shows.
pub(crate) fn original<'a>(p: &'a ValidProject, c: &Clip) -> Option<&'a Media> {
    model::of_clip(c, |id| p.media_by_id(id).map(|m| &**m))
}

/// `change` made to those of `ids` in `p` that show camera RAW.
fn changed(p: &ValidProject, ids: &[ClipId], change: &Change, ctx: Ctx) -> Outcome {
    let mut next = p.to_project();
    let mut any = false;
    for id in ids {
        let Some(c) = p.clip(id) else { continue };
        let Some(m) = original(p, c) else { continue };
        let mut to = (**c).clone();
        model::change(&mut to, m, change);
        if to.raw_settings != c.raw_settings
            && let Some(i) = next.clips.position(id)
        {
            next.clips.make_mut(i).raw_settings = to.raw_settings;
            any = true;
        }
    }
    if any { splice_model::edit::commit(p, next, ctx) } else { Ok(None) }
}

impl SpliceApp {
    /// Where the file of `m` is, as last found, and whether that is the original's.
    fn raw_file(&self, m: &Media) -> Option<crate::document::MediaFile> {
        self.media_files.file(m, self.doc.base_dir()).flatten()
    }

    fn raw_facts(&self, m: &Media) -> Option<&Facts> {
        self.raw.facts(self.raw_file(m)?.original()?)
    }

    fn raw_format(&self, m: &Media) -> RawFormat {
        self.raw_facts(m).map_or_else(|| engine::format_of(m), |f| f.format)
    }

    /// The project the monitor shows with a held value applied: to the clips as they are now, so
    /// whatever came in meanwhile stays.
    pub(crate) fn raw_shown(&mut self, shown: ValidProject) -> ValidProject {
        let Some((ids, change)) = self.raw.held.clone() else {
            self.raw.cache = None;
            return shown;
        };
        if let Some((base, i, c, made)) = &self.raw.cache
            && ValidProject::ptr_eq(base, &shown)
            && (i, c) == (&ids, &change)
        {
            return made.clone();
        }
        let ctx = Ctx { time: self.doc.editor.time, selected: None, linking: false, block: None };
        let made = match changed(&shown, &ids, &change, ctx) {
            Ok(Some(v)) => v,
            _ => shown.clone(),
        };
        self.raw.cache = Some((shown, ids, change, made.clone()));
        made
    }

    /// Runs [`Command::Raw`]: one undo step for every clip that takes it.
    pub(crate) fn raw_edit(&mut self, ids: &[ClipId], change: &Change) -> Result<(), String> {
        let p = self.doc.project().clone();
        let (mut take, mut why) = (Vec::new(), Vec::new());
        for c in ids.iter().filter_map(|i| p.clip(i)) {
            let Some(m) = original(&p, c) else { continue };
            let format = self.raw_format(m);
            match takes(change, format, &engine::effective(Some(c), m, format), self.raw_facts(m)) {
                Ok(()) => take.push(c.id.clone()),
                Err(e) => why.push(e),
            }
        }
        if take.is_empty() {
            return Err(why.into_iter().next().unwrap_or("Select camera RAW clips.".into()));
        }
        self.edit(|p, ctx, _| changed(p, &take, change, ctx))?;
        if let Some(first) = why.first() {
            self.notify(format!("Changed on {} of {} RAW clips. {first}", take.len(), take.len() + why.len()));
        }
        Ok(())
    }

    /// Each frame, before the panels: takes in what was looked for.
    pub(crate) fn raw_frame(&mut self, ctx: &egui::Context) {
        // A held value whose control went away with the panel is let go.
        let up = !ctx.input(|i| i.pointer.any_down() || i.pointer.any_released());
        if up && self.raw.held.is_some() && std::mem::replace(&mut self.raw.left, true) {
            self.raw.held = None;
        }
        self.raw.left &= up && self.raw.held.is_some();
        let mut found = Vec::new();
        if let Some(from) = &self.raw.asking {
            loop {
                match from.try_recv() {
                    Ok(a) => found.push(a),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.raw.asking = None;
                        break;
                    }
                }
            }
        }
        for (path, facts) in found {
            let now = Known { facts, at: Some(Instant::now()) };
            let here = !now.unread();
            if self.raw.known.insert(path.clone(), now).is_some_and(|was| was.unread()) && here {
                // Its decoder is here now: the monitor opens the file again.
                self.program.renderer.forget(&path);
                self.program.renderer.redraw();
                self.program_force = true;
            }
        }
        if let Some((id, from)) = &self.raw.picked {
            match from.try_recv() {
                Err(TryRecvError::Empty) => {}
                answer => {
                    let id = id.clone();
                    self.raw.picked = None;
                    match answer.unwrap_or_else(|_| Err("The white balance could not be worked out.".into())) {
                        Ok((k, t)) => {
                            let ids = self.raw_targets(&id);
                            self.raw.picking = None;
                            self.pending.push(Command::Raw(ids, Change::Neutral(k, t)));
                        }
                        Err(e) => self.notify_error(e),
                    }
                }
            }
        }
    }

    /// Asks what reads the files `paths`, those not known (any more).
    fn raw_ask(&mut self, ctx: &egui::Context, files: Vec<(Media, PathBuf)>) {
        let saved = vendor::times_saved();
        if self.raw.saved != saved {
            self.raw.saved = saved;
            self.raw.known.values_mut().for_each(|k| k.at = None);
        }
        if self.raw.asking.is_some() {
            return;
        }
        let ask: Vec<(Media, PathBuf)> =
            files.into_iter().filter(|(_, f)| self.raw.known.get(f).is_none_or(Known::old)).take(ASKED).collect();
        if ask.is_empty() {
            return;
        }
        let (to, from) = channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("splice-raw-facts".into()).spawn(move || {
            for (m, path) in ask {
                let facts = engine::facts(&m, &path);
                if to.send((path, facts)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
            drop(to);
            ctx.request_repaint();
        });
        if spawned.is_ok() {
            self.raw.asking = Some(from);
        }
    }

    /// The clips a change made on clip `id` is made on: the selected RAW clips with it.
    fn raw_targets(&self, id: &ClipId) -> Vec<ClipId> {
        if !self.selection.contains(id) {
            return vec![id.clone()];
        }
        let p = self.doc.project();
        let raw = |i: &&ClipId| p.clip(i).is_some_and(|c| original(p, c).is_some());
        self.selection.iter().filter(raw).cloned().collect()
    }

    /// Which values are not the same in all of `ids`.
    fn raw_differ(&mut self, p: &ValidProject, ids: &[ClipId]) -> HashSet<&'static str> {
        if ids.len() < 2 {
            return HashSet::new();
        }
        if let Some((base, i, d)) = &self.raw.several
            && ValidProject::ptr_eq(base, p)
            && i == ids
        {
            return d.clone();
        }
        let mut d = HashSet::new();
        let mut first: Option<RawSettings> = None;
        for c in ids.iter().filter_map(|i| p.clip(i)) {
            let Some(m) = original(p, c) else { continue };
            let s = engine::effective(Some(c), m, self.raw_format(m));
            let Some(f) = &first else {
                first = Some(s);
                continue;
            };
            let same = [
                ("look", f.decode_using_clip == s.decode_using_clip),
                ("iso", f.iso == s.iso),
                ("exposure", f.exposure == s.exposure),
                ("kelvin", f.kelvin == s.kelvin),
                ("tint", f.tint == s.tint),
                ("colorSpace", f.color_space == s.color_space),
                ("gamma", f.gamma == s.gamma),
                ("highlightRecovery", f.highlight_recovery == s.highlight_recovery),
                ("debayer", f.debayer == s.debayer),
            ];
            d.extend(same.into_iter().filter(|(_, same)| !same).map(|(k, _)| k));
        }
        self.raw.several = Some((p.clone(), ids.to_vec(), d.clone()));
        d
    }

    /// The clip whose picture the white balance picker waits for a click on.
    pub(crate) fn raw_picking(&self) -> Option<ClipId> {
        self.raw.picking.clone().filter(|id| self.primary_clip().as_ref() == Some(id))
    }

    /// The monitor overlay: the white balance picker's click. `rect` is where the program picture is.
    pub(crate) fn raw_overlay(&mut self, ui: &mut Ui, rect: Rect) {
        let Some(id) = self.raw_picking() else {
            self.raw.picking = None;
            return;
        };
        let r = ui.interact(rect, egui::Id::unique("raw-overlay"), Sense::click());
        if r.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if r.clicked()
            && let Some(p) = r.interact_pointer_pos()
        {
            let at = [(p.x - rect.min.x) / rect.width(), (p.y - rect.min.y) / rect.height()];
            self.pending.push(Command::PickNeutral(id, at));
        }
    }

    /// Runs [`Command::PickNeutral`]: works out, on a thread, the white balance that makes what the
    /// picker clicked (fractions of the frame) grey. The clip gets it as an edit then.
    pub(crate) fn pick_neutral(&mut self, id: &ClipId, at: [f32; 2]) -> Result<(), String> {
        let p = self.doc.project().clone();
        let c = p.clip(id).cloned().ok_or("That clip is gone.")?;
        let m = original(&p, &c).cloned().ok_or("That is no camera RAW clip.")?;
        if let Some(why) = self.raw_facts(&m).and_then(Facts::no_picker) {
            return Err(why.into());
        }
        let file = self.raw_file(&m).and_then(|f| f.original().map(Path::to_path_buf));
        let file = file.ok_or("The original is not here: a white balance is picked from its picture.")?;
        let whole = Rect::from_min_size(egui::Pos2::ZERO, vec2(1.0, 1.0));
        let map = self.picture_map(id, whole).ok_or("The clip is not on the monitor.")?;
        let (u, v) = map.picture(egui::pos2(at[0], at[1]));
        if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
            return Err("Click inside the clip's picture.".into());
        }
        let shown = self.program.renderer.source_frame(id).filter(|(f, _)| *f == file);
        let (_, n) = shown.ok_or("The monitor does not show the clip's original yet: click again.")?;
        let (to, from) = channel();
        let ctx = self.raw.ctx.clone();
        std::thread::Builder::new()
            .name("splice-raw-neutral".into())
            .spawn(move || {
                let _ = to.send(engine::neutral(&m, &file, n, (u, v)));
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            })
            .map_err(|e| format!("Cannot work out the white balance: {e}"))?;
        self.raw.picked = Some((id.clone(), from));
        Ok(())
    }

    /// The section of RAW settings for clip `id`, where it is camera RAW (`open`: at first).
    pub(crate) fn raw_ui(&mut self, ui: &mut Ui, id: &ClipId, open: bool) {
        let p = self.doc.project().clone();
        let Some(clip) = p.clip(id).cloned() else { return };
        let Some(m) = original(&p, &clip).cloned() else { return };
        let format = self.raw_format(&m);
        egui::CollapsingHeader::new(format!("Camera RAW  ·  {}", short(format)))
            .id_salt("camera-raw")
            .default_open(open)
            .show(ui, |ui| {
                // (The inspector's other rows are wider than it is, and it scrolls sideways.)
                ui.set_max_width(ui.available_width().min(ui.clip_rect().width() - 34.0).max(120.0));
                self.raw_section(ui, &p, &clip, &m, format);
            });
        ui.add_space(4.0);
    }

    fn raw_section(&mut self, ui: &mut Ui, p: &ValidProject, clip: &Clip, m: &Media, format: RawFormat) {
        let ids = self.raw_targets(&clip.id);
        let file = self.raw_file(m);
        let items = ids.iter().filter_map(|i| original(p, p.clip(i)?));
        let mut asked = HashSet::new();
        let files: Vec<(Media, PathBuf)> = items
            .filter(|m| asked.insert(m.id.clone()))
            .filter_map(|m| Some((m.clone(), self.raw_file(m)?.original()?.to_path_buf())))
            .take(ASKED)
            .collect();
        self.raw_ask(ui.ctx(), files);
        let facts = self.raw_facts(m).cloned();
        let differ = self.raw_differ(p, &ids);

        let quiet = |ui: &mut Ui, text: String| {
            ui.add(egui::Label::new(RichText::new(text).small().color(theme::MUTED)).wrap());
        };
        let warn = |ui: &mut Ui, text: String| {
            ui.add(egui::Label::new(RichText::new(text).small().color(theme::WARN)).wrap());
        };

        // What develops it.
        let by = match facts.as_ref().map(|f| &f.decoder) {
            None => String::new(),
            Some(Decoder::Splice | Decoder::ProresRaw) => "Developed by Splice".into(),
            Some(Decoder::Program(t)) => format!("Developed by {}", t.name()),
            Some(Decoder::Library(v)) if v.is_empty() => "Developed by Blackmagic's library".into(),
            Some(Decoder::Library(v)) => format!("Developed by Blackmagic's library {v}"),
            Some(Decoder::Missing(_)) => "Nothing here reads this format".into(),
            Some(Decoder::Failing(_)) => "Its decoder cannot read this clip".into(),
        };
        let camera = facts.as_ref().and_then(|f| f.camera.clone()).filter(|c| !c.is_empty());
        let head: Vec<String> = [Some(by).filter(|b| !b.is_empty()), camera].into_iter().flatten().collect();
        if !head.is_empty() {
            quiet(ui, format!("{}.", head.join(" · ")));
        }
        if let Some(Decoder::Missing(why) | Decoder::Failing(why)) = facts.as_ref().map(|f| &f.decoder) {
            warn(ui, why.clone());
            if ui.button("RAW decoders…").clicked() {
                self.open_raw_decoders(ui.ctx());
            }
            quiet(ui, "What is set here is kept, and is used once the clip can be read.".into());
            // (It is looked for again, and found without anything being pressed.)
            ui.ctx().request_repaint_after(LOOK_AGAIN);
        }
        if let Some(n) = facts.as_ref().map(|f| f.missing_frames).filter(|n| *n > 0) {
            warn(ui, format!("{n} frame numbers missing: later frames play early."));
        }
        match &file {
            Some(f) if f.proxy => warn(
                ui,
                "The original is not here: you see the proxy the project came with, in the look it was made with. \
                 What is set here is kept for the original."
                    .into(),
            ),
            None => quiet(ui, "The original is not here. What is set here is kept for it.".into()),
            Some(f) if f.made.is_some() && self.prefs.use_proxies => quiet(
                ui,
                "The monitor shows this clip's proxy, in the look it was made with. The original with these \
                 settings is in every export, and here while proxies are off."
                    .into(),
            ),
            _ => {}
        }
        let others = self.selection.iter().filter(|i| p.clip(i).is_some_and(|c| c.kind == clip.kind)).count();
        if ids.len() > 1 {
            let left = others.saturating_sub(ids.len());
            let left = if left > 0 {
                format!(" {left} selected without RAW settings stay as they are.")
            } else {
                String::new()
            };
            let star = if differ.is_empty() { "" } else { " (* differs between them)" };
            quiet(ui, format!("{} RAW clips: what you change here changes in all of them{star}.{left}", ids.len()));
        }

        // The values, with one being held.
        let mut to = clip.clone();
        if let Some((held, change)) = &self.raw.held
            && held.contains(&clip.id)
        {
            model::change(&mut to, m, change);
        }
        let s = engine::effective(Some(&to), m, format);
        let recorded = model::recorded(m);
        let estimated = facts.as_ref().map_or(&[][..], |f| &f.estimated);
        // What the library did not take of these values, as the picture on the monitor says.
        let library = facts.as_ref().map_or(format == RawFormat::Braw, |f| matches!(f.decoder, Decoder::Library(_)));
        let mut refused = if library { self.program.renderer.raw_refused(&clip.id) } else { Vec::new() };
        // (What Splice asks for in every clip besides is in the monitor's own notices.)
        refused.retain(|k| NAMES.iter().any(|(n, _)| n == k));
        let note = |key: &str| -> Note {
            if refused.contains(&key) {
                return Some(("not taken", "Blackmagic's library does not take this value for this clip.".into()));
            }
            if differ.contains(key) {
                return Some((
                    "differs",
                    "The selected clips have different values: this is the clip's named above.".into(),
                ));
            }
            let guess = !s.decode_using_clip && estimated.iter().any(|e| e == key);
            guess.then(|| ("estimated", "Not recorded in the file: Splice shows a usual value.".into()))
        };
        let off = |key: &str| facts.as_ref().and_then(|f| f.off(key));
        let mut set: Option<(Change, bool)> = None;

        ui.horizontal(|ui| {
            for (own, label) in [(false, "Camera's own"), (true, "This clip's")] {
                let r = ui.selectable_label(s.decode_using_clip == own, label);
                if r.clicked() && s.decode_using_clip != own {
                    set = Some((Change::ByClip(own), true));
                }
            }
            if let Some((_, why)) = note("look") {
                ui.label("*").on_hover_text(why);
            }
        });
        let mut value =
            |ui: &mut Ui, key: &'static str, name: &str, now: f64, back: f64, d: &Dial, make: fn(f64) -> Change| {
                let why = off(key);
                let r = row(ui, name, &note(key), |ui, w, label| {
                    let r = ui.add_enabled_ui(why.is_none(), |ui| dial(ui, w, label, now, back, d));
                    if let Some(why) = &why {
                        r.response.on_hover_text(why);
                    }
                    r.inner
                });
                if let Some((v, stays)) = r {
                    set = Some((make(v), stays));
                }
            };
        value(ui, "iso", "ISO", s.iso as f64, recorded.iso.unwrap_or(ISO.2), &ISO_DIAL, Change::Iso);
        let back = recorded.exposure.unwrap_or(EXPOSURE.2);
        value(ui, "exposure", "Exposure", s.exposure, back, &EXPOSURE_DIAL, Change::Exposure);
        let back = recorded.kelvin.unwrap_or(KELVIN.2);
        value(ui, "kelvin", "White balance", s.kelvin as f64, back, &KELVIN_DIAL, Change::Kelvin);
        value(ui, "tint", "Tint", s.tint, recorded.tint.unwrap_or(TINT.2), &TINT_DIAL, Change::Tint);

        // The picker.
        match facts.as_ref().map(Facts::no_picker) {
            Some(None) => {
                let on = self.raw_picking().is_some();
                let label = if on { "Click something grey or white…" } else { "Pick a neutral" };
                let r = ui.add(egui::Button::new(label).selected(on)).on_hover_text(
                    "Click something on the program monitor that is grey or white: the white balance and tint that make it so are set.",
                );
                if r.clicked() {
                    self.raw.picking = (!on).then(|| clip.id.clone());
                    self.effects.picking = false;
                    self.secondaries.picking = None;
                    self.raw.ctx = Some(ui.ctx().clone());
                }
            }
            Some(Some(why))
                if !matches!(facts.as_ref().map(|f| &f.decoder), Some(Decoder::Missing(_) | Decoder::Failing(_))) =>
            {
                quiet(ui, why.into());
            }
            _ => {}
        }

        // The colours.
        let pair = |space: &str, gamma: &str| facts.as_ref().is_none_or(|f| f.takes_pair(space, gamma));
        let (space_list, gamma_list) = (spaces(format), gammas(format));
        let choice =
            |ui: &mut Ui, key: &'static str, name: &str, now: &str, list: Choices, able: &dyn Fn(&str) -> bool| {
                let why = off(key);
                row(ui, name, &note(key), |ui, w, label| {
                    let mut picked = None;
                    let r = ui.add_enabled_ui(why.is_none(), |ui| {
                        let combo = egui::ComboBox::from_id_salt(("raw", key))
                            .width(w)
                            .truncate()
                            .selected_text(label_of(list, now));
                        let r = combo.show_ui(ui, |ui| {
                            if !list.iter().any(|(i, _)| *i == now) {
                                let _ = ui.selectable_label(true, label_of(list, now));
                            }
                            for (i, l) in list {
                                let r = ui.add_enabled(able(i), egui::Button::selectable(*i == now, *l));
                                if r.on_disabled_hover_text("Its decoder does not make this one.").clicked()
                                    && *i != now
                                {
                                    picked = Some((*i).to_owned());
                                }
                            }
                        });
                        r.response.labelled_by(label);
                    });
                    if let Some(why) = &why {
                        r.response.on_hover_text(why);
                    }
                    picked
                })
            };
        // (A decoder that has only certain pairs: a colour space comes with the first curve it has there.)
        let with = |space: &str| -> Option<&str> {
            if pair(space, &s.gamma) {
                return Some(s.gamma.as_str());
            }
            gamma_list.iter().map(|(g, _)| *g).find(|g| pair(space, g))
        };
        if let Some(space) =
            choice(ui, "colorSpace", "Colour space", &s.color_space, space_list, &|i| with(i).is_some())
        {
            set = Some((
                match with(&space) {
                    Some(g) if g != s.gamma => Change::Colour(space, g.to_owned()),
                    _ => Change::ColorSpace(space),
                },
                true,
            ));
        }
        if let Some(gamma) = choice(ui, "gamma", "Gamma", &s.gamma, gamma_list, &|g| pair(&s.color_space, g)) {
            set = Some((Change::Gamma(gamma), true));
        }
        if engine::to_turn(&s) {
            let lut = crate::input_colour::Reading::of_clip(p, clip).lut.is_some();
            let mut on = !lut && engine::turned(Some(&to), m, library, &s);
            let r = ui.add_enabled(!lut, egui::Checkbox::new(&mut on, "Turn into the sequence's colours"));
            let r = r.on_hover_text(
                "On: Splice turns this colour space and gamma into the sequence's, before the grade. Off: the picture stays as the decoder made it, for a LUT or a transform of your own.",
            );
            if r.on_disabled_hover_text("The clip's input LUT does it.").changed() {
                set = Some((Change::Transform(on), true));
            }
            if lut {
                quiet(ui, "The clip's input LUT gets this picture as it is.".into());
            }
        }

        let why = off("highlightRecovery");
        let mut on = s.highlight_recovery;
        let r = ui.add_enabled(why.is_none(), egui::Checkbox::new(&mut on, "Highlight recovery"));
        if r.on_disabled_hover_text(why.unwrap_or_default()).changed() {
            set = Some((Change::HighlightRecovery(on), true));
        }
        let qualities: Choices = &[("full", "Full"), ("half", "Half"), ("quarter", "Quarter")];
        if let Some(q) = choice(ui, "debayer", "Quality", s.debayer.name(), qualities, &|_| true) {
            set = Some((Change::Debayer(q), true));
        }
        quiet(ui, "Quality is the monitor's: exports always develop the whole picture.".into());

        // What is off here, and what is not what it seems.
        let gone: Vec<&str> = NAMES.iter().map(|(k, _)| *k).filter(|k| off(k).is_some()).collect();
        if let Some(Decoder::Program(tool)) = facts.as_ref().map(|f| &f.decoder)
            && !gone.is_empty()
        {
            let is = if gone.len() == 1 { "that control is" } else { "those controls are" };
            quiet(ui, format!("{} cannot take {}: {is} off for this clip.", tool.name(), sentence(&gone)));
        } else {
            gone.iter().filter_map(|k| off(k)).for_each(|why| quiet(ui, why));
        }
        if !refused.is_empty() {
            warn(
                ui,
                format!(
                    "Blackmagic's library does not take this {} for this clip: the picture has the camera's.",
                    sentence(&refused)
                ),
            );
        }
        if !s.decode_using_clip && !estimated.is_empty() {
            let keys: Vec<&str> = estimated.iter().map(String::as_str).collect();
            quiet(
                ui,
                format!(
                    "* Estimated: {}. The file does not say. Once a value is changed the picture is developed with \
                     all of these, so it can shift.",
                    sentence(&keys)
                ),
            );
        }
        let developed = matches!(facts.as_ref().map(|f| &f.decoder), Some(Decoder::Splice | Decoder::ProresRaw));
        if developed
            && !s.decode_using_clip
            && let Some(iso) = recorded.iso.filter(|i| (i / ISO.2).log2().abs() > 0.05)
        {
            let stops = (iso / ISO.2).log2();
            let way = if stops > 0.0 { "brighter" } else { "darker" };
            quiet(
                ui,
                format!(
                    "Filmed at ISO {iso:.0}. The camera's own look is developed as ISO 800; with this clip's own \
                     values the picture gets {:.1} stops {way}.",
                    stops.abs()
                ),
            );
        }
        let own = clip.raw_settings.is_some() || !differ.is_empty();
        if ui.add_enabled(own, egui::Button::new("Back to the camera's")).clicked() {
            set = Some((Change::Reset, true));
        }
        match set {
            Some((change, true)) => {
                self.raw.held = None;
                self.pending.push(Command::Raw(ids, change));
            }
            Some((change, false)) => {
                let takes = |i: &ClipId| {
                    let c = p.clip(i)?;
                    let m = original(p, c)?;
                    let f = self.raw_format(m);
                    takes(&change, f, &engine::effective(Some(c), m, f), self.raw_facts(m)).ok()
                };
                let ids = ids.into_iter().filter(|i| takes(i).is_some()).collect();
                self.raw.held = Some((ids, change));
            }
            None => {}
        }
    }
}

/// A format's name for a heading.
fn short(f: RawFormat) -> &'static str {
    match f {
        RawFormat::StillRaw => "Still photo",
        RawFormat::R3d => "RED R3D",
        other => other.label(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dragged_iso_lands_on_values_one_would_dial() {
        for (v, is) in [(53.2, 53.0), (803.0, 800.0), (846.0, 850.0), (3222.0, 3200.0), (12_840.0, 13_000.0)] {
            assert_eq!(iso_step(v), is, "{v}");
        }
    }

    #[test]
    fn a_clip_takes_what_its_format_and_its_decoder_have() {
        let f = RawFormat::Arriraw;
        let now = RawSettings::normalize(None, f, None).unwrap();
        let decoder = Decoder::Program(vendor::Tool::ArtCmd);
        let facts = Facts { format: f, decoder, camera: None, missing_frames: 0, estimated: Vec::new() };
        let ok = |c: Change, facts: Option<&Facts>| takes(&c, f, &now, facts).is_ok();
        let pair = |s: &str, g: &str| Change::Colour(s.into(), g.into());
        // Another colour space only with a curve art-cmd has there; without a decoder any of the format's.
        assert!(!ok(Change::ColorSpace("arri_wide_gamut_3".into()), Some(&facts)));
        assert!(ok(pair("arri_wide_gamut_3", "arri_logc3"), Some(&facts)));
        assert!(ok(Change::ColorSpace("arri_wide_gamut_3".into()), None));
        assert!(!ok(Change::ColorSpace("bmd_wide_gamut_gen5".into()), None));
        assert!(!ok(Change::Exposure(1.0), Some(&facts)) && ok(Change::Exposure(1.0), None));
        assert!(ok(Change::Iso(400.0), Some(&facts)) && ok(Change::Reset, Some(&facts)));
        assert_eq!(sentence(&["tint", "iso", "gamma"]), "ISO, tint and gamma");
    }

    #[test]
    fn every_choice_is_one_the_engine_has_and_every_format_begins_with_its_own() {
        for id in ["cinemadng", "prores_raw", "still_raw", "canon_crm", "braw", "r3d", "arriraw", "nraw", "xocn"] {
            let f = RawFormat::from_id(id).unwrap();
            assert!(spaces(f).iter().all(|(i, _)| splice_raw::color::COLOR_SPACES.contains(i)), "{id}");
            assert!(gammas(f).iter().all(|(i, _)| splice_raw::color::GAMMAS.contains(i)), "{id}");
            assert_eq!((spaces(f)[0].0, gammas(f)[0].0), f.defaults(), "{id}");
        }
    }
}
