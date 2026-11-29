//! User-remappable shortcuts with chords ("ctrl+k ctrl+v") and layout-aware matching.
//!
//! A spike turns its key event into a `KeyInput` with the *logical* key (what the active
//! layout produces: `z` on QWERTY and AZERTY alike, `я` on a Russian layout) and the
//! *physical* key (the US-QWERTY name of the key's position). Bindings match the logical
//! key, so Ctrl+Z is the key labelled Z on every Latin layout. When the logical key is not
//! ASCII (Cyrillic, Greek, ...) the physical key is used, so shortcuts still work without
//! switching layouts. Shift is ignored for symbol keys when the binding does not mention
//! it, because `+` needs Shift on some layouts and not others.

use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Action {
    PlayPause,
    ShuttleBack,
    ShuttleStop,
    ShuttleForward,
    StepBack,
    StepForward,
    PrevEdit,
    NextEdit,
    Undo,
    Redo,
    ZoomIn,
    ZoomOut,
    ZoomToFit,
    AddMarker,
    SelectAll,
    Deselect,
    ToggleSnap,
    DetachViewer,
    ResetLayout,
}

impl Action {
    pub const ALL: [Action; 19] = [
        Action::PlayPause,
        Action::ShuttleBack,
        Action::ShuttleStop,
        Action::ShuttleForward,
        Action::StepBack,
        Action::StepForward,
        Action::PrevEdit,
        Action::NextEdit,
        Action::Undo,
        Action::Redo,
        Action::ZoomIn,
        Action::ZoomOut,
        Action::ZoomToFit,
        Action::AddMarker,
        Action::SelectAll,
        Action::Deselect,
        Action::ToggleSnap,
        Action::DetachViewer,
        Action::ResetLayout,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Action::PlayPause => "play_pause",
            Action::ShuttleBack => "shuttle_back",
            Action::ShuttleStop => "shuttle_stop",
            Action::ShuttleForward => "shuttle_forward",
            Action::StepBack => "step_back",
            Action::StepForward => "step_forward",
            Action::PrevEdit => "prev_edit",
            Action::NextEdit => "next_edit",
            Action::Undo => "undo",
            Action::Redo => "redo",
            Action::ZoomIn => "zoom_in",
            Action::ZoomOut => "zoom_out",
            Action::ZoomToFit => "zoom_to_fit",
            Action::AddMarker => "add_marker",
            Action::SelectAll => "select_all",
            Action::Deselect => "deselect",
            Action::ToggleSnap => "toggle_snap",
            Action::DetachViewer => "detach_viewer",
            Action::ResetLayout => "reset_layout",
        }
    }

    pub fn from_name(s: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.name() == s)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyMods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub super_key: bool,
}

/// One key press with modifiers, e.g. `ctrl+shift+z`. Keys are lower-case names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Stroke {
    pub mods: KeyMods,
    pub key: String,
}

impl Stroke {
    pub fn parse(s: &str) -> Option<Stroke> {
        let mut mods = KeyMods::default();
        let mut key = None;
        // "ctrl++" means Ctrl and the plus key.
        let s = s.trim().to_lowercase();
        if s == "+" {
            return Some(Stroke { mods, key: s });
        }
        let parts: Vec<&str> = if let Some(stripped) = s.strip_suffix("++") {
            stripped.split('+').chain(std::iter::once("+")).collect()
        } else {
            s.split('+').collect()
        };
        for p in parts {
            match p {
                "ctrl" | "control" | "cmd" => mods.ctrl = true,
                "shift" => mods.shift = true,
                "alt" | "option" => mods.alt = true,
                "super" | "win" | "meta" => mods.super_key = true,
                "" => return None,
                k => key = Some(normalize_key(k)),
            }
        }
        key.map(|key| Stroke { mods, key })
    }
}

impl std::fmt::Display for Stroke {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.mods.ctrl {
            f.write_str("ctrl+")?;
        }
        if self.mods.alt {
            f.write_str("alt+")?;
        }
        if self.mods.shift {
            f.write_str("shift+")?;
        }
        if self.mods.super_key {
            f.write_str("super+")?;
        }
        f.write_str(&self.key)
    }
}

pub fn normalize_key(k: &str) -> String {
    match k {
        " " | "spacebar" => "space".into(),
        "arrowleft" => "left".into(),
        "arrowright" => "right".into(),
        "arrowup" => "up".into(),
        "arrowdown" => "down".into(),
        "esc" => "escape".into(),
        "return" => "enter".into(),
        "del" => "delete".into(),
        "plus" => "+".into(),
        "minus" => "-".into(),
        "equals" => "=".into(),
        k => k.to_lowercase(),
    }
}

/// A key event as a toolkit reports it.
#[derive(Clone, Debug, Default)]
pub struct KeyInput {
    pub mods: KeyMods,
    /// The key the layout produced (`Some("z")`, `Some("я")`, `Some("left")`).
    pub logical: Option<String>,
    /// The US-QWERTY name of the physical key, when the toolkit reports it.
    pub physical: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Feed {
    /// A binding completed.
    Action(Action),
    /// The key started or continued a chord; swallow it and wait.
    Pending,
    /// Not a shortcut.
    None,
}

pub struct Keymap {
    bindings: BTreeMap<Vec<Stroke>, Action>,
    pending: Vec<Stroke>,
    pending_since: f64,
    pub chord_timeout_s: f64,
}

impl Default for Keymap {
    fn default() -> Self {
        Keymap::parse(DEFAULT_KEYMAP).expect("default keymap parses")
    }
}

pub const DEFAULT_KEYMAP: &str = "\
# action = keys  (several bindings separated by ',', chords by spaces)
play_pause = space
shuttle_back = j
shuttle_stop = k
shuttle_forward = l
step_back = left
step_forward = right
prev_edit = up
next_edit = down
undo = ctrl+z
redo = ctrl+shift+z, ctrl+y
zoom_in = =, +
zoom_out = -
zoom_to_fit = shift+z
add_marker = m
select_all = ctrl+a
deselect = escape
toggle_snap = s
detach_viewer = ctrl+k ctrl+v
reset_layout = ctrl+k ctrl+r
";

impl Keymap {
    pub fn parse(text: &str) -> Result<Keymap, String> {
        let mut bindings = BTreeMap::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (name, keys) = line
                .split_once(" = ")
                .or_else(|| line.split_once('='))
                .ok_or(format!("line {}: no '='", n + 1))?;
            let action = Action::from_name(name.trim())
                .ok_or(format!("line {}: unknown action {name}", n + 1))?;
            for binding in keys.split(", ") {
                let seq: Option<Vec<Stroke>> =
                    binding.split_whitespace().map(Stroke::parse).collect();
                let seq = seq
                    .filter(|s| !s.is_empty())
                    .ok_or(format!("line {}: bad keys {binding}", n + 1))?;
                bindings.insert(seq, action);
            }
        }
        Ok(Keymap {
            bindings,
            pending: Vec::new(),
            pending_since: 0.0,
            chord_timeout_s: 1.5,
        })
    }

    pub fn to_text(&self) -> String {
        let mut by_action: BTreeMap<Action, Vec<String>> = BTreeMap::new();
        for (seq, a) in &self.bindings {
            by_action.entry(*a).or_default().push(
                seq.iter()
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
        let mut out = String::new();
        for (a, b) in by_action {
            out += &format!("{} = {}\n", a.name(), b.join(", "));
        }
        out
    }

    pub fn bind(&mut self, keys: &str, action: Action) -> Result<(), String> {
        let seq: Option<Vec<Stroke>> = keys.split_whitespace().map(Stroke::parse).collect();
        let seq = seq.ok_or(format!("bad keys {keys}"))?;
        self.bindings.retain(|_, a| *a != action);
        self.bindings.insert(seq, action);
        Ok(())
    }

    pub fn keys_for(&self, action: Action) -> Vec<String> {
        self.bindings
            .iter()
            .filter(|(_, a)| **a == action)
            .map(|(seq, _)| {
                seq.iter()
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }

    pub fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// The strokes this key event could be, best first.
    fn candidates(input: &KeyInput) -> Vec<Stroke> {
        let mut keys = Vec::new();
        if let Some(l) = &input.logical {
            let l = normalize_key(l);
            if l.is_ascii() {
                keys.push(l);
            }
        }
        if let Some(p) = &input.physical {
            let p = normalize_key(p);
            if !keys.contains(&p) {
                keys.push(p);
            }
        }
        let mut out = Vec::new();
        for key in keys {
            let symbol = key.chars().count() == 1 && !key.chars().next().unwrap().is_alphanumeric();
            out.push(Stroke {
                mods: input.mods,
                key: key.clone(),
            });
            if symbol && input.mods.shift {
                out.push(Stroke {
                    mods: KeyMods {
                        shift: false,
                        ..input.mods
                    },
                    key,
                });
            }
        }
        out
    }

    /// Feed one key press. The caller must not call this while a text field has focus.
    pub fn feed(&mut self, input: &KeyInput, now_s: f64) -> Feed {
        if !self.pending.is_empty() && now_s - self.pending_since > self.chord_timeout_s {
            self.pending.clear();
        }
        let modifier_only = matches!(
            input.logical.as_deref().map(normalize_key).as_deref(),
            Some("control" | "shift" | "alt" | "super" | "meta")
        );
        if modifier_only {
            return if self.pending.is_empty() {
                Feed::None
            } else {
                Feed::Pending
            };
        }
        for cand in Self::candidates(input) {
            let mut seq = self.pending.clone();
            seq.push(cand);
            if let Some(a) = self.bindings.get(&seq) {
                self.pending.clear();
                return Feed::Action(*a);
            }
            if self
                .bindings
                .keys()
                .any(|k| k.len() > seq.len() && k.starts_with(&seq))
            {
                self.pending = seq;
                self.pending_since = now_s;
                return Feed::Pending;
            }
        }
        let was_pending = !self.pending.is_empty();
        self.pending.clear();
        if was_pending {
            Feed::Pending
        } else {
            Feed::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(mods: KeyMods, logical: &str, physical: &str) -> KeyInput {
        KeyInput {
            mods,
            logical: Some(logical.into()),
            physical: Some(physical.into()),
        }
    }
    const CTRL: KeyMods = KeyMods {
        ctrl: true,
        shift: false,
        alt: false,
        super_key: false,
    };

    #[test]
    fn plain_and_modified() {
        let mut k = Keymap::default();
        assert_eq!(
            k.feed(&key(KeyMods::default(), " ", "space"), 0.0),
            Feed::Action(Action::PlayPause)
        );
        assert_eq!(
            k.feed(&key(CTRL, "z", "z"), 0.0),
            Feed::Action(Action::Undo)
        );
        let cs = KeyMods {
            shift: true,
            ..CTRL
        };
        assert_eq!(k.feed(&key(cs, "Z", "z"), 0.0), Feed::Action(Action::Redo));
    }

    #[test]
    fn azerty_uses_the_labelled_key_and_cyrillic_falls_back_to_position() {
        let mut k = Keymap::default();
        // AZERTY: the key labelled Z sits where QWERTY has W.
        assert_eq!(
            k.feed(&key(CTRL, "z", "w"), 0.0),
            Feed::Action(Action::Undo)
        );
        // Russian layout: the Z position produces 'я'.
        assert_eq!(
            k.feed(&key(CTRL, "я", "z"), 0.0),
            Feed::Action(Action::Undo)
        );
    }

    #[test]
    fn chords_and_timeout() {
        let mut k = Keymap::default();
        assert_eq!(k.feed(&key(CTRL, "k", "k"), 0.0), Feed::Pending);
        assert_eq!(
            k.feed(&key(CTRL, "v", "v"), 0.5),
            Feed::Action(Action::DetachViewer)
        );
        assert_eq!(k.feed(&key(CTRL, "k", "k"), 1.0), Feed::Pending);
        // Too late: the chord resets and plain Ctrl+V is not bound.
        assert_eq!(k.feed(&key(CTRL, "v", "v"), 3.0), Feed::None);
    }

    #[test]
    fn shifted_symbols_and_remapping_round_trip() {
        let mut k = Keymap::default();
        let shift = KeyMods {
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            k.feed(&key(shift, "+", "="), 0.0),
            Feed::Action(Action::ZoomIn)
        );
        k.bind("ctrl+alt+p", Action::PlayPause).unwrap();
        let text = k.to_text();
        let mut k2 = Keymap::parse(&text).unwrap();
        let ca = KeyMods { alt: true, ..CTRL };
        assert_eq!(
            k2.feed(&key(ca, "p", "p"), 0.0),
            Feed::Action(Action::PlayPause)
        );
        assert_eq!(
            k2.feed(&key(KeyMods::default(), " ", "space"), 0.0),
            Feed::None
        );
    }
}
