//! How a transition looks beyond its type: the menu's entries, its name, and its rows in the
//! inspector (direction, soft edge, border, colour, strength, speed). The settings are
//! [`splice_model::transition::TransitionStyle`].

use egui::{Color32, Painter, Rect, Stroke, Ui, pos2, vec2};
use splice_model::MediaId;
use splice_model::schema::{Clip, Media, MediaKind, Project, Transition};
use splice_model::transition::{self, TransitionStyle};

use crate::transitions::{Look, Shown, TransitionEdit};

/// The directions, as the inspector names them.
const DIRECTIONS: [(&str, &str); 10] = [
    ("right", "To the right"),
    ("left", "To the left"),
    ("down", "Downwards"),
    ("up", "Upwards"),
    ("out", "Opens from the middle"),
    ("in", "Closes to the middle"),
    ("clockwise", "Clockwise"),
    ("anticlockwise", "Anticlockwise"),
    ("dark", "Dark parts first"),
    ("light", "Light parts first"),
];
const EASES: [(Option<&str>, &str); 4] =
    [(None, "Even"), (Some("in"), "Starts slowly"), (Some("out"), "Ends slowly"), (Some("inOut"), "Both slowly")];

/// One kind of transition as it is offered: its name, its type and what sets it apart.
pub(crate) struct Entry {
    pub label: &'static str,
    pub kind: Transition,
    pub motion: Option<&'static str>,
    color: Option<&'static str>,
}

impl Entry {
    /// Its look with nothing else set.
    pub(crate) fn style(&self) -> TransitionStyle {
        let own = |v: Option<&str>| v.map(String::from);
        TransitionStyle { motion: own(self.motion), color: own(self.color), ..Default::default() }
    }
}

/// Every kind there is, as the inspector and the gallery list them.
pub(crate) fn looks() -> Vec<Entry> {
    let e = |label, kind, motion, color| Entry { label, kind, motion, color };
    let mix = |label, motion| e(label, Transition::Dissolve, motion, None);
    let wipe = |label, motion| e(label, Transition::Wipe, motion, None);
    vec![
        mix("Cross dissolve", None),
        mix("Film dissolve", Some("film")),
        mix("Blur dissolve", Some("blur")),
        mix("Zoom", Some("zoom")),
        mix("Whip pan", Some("whip")),
        wipe("Wipe", None),
        wipe("Push", Some("push")),
        wipe("Slide", Some("slide")),
        wipe("Round iris", Some("iris")),
        wipe("Box iris", Some("box")),
        wipe("Clock wipe", Some("clock")),
        wipe("Wipe by a picture", Some("luma")),
        e("Dip to black", Transition::Fade, None, None),
        e("Dip to white", Transition::Fade, None, Some("#ffffff")),
        mix("Light leak", Some("leak")),
    ]
}

/// What one does, for the inspector and the gallery.
pub(crate) fn told(kind: &Transition, motion: Option<&str>) -> &'static str {
    match (kind, motion) {
        (Transition::Fade, _) => "The outgoing clip goes to a colour and the incoming one comes out of it.",
        (_, Some("film")) => "Mixes the two as light, as a film printer does: bright things last longer.",
        (_, Some("blur")) => "The outgoing clip goes out of focus and the incoming one comes into it.",
        (_, Some("zoom")) => "Flies into the outgoing clip and out into the incoming one.",
        (_, Some("whip")) => "The camera swings from the one to the other, blurred by its speed.",
        (_, Some("leak")) => "Light spills over the film while the two mix.",
        (_, Some("push")) => "Both clips move: the incoming one pushes the other out of the frame.",
        (_, Some("slide")) => "The incoming clip moves in over the other, which stays where it is.",
        (_, Some("iris")) => "A circle opens from the middle, or closes to it.",
        (_, Some("box")) => "A box of the frame's shape opens from the middle, or closes to it.",
        (_, Some("clock")) => "A hand goes round and uncovers the incoming clip.",
        (_, Some("luma")) => "Goes by the brightness of a picture of yours: its dark parts change over first.",
        (Transition::Wipe, _) => "An edge crosses the frame and uncovers the incoming clip. Neither clip moves.",
        _ => "The one fades into the other.",
    }
}

/// The pictures a wipe can go by: the stills in the bins.
pub(crate) fn pictures(p: &Project) -> Vec<(MediaId, String)> {
    let still = |m: &&std::sync::Arc<Media>| splice_engine::plan::is_still(m) && m.nested_project.is_none();
    p.media.iter().filter(still).map(|m| (m.id.clone(), m.name.clone())).collect()
}

fn dip(color: &str) -> TransitionStyle {
    TransitionStyle { color: Some(color.into()), ..Default::default() }
}

/// What a cut's menu offers: a label, a type and a look. (The rest is in the gallery.)
pub(crate) fn menu() -> impl Iterator<Item = (&'static str, Transition, TransitionStyle)> {
    let few = |l: &Entry| matches!(l.motion, None | Some("push" | "slide"));
    looks().into_iter().filter(few).map(|l| {
        let label = if l.label == "Wipe" { Look::Wipe.name() } else { l.label };
        (label, l.kind.clone(), l.style())
    })
}

impl Shown {
    /// Whether it is this entry of the menu: a push is one whichever way it goes, a wipe only as
    /// the plain one the menu makes.
    pub(crate) fn is(&self, kind: &Transition, style: &TransitionStyle) -> bool {
        let look = match kind {
            Transition::Dissolve => Look::Dissolve,
            Transition::Wipe => Look::Wipe,
            _ => Look::Dip,
        };
        self.look == look
            && match style.motion.as_deref() {
                Some(m) => self.style.motion.as_deref() == Some(m),
                None => self.style == *style || (self.style.color() == style.color() && look == Look::Dip),
            }
    }
}

/// A transition's name by its type.
pub(crate) fn name_of(kind: &Transition, style: &TransitionStyle) -> String {
    let look = match kind {
        Transition::Wipe => Look::Wipe,
        Transition::Fade => Look::Dip,
        _ => Look::Dissolve,
    };
    name(look, style)
}

/// The transition into a clip, for a sentence: `the transition “Iris open” into “b.mov” on V1`.
pub(crate) fn into_clip(p: &splice_model::ValidProject, c: &Clip) -> String {
    let kind = c.transition_kind();
    let name = match (&kind, &c.transition_match_name) {
        (Transition::Native, Some(n)) => crate::agent::tools::one_line(n),
        _ => name_of(&kind, &c.transition_style.clone().unwrap_or_default()),
    };
    format!("the transition “{name}” into “{}” on {}", crate::agent::tools::clip_name(p, c), c.track)
}

/// A transition's name: "Wipe left to right", "Push upwards", "Dip to white".
pub(crate) fn name(look: Look, style: &TransitionStyle) -> String {
    let direction = style.direction();
    let way = |right: &str, left: &str, down: &str, up: &str| match direction {
        "left" => left.to_string(),
        "down" => down.to_string(),
        "up" => up.to_string(),
        _ => right.to_string(),
    };
    let first = splice_model::transition::directions(style.motion()).first() == Some(&direction);
    match (look, style.motion.as_deref()) {
        (Look::Wipe, Some("push")) => way("Push to the right", "Push to the left", "Push downwards", "Push upwards"),
        (Look::Wipe, Some("slide")) => {
            way("Slide to the right", "Slide to the left", "Slide downwards", "Slide upwards")
        }
        (Look::Wipe | Look::Dissolve, Some(m)) => {
            let label = looks().iter().find(|l| l.motion == Some(m)).map_or(look.name(), |l| l.label);
            let how = match (first, direction) {
                (false, "in") => " closing",
                (false, "anticlockwise") => " anticlockwise",
                (false, "light") => ", light first",
                _ => "",
            };
            format!("{label}{how}")
        }
        (Look::Wipe, _) => way(Look::Wipe.name(), "Wipe right to left", "Wipe top to bottom", "Wipe bottom to top"),
        (Look::Dip, _) => match style.color() {
            [0, 0, 0] => Look::Dip.name().into(),
            [255, 255, 255] => "Dip to white".into(),
            [r, g, b] => format!("Dip to colour #{r:02x}{g:02x}{b:02x}"),
        },
        _ => look.name().into(),
    }
}

/// What the selected one does, for the inspector.
pub(crate) fn explained(s: &Shown) -> Option<&'static str> {
    match s.look {
        Look::Wipe => Some(told(&Transition::Wipe, s.style.motion.as_deref())),
        Look::Dissolve if s.style.motion.is_some() => Some(told(&Transition::Dissolve, s.style.motion.as_deref())),
        _ => None,
    }
}

/// A wipe that goes by a picture needs one that is there.
pub(crate) fn has_picture(p: &Project, kind: &Transition, style: &TransitionStyle) -> Result<(), String> {
    if *kind != Transition::Wipe || style.motion() != "luma" {
        return Ok(());
    }
    let id = style.picture.as_deref().ok_or("This wipe goes by a picture: name one in the bins.")?;
    match p.media_by_id(id) {
        Some(m) if m.kind == MediaKind::Video && m.nested_project.is_none() => Ok(()),
        Some(m) => Err(format!("A wipe goes by a picture or a video, not by {}.", m.name)),
        None => Err("The picture for this wipe is not in the bins.".into()),
    }
}

/// What a box on the timeline has drawn in it for a kind of its own; false for the plain ones.
pub(crate) fn mark(p: &Painter, i: Rect, motion: Option<&str>, line: Stroke, dark: Color32) -> bool {
    let (c, r) = (i.center(), i.height() / 2.0);
    let half = Rect::from_min_max(pos2(c.x, i.min.y), i.max);
    match motion {
        Some("iris") => drop(p.circle(c, r * 0.8, dark, line)),
        Some("box") => {
            let b = Rect::from_center_size(c, vec2(r * 2.4, r * 1.35));
            p.rect(b, 0.0, dark, line, egui::StrokeKind::Middle);
        }
        Some("clock") => {
            p.circle(c, r * 0.8, dark, line);
            p.line_segment([c, c - vec2(0.0, r * 0.8)], line);
            p.line_segment([c, c + vec2(r * 0.55, r * 0.3)], line);
        }
        Some("luma") => {
            for n in 0..4 {
                let x = i.min.x + i.width() * n as f32 / 4.0;
                let shade = dark.gamma_multiply(1.6 * (n + 1) as f32 / 4.0);
                p.rect_filled(Rect::from_min_size(pos2(x, i.min.y), vec2(i.width() / 4.0, i.height())), 0.0, shade);
            }
        }
        Some("film") => {
            p.rect_filled(i, 0.0, dark.gamma_multiply(0.6));
            for n in 0..40 {
                let x = i.min.x + 3.0 + 7.0 * n as f32;
                for y in [i.min.y + 2.0, i.max.y - 3.0] {
                    p.rect_filled(Rect::from_center_size(pos2(x, y), vec2(3.0, 2.0)), 0.0, line.color);
                }
            }
        }
        Some("blur") => {
            for n in [1.0, 0.7, 0.4] {
                p.circle_filled(c, r * n, dark);
            }
        }
        Some("zoom") => {
            for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                p.line_segment([c + vec2(x * r * 0.5, y * r * 0.25), c + vec2(x * r * 2.0, y * r)], line);
            }
        }
        Some("whip") => {
            p.rect_filled(half, 0.0, dark);
            for n in 1..4 {
                let y = i.min.y + i.height() * n as f32 / 4.0;
                p.line_segment([pos2(c.x - r * 2.0, y), pos2(c.x + r * 2.0, y)], line);
            }
        }
        Some("leak") => {
            let warm = Color32::from_rgba_unmultiplied(0xff, 0x9a, 0x4e, 110);
            for n in [1.8, 1.2, 0.6] {
                p.circle_filled(c, r * n, warm.gamma_multiply(0.6));
            }
        }
        _ => return false,
    }
    true
}

/// Refuses a look the file would not take.
pub(crate) fn allowed(style: &TransitionStyle) -> Result<(), String> {
    transition::validate(&serde_json::to_value(style).unwrap_or_default())
}

/// The look `now` as another kind of transition: what that has too stays as it is set.
fn into(now: &TransitionStyle, l: &Entry, pictures: &[(MediaId, String)]) -> TransitionStyle {
    let ways = transition::directions(l.motion.unwrap_or(transition::MOTIONS[0]));
    let direction = now.direction.clone().filter(|d| ways.contains(&d.as_str()));
    let kept = TransitionStyle {
        softness: now.softness,
        border: now.border,
        amount: now.amount,
        ease: now.ease.clone(),
        color: now.color.clone().filter(|_| now.border.is_some()),
        direction,
        ..l.style()
    };
    let picture = (l.motion == Some("luma")).then(|| pictures.first().map(|p| p.0.clone())).flatten();
    TransitionStyle { picture, ..kept }.tidy(&l.kind).unwrap_or_default()
}

/// The types in the inspector: a label, whether it is this one, and what choosing it makes of the
/// look there is (`None`: it needs a picture first).
fn types(s: &Shown, pictures: &[(MediaId, String)]) -> Vec<(&'static str, bool, Option<TransitionEdit>)> {
    let mut out: Vec<_> = looks()
        .iter()
        .map(|l| {
            let bare = l.motion.is_none();
            let is = s.is(&l.kind, &l.style())
                || (bare && l.kind == Transition::Wipe && s.look == Look::Wipe && s.style.motion.is_none());
            let style = if l.kind == Transition::Fade { l.style() } else { into(&s.style, l, pictures) };
            let edit = if style == TransitionStyle::default() {
                TransitionEdit::Kind(l.kind.clone())
            } else {
                TransitionEdit::Style(l.kind.clone(), style)
            };
            (l.label, is, (l.motion != Some("luma") || !pictures.is_empty()).then_some(edit))
        })
        .collect();
    let own = s.look == Look::Dip && !out.iter().any(|t| t.1);
    let at = out.iter().position(|t| t.0 == "Dip to white").map_or(out.len(), |i| i + 1);
    let red = TransitionEdit::Style(Transition::Fade, dip("#c03030"));
    out.insert(at, ("Dip to a colour", own, Some(red)));
    out
}

/// A list of the inspector's: the one chosen, if another than now.
fn list<K: PartialEq + Copy>(ui: &mut Ui, id: &str, label: &str, now: K, of: &[(K, &str)]) -> Option<K> {
    let l = ui.label(label);
    let mut chosen = None;
    let text = of.iter().find(|d| d.0 == now).map_or("", |d| d.1);
    egui::ComboBox::from_id_salt(id)
        .selected_text(text)
        .show_ui(ui, |ui| {
            for (key, label) in of {
                if ui.selectable_label(now == *key, *label).clicked() && now != *key {
                    chosen = Some(*key);
                }
            }
        })
        .response
        .labelled_by(l.id);
    ui.end_row();
    chosen
}

/// The inspector's rows (in its grid): the type, and what it has to set.
pub(crate) fn rows(ui: &mut Ui, s: &Shown, p: &Project) -> Vec<TransitionEdit> {
    let mut edits = Vec::new();
    let pictures = pictures(p);
    let types = types(s, &pictures);
    let l = ui.label("Type");
    let text = types.iter().find(|t| t.1).map_or(s.look.name(), |t| t.0);
    egui::ComboBox::from_id_salt("transition-type")
        .selected_text(text)
        .height(420.0)
        .show_ui(ui, |ui| {
            for (label, current, edit) in types {
                let r = ui.add_enabled(edit.is_some(), egui::Button::selectable(current, label));
                let r = r.on_disabled_hover_text("Import a picture for it first");
                if let Some(edit) = edit.filter(|_| r.clicked() && !current) {
                    edits.push(edit);
                    ui.close();
                }
            }
        })
        .response
        .labelled_by(l.id);
    ui.end_row();
    let kind = match s.look {
        Look::Wipe => Transition::Wipe,
        Look::Dip => Transition::Fade,
        _ => Transition::Dissolve,
    };
    let own = s.style.motion.as_deref();
    let motion = s.style.motion();
    let named = kind == Transition::Wipe || (kind == Transition::Dissolve && own.is_some());
    let mut set = |style: TransitionStyle| edits.push(TransitionEdit::Style(kind.clone(), style));
    if motion == "luma" && named {
        let now = s.style.picture.clone();
        let none = [(None, "None: choose one")];
        let of: Vec<_> = pictures.iter().map(|(id, name)| (Some(id), name.as_str())).collect();
        let gone = !pictures.iter().any(|p| Some(&p.0) == now.as_ref());
        let of: Vec<_> = if gone { none.into_iter().chain(of).collect() } else { of };
        let now = now.as_ref().filter(|_| !gone);
        if let Some(Some(id)) = list(ui, "transition-picture", "Picture", now, &of) {
            set(TransitionStyle { picture: Some(id.clone()), ..s.style.clone() });
        }
    }
    let ways = if named { transition::directions(motion) } else { &[] };
    if !ways.is_empty() {
        let of: Vec<_> = DIRECTIONS.into_iter().filter(|d| ways.contains(&d.0)).collect();
        if let Some(d) = list(ui, "transition-direction", "Direction", s.style.direction(), &of) {
            set(TransitionStyle { direction: Some(d.into()), ..s.style.clone() });
        }
    }
    let number = |ui: &mut Ui, label: &str, now: f64, most: f64, tip: &str| {
        let l = ui.label(label);
        let f = crate::sound_fx::field(ui, ui.scope_id().with(("transition", label)), now, |v| {
            v.range(0.0..=most).suffix(" %").max_decimals(1).speed(0.25)
        });
        f.response.on_hover_text(tip).labelled_by(l.id);
        ui.end_row();
        f.set
    };
    if kind == Transition::Wipe && transition::has_edge(motion) {
        let tip = match motion {
            "clock" | "luma" => "How soft the edge is, in parts of its whole way. 0: a hard edge.",
            _ => "The edge's width, in parts of the frame's height. 0: a hard edge.",
        };
        if let Some(n) = number(ui, "Soft edge", s.style.softness.unwrap_or(0.0), transition::MAX_SOFTNESS, tip) {
            set(TransitionStyle { softness: Some(n), ..s.style.clone() });
        }
        let tip = "A line along the edge, in parts of the frame's height. 0: none.";
        if let Some(n) = number(ui, "Border", s.style.border.unwrap_or(0.0), transition::MAX_BORDER, tip) {
            set(TransitionStyle { border: Some(n), ..s.style.clone() });
        }
    }
    let strength = match own {
        Some("blur") => Some(("Blur", "How far out of focus it goes")),
        Some("zoom") => Some(("Enlarged", "How far in it flies")),
        Some("whip") => Some(("Smear", "How long the shutter is open: 0 is sharp, 50 a film camera's")),
        Some("leak") => Some(("Light", "How bright the light is")),
        _ => None,
    };
    if let Some((label, tip)) = strength.filter(|_| kind == Transition::Dissolve)
        && let Some(n) = number(ui, label, s.style.amount(), 100.0, tip)
    {
        set(TransitionStyle { amount: Some(n), ..s.style.clone() });
    }
    let coloured = s.look == Look::Dip || s.style.border.is_some() || own == Some("leak");
    if coloured {
        let l = ui.label(if s.style.border.is_some() { "Border's colour" } else { "Colour" });
        if let Some([r, g, b]) = colour_field(ui, "transition-colour", s.style.color(), l.id) {
            set(TransitionStyle { color: Some(format!("#{r:02x}{g:02x}{b:02x}")), ..s.style.clone() });
        }
        ui.end_row();
    }
    if kind != Transition::Fade && own != Some("whip") {
        let now = s.style.ease.as_deref();
        if let Some(e) = list(ui, "transition-ease", "Speed", now, &EASES) {
            set(TransitionStyle { ease: e.map(String::from), ..s.style.clone() });
        }
    }
    edits
}

/// A colour with its picker: the new one once the picker or its field is let go of.
pub(crate) fn colour_field(ui: &mut Ui, id: &str, now: [u8; 3], label: egui::Id) -> Option<[u8; 3]> {
    let key = ui.scope_id().with(id);
    let mut c = ui.data(|d| d.get_temp::<[u8; 3]>(key)).unwrap_or(now);
    let r = ui.color_edit_button_srgb(&mut c).labelled_by(label);
    if r.changed() {
        ui.data_mut(|d| d.insert_temp(key, c));
    }
    // One edit for one visit, not one for every shade the pointer passes.
    let done = !ui.input(|i| i.pointer.any_down()) && !r.changed();
    let held = ui.data(|d| d.get_temp::<[u8; 3]>(key));
    if let (true, Some(c)) = (done, held) {
        ui.data_mut(|d| d.remove::<[u8; 3]>(key));
        return (c != now).then_some(c);
    }
    None
}
