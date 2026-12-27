//! What a clip, a track and the master bus do to sound, beside the mixer's faders:
//!
//! * the sound effects panel ([`SpliceApp::sound_fx_ui`]): every effect of the selected clip, a
//!   track or the master bus in the order the sound goes through them, and a clip's channels;
//! * the inspector's Sound section;
//! * the fade handles at the top corners of the timeline's sound clips.
//!
//! The settings, their bounds and their processing are `splice-audio`'s ([`fx`]); the project
//! holds them as the reference does (`audioFx`, `trackMix[n].fx`, `masterFx`). A changed setting
//! is one edit, made when the control is let go; while it is held it is heard ([`crate::hear`]).

use egui::{Color32, FontId, Pos2, Rect, RichText, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use splice_audio::dsp::biquad;
use splice_audio::dsp::fx::{self, FxSettings, Param};
use splice_model::edit::Edge;
use splice_model::edit::ops::{Ctx, Outcome};
use splice_model::edit::project_ops::{ClipSound, track_count};
use splice_model::schema::{
    AudioFx, ChannelMap, Clip, ClipKind, Dynamics, EqBand, Equalizer, Project, TrackKind, TrackRef,
};
use splice_model::{ClipId, Time, ValidProject};

use crate::app::{SpliceApp, Tab, Tool};
use crate::commands::Command;
use crate::number::{ByHand as _, decibels};
use crate::program::Loudness;
use crate::theme;
use crate::timeline::{Drag, TimelineView};

/// The rate the EQ curve is drawn at (the export's).
const CURVE_RATE: f64 = 48_000.0;
/// The band types as `audio-fx.js` names them.
const KINDS: [(&str, &str); 5] = [
    ("peak", "Bell"),
    ("lowshelf", "Low shelf"),
    ("highshelf", "High shelf"),
    ("highpass", "High-pass"),
    ("lowpass", "Low-pass"),
];
/// `audio-fx.js` presets: type, frequency, Q, gain.
type Preset = (&'static str, &'static [(&'static str, f64, f64, f64)]);
const PRESETS: [Preset; 3] = [
    (
        "Dialogue clean-up",
        &[("highpass", 80.0, fx::EQ_DEFAULT_Q, 0.0), ("peak", 250.0, 1.2, -2.0), ("peak", 4000.0, 1.0, 2.0)],
    ),
    ("De-ess band cut", &[("peak", 6500.0, 3.0, -5.0)]),
    ("Music under dialogue", &[("peak", 2500.0, 1.2, -4.0), ("highpass", 40.0, fx::EQ_DEFAULT_Q, 0.0)]),
];
/// Channel maps as the reference names them.
const CHANNELS: [(ChannelMap, &str); 5] = [
    (ChannelMap::Stereo, "As recorded"),
    (ChannelMap::Left, "Left to both channels"),
    (ChannelMap::Right, "Right to both channels"),
    (ChannelMap::Mono, "Sum to mono"),
    (ChannelMap::Swap, "Swap left and right"),
];

/// Whose sound effects.
#[derive(Clone, Debug, PartialEq)]
pub enum FxTarget {
    Clip(ClipId),
    /// Sound track number (1 is A1).
    Track(u16),
    Master,
}

/// The panel's state.
#[derive(Default)]
pub struct State {
    /// The track or master shown; `None`: the selected clip.
    pub target: Option<FxTarget>,
    /// The loudness of what was played since the last reset (read once a frame).
    pub loudness: Option<Loudness>,
    /// The loudness target of the mixer's meter (an index into `loudness::TARGETS`).
    pub loudness_target: usize,
}

/// A number that is one edit: while it is dragged the value is kept with the field and `live`
/// follows it; `set` is the value to store, when it is let go or typed.
pub(crate) struct Field {
    pub response: egui::Response,
    pub live: f64,
    pub set: Option<f64>,
    /// Where it stands while it is dragged.
    pub held: Option<f64>,
}

/// Adds a [`Field`] showing `now`, set up by `build`.
pub(crate) fn field(
    ui: &mut Ui,
    id: egui::Id,
    now: f64,
    build: impl for<'a> FnOnce(egui::DragValue<'a>) -> egui::DragValue<'a>,
) -> Field {
    let held: Option<f64> = ui.data(|d| d.get_temp(id));
    let mut v = held.unwrap_or(now);
    let r = ui.add(build(egui::DragValue::new(&mut v).by_hand(ui, "")).update_while_editing(false));
    if r.dragged() && !r.drag_stopped() {
        ui.data_mut(|d| d.insert_temp(id, v));
    } else if held.is_some() {
        ui.data_mut(|d| d.remove_temp::<f64>(id));
    }
    let done = r.drag_stopped() || (r.changed() && !r.dragged());
    // (Those with a reading of their own, decibels, too.)
    let done = done && !crate::number::left_with_escape(ui.ctx());
    let held = (r.dragged() && !r.drag_stopped()).then_some(v);
    Field { set: (done && v != now).then_some(v), live: v, held, response: r }
}

/// The part of a stage's switch, heading and Reset; returns (switched, reset).
fn stage_head(ui: &mut Ui, name: &str, on: bool, set: bool) -> (Option<bool>, bool) {
    let mut out = (None, false);
    ui.horizontal(|ui| {
        let mut v = on;
        if ui.checkbox(&mut v, RichText::new(name).strong()).changed() {
            out.0 = Some(v);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let r = ui.add_enabled(set, egui::Button::new("Reset").small());
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, set, format!("Reset {name}")));
            out.1 = r.clicked();
        });
    });
    out
}

/// A setting as the project stores it.
fn value(d: &Dynamics, p: &Param) -> f64 {
    d.settings.get(p.key).and_then(|v| v.as_f64()).unwrap_or(p.default)
}

/// A stage switched on with the reference's defaults written out.
fn defaults(stage: &fx::Stage) -> Dynamics {
    Dynamics {
        enabled: Some(true),
        settings: stage.params.iter().map(|p| (p.key.to_string(), serde_json::json!(p.default))).collect(),
    }
}

/// One dynamics stage: its switch, Reset and settings. Returns true when it is to be stored.
fn stage_ui(ui: &mut Ui, title: &str, stage: &fx::Stage, slot: &mut Option<Dynamics>, hint: &str) -> bool {
    let mut store = false;
    ui.group(|ui| {
        ui.set_width(ui.available_width());
        let on = slot.as_ref().is_some_and(|d| d.enabled != Some(false));
        let (switched, reset) = stage_head(ui, title, on, slot.is_some());
        if let Some(on) = switched {
            slot.get_or_insert_with(|| defaults(stage)).enabled = Some(on);
            store = true;
        }
        if reset {
            *slot = on.then(|| defaults(stage));
            store = true;
        }
        if !on {
            ui.label(RichText::new(hint).small().color(theme::MUTED));
            return;
        }
        let Some(d) = slot.as_mut() else { return };
        // Two settings to a row; where one is a choice between two buttons there is no room for that
        // in a panel as narrow as it opens.
        let choice = |p: &fx::Param| p.key == "frequency" && p.max == 60.0;
        let pairs = if stage.params.iter().any(choice) { 1 } else { 2 };
        egui::Grid::new(("stage", title)).num_columns(2 * pairs).spacing([8.0, 4.0]).show(ui, |ui| {
            for (i, p) in stage.params.iter().enumerate() {
                let mut name = p.name.to_string();
                name[..1].make_ascii_uppercase();
                let l = ui.label(name);
                let now = value(d, p);
                if choice(p) {
                    // Mains: one or the other.
                    ui.horizontal(|ui| {
                        for hz in [50.0, 60.0] {
                            if ui.selectable_label(now == hz, format!("{hz:.0} Hz")).clicked() && now != hz {
                                d.settings.insert(p.key.into(), serde_json::json!(hz));
                                store = true;
                            }
                        }
                    });
                    ui.end_row();
                    continue;
                }
                let f = field(ui, ui.scope_id().with(("setting", title, p.key)), now, |v| {
                    let v = v.range(p.min..=p.max).max_decimals(match p.unit {
                        "ms" => 2,
                        "semitones" => 2,
                        "Hz" | "" => 0,
                        _ => 1,
                    });
                    // Times and ratios run over decades: a drag is proportional to the value.
                    let speed = if p.unit == "ms" || p.unit == ":1" { (now.abs() * 0.01).max(0.01) } else { 0.1 };
                    let speed = if p.unit == "Hz" { (now * 0.01).max(1.0) } else { speed };
                    v.speed(speed).suffix(if p.unit == ":1" { ":1".into() } else { format!(" {}", p.unit) })
                });
                f.response.labelled_by(l.id);
                if f.live != now {
                    let v = if p.unit.is_empty() { f.live.round() } else { f.live };
                    d.settings.insert(p.key.into(), serde_json::json!(v));
                }
                store |= f.set.is_some();
                if (i + 1) % pairs == 0 {
                    ui.end_row();
                }
            }
        });
    });
    store
}

/// The EQ curve's frame.
struct Plot(Rect);

impl Plot {
    const LOW: f64 = 20.0;
    const HIGH: f64 = 20_000.0;
    const RANGE: f64 = 24.0;
    fn x(&self, freq: f64) -> f32 {
        let f = (freq / Self::LOW).ln() / (Self::HIGH / Self::LOW).ln();
        self.0.min.x + self.0.width() * f as f32
    }
    fn freq(&self, x: f32) -> f64 {
        let f = f64::from((x - self.0.min.x) / self.0.width());
        (Self::LOW * (Self::HIGH / Self::LOW).powf(f)).clamp(Self::LOW, Self::HIGH)
    }
    fn y(&self, db: f64) -> f32 {
        self.0.center().y - self.0.height() / 2.0 * (db / Self::RANGE).clamp(-1.0, 1.0) as f32
    }
    fn db(&self, y: f32) -> f64 {
        (f64::from((self.0.center().y - y) / (self.0.height() / 2.0)) * Self::RANGE).clamp(-Self::RANGE, Self::RANGE)
    }
}

/// The response of `eq` in dB at `freq` (as the mix's filters give it), whether it is on or not.
pub fn response_db(eq: &Equalizer, freq: f64) -> f64 {
    let on = AudioFx { eq: Some(Equalizer { enabled: Some(true), ..eq.clone() }), ..Default::default() };
    FxSettings::from_model(Some(&on), false)
        .map_or(0.0, |s| biquad::magnitude_db(&s.eq_sections(CURVE_RATE), freq, CURVE_RATE))
}

/// The curve with a point per band to drag. Returns true when the EQ is to be stored.
fn curve_ui(ui: &mut Ui, eq: &mut Equalizer, on: bool) -> bool {
    let mut store = false;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(160.0), 130.0), Sense::hover());
    let plot = Plot(rect.shrink2(vec2(6.0, 8.0)));
    // The points first: a held one changes the band the curve is drawn from.
    let mut dots: Vec<(usize, Pos2, bool)> = Vec::new();
    for (i, b) in eq.bands.iter_mut().enumerate() {
        let id = egui::Id::unique(("eq-point", i));
        let passes = matches!(b.kind.as_str(), "highpass" | "lowpass");
        let at = |b: &EqBand| pos2(plot.x(b.freq), plot.y(if passes { 0.0 } else { b.gain.unwrap_or(0.0) }));
        let r = ui.interact(Rect::from_center_size(at(b), vec2(14.0, 14.0)), id, Sense::drag());
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, true, format!("EQ band {} point", i + 1)));
        let held: Option<Pos2> = ui.data(|d| d.get_temp(id));
        if r.dragged() || r.drag_stopped() {
            // Followed without rounding; what is stored is whole hertz and tenths of a dB.
            let p = held.unwrap_or_else(|| at(b)) + r.drag_delta();
            ui.data_mut(|d| d.insert_temp(id, p));
            b.freq = plot.freq(p.x).round();
            if !passes {
                b.gain = Some((plot.db(p.y) * 10.0).round() / 10.0);
            }
        }
        if !r.dragged() && held.is_some() {
            ui.data_mut(|d| d.remove_temp::<Pos2>(id));
            store |= r.drag_stopped();
        }
        dots.push((i, at(b), b.enabled != Some(false)));
        r.on_hover_text(format!("Band {}: drag for frequency and gain", i + 1));
    }
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 3.0, theme::BG);
    let small = FontId::proportional(9.0);
    for (f, name) in [(100.0, "100"), (1000.0, "1k"), (10_000.0, "10k")] {
        let x = plot.x(f);
        p.line_segment([pos2(x, rect.min.y), pos2(x, rect.max.y)], Stroke::new(1.0, theme::LINE));
        p.text(pos2(x + 2.0, rect.max.y), egui::Align2::LEFT_BOTTOM, name, small.clone(), theme::MUTED);
    }
    for db in [-12.0, 0.0, 12.0] {
        let y = plot.y(db);
        p.line_segment([pos2(rect.min.x, y), pos2(rect.max.x, y)], Stroke::new(1.0, theme::LINE));
        let name = if db == 0.0 { "0 dB".into() } else { format!("{db:+.0}") };
        p.text(pos2(rect.min.x + 2.0, y), egui::Align2::LEFT_BOTTOM, name, small.clone(), theme::MUTED);
    }
    let colour = if on { theme::ACCENT } else { theme::MUTED };
    let all = AudioFx { eq: Some(Equalizer { enabled: Some(true), ..eq.clone() }), ..Default::default() };
    if let Ok(s) = FxSettings::from_model(Some(&all), false) {
        let sections = s.eq_sections(CURVE_RATE);
        let line: Vec<Pos2> = (0..=plot.0.width() as usize)
            .map(|i| {
                let x = plot.0.min.x + i as f32;
                pos2(x, plot.y(biquad::magnitude_db(&sections, plot.freq(x), CURVE_RATE)))
            })
            .collect();
        p.add(Shape::line(line, Stroke::new(1.8, colour)));
    }
    for (i, at, lit) in dots {
        p.circle(at, 5.0, if lit && on { theme::ACCENT_DARK } else { theme::PANEL }, Stroke::new(1.5, colour));
        p.text(at, egui::Align2::CENTER_CENTER, i + 1, small.clone(), theme::TEXT);
    }
    if let Some(at) = resp.hover_pos() {
        let f = plot.freq(at.x);
        resp.on_hover_text_at_pointer(format!("{f:.0} Hz: {:+.1} dB", response_db(eq, f)));
    }
    store
}

/// The EQ: switch, Reset, presets, curve and bands. Returns true when it is to be stored.
fn eq_ui(ui: &mut Ui, slot: &mut Option<Equalizer>) -> bool {
    let mut store = false;
    ui.group(|ui| {
        ui.set_width(ui.available_width());
        let on = slot.as_ref().is_some_and(|e| e.enabled != Some(false));
        let (switched, reset) = stage_head(ui, "EQ", on, slot.is_some());
        let empty = || Equalizer { bands: Vec::new(), enabled: Some(true), extra: Default::default() };
        if let Some(on) = switched {
            slot.get_or_insert_with(empty).enabled = Some(on);
            store = true;
        }
        if reset {
            *slot = on.then(empty);
            store = true;
        }
        // Drawn from an empty EQ when there is none, which is not stored until something is set.
        let mut eq = slot.clone().unwrap_or_else(empty);
        let mut changed = curve_ui(ui, &mut eq, on);
        let mut remove = None;
        for (i, b) in eq.bands.iter_mut().enumerate() {
            let n = i + 1;
            ui.horizontal_wrapped(|ui| {
                let label = |r: &egui::Response, role, what: &str| {
                    let text = format!("Band {n} {what}");
                    r.widget_info(|| egui::WidgetInfo::labeled(role, true, text.clone()));
                };
                let mut lit = b.enabled != Some(false);
                if ui.checkbox(&mut lit, format!("{n}")).on_hover_text(format!("Band {n} on")).changed() {
                    b.enabled = Some(lit);
                    changed = true;
                }
                let name = KINDS.iter().find(|k| k.0 == b.kind).map_or(b.kind.as_str(), |k| k.1).to_string();
                egui::ComboBox::from_id_salt(("eq-kind", i)).width(64.0).selected_text(name).show_ui(ui, |ui| {
                    for (key, name) in KINDS {
                        if ui.selectable_label(b.kind == key, name).clicked() && b.kind != key {
                            b.kind = key.into();
                            changed = true;
                        }
                    }
                });
                let speed = (b.freq * 0.01).max(0.1);
                let f = field(ui, ui.scope_id().with(("eq-freq", i)), b.freq, |v| {
                    v.range(fx::EQ_FREQ.0..=fx::EQ_FREQ.1).speed(speed).max_decimals(0).suffix(" Hz")
                });
                label(&f.response, egui::Role::SpinButton, "frequency");
                b.freq = f.live;
                changed |= f.set.is_some();
                let passes = matches!(b.kind.as_str(), "highpass" | "lowpass");
                let gain = b.gain.unwrap_or(0.0);
                ui.add_enabled_ui(!passes, |ui| {
                    let f = field(ui, ui.scope_id().with(("eq-gain", i)), if passes { 0.0 } else { gain }, |v| {
                        decibels(v.range(fx::EQ_GAIN.0..=fx::EQ_GAIN.1).speed(0.1))
                    });
                    label(&f.response, egui::Role::SpinButton, "gain");
                    if !passes && f.live != gain {
                        b.gain = Some(f.live);
                    }
                    changed |= f.set.is_some();
                });
                let q = b.q.unwrap_or(fx::EQ_DEFAULT_Q);
                let f = field(ui, ui.scope_id().with(("eq-q", i)), q, |v| {
                    v.range(fx::EQ_Q.0..=fx::EQ_Q.1).speed(0.01).max_decimals(2).prefix("Q ")
                });
                label(&f.response, egui::Role::SpinButton, "Q");
                if f.live != q {
                    b.q = Some(f.live);
                }
                changed |= f.set.is_some();
                if ui.small_button("×").on_hover_text(format!("Remove band {n}")).clicked() {
                    remove = Some(i);
                }
            });
        }
        ui.horizontal(|ui| {
            let room = eq.bands.len() < fx::MAX_EQ_BANDS;
            let full = format!("At most {} bands", fx::MAX_EQ_BANDS);
            if ui.add_enabled(room, egui::Button::new("Add band")).on_disabled_hover_text(full).clicked() {
                eq.bands.push(band("peak", 1000.0, 1.0, 0.0));
                eq.enabled = Some(true);
                changed = true;
            }
            ui.menu_button("Presets", |ui| {
                for (name, bands) in PRESETS {
                    if ui.button(name).clicked() {
                        eq.bands = bands.iter().map(|(k, f, q, g)| band(k, *f, *q, *g)).collect();
                        eq.enabled = Some(true);
                        changed = true;
                        ui.close();
                    }
                }
            });
        });
        if let Some(i) = remove {
            eq.bands.remove(i);
            changed = true;
        }
        // (A band held is in what the panel shows, to be heard; one of an EQ there is.)
        if changed || slot.as_ref().is_some_and(|s| *s != eq) {
            *slot = Some(eq);
        }
        store |= changed;
    });
    store
}

fn band(kind: &str, freq: f64, q: f64, gain: f64) -> EqBand {
    EqBand { kind: kind.into(), freq, q: Some(q), gain: Some(gain), enabled: Some(true), extra: Default::default() }
}

/// The boost, for clips and tracks: a label and a field. Returns true when it is to be stored.
fn boost_ui(ui: &mut Ui, boost: &mut Option<f64>) -> bool {
    let l = ui.label("Boost");
    let f = field(ui, ui.scope_id().with("boost"), boost.unwrap_or(0.0), |v| {
        decibels(v.range(0.0..=fx::MAX_BOOST_DB).speed(0.1).max_decimals(1))
    });
    f.response.labelled_by(l.id).on_hover_text(format!(
        "For quiet recordings: up to {:.0} dB before the other effects, on top of the volume (which stops at 200 %, \
         +6 dB)",
        fx::MAX_BOOST_DB
    ));
    if f.live != boost.unwrap_or(0.0) {
        *boost = (f.live != 0.0).then_some(f.live);
    }
    f.set.is_some()
}

/// The choice of how a clip's channels are used (a label and a list); the new one when one is
/// made.
fn channel_choice(ui: &mut Ui, clip: &Clip, salt: &str) -> Option<ChannelMap> {
    let l = ui.label("Channels");
    let now = clip.channel_map.clone().unwrap_or(ChannelMap::Stereo);
    let name = CHANNELS.iter().find(|c| c.0 == now).map_or("Unknown", |c| c.1);
    let mut chosen = None;
    egui::ComboBox::from_id_salt((salt, "channels"))
        .selected_text(name)
        .show_ui(ui, |ui| {
            for (map, name) in CHANNELS {
                if ui.selectable_label(now == map, name).clicked() && now != map {
                    chosen = Some(map);
                }
            }
        })
        .response
        .labelled_by(l.id);
    chosen
}

/// A fade handle being dragged.
#[derive(Clone, Debug)]
pub struct FadeDrag {
    pub clip: ClipId,
    pub edge: Edge,
    from_x: f32,
    from: Time,
    pub length: Time,
}

/// The command that sets a dragged fade.
fn fade_set(d: &FadeDrag) -> Command {
    let (length, start) = (Some(d.length), d.edge == Edge::Start);
    let sound = if start {
        ClipSound { fade_in: length, ..Default::default() }
    } else {
        ClipSound { fade_out: length, ..Default::default() }
    };
    Command::SetSound(d.clip.clone(), Box::new(sound))
}

/// A clip's fade at an edge.
fn fade_of(c: &Clip, edge: Edge) -> Time {
    (if edge == Edge::Start { c.fade_in } else { c.fade_out }).unwrap_or(Time::ZERO).clamp_to(Time::ZERO, c.duration)
}

fn other(edge: Edge) -> Edge {
    if edge == Edge::Start { Edge::End } else { Edge::Start }
}

/// Where a clip's fade handle is, in panel coordinates (`fade` long, in a row at `top`).
fn handle(view: &TimelineView, c: &Clip, edge: Edge, fade: Time, top: f32) -> Pos2 {
    let (x0, x1) = (view.x_of(c.start), view.x_of(c.end()));
    let w = ((fade.as_secs_f64() * view.pps) as f32).clamp(9.0, (x1 - x0 - 9.0).max(9.0));
    pos2(if edge == Edge::Start { x0 + w } else { x1 - w }, top + 7.0)
}

impl SpliceApp {
    /// Runs an edit to the sound: refused, with the mix's own words, when the project could no
    /// longer be mixed (played or exported) after it.
    pub(crate) fn edit_sound(
        &mut self,
        f: impl FnOnce(&ValidProject, Ctx, &mut splice_model::edit::Ids) -> Outcome,
    ) -> Result<bool, String> {
        self.edit(|p, c, ids| {
            let out = f(p, c, ids)?;
            let options = splice_audio::plan::PlanOptions::default();
            if let Some(next) = &out
                && let Err(e) = splice_audio::plan::Plan::new(next, &options)
                && splice_audio::plan::Plan::new(p, &options).is_ok()
            {
                return Err(splice_model::ModelError::new(splice_model::error::Code::Refused, e.to_string()));
            }
            Ok(out)
        })
    }

    /// The clip whose sound the panel works on: the selected one, or the sound selected with it.
    pub fn sound_clip(&self) -> Option<ClipId> {
        let p = self.doc.project();
        let first = self.doc.editor.selected.iter().filter(|id| self.selection.contains(*id));
        first.chain(&self.selection).find(|id| p.clip(id).is_some_and(|c| self.sounds(c))).cloned()
    }

    /// Stores the sound effects of a clip, a track or the master bus (one edit).
    pub fn set_sound_fx(&mut self, target: &FxTarget, fx: Option<AudioFx>) -> Result<(), String> {
        FxSettings::from_model(fx.as_ref(), *target == FxTarget::Master).map_err(|e| e.to_string())?;
        self.edit_sound(|p, c, _| crate::hear::store_fx(p, target, fx, c))?;
        Ok(())
    }

    /// Shows the sound effects of a track, the master bus or (`None`) the selected clip.
    pub(crate) fn open_sound_fx(&mut self, target: Option<FxTarget>) {
        self.sound_fx.target = target;
        self.show_tab(Tab::SoundFx);
    }

    /// The sound effects panel.
    pub fn sound_fx_ui(&mut self, ui: &mut Ui) {
        let p = self.doc.project().clone();
        let tracks = track_count(&p, TrackKind::Audio) as u16;
        if matches!(self.sound_fx.target, Some(FxTarget::Track(t)) if t > tracks) {
            self.sound_fx.target = None;
        }
        let name = |t: &Option<FxTarget>| match t {
            Some(FxTarget::Track(n)) => format!("Track A{n}"),
            Some(FxTarget::Master) => "Master".into(),
            _ => "Selected clip".to_string(),
        };
        ui.horizontal(|ui| {
            let l = ui.label("Effects of");
            egui::ComboBox::from_id_salt("fx-target")
                .selected_text(name(&self.sound_fx.target))
                .show_ui(ui, |ui| {
                    let all = (1..=tracks).map(|n| Some(FxTarget::Track(n)));
                    for t in std::iter::once(None).chain(all).chain([Some(FxTarget::Master)]) {
                        let text = name(&t);
                        ui.selectable_value(&mut self.sound_fx.target, t, text);
                    }
                })
                .response
                .labelled_by(l.id);
        });
        let target = match self.sound_fx.target.clone().or_else(|| self.sound_clip().map(FxTarget::Clip)) {
            Some(t) => t,
            None => {
                ui.label(
                    RichText::new("Select a clip with sound on the timeline, or choose a track or the master above.")
                        .color(theme::MUTED),
                );
                return;
            }
        };
        let stored = match &target {
            FxTarget::Clip(id) => {
                let Some(c) = p.clip(id) else { return };
                let media = p.media_of(c).map_or("clip", |m| m.name.as_str());
                let title = c.title.as_deref().filter(|t| !t.is_empty()).unwrap_or(media);
                ui.label(format!("{title}, {}", track_name(c.track)));
                let mut map = None;
                ui.horizontal(|ui| map = channel_choice(ui, c, "panel"));
                if let Some(map) = map {
                    self.pending.push(Command::SetSound(
                        id.clone(),
                        Box::new(ClipSound { channel_map: Some(map), ..Default::default() }),
                    ));
                }
                c.audio_fx.clone()
            }
            FxTarget::Track(n) => p.track_mix.as_ref().and_then(|m| m.get(&format!("-{n}"))).and_then(|m| m.fx.clone()),
            FxTarget::Master => p.master_fx.clone(),
        };
        let master = target == FxTarget::Master;
        let mut fx = stored.clone().unwrap_or_default();
        if let Err(e) = FxSettings::from_model(stored.as_ref(), master) {
            ui.add(egui::Label::new(RichText::new(e.to_string()).color(theme::WARN)).wrap());
        }
        // In the order the sound goes through them.
        let mut store = false;
        ui.push_id(("sound-fx", name(&Some(target.clone())), format!("{target:?}")), |ui| {
            if !master {
                store |= ui.horizontal(|ui| boost_ui(ui, &mut fx.boost)).inner;
                store |= stage_ui(
                    ui,
                    "Hum removal",
                    &fx::HUM,
                    &mut fx.hum,
                    "Takes out mains hum and its harmonics, and leaves what lies between them.",
                );
                store |= stage_ui(
                    ui,
                    "De-noise",
                    &fx::DENOISE,
                    &mut fx.denoise,
                    "Lowers steady noise: hiss, hum, air conditioning.",
                );
                store |=
                    stage_ui(ui, "Gate", &fx::GATE, &mut fx.gate, "Turns the sound down while it is under a level.");
                store |= stage_ui(ui, "Pitch", &fx::PITCH, &mut fx.pitch, "Higher or lower, at the same length.");
            }
            store |= eq_ui(ui, &mut fx.eq);
            if !master {
                store |= stage_ui(
                    ui,
                    "De-esser",
                    &fx::DEESS,
                    &mut fx.deess,
                    "Turns down harsh esses, and only while they last.",
                );
            }
            store |= stage_ui(
                ui,
                "Compressor",
                &fx::COMPRESSOR,
                &mut fx.comp,
                "Evens out loud and quiet: turns down what is over a level.",
            );
            if !master {
                store |= stage_ui(ui, "Echo", &fx::ECHO, &mut fx.echo, "Repeats the sound, each time quieter.");
                store |= stage_ui(ui, "Reverb", &fx::REVERB, &mut fx.reverb, "Puts the sound in a room.");
            }
            store |= stage_ui(ui, "Limiter", &fx::LIMITER, &mut fx.limiter, "Holds every peak under a ceiling.");
            if ui.add_enabled(stored.is_some(), egui::Button::new("Remove all effects")).clicked() {
                fx = AudioFx::default();
                store = true;
            }
        });
        let held = fx != stored.unwrap_or_default();
        let set = Command::SoundFx(target, (fx != AudioFx::default()).then(|| Box::new(fx)));
        if store {
            self.pending.push(set);
        } else if held {
            self.hear(&set);
        }
    }

    /// The inspector's Sound section, for a clip that makes sound.
    pub(crate) fn sound_ui(&mut self, ui: &mut Ui, clip: &Clip) {
        if !self.sounds(clip) {
            return;
        }
        let p = self.doc.project().clone();
        let mut sound = ClipSound::default();
        // What a control being dragged stands at.
        let mut heard = ClipSound::default();
        let mut fx = None;
        let mut open = false;
        ui.add_space(6.0);
        ui.label(RichText::new("Sound").strong());
        egui::Grid::new(("inspector-sound", clip.id.as_str())).num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            // (A sound clip's volume is above, with its keyframes.)
            if clip.kind == ClipKind::Video {
                let l = ui.label("Volume");
                let f = field(ui, ui.scope_id().with("volume"), clip.volume.unwrap_or(100.0), crate::mixer::percent_db);
                f.response.labelled_by(l.id);
                sound.volume = f.set;
                heard.volume = f.held;
                ui.end_row();
            }
            let l = ui.label("Pan");
            let now = clip.pan.unwrap_or(0.0);
            let f = field(ui, ui.scope_id().with("pan"), now, crate::mixer::pan_field);
            f.response
                .labelled_by(l.id)
                .on_hover_text("Left or right in the picture's sound, before the track's own pan");
            sound.pan = f.set.map(f64::round);
            heard.pan = f.held.map(f64::round);
            ui.end_row();
            let mut set = clip.audio_fx.clone().unwrap_or_default();
            if boost_ui(ui, &mut set.boost) {
                fx = Some(set);
            } else if set.boost != clip.audio_fx.as_ref().and_then(|f| f.boost) {
                heard.fx = Some(Some(set));
            }
            ui.end_row();
            for (edge, name) in [(Edge::Start, "Fade in"), (Edge::End, "Fade out")] {
                let l = ui.label(name);
                let now = fade_of(clip, edge);
                let most = (clip.duration - fade_of(clip, other(edge))).max(now);
                let f = field(ui, ui.scope_id().with(name), now.as_secs_f64(), |v| {
                    v.range(0.0..=most.as_secs_f64()).speed(0.02).max_decimals(3).suffix(" s")
                });
                f.response.labelled_by(l.id);
                let at =
                    |v: f64| p.frame_rate.snap(Time::from_secs_f64(v).unwrap_or(Time::ZERO)).clamp_to(Time::ZERO, most);
                for (to, v) in [(&mut sound, f.set), (&mut heard, f.held)] {
                    if let Some(t) = v.map(at) {
                        if edge == Edge::Start { to.fade_in = Some(t) } else { to.fade_out = Some(t) }
                    }
                }
                ui.end_row();
            }
            sound.channel_map = channel_choice(ui, clip, "inspector");
            ui.end_row();
            let l = ui.label("Comes in with");
            if let Some(t) = crate::transitions::sound_choice(ui, &p, clip, l.id) {
                self.pending
                    .push(Command::EditTransition(clip.id.clone(), crate::transitions::TransitionEdit::Sound(t)));
            }
            ui.end_row();
        });
        let on = clip.audio_fx.as_ref().and_then(|f| FxSettings::from_model(Some(f), false).ok());
        let text = on.filter(|s| !s.is_empty()).map_or("none".into(), |s| s.describe());
        ui.horizontal_wrapped(|ui| {
            open = ui.button("Sound effects…").clicked();
            ui.label(RichText::new(text).color(theme::MUTED));
        });
        if open {
            self.pending.push(Command::OpenSoundFx(None));
        }
        if heard != ClipSound::default() {
            self.hear(&Command::SetSound(clip.id.clone(), Box::new(heard)));
        }
        if sound != ClipSound::default() {
            self.pending.push(Command::SetSound(clip.id.clone(), Box::new(sound)));
        }
        if let Some(fx) = fx {
            let fx = (fx != AudioFx::default()).then(|| Box::new(fx));
            self.pending.push(Command::SoundFx(FxTarget::Clip(clip.id.clone()), fx));
        }
    }

    /// The fade handle under panel position `l`.
    fn fade_at(&self, l: egui::Vec2, project: &Project, rows: &[TrackRef], tops: &[f32]) -> Option<(ClipId, Edge)> {
        if self.tool != Tool::Select || l.x < crate::timeline::HEADER_W || l.y < crate::timeline::RULER_H {
            return None;
        }
        let r = rows.iter().zip(tops).position(|(r, t)| l.y >= *t && l.y < t + self.timeline.height(*r))?;
        // (Beside a clip's edge its handle is not reached: the edge trims.)
        let e = self.timeline.index.at(rows[r], self.timeline.time_at(l.x))?;
        let c = project.clips.get(e.index)?;
        if c.kind != ClipKind::Audio || !wide_enough(&self.timeline, c) {
            return None;
        }
        [Edge::Start, Edge::End]
            .into_iter()
            .map(|edge| (edge, handle(&self.timeline, c, edge, fade_of(c, edge), tops[r]).distance(l.to_pos2())))
            .filter(|(_, d)| *d <= 6.5)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(edge, _)| (c.id.clone(), edge))
    }

    /// The panel position of a sound clip's fade handle (tests drive the pointer with it).
    pub fn fade_handle(&self, id: &str, edge: Edge) -> Option<Pos2> {
        let p = self.doc.project();
        let c = p.clip(id).filter(|c| c.kind == ClipKind::Audio)?;
        let rows = crate::timeline::rows(p);
        let r = rows.iter().position(|l| *l == c.track)?;
        let top = self.timeline.row_tops(&rows)[r];
        Some(self.timeline.rect.min + handle(&self.timeline, c, edge, fade_of(c, edge), top).to_vec2())
    }

    /// A press on the timeline: takes it when it is on a fade handle.
    pub(crate) fn fade_press(
        &mut self,
        l: egui::Vec2,
        project: &ValidProject,
        rows: &[TrackRef],
        tops: &[f32],
    ) -> bool {
        let Some((id, edge)) = self.fade_at(l, project, rows, tops) else { return false };
        let Some(c) = project.clip(&id) else { return false };
        let from = fade_of(c, edge);
        self.pending.push(Command::Select(vec![id.clone()], crate::commands::SelectMode::Keep));
        self.timeline.drag = Some(Drag::Fade(FadeDrag { clip: id, edge, from_x: l.x, from, length: from }));
        true
    }

    /// The pointer moved with a fade handle held.
    pub(crate) fn fade_drag(&mut self, l: egui::Vec2, project: &Project) {
        let pps = self.timeline.pps;
        let Some(Drag::Fade(d)) = &mut self.timeline.drag else { return };
        let Some(c) = project.clip(&d.clip) else { return };
        let dx = f64::from(l.x - d.from_x) / pps * if d.edge == Edge::Start { 1.0 } else { -1.0 };
        if l.x == d.from_x {
            d.length = d.from;
            return;
        }
        let most = (c.duration - fade_of(c, other(d.edge))).max(Time::ZERO);
        let to = d.from + Time::from_secs_f64(dx).unwrap_or(Time::ZERO);
        d.length = project.frame_rate.snap(to.max(Time::ZERO)).clamp_to(Time::ZERO, most);
        let set = fade_set(d);
        self.hear(&set);
    }

    /// A held fade handle let go: one edit when it changed.
    pub(crate) fn fade_release(&mut self, d: FadeDrag) {
        if d.length != d.from {
            self.pending.push(fade_set(&d));
        }
    }

    /// Draws the fades of the sound clips in view, and the handles of the one under the pointer.
    pub(crate) fn draw_fades(
        &self,
        ui: &Ui,
        painter: &egui::Painter,
        project: &Project,
        rows: &[TrackRef],
        tops: &[f32],
        pointer: Option<egui::Vec2>,
    ) {
        let o = self.timeline.rect.min.to_vec2();
        let (from, to) = self.timeline.span(self.timeline.rect.width());
        let held = match &self.timeline.drag {
            Some(Drag::Fade(d)) => Some(d),
            _ => None,
        };
        let over = pointer.filter(|l| painter.clip_rect().contains((*l + o).to_pos2()));
        for (r, lane) in rows.iter().enumerate().filter(|(_, l)| l.is_audio()) {
            let h = self.timeline.height(*lane);
            // (While a lane shows its automation, that is what it edits.)
            let free = !self.automation.shown.contains_key(&lane.index());
            if tops[r] + h < crate::timeline::RULER_H || tops[r] > self.timeline.rect.height() {
                continue;
            }
            for e in self.timeline.index.visible(*lane, from, to) {
                let Some(c) = project.clips.get(e.index) else { continue };
                if !wide_enough(&self.timeline, c) {
                    continue;
                }
                let (x0, x1) = (self.timeline.x_of(e.start), self.timeline.x_of(e.end));
                let near = over.is_some_and(|l| l.x >= x0 && l.x < x1 && l.y >= tops[r] && l.y < tops[r] + h);
                for edge in [Edge::Start, Edge::End] {
                    let mine = held.filter(|d| d.clip == c.id && d.edge == edge);
                    let fade = mine.map_or_else(|| fade_of(c, edge), |d| d.length);
                    let at = handle(&self.timeline, c, edge, fade, tops[r]) + o;
                    if fade > Time::ZERO {
                        let w = (fade.as_secs_f64() * self.timeline.pps) as f32;
                        let (edge_x, in_x) = if edge == Edge::Start { (x0, x0 + w) } else { (x1, x1 - w) };
                        let top = tops[r] + 2.0;
                        let foot = pos2(edge_x, tops[r] + h - 2.0) + o;
                        let peak = pos2(in_x, top) + o;
                        painter.add(Shape::convex_polygon(
                            vec![pos2(edge_x, top) + o, peak, foot],
                            Color32::from_black_alpha(110),
                            Stroke::NONE,
                        ));
                        painter.line_segment([foot, peak], Stroke::new(1.5, Color32::from_white_alpha(210)));
                    }
                    let shown = mine.is_some() || (near && free && held.is_none() && self.tool == Tool::Select);
                    if shown || (free && fade > Time::ZERO) {
                        let lit = if shown { theme::ACCENT } else { Color32::from_white_alpha(210) };
                        painter.circle(at, 4.0, theme::BG, Stroke::new(1.8, lit));
                    }
                    if mine.is_some() {
                        let name = if edge == Edge::Start { "Fade in" } else { "Fade out" };
                        let text = format!("{name} {:.2} s", fade.as_secs_f64());
                        let g = painter.layout_no_wrap(text, FontId::proportional(11.0), theme::TEXT);
                        let tag = Rect::from_center_size(at + vec2(0.0, 18.0), g.size() + vec2(8.0, 4.0));
                        painter.rect_filled(tag, 3.0, theme::BG);
                        painter.rect_stroke(tag, 3.0, Stroke::new(1.0, theme::LINE), StrokeKind::Inside);
                        painter.galley(tag.min + vec2(4.0, 2.0), g, theme::TEXT);
                    }
                }
            }
        }
        if held.is_some() || over.is_some_and(|l| self.fade_at(l, project, rows, tops).is_some()) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
    }
}

/// A clip wide enough to hold its fade handles beside its trim edges.
fn wide_enough(view: &TimelineView, c: &Clip) -> bool {
    view.x_of(c.end()) - view.x_of(c.start) >= 40.0
}

/// "A1", "V2".
fn track_name(t: TrackRef) -> String {
    format!("{}{}", if t.is_audio() { "A" } else { "V" }, t.index())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_curve_is_the_filters_response() {
        let eq = Equalizer { bands: vec![band("peak", 1000.0, 1.0, 6.0)], enabled: None, extra: Default::default() };
        assert!((response_db(&eq, 1000.0) - 6.0).abs() < 1e-6);
        assert!(response_db(&eq, 40.0).abs() < 0.2);
        let plot = Plot(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 100.0)));
        assert!((plot.freq(plot.x(440.0)) - 440.0).abs() < 0.01);
        assert!((plot.db(plot.y(-7.5)) + 7.5).abs() < 0.01);
    }

    #[test]
    fn a_stage_switched_on_is_what_the_mix_reads() {
        let fx = AudioFx { comp: Some(defaults(&fx::COMPRESSOR)), ..Default::default() };
        let on = FxSettings::from_model(Some(&fx), true).unwrap().comp.unwrap();
        assert_eq!((on.threshold, on.ratio, on.makeup), (-18.0, 3.0, 0.0));
    }
}
