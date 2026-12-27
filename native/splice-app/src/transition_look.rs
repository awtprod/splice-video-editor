//! How a transition looks beyond its type: the menu's entries, its name, and its rows in the
//! inspector (direction, soft edge, colour). The settings are
//! [`splice_model::transition::TransitionStyle`].

use egui::Ui;
use splice_model::schema::Transition;
use splice_model::transition::{self, TransitionStyle};

use crate::transitions::{Look, Shown, TransitionEdit};

/// The directions, as the inspector names them.
const DIRECTIONS: [(&str, &str); 4] =
    [("right", "To the right"), ("left", "To the left"), ("down", "Downwards"), ("up", "Upwards")];

fn motion(name: &str) -> TransitionStyle {
    TransitionStyle { motion: Some(name.into()), ..Default::default() }
}

fn dip(color: &str) -> TransitionStyle {
    TransitionStyle { color: Some(color.into()), ..Default::default() }
}

/// What a cut's menu offers: a label, a type and a look.
pub(crate) fn menu() -> [(&'static str, Transition, TransitionStyle); 6] {
    [
        (Look::Dissolve.name(), Transition::Dissolve, TransitionStyle::default()),
        (Look::Wipe.name(), Transition::Wipe, TransitionStyle::default()),
        ("Push", Transition::Wipe, motion("push")),
        ("Slide", Transition::Wipe, motion("slide")),
        (Look::Dip.name(), Transition::Fade, TransitionStyle::default()),
        ("Dip to white", Transition::Fade, dip("#ffffff")),
    ]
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
                Some(m) => self.style.motion() == m,
                None => self.style == *style || (self.style.color() == style.color() && look == Look::Dip),
            }
    }
}

/// A transition's name: "Wipe left to right", "Push upwards", "Dip to white".
pub(crate) fn name(look: Look, style: &TransitionStyle) -> String {
    let way = |right: &str, left: &str, down: &str, up: &str| match style.direction() {
        "left" => left.to_string(),
        "down" => down.to_string(),
        "up" => up.to_string(),
        _ => right.to_string(),
    };
    match (look, style.motion()) {
        (Look::Wipe, "push") => way("Push to the right", "Push to the left", "Push downwards", "Push upwards"),
        (Look::Wipe, "slide") => way("Slide to the right", "Slide to the left", "Slide downwards", "Slide upwards"),
        (Look::Wipe, _) => way(Look::Wipe.name(), "Wipe right to left", "Wipe top to bottom", "Wipe bottom to top"),
        (Look::Dip, _) => match style.color() {
            [0, 0, 0] => Look::Dip.name().into(),
            [255, 255, 255] => "Dip to white".into(),
            [r, g, b] => format!("Dip to colour #{r:02x}{g:02x}{b:02x}"),
        },
        _ => look.name().into(),
    }
}

/// What a wipe, a push and a slide do, for the inspector.
pub(crate) fn explained(s: &Shown) -> Option<&'static str> {
    match (s.look, s.style.motion()) {
        (Look::Wipe, "push") => Some("Both clips move: the incoming one pushes the other out of the frame."),
        (Look::Wipe, "slide") => Some("The incoming clip moves in over the other, which stays where it is."),
        (Look::Wipe, _) => Some("An edge crosses the frame and uncovers the incoming clip. Neither clip moves."),
        _ => None,
    }
}

/// Refuses a look the file would not take.
pub(crate) fn allowed(style: &TransitionStyle) -> Result<(), String> {
    transition::validate(&serde_json::to_value(style).unwrap_or_default())
}

/// The types in the inspector: a label and what choosing it makes of the look there is.
fn types(s: &Shown) -> Vec<(&'static str, bool, TransitionEdit)> {
    let now = &s.style;
    let moving = |m: &str| TransitionStyle {
        motion: Some(m.into()),
        direction: now.direction.clone(),
        softness: now.softness,
        ..Default::default()
    };
    let wipes = |m: &str| s.look == Look::Wipe && now.motion() == m;
    let dips = |c: [u8; 3]| s.look == Look::Dip && now.color() == c;
    let (black, white) = (dips([0; 3]), dips([255; 3]));
    let fade = |c: &str| TransitionEdit::Style(Transition::Fade, dip(c));
    vec![
        ("Cross dissolve", s.look == Look::Dissolve, TransitionEdit::Kind(Transition::Dissolve)),
        ("Wipe", wipes("wipe"), TransitionEdit::Style(Transition::Wipe, moving("wipe"))),
        ("Push", wipes("push"), TransitionEdit::Style(Transition::Wipe, moving("push"))),
        ("Slide", wipes("slide"), TransitionEdit::Style(Transition::Wipe, moving("slide"))),
        ("Dip to black", black, TransitionEdit::Kind(Transition::Fade)),
        ("Dip to white", white, fade("#ffffff")),
        ("Dip to a colour", s.look == Look::Dip && !black && !white, fade("#c03030")),
    ]
}

/// The inspector's rows (in its grid): the type, and what it has to set.
pub(crate) fn rows(ui: &mut Ui, s: &Shown) -> Vec<TransitionEdit> {
    let mut edits = Vec::new();
    let types = types(s);
    let l = ui.label("Type");
    let text = types.iter().find(|t| t.1).map_or(s.look.name(), |t| t.0);
    egui::ComboBox::from_id_salt("transition-type")
        .selected_text(text)
        .show_ui(ui, |ui| {
            for (label, current, edit) in types {
                if ui.selectable_label(current, label).clicked() && !current {
                    edits.push(edit);
                }
            }
        })
        .response
        .labelled_by(l.id);
    ui.end_row();
    let mut set = |kind: Transition, style: TransitionStyle| edits.push(TransitionEdit::Style(kind, style));
    if s.look == Look::Wipe {
        let l = ui.label("Direction");
        let now = s.style.direction();
        let text = DIRECTIONS.iter().find(|d| d.0 == now).map_or(now, |d| d.1);
        egui::ComboBox::from_id_salt("transition-direction")
            .selected_text(text)
            .show_ui(ui, |ui| {
                for (key, label) in DIRECTIONS {
                    if ui.selectable_label(now == key, label).clicked() && now != key {
                        set(Transition::Wipe, TransitionStyle { direction: Some(key.into()), ..s.style.clone() });
                    }
                }
            })
            .response
            .labelled_by(l.id);
        ui.end_row();
    }
    if s.look == Look::Wipe && s.style.motion() == "wipe" {
        let l = ui.label("Soft edge");
        let now = s.style.softness.unwrap_or(0.0);
        let f = crate::sound_fx::field(ui, ui.scope_id().with("transition-softness"), now, |v| {
            v.range(0.0..=transition::MAX_SOFTNESS).suffix(" %").max_decimals(1).speed(0.25)
        });
        f.response.on_hover_text("The edge's width, in parts of the frame's height. 0: a hard edge.").labelled_by(l.id);
        if let Some(n) = f.set {
            set(Transition::Wipe, TransitionStyle { softness: Some(n), ..s.style.clone() });
        }
        ui.end_row();
    }
    if s.look == Look::Dip {
        let l = ui.label("Colour");
        if let Some([r, g, b]) = crate::transition_look::colour_field(ui, "transition-colour", s.style.color(), l.id) {
            set(Transition::Fade, dip(&format!("#{r:02x}{g:02x}{b:02x}")));
        }
        ui.end_row();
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
