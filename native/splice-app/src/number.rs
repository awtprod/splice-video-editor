//! Numbers that are changed by hand only. egui's sliders round and clamp the value they are given
//! and call that a change, and so does one of its number fields that is entered and left again: a
//! project's 0.30000001 would become 0.3 by being looked at. A slider or a field set up with
//! [`ByHand::by_hand`] shows such a value and leaves it alone.
//!
//! What is typed may have a comma for the point (`1,5`), and the unit given to
//! [`ByHand::by_hand`] with it (`3200K`). It is taken once, when the field is left: taken with
//! every key, `150` would be three steps to undo (1, 15 and 150). Escape takes it back.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use egui::{Id, Key, Ui};

/// What a field shows, for what is typed into it.
#[derive(Default)]
pub struct Typed {
    shown: RefCell<String>,
    /// It has no decimals: `12,800` is twelve thousand eight hundred.
    whole: Cell<bool>,
    nonsense: RefCell<Option<String>>,
}

impl Typed {
    /// What was typed and is no number.
    pub fn nonsense(&self) -> Option<String> {
        self.nonsense.borrow_mut().take()
    }

    /// The value a text means (`None`: the one that is there stays).
    fn read(&self, text: &str, unit: &str) -> Option<f64> {
        if text == *self.shown.borrow() {
            return None;
        }
        let v = number(text, unit, self.whole.get());
        if v.is_none() && !text.trim().is_empty() {
            *self.nonsense.borrow_mut() = Some(text.trim().chars().take(40).collect());
        }
        v
    }
}

/// `text` as a number, its unit left out.
pub(crate) fn number(text: &str, unit: &str, whole: bool) -> Option<f64> {
    let plain = |t: &str| -> String {
        t.chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .map(|c| if c == '−' { '-' } else { c })
            .collect()
    };
    let (t, unit) = (plain(text), plain(unit));
    let t = t.strip_suffix(&unit).unwrap_or(&t);
    let groups = |sep: char| {
        let mut g = t.trim_start_matches(['-', '+']).split(sep);
        let first = g.next().unwrap_or("");
        let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        let mut rest = g.peekable();
        rest.peek().is_some()
            && matches!(first.len(), 1..=3)
            && !first.starts_with('0')
            && digits(first)
            && rest.all(|s| s.len() == 3 && digits(s))
    };
    let t = match (t.matches(',').count(), t.contains('.')) {
        _ if whole && (groups(',') || groups('.')) => t.replace([',', '.'], ""),
        (1, false) => t.replace(',', "."),
        _ => t.to_owned(),
    };
    t.parse().ok().filter(|v: &f64| v.is_finite())
}

fn escaped() -> Id {
    Id::unique("number-escaped")
}

/// At the end of a frame: whether Escape was pressed in it. egui takes what is in a field once more
/// in the frame after the one that left it, and by then it has forgotten why.
pub(crate) fn note_escape(ctx: &egui::Context) {
    let on = ctx.input(|i| i.key_pressed(Key::Escape));
    ctx.data_mut(|d| d.insert_temp(escaped(), on));
}

/// Whether a field that was left was left with Escape.
pub(crate) fn left_with_escape(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp(escaped())).unwrap_or(false) || ctx.input(|i| i.key_pressed(Key::Escape))
}

/// A slider or a number field that is changed by hand only (see the module's text).
pub trait ByHand: Sized {
    /// `unit`: what stands after the number.
    fn by_hand(self, ui: &Ui, unit: &'static str) -> Self {
        self.telling(ui, unit, &Rc::default())
    }

    /// [`ByHand::by_hand`], and what was typed goes to `typed` where it is no number.
    fn telling(self, ui: &Ui, unit: &'static str, typed: &Rc<Typed>) -> Self;
}

/// [`ByHand::by_hand`] for a field that writes its number in its own way (decibels, `L30`): `read`
/// is asked only for a text that is not the one it shows. Whoever stores its value asks
/// [`left_with_escape`] first.
pub(crate) fn shown_as<'a>(
    field: egui::DragValue<'a>,
    show: impl Fn(f64) -> String + 'a,
    read: impl Fn(&str) -> Option<f64> + 'a,
) -> egui::DragValue<'a> {
    let shows = Rc::new(RefCell::new(String::new()));
    let shown = shows.clone();
    field
        .clamp_existing_to_range(false)
        .update_while_editing(false)
        .custom_formatter(move |v, _| {
            let text = show(v);
            shows.borrow_mut().clone_from(&text);
            text
        })
        .custom_parser(move |text| if text == *shown.borrow() { None } else { read(text) })
}

/// A number of decibels with its sign, as a field shows it.
pub(crate) fn decibels(field: egui::DragValue<'_>) -> egui::DragValue<'_> {
    shown_as(field, |v| format!("{v:+.1}"), |t| number(t, " dB", false)).suffix(" dB")
}

/// The same down to `silent`, which is shown as silence.
pub(crate) fn level_or_silent(field: egui::DragValue<'_>, silent: f64) -> egui::DragValue<'_> {
    let show = move |v: f64| if v <= silent { "silent".into() } else { format!("{v:+.1} dB") };
    let read = move |t: &str| match t.trim().to_lowercase().as_str() {
        "silent" | "-inf" | "off" => Some(silent),
        _ => number(t, " dB", false),
    };
    shown_as(field, show, read)
}

macro_rules! by_hand {
    ($widget:ident, $keep:ident, $how:expr) => {
        impl ByHand for egui::$widget<'_> {
            fn telling(self, ui: &Ui, unit: &'static str, typed: &Rc<Typed>) -> Self {
                let (format, left) = (ui.style().number_formatter.clone(), left_with_escape(ui.ctx()));
                let (shows, reads) = (typed.clone(), typed.clone());
                let me = self.$keep($how).update_while_editing(false);
                let me = if unit.is_empty() { me } else { me.suffix(unit) };
                me.custom_formatter(move |v, decimals| {
                    shows.whole.set(*decimals.end() == 0);
                    let text = format.format(v, decimals);
                    shows.shown.borrow_mut().clone_from(&text);
                    text
                })
                .custom_parser(move |text| if left { None } else { reads.read(text, unit) })
            }
        }
    };
}
by_hand!(Slider, clamping, egui::SliderClamping::Edits);
by_hand!(DragValue, clamp_existing_to_range, false);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_typed_is_read_with_its_unit_and_a_comma() {
        for (text, unit, whole, is) in [
            ("1,5", " EV", false, Some(1.5)),
            ("-0,25 ev", " EV", false, Some(-0.25)),
            ("−1", "", false, Some(-1.0)),
            ("3200K", " K", true, Some(3200.0)),
            ("3200 k", " K", true, Some(3200.0)),
            ("12,800", "", true, Some(12_800.0)),
            ("102.400", "", true, Some(102_400.0)),
            ("0,500", "", true, Some(0.5)),
            ("1,234", "", false, Some(1.234)),
            ("50%", " %", false, Some(50.0)),
            ("1e3", "", false, Some(1000.0)),
            ("nan", "", false, None),
            ("inf", "", false, None),
            ("1,2,3", "", false, None),
            ("3200 EV", " K", true, None),
            ("K", " K", true, None),
            ("", "", false, None),
        ] {
            assert_eq!(number(text, unit, whole), is, "{text:?}");
        }
    }

    /// Every kind of value a file may hold, seen, clicked, entered and left: it is what it was.
    #[test]
    fn a_value_that_is_looked_at_stays_what_it_is() {
        use egui::{Event, Modifiers, PointerButton, pos2};
        for value in [0.300_000_011_920_928_96, -0.699_999_988_079_071, 1.0 / 3.0, 12.0, -7.25] {
            for field in [false, true] {
                let ctx = egui::Context::default();
                let (mut v, mut rect) = (value, egui::Rect::NOTHING);
                let mut frame = |events: Vec<Event>| {
                    let raw = egui::RawInput { events, ..Default::default() };
                    let mut changed = false;
                    let mut out = ctx.run_ui(raw, |ui| {
                        let r = if field {
                            let w = egui::DragValue::new(&mut v).range(-4.0..=4.0).max_decimals(2);
                            ui.add(w.by_hand(ui, " EV"))
                        } else {
                            let w = egui::Slider::new(&mut v, -4.0..=4.0).max_decimals(2);
                            ui.add(w.by_hand(ui, " EV"))
                        };
                        (changed, rect) = (r.changed(), r.rect);
                        note_escape(ui.ctx());
                    });
                    out.textures_delta.clear();
                    (changed, v, rect)
                };
                let (_, _, rect) = (frame(vec![]), frame(vec![]), frame(vec![]).2);
                let at = pos2(rect.right() - 12.0, rect.center().y);
                let button = |pressed| Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                };
                let key = |key, pressed| Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                };
                for leave in [Key::Enter, Key::Tab, Key::Escape] {
                    let typed = if leave == Key::Escape { vec![Event::Text("2".into())] } else { vec![] };
                    for events in [
                        vec![Event::PointerMoved(at)],
                        vec![button(true)],
                        vec![button(false)],
                        vec![],
                        typed,
                        vec![],
                        vec![key(leave, true)],
                        vec![key(leave, false)],
                        vec![],
                        vec![],
                    ] {
                        let now = frame(events);
                        assert_eq!((now.0, now.1), (false, value), "field {field}, left with {leave:?}");
                    }
                }
            }
        }
    }
}
