//! Keyboard shortcuts: the reference application's keymap (`workspace.js`), remappable.
//!
//! The keymap is a text file of `action = keys` lines (`#` starts a comment); one action can
//! have several bindings separated by `,`. Keys are written as `Ctrl+Shift+Z`, `Alt+Left`,
//! `Space`, `Comma`. A binding matches the key the keyboard layout produces (so Ctrl+Z is the
//! key labelled Z on QWERTY and AZERTY) and falls back to the physical key when the layout
//! produces no Latin key (Russian, Greek). Ctrl means Cmd on macOS.

use std::collections::BTreeMap;

use egui::{Key, Modifiers};

macro_rules! actions {
    ($($variant:ident = $name:literal, $label:literal;)*) => {
        /// Everything a shortcut can do.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Action { $(#[doc = $label] $variant,)* }
        impl Action {
            /// Every action, in keymap order.
            pub const ALL: &'static [Action] = &[$(Action::$variant,)*];
            /// The name used in the keymap file.
            pub fn name(self) -> &'static str { match self { $(Action::$variant => $name,)* } }
            /// What it does, for the keyboard reference.
            pub fn label(self) -> &'static str { match self { $(Action::$variant => $label,)* } }
            /// The action with a keymap name.
            pub fn from_name(name: &str) -> Option<Action> { match name { $($name => Some(Action::$variant),)* _ => None } }
        }
    };
}

actions! {
    PlayPause = "play-pause", "Play / pause";
    ShuttleReverse = "shuttle-reverse", "Play reverse (repeat to speed up)";
    ShuttleStop = "shuttle-stop", "Stop";
    ShuttleForward = "shuttle-forward", "Play forward (repeat to speed up)";
    StepBack = "step-back", "Step one frame back";
    StepForward = "step-forward", "Step one frame forward";
    StepBack5 = "step-back-5", "Step five frames back";
    StepForward5 = "step-forward-5", "Step five frames forward";
    PrevEdit = "previous-edit", "Go to the previous edit point";
    NextEdit = "next-edit", "Go to the next edit point";
    GoStart = "go-start", "Go to the start";
    GoEnd = "go-end", "Go to the end";
    MarkIn = "mark-in", "Mark In";
    MarkOut = "mark-out", "Mark Out";
    GoIn = "go-in", "Go to the In mark";
    GoOut = "go-out", "Go to the Out mark";
    MarkClip = "mark-clip", "Mark In and Out around the selected clip";
    ClearMarks = "clear-marks", "Clear timeline In and Out";
    Lift = "lift", "Lift the In/Out range on unlocked tracks";
    Extract = "extract", "Extract the In/Out range on unlocked tracks";
    Insert = "insert", "Insert from the source monitor";
    Overwrite = "overwrite", "Overwrite from the source monitor";
    Append = "append", "Append the source to the end of the targeted tracks";
    AddEdit = "add-edit", "Add edit to the selected clip at the playhead";
    AddEditAll = "add-edit-all", "Add edit on all unlocked tracks";
    RippleTrimStart = "ripple-trim-start", "Ripple trim the clip start to the playhead";
    RippleTrimEnd = "ripple-trim-end", "Ripple trim the clip end to the playhead";
    Nudge1Back = "nudge-back", "Nudge selected clips one frame earlier";
    Nudge1Forward = "nudge-forward", "Nudge selected clips one frame later";
    Nudge5Back = "nudge-back-5", "Nudge selected clips five frames earlier";
    Nudge5Forward = "nudge-forward-5", "Nudge selected clips five frames later";
    SlipBack = "slip-back", "Slip the selected clip one frame back";
    SlipForward = "slip-forward", "Slip the selected clip one frame forward";
    SlideBack = "slide-back", "Slide the selected clip one frame earlier";
    SlideForward = "slide-forward", "Slide the selected clip one frame later";
    SelectForward = "select-forward", "Select forward on the selected clip's track";
    SelectBackward = "select-backward", "Select backward on the selected clip's track";
    SelectAll = "select-all", "Select all clips";
    Deselect = "deselect", "Deselect";
    Delete = "delete", "Delete the selection (ripple when ripple mode is on)";
    RippleDelete = "ripple-delete", "Ripple delete the selection";
    ToggleEnabled = "toggle-enabled", "Enable or disable the selected clips";
    ToggleLink = "toggle-link", "Link or unlink clips";
    ToggleLinkedSelection = "toggle-linked-selection", "Linked selection on or off";
    ZoomIn = "zoom-in", "Zoom in";
    ZoomOut = "zoom-out", "Zoom out";
    ZoomFit = "zoom-fit", "Zoom to fit the whole timeline";
    AddMarker = "add-marker", "Add a sequence marker";
    AddClipMarker = "add-clip-marker", "Add a clip marker to the selected clip";
    PrevMarker = "previous-marker", "Go to the previous marker";
    NextMarker = "next-marker", "Go to the next marker";
    DefaultTransition = "default-transition", "Add the default transition at the nearest cut";
    Transitions = "transitions", "Choose a transition for the nearest cut, with a preview of each";
    DefaultAudioTransition = "default-audio-transition", "Add the default sound transition at the nearest cut";
    NewTitle = "new-title", "New title at the playhead";
    Nest = "nest", "Nest the selected clips as a sequence";
    MakeSubclip = "make-subclip", "Make a subclip of the source monitor's marks or the selected clip";
    NewAdjustmentClip = "new-adjustment-clip", "New adjustment clip at the playhead (grades every track beneath it)";
    ToggleSnap = "toggle-snap", "Snapping on or off";
    ToggleRipple = "toggle-ripple", "Ripple mode on or off";
    ToolSelect = "tool-select", "Selection tool";
    ToolRazor = "tool-razor", "Razor tool";
    MatchFrame = "match-frame", "Match frame: open the clip's source on this frame";
    Undo = "undo", "Undo";
    Redo = "redo", "Redo";
    NewProject = "new-project", "New project";
    OpenProject = "open-project", "Open project";
    SaveProject = "save-project", "Save project";
    SaveProjectAs = "save-project-as", "Save project as";
    Import = "import", "Import media";
    FocusSource = "focus-source", "Source monitor takes the transport keys";
    FocusProgram = "focus-program", "Program monitor takes the transport keys";
    Cut = "cut", "Cut the selected clips";
    Copy = "copy", "Copy the selected clips";
    Paste = "paste", "Paste the copied clips at the playhead";
    PasteInsert = "paste-insert", "Paste at the playhead, moving later clips along";
    PasteAttributes = "paste-attributes", "Paste the copied clip's look and sound on the selected clips";
    Duplicate = "duplicate", "Duplicate the selected clips right after them";
    FreezeFrame = "freeze-frame", "Freeze the clip from the playhead on";
    InsertFreezeFrame = "insert-freeze-frame", "Insert two seconds of the frame at the playhead";
    ReplaceClip = "replace-clip", "Replace the selected clip with the source monitor's, from its In mark";
    FullScreen = "full-screen", "Show the program picture alone on a screen";
    SequenceSettings = "sequence-settings", "Sequence settings (size, frame rate, timecode)";
    Assistant = "assistant", "Write to the assistant";
}

/// The default keymap: the reference application's bindings, plus the tool keys (V, C).
pub const DEFAULT_KEYMAP: &str = "\
# Splice keymap: action = keys. Several bindings: separate them with commas.
# Modifiers: Ctrl (Cmd on macOS), Shift, Alt. Key names: A-Z, 0-9, Space, Left, Right, Up, Down,
# Home, End, Comma, Period, Semicolon, Quote, OpenBracket, CloseBracket, Equals, Minus,
# Backslash, Delete, Backspace, Escape, Enter, Tab, F1-F12.
play-pause = Space
shuttle-reverse = J
shuttle-stop = K
shuttle-forward = L
step-back = Left
step-forward = Right
step-back-5 = Shift+Left
step-forward-5 = Shift+Right
previous-edit = Up
next-edit = Down
go-start = Home
go-end = End
mark-in = I
mark-out = O
go-in = Shift+I
go-out = Shift+O
mark-clip = X
clear-marks = Ctrl+Shift+X
lift = Semicolon
extract = Quote
insert = Comma
overwrite = Period
append = Shift+Period
add-edit = S, Ctrl+K
add-edit-all = Ctrl+Shift+K
ripple-trim-start = Q
ripple-trim-end = W
nudge-back = Alt+Left
nudge-forward = Alt+Right
nudge-back-5 = Alt+Shift+Left
nudge-forward-5 = Alt+Shift+Right
slip-back = Ctrl+Alt+Left
slip-forward = Ctrl+Alt+Right
slide-back = Alt+Comma
slide-forward = Alt+Period
select-forward = A
select-backward = Shift+A
select-all = Ctrl+A
deselect = Escape
delete = Delete, Backspace
ripple-delete = Shift+Delete, Shift+Backspace
toggle-enabled = Shift+E
toggle-link = Ctrl+L
toggle-linked-selection = Ctrl+Shift+L
zoom-in = Equals
zoom-out = Minus
zoom-fit = Backslash
add-marker = M
add-clip-marker = Alt+M
previous-marker = OpenBracket
next-marker = CloseBracket
default-transition = Ctrl+D
default-audio-transition = Ctrl+Shift+D
new-title = Ctrl+T
transitions = Ctrl+Shift+T
new-adjustment-clip = Ctrl+Alt+A
make-subclip = Ctrl+U
toggle-snap = N
toggle-ripple = R
tool-select = V
tool-razor = C
match-frame = F
undo = Ctrl+Z
redo = Ctrl+Shift+Z, Ctrl+Y
new-project = Ctrl+Alt+N
open-project = Ctrl+O
save-project = Ctrl+S
save-project-as = Ctrl+Shift+S
import = Ctrl+I
focus-source = Shift+1
focus-program = Shift+2
cut = Ctrl+X
copy = Ctrl+C
paste = Ctrl+V
paste-insert = Ctrl+Shift+V
paste-attributes = Ctrl+Alt+V
duplicate = Ctrl+Alt+D
freeze-frame = Shift+K
replace-clip = F11
full-screen = Ctrl+Backtick
assistant = Ctrl+J
";

/// Actions added since keymaps were first saved: a file from before them does not name them.
const ADDED: [Action; 12] = [
    Action::Cut,
    Action::Copy,
    Action::Paste,
    Action::PasteInsert,
    Action::PasteAttributes,
    Action::Duplicate,
    Action::FreezeFrame,
    Action::ReplaceClip,
    Action::FullScreen,
    Action::Assistant,
    Action::MakeSubclip,
    Action::Transitions,
];

/// A saved keymap file with the default keys of the actions it is too old to know, where those
/// keys are free. (An action it names, with or without keys, stays as it says.)
pub fn with_added_actions(mut text: String) -> String {
    let (Ok(saved), default) = (Keymap::parse(&text), Keymap::default()) else { return text };
    let named = |a: Action| {
        text.lines()
            .any(|l| l.split('#').next().and_then(|l| l.split_once('=')).is_some_and(|(n, _)| n.trim() == a.name()))
    };
    let mut lines = String::new();
    for a in ADDED.into_iter().filter(|a| !named(*a)) {
        let free: Vec<String> =
            default.by_action[&a].iter().filter(|c| !saved.bindings.contains_key(c)).map(Chord::text).collect();
        lines.push_str(&format!("{} = {}\n", a.name(), free.join(", ")));
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text + &lines
}

/// Modifier state of a binding. `ctrl` is Ctrl, or Cmd on macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Mods {
    /// From egui's modifiers.
    pub fn of(m: Modifiers) -> Mods {
        Mods { ctrl: m.command || m.ctrl, shift: m.shift, alt: m.alt }
    }
}

/// One key with its modifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Chord {
    pub mods: Mods,
    pub key: Key,
}

impl Chord {
    /// `Ctrl+Shift+Z` and similar.
    pub fn parse(text: &str) -> Result<Chord, String> {
        let mut mods = Mods::default();
        let parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let (last, rest) = parts.split_last().ok_or_else(|| "empty binding".to_string())?;
        for m in rest {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "cmd" | "control" | "command" => mods.ctrl = true,
                "shift" => mods.shift = true,
                "alt" | "option" => mods.alt = true,
                other => return Err(format!("unknown modifier {other:?} in {text:?}")),
            }
        }
        let key = key_from_name(last).ok_or_else(|| format!("unknown key {last:?} in {text:?}"))?;
        Ok(Chord { mods, key })
    }

    /// The text form, as [`Chord::parse`] reads it.
    pub fn text(&self) -> String {
        let mut s = String::new();
        if self.mods.ctrl {
            s.push_str("Ctrl+");
        }
        if self.mods.alt {
            s.push_str("Alt+");
        }
        if self.mods.shift {
            s.push_str("Shift+");
        }
        s.push_str(key_name(self.key));
        s
    }
}

/// egui's key for a keymap key name.
pub fn key_from_name(name: &str) -> Option<Key> {
    let aliases = [
        ("Comma", Key::Comma),
        ("Period", Key::Period),
        ("Semicolon", Key::Semicolon),
        ("Quote", Key::Quote),
        ("OpenBracket", Key::OpenBracket),
        ("CloseBracket", Key::CloseBracket),
        ("Equals", Key::Equals),
        ("Minus", Key::Minus),
        ("Backslash", Key::Backslash),
        ("Left", Key::ArrowLeft),
        ("Right", Key::ArrowRight),
        ("Up", Key::ArrowUp),
        ("Down", Key::ArrowDown),
        ("Esc", Key::Escape),
        ("Del", Key::Delete),
        ("Return", Key::Enter),
    ];
    if let Some((_, k)) = aliases.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
        return Some(*k);
    }
    if name.len() == 1 {
        let c = name.chars().next()?.to_ascii_uppercase();
        return Key::from_name(&c.to_string()).or_else(|| Key::from_name(&format!("Num{c}")));
    }
    Key::from_name(name).or_else(|| {
        let mut chars = name.chars();
        let first = chars.next()?.to_ascii_uppercase();
        Key::from_name(&format!("{first}{}", chars.as_str().to_ascii_lowercase()))
    })
}

/// The keymap name of a key.
pub fn key_name(key: Key) -> &'static str {
    match key {
        Key::ArrowLeft => "Left",
        Key::ArrowRight => "Right",
        Key::ArrowUp => "Up",
        Key::ArrowDown => "Down",
        Key::Num0 => "0",
        Key::Num1 => "1",
        Key::Num2 => "2",
        Key::Num3 => "3",
        Key::Num4 => "4",
        Key::Num5 => "5",
        Key::Num6 => "6",
        Key::Num7 => "7",
        Key::Num8 => "8",
        Key::Num9 => "9",
        k => k.name(),
    }
}

impl Action {
    /// Whether holding its key goes on doing it: stepping and seeking, nudges, slips and slides
    /// by frame, zoom, undo and redo. Everything else (toggles, play and pause, inserts, markers,
    /// delete, split, dialogs, saves) acts once for each press.
    pub fn repeats(self) -> bool {
        matches!(
            self,
            Action::StepBack
                | Action::StepForward
                | Action::StepBack5
                | Action::StepForward5
                | Action::PrevEdit
                | Action::NextEdit
                | Action::PrevMarker
                | Action::NextMarker
                | Action::Nudge1Back
                | Action::Nudge1Forward
                | Action::Nudge5Back
                | Action::Nudge5Forward
                | Action::SlipBack
                | Action::SlipForward
                | Action::SlideBack
                | Action::SlideForward
                | Action::ZoomIn
                | Action::ZoomOut
                | Action::Undo
                | Action::Redo
        )
    }

    /// Whether it pastes the copied clips, and so waits for the clipboard first.
    pub(crate) fn pastes_clips(self) -> bool {
        matches!(self, Action::Paste | Action::PasteInsert | Action::PasteAttributes)
    }
}

/// A parsed keymap.
#[derive(Clone, Debug)]
pub struct Keymap {
    bindings: BTreeMap<Chord, Action>,
    by_action: BTreeMap<Action, Vec<Chord>>,
}

impl Default for Keymap {
    fn default() -> Keymap {
        Keymap::parse(DEFAULT_KEYMAP).expect("the default keymap parses")
    }
}

impl Keymap {
    /// Parses a keymap file. Unknown actions, unknown keys and a key bound twice are errors
    /// naming the line; actions the file leaves out keep no binding.
    pub fn parse(text: &str) -> Result<Keymap, String> {
        let mut bindings = BTreeMap::new();
        let mut by_action: BTreeMap<Action, Vec<Chord>> = BTreeMap::new();
        for (n, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let (name, keys) = line.split_once('=').ok_or_else(|| format!("line {}: expected action = keys", n + 1))?;
            let action = Action::from_name(name.trim())
                .ok_or_else(|| format!("line {}: unknown action {:?}", n + 1, name.trim()))?;
            for k in keys.split(',').map(str::trim).filter(|k| !k.is_empty()) {
                let chord = Chord::parse(k).map_err(|e| format!("line {}: {e}", n + 1))?;
                if let Some(other) = bindings.insert(chord, action)
                    && other != action
                {
                    return Err(format!("line {}: {} is already bound to {}", n + 1, chord.text(), other.name()));
                }
                by_action.entry(action).or_default().push(chord);
            }
        }
        Ok(Keymap { bindings, by_action })
    }

    /// The keymap as text, as [`Keymap::parse`] reads it.
    pub fn to_text(&self) -> String {
        let mut s = String::from("# Splice keymap: action = keys\n");
        for a in Action::ALL {
            let keys = self.by_action.get(a).map(|v| v.iter().map(Chord::text).collect::<Vec<_>>().join(", "));
            s.push_str(&format!("{} = {}\n", a.name(), keys.unwrap_or_default()));
        }
        s
    }

    /// The action for a key press: the logical key first, then the physical key when the
    /// logical one is not a key the keymap can name (a non-Latin layout).
    pub fn lookup(&self, logical: Key, physical: Option<Key>, mods: Modifiers) -> Option<Action> {
        let mods = Mods::of(mods);
        self.bindings
            .get(&Chord { mods, key: logical })
            .or_else(|| physical.and_then(|p| self.bindings.get(&Chord { mods, key: p })))
            .copied()
    }

    /// The bindings of an action, as text (`"S, Ctrl+K"`).
    pub fn keys_of(&self, action: Action) -> String {
        self.by_action
            .get(&action)
            .map(|v| v.iter().map(Chord::text).collect::<Vec<_>>().join(", "))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_keymap_round_trips_and_binds_the_reference_keys() {
        let k = Keymap::default();
        let again = Keymap::parse(&k.to_text()).unwrap();
        assert_eq!(again.bindings, k.bindings);
        let none = Modifiers::NONE;
        assert_eq!(k.lookup(Key::J, None, none), Some(Action::ShuttleReverse));
        assert_eq!(k.lookup(Key::K, None, none), Some(Action::ShuttleStop));
        assert_eq!(k.lookup(Key::L, None, none), Some(Action::ShuttleForward));
        assert_eq!(k.lookup(Key::I, None, none), Some(Action::MarkIn));
        assert_eq!(k.lookup(Key::Comma, None, none), Some(Action::Insert));
        assert_eq!(k.lookup(Key::Period, None, none), Some(Action::Overwrite));
        assert_eq!(k.lookup(Key::Q, None, none), Some(Action::RippleTrimStart));
        assert_eq!(k.lookup(Key::C, None, none), Some(Action::ToolRazor));
        assert_eq!(k.lookup(Key::V, None, none), Some(Action::ToolSelect));
        assert_eq!(k.lookup(Key::A, None, none), Some(Action::SelectForward));
        assert_eq!(k.lookup(Key::Z, None, Modifiers::COMMAND), Some(Action::Undo));
        assert_eq!(k.lookup(Key::Z, None, Modifiers::COMMAND | Modifiers::SHIFT), Some(Action::Redo));
        assert_eq!(k.lookup(Key::ArrowLeft, None, Modifiers::ALT), Some(Action::Nudge1Back));
        assert_eq!(k.lookup(Key::Z, None, none), None);
    }

    #[test]
    fn remapping_and_errors() {
        let k = Keymap::parse("undo = Ctrl+U\nplay-pause = P, Space").unwrap();
        assert_eq!(k.lookup(Key::U, None, Modifiers::COMMAND), Some(Action::Undo));
        assert_eq!(k.lookup(Key::P, None, Modifiers::NONE), Some(Action::PlayPause));
        assert_eq!(k.keys_of(Action::PlayPause), "P, Space");
        assert!(Keymap::parse("nonsense = A").unwrap_err().contains("unknown action"));
        assert!(Keymap::parse("undo = Hyper+A").unwrap_err().contains("unknown modifier"));
        assert!(Keymap::parse("undo = A\nredo = A").unwrap_err().contains("already bound"));
    }

    #[test]
    fn a_keymap_saved_before_an_action_existed_gets_its_keys_where_they_are_free() {
        let old = "undo = Ctrl+Z\nadd-marker = Ctrl+X, M\npaste =".to_string();
        let k = Keymap::parse(&with_added_actions(old)).unwrap();
        assert_eq!(k.keys_of(Action::Copy), "Ctrl+C");
        assert_eq!(k.keys_of(Action::Cut), "", "Ctrl+X is the user's");
        assert_eq!(k.lookup(Key::X, None, Modifiers::COMMAND), Some(Action::AddMarker));
        assert_eq!(k.keys_of(Action::Paste), "", "unbound on purpose");
        assert_eq!(k.keys_of(Action::Redo), "", "left out of the file as before");
        assert_eq!(with_added_actions(DEFAULT_KEYMAP.to_string()), DEFAULT_KEYMAP);
    }

    #[test]
    fn a_non_latin_layout_falls_back_to_the_physical_key() {
        let k = Keymap::default();
        // A layout whose J position produces no key egui can name arrives as some other logical
        // key; the physical key still finds the binding.
        assert_eq!(k.lookup(Key::F35, Some(Key::J), Modifiers::NONE), Some(Action::ShuttleReverse));
    }
}
