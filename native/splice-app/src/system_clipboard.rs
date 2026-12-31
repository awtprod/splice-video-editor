//! The system's clipboard, for text, without ever waiting on another program.
//!
//! eframe can open the system clipboard itself (its `clipboard` feature), but it reads it on the
//! interface's thread: a program that has copied something and hangs would freeze the editor,
//! for 28 seconds on X11 and for as long as it hangs on Wayland. So eframe leaves the clipboard
//! keys alone (`clipboard_shortcuts: false`), and this plugin of egui turns them into egui's own
//! copy, cut and paste events, as eframe would, with threads of its own doing the reading and
//! writing. The keyboard waits for an answer, up to [`LIMIT`], so that what is typed after
//! Ctrl+V comes after the pasted text; drawing, playing and the mouse go on, and a click ends
//! the wait. The keys the application pastes clips by wait in the same way. Where there is no
//! system clipboard, the text Splice copied last stands in for it.
//!
//! A text field takes only so much text ([`FIELD_LIMIT`], or its own [`field_limit`]): what
//! would be too long is not pasted at all, and the user is told.
//!
//! Copied clips are on it as a line of text, which other programs paste. A paste that finds that
//! line, or no text, or gets no answer reaches the application as [`Event::Paste`] with no text.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use egui::text::{CCursor, CharIndex};
use egui::{Event, Id, Key, Modifiers, OutputCommand, TextBuffer};
use splice_model::validate::{text_length, text_within};

use crate::keymap::{Action, Keymap};

/// How long a paste waits for the program that holds the clipboard.
pub const LIMIT: Duration = Duration::from_secs(1);
/// How long of it in the frame of the key press; nearly every answer comes within it.
const AT_ONCE: Duration = Duration::from_millis(20);
/// Reads that may be stuck in a program that hangs.
const MOST_STUCK: usize = 8;

/// How many characters a text field holds after a paste. Every frame lays out and draws all of
/// a field's text, so a long one slows the whole interface, and one of some millions is more
/// than the graphics card takes.
pub const FIELD_LIMIT: usize = 10_000;
/// The most any field takes: a credit roll's text, of which only the part in view is drawn.
pub const LONGEST: usize = splice_model::edit::titles::ROLL_TEXT_LIMIT;
/// The same in bytes, at the most.
const MOST_BYTES: usize = LONGEST * 3;

/// Gives text field `id` a limit of its own for pastes.
pub(crate) fn field_limit(ctx: &egui::Context, id: Id, limit: usize) {
    ctx.data_mut(|d| d.insert_temp(id.with("field limit"), limit));
}

/// The text of a field with a [`field_limit`]: what is typed stops there. (`TextEdit`'s own
/// limit counts characters, the project UTF-16 units: [`text_length`].)
pub(crate) struct Limited<'a>(pub &'a mut String, pub usize);

impl TextBuffer for Limited<'_> {
    fn is_mutable(&self) -> bool {
        true
    }

    fn as_str(&self) -> &str {
        self.0
    }

    fn insert_text(&mut self, text: &str, at: CharIndex) -> usize {
        self.0.insert_text(text, at)
    }

    fn delete_char_range(&mut self, range: std::ops::Range<CharIndex>) {
        self.0.delete_char_range(range);
    }

    fn insert_text_at(&mut self, cursor: &mut CCursor, text: &str, _: usize) {
        let room = self.1.saturating_sub(text_length(self.0));
        cursor.index += self.0.insert_text(text_within(text, room), cursor.index);
    }

    fn type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Limited<'static>>()
    }
}

/// What the system clipboard holds.
#[derive(Clone, Debug, PartialEq)]
pub enum Contents {
    Text(String),
    /// More text than any field takes, let go of already.
    TooLong,
    /// No text: a picture, files, nothing at all.
    Nothing,
}

impl From<String> for Contents {
    fn from(text: String) -> Contents {
        if text.is_empty() {
            Contents::Nothing
        } else if text.len() > MOST_BYTES || text_length(&text) > LONGEST {
            Contents::TooLong
        } else {
            Contents::Text(text)
        }
    }
}

/// Where an answer goes; the interface is woken for it. Dropped unanswered: nothing is known.
pub struct Reply {
    to: Sender<Contents>,
    wake: egui::Context,
}

impl Reply {
    pub fn send(self, contents: Contents) {
        let _ = self.to.send(contents);
        self.wake.request_repaint();
    }
}

/// The clipboard of a system. Neither call may wait.
pub trait Backend: Send {
    fn put(&mut self, text: String);
    fn read(&mut self, reply: Reply);
}

/// What a paste waits with.
enum Asked {
    /// The paste key, which becomes egui's paste event.
    Key,
    /// A key the application pastes clips by, passed on with the answer.
    Clips(Event),
    /// A paste chosen from a menu.
    Menu(Action),
}

struct Waiting {
    answer: Receiver<Contents>,
    since: Instant,
    by: Asked,
}

struct State {
    backend: Option<Box<dyn Backend>>,
    /// The text that stands for the copied clips.
    clips: Option<String>,
    waiting: Option<Waiting>,
    /// A paste chosen from a menu, to be asked about.
    wanted: Option<Action>,
    /// Keys pressed while waiting, and what has to wait for the next frame.
    held: VecDeque<Event>,
    /// The key of a paste while it is down.
    down: Option<Key>,
    answers: Vec<(Action, String)>,
    /// The answers to the [`Asked::Clips`] keys among this frame's events.
    read: VecDeque<String>,
    /// The application's keys, while they are its own.
    keymap: Option<Arc<Keymap>>,
    /// What the text field with the focus held after the last frame.
    text: String,
    /// What a paste into a text field has to tell; empty: nothing, it pasted.
    notice: Option<String>,
}

/// The application's hold on the system clipboard.
#[derive(Clone)]
pub struct SystemClipboard(Arc<Mutex<State>>);

/// Its place in egui's input and output.
struct Hook(SystemClipboard);

impl egui::Plugin for Hook {
    fn debug_name(&self) -> &'static str {
        "system clipboard"
    }

    fn input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let typing = ctx.egui_wants_keyboard_input();
        let events = std::mem::take(&mut input.events);
        input.events = self.0.state().step(ctx, events, typing);
    }

    fn output_hook(&mut self, _: &egui::Context, output: &mut egui::FullOutput) {
        let mut state = self.0.state();
        output.platform_output.commands.retain(|c| match c {
            OutputCommand::CopyText(text) => {
                if let Some(b) = &mut state.backend {
                    b.put(text.clone());
                }
                false
            }
            _ => true,
        });
        for e in &output.platform_output.events {
            if let Some(text) = &e.widget_info().current_text_value {
                state.text.clone_from(text);
            }
        }
    }
}

impl SystemClipboard {
    /// Takes over the clipboard keys and `Context::copy_text` of `ctx`.
    pub fn install(ctx: &egui::Context, backend: impl Backend + 'static) -> SystemClipboard {
        let system = SystemClipboard(Arc::new(Mutex::new(State {
            backend: Some(Box::new(backend)),
            clips: None,
            waiting: None,
            wanted: None,
            held: VecDeque::new(),
            down: None,
            answers: Vec::new(),
            read: VecDeque::new(),
            keymap: None,
            text: String::new(),
            notice: None,
        })));
        ctx.add_plugin(Hook(system.clone()));
        system
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Clips were copied; `line` is what the clipboard says of them.
    pub(crate) fn clips_are(&self, line: &str) {
        self.state().clips = Some(line.to_string());
    }

    /// Reads the clipboard for a paste chosen from a menu; [`Self::answers`] has the answer.
    pub(crate) fn ask(&self, action: Action) {
        self.state().wanted = Some(action);
    }

    /// Whether the next frame has something to ask.
    pub(crate) fn asking(&self) -> bool {
        self.state().wanted.is_some()
    }

    /// The keys among which are those that paste clips; `None` while a dialog has the keyboard.
    pub(crate) fn keys_are(&self, keymap: Option<Arc<Keymap>>) {
        self.state().keymap = keymap;
    }

    /// The text that the next of this frame's keys that paste clips found.
    pub(crate) fn read(&self) -> Option<String> {
        self.state().read.pop_front()
    }

    /// The text each paste chosen from a menu found, as [`Event::Paste`] has it.
    pub(crate) fn answers(&self) -> Vec<(Action, String)> {
        std::mem::take(&mut self.state().answers)
    }

    /// What to tell the user of a paste into a text field; empty once one has pasted.
    pub(crate) fn notice(&self) -> Option<String> {
        self.state().notice.take()
    }

    /// Lets go of the clipboard; what Splice copied is handed to the desktop, where it has a
    /// place for it.
    pub(crate) fn close(&self) {
        let backend = self.state().backend.take();
        drop(backend);
    }
}

impl State {
    /// Asks for the clipboard; the answer is taken at once if it comes at once.
    fn begin(&mut self, ctx: &egui::Context, by: Asked, typing: bool, out: &mut Vec<Event>) {
        let (to, answer) = channel();
        if let Some(b) = &mut self.backend {
            b.read(Reply { to, wake: ctx.clone() });
        }
        self.waiting = Some(Waiting { answer, since: Instant::now(), by });
        self.take_answer(ctx, AT_ONCE, typing, out);
    }

    /// Whether `e` is a key the application pastes clips by.
    fn pastes_clips(&self, e: &Event) -> bool {
        let (Event::Key { key, physical_key, pressed: true, modifiers, .. }, Some(k)) = (e, &self.keymap) else {
            return false;
        };
        k.lookup(*key, *physical_key, *modifiers).is_some_and(Action::pastes_clips)
    }

    /// Leaves out of `events` what a paste key held down repeats while a paste of it waits: a frame
    /// takes one, and those of a slow one would go on after the key is let go.
    fn without_repeats(&mut self, events: &mut Vec<Event>, typing: bool) {
        let pastes = |s: &State, e: &Event| clipboard_key(e) == Some(Key::Paste) || !typing && s.pastes_clips(e);
        let mut waits = self.waiting.is_some() || self.held.iter().any(|e| pastes(self, e));
        events.retain(|e| match e {
            Event::Key { key, pressed: true, .. } if pastes(self, e) => {
                // (egui says only after this which presses are repeats.)
                let repeated = self.down.replace(*key) == Some(*key);
                !(std::mem::replace(&mut waits, true) && repeated)
            }
            Event::Key { key, pressed: false, .. } => {
                self.down.take_if(|down| down == key);
                true
            }
            // (A keyboard repeats the key pressed last.)
            Event::Key { pressed: true, .. } | Event::Text(_) => {
                self.down = None;
                true
            }
            _ => true,
        });
    }

    /// This frame's events with the clipboard's answers among them.
    fn step(&mut self, ctx: &egui::Context, mut events: Vec<Event>, typing: bool) -> Vec<Event> {
        self.without_repeats(&mut events, typing);
        let mut out = Vec::with_capacity(events.len());
        self.read.clear();
        self.take_answer(ctx, Duration::ZERO, typing, &mut out);
        if self.waiting.is_none()
            && let Some(a) = self.wanted.take()
        {
            self.begin(ctx, Asked::Menu(a), typing, &mut out);
        }
        let mut todo = std::mem::take(&mut self.held);
        todo.extend(events);
        let mut later = false;
        while let Some(e) = todo.pop_front() {
            let key = clipboard_key(&e);
            // What was typed comes before a paste, which has to know what room it leaves, and
            // before a click, which takes the keyboard to another field.
            let after = typing
                && self.waiting.is_none()
                && (key == Some(Key::Paste) || matches!(e, Event::PointerButton { pressed: true, .. }))
                && out.iter().any(writes);
            // What a click does (a paste from a menu, another field) comes before the next key,
            // and what waits before all that follows it.
            later |= after;
            if after || later && (is_key(&e) || !self.held.is_empty()) {
                self.held.push_back(e);
                ctx.request_repaint();
                continue;
            }
            if self.waiting.is_none() {
                match key {
                    Some(Key::Paste) => self.begin(ctx, Asked::Key, typing, &mut out),
                    Some(Key::Copy) => out.push(Event::Copy),
                    Some(_) => out.push(Event::Cut),
                    None if !typing && self.pastes_clips(&e) => {
                        self.begin(ctx, Asked::Clips(e), typing, &mut out);
                    }
                    None => {
                        later |= matches!(e, Event::PointerButton { .. });
                        out.push(e);
                    }
                }
                continue;
            }
            match e {
                // Pressed again meanwhile: the same paste.
                _ if key == Some(Key::Paste) => {}
                _ if is_key(&e) => self.held.push_back(e),
                // What is clicked must not be pasted on: the paste is over, then the keys that
                // waited for it, then the click.
                Event::PointerButton { pressed: true, .. } => {
                    self.answered(ctx, None, typing, &mut out);
                    todo.push_front(e);
                    while let Some(k) = self.held.pop_back() {
                        todo.push_front(k);
                    }
                }
                _ => out.push(e),
            }
        }
        if let Some(w) = &self.waiting {
            ctx.request_repaint_after(LIMIT.saturating_sub(w.since.elapsed()));
        }
        out
    }

    /// Takes the answer if it comes within `wait`, or gives up when it is overdue.
    fn take_answer(&mut self, ctx: &egui::Context, wait: Duration, typing: bool, out: &mut Vec<Event>) {
        let Some(w) = &self.waiting else { return };
        match w.answer.recv_timeout(wait) {
            Ok(contents) => self.answered(ctx, Some(contents), typing, out),
            Err(RecvTimeoutError::Timeout) if w.since.elapsed() < LIMIT => {}
            Err(_) => self.answered(ctx, None, typing, out),
        }
    }

    /// `None`: no answer came.
    fn answered(&mut self, ctx: &egui::Context, contents: Option<Contents>, typing: bool, out: &mut Vec<Event>) {
        let Some(w) = self.waiting.take() else { return };
        let ours = matches!(&contents, Some(Contents::Text(t)) if self.clips.as_ref() == Some(t));
        let mut text = match &contents {
            Some(Contents::Text(t)) if !ours => t.replace("\r\n", "\n"),
            _ => String::new(),
        };
        if typing && matches!(w.by, Asked::Key) {
            let (limit, room) = self.room(ctx);
            self.notice = match contents {
                _ if ours => Some("The clipboard holds clips: paste them on the timeline.".into()),
                None => Some(
                    "The program that holds the clipboard has not handed over its text. Nothing was pasted; try again."
                        .into(),
                ),
                Some(Contents::Nothing) => Some("No text could be read from the clipboard. Nothing was pasted.".into()),
                Some(Contents::Text(_)) if text_length(&text) <= room => Some(String::new()),
                Some(_) => Some(format!(
                    "The text is too long: this field holds up to {} characters{}. Nothing was pasted.",
                    thousands(limit),
                    if text.chars().any(|c| c.len_utf16() > 1) { " (most emoji count as two)" } else { "" }
                )),
            };
            if self.notice.as_ref().is_some_and(|n| !n.is_empty()) {
                text.clear();
            }
        }
        match w.by {
            Asked::Key => out.push(Event::Paste(text)),
            Asked::Clips(key) => {
                self.read.push_back(text);
                out.push(key);
            }
            Asked::Menu(a) => self.answers.push((a, text)),
        }
    }

    /// How long a text the field with the focus holds at the most, and how much more it takes
    /// now, in place of what is selected in it.
    fn room(&self, ctx: &egui::Context) -> (usize, usize) {
        let Some(id) = ctx.memory(|m| m.focused()) else { return (FIELD_LIMIT, FIELD_LIMIT) };
        let limit = ctx.data(|d| d.get_temp(id.with("field limit"))).unwrap_or(FIELD_LIMIT);
        let selected = egui::text_edit::TextEditState::load(ctx, id)
            .and_then(|s| s.cursor.char_range())
            .map_or(0, |r| text_length(self.text.char_range(r.as_sorted_char_range())));
        (limit, limit.saturating_sub(text_length(&self.text).saturating_sub(selected)))
    }
}

/// Whether `e` is of the keyboard.
fn is_key(e: &Event) -> bool {
    matches!(e, Event::Key { .. } | Event::Text(_) | Event::Ime(_))
}

/// Whether `e` may change the text of a field, or what is selected in it.
fn writes(e: &Event) -> bool {
    matches!(e, Event::Key { pressed: true, .. } | Event::Text(_) | Event::Ime(_) | Event::Paste(_) | Event::Cut)
}

/// `n` with commas between its thousands.
fn thousands(n: usize) -> String {
    if n < 1000 { n.to_string() } else { format!("{},{:03}", thousands(n / 1000), n % 1000) }
}

/// Which clipboard key `e` presses, as egui-winit has them.
fn clipboard_key(e: &Event) -> Option<Key> {
    let Event::Key { key, pressed: true, modifiers: m, .. } = e else { return None };
    let windows = cfg!(target_os = "windows");
    match key {
        Key::Cut | Key::Copy | Key::Paste => Some(*key),
        Key::X if m.command_only() => Some(Key::Cut),
        Key::C if m.command_only() => Some(Key::Copy),
        Key::V if m.command_only() => Some(Key::Paste),
        Key::Delete if windows && m.contains(Modifiers::SHIFT) => Some(Key::Cut),
        Key::Insert if windows && m.contains(Modifiers::CTRL) => Some(Key::Copy),
        Key::Insert if windows && m.contains(Modifiers::SHIFT) => Some(Key::Paste),
        _ => None,
    }
}

enum Job {
    Put(String),
    Read(Reply),
}

/// The system's clipboard as one thread writes it and others, one for each read, read it.
pub struct Threads {
    jobs: Option<Sender<Job>>,
    ended: Receiver<()>,
}

impl Threads {
    /// `wayland`: the window's `wl_display`, which is the only way to the clipboard there.
    ///
    /// # Safety
    /// A `wayland` display must stay open until the process ends.
    pub unsafe fn start(wayland: Option<std::ptr::NonNull<std::ffi::c_void>>) -> Threads {
        #[cfg(target_os = "linux")]
        if let Some(display) = wayland {
            // SAFETY: the caller's promise.
            return Threads::run(unsafe { wayland::Board::new(display) });
        }
        let _ = wayland;
        Threads::run(Desktop::default())
    }

    fn run(mut board: impl Board + 'static) -> Threads {
        let (jobs, todo) = channel();
        let (end, ended) = channel();
        let work = move || {
            let stuck = Arc::new(AtomicUsize::new(0));
            // The text Splice copied last, where the system would not take it.
            let mut kept: Option<String> = None;
            for job in todo {
                match job {
                    Job::Put(text) => kept = (!board.put(&text)).then_some(text),
                    Job::Read(reply) => match (&kept, board.reader()) {
                        (Some(text), _) => reply.send(text.clone().into()),
                        (None, Some(read)) if stuck.load(Ordering::Acquire) < MOST_STUCK => {
                            stuck.fetch_add(1, Ordering::AcqRel);
                            let stuck = stuck.clone();
                            std::thread::spawn(move || {
                                let contents = read();
                                stuck.fetch_sub(1, Ordering::AcqRel);
                                if let Some(c) = contents {
                                    reply.send(c);
                                }
                            });
                        }
                        // No clipboard, and nothing copied.
                        (None, None) => reply.send(Contents::Nothing),
                        _ => {}
                    },
                }
            }
            drop(board);
            let _ = end.send(());
        };
        if let Err(e) = std::thread::Builder::new().name("clipboard".into()).spawn(work) {
            log::warn!("no clipboard: {e}");
        }
        Threads { jobs: Some(jobs), ended }
    }

    fn send(&self, job: Job) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(job);
        }
    }
}

impl Backend for Threads {
    fn put(&mut self, text: String) {
        self.send(Job::Put(text));
    }

    fn read(&mut self, reply: Reply) {
        self.send(Job::Read(reply));
    }
}

impl Drop for Threads {
    fn drop(&mut self) {
        self.jobs = None;
        // The desktop's clipboard manager may be taking over what was copied (0.1 s at most).
        let _ = self.ended.recv_timeout(Duration::from_millis(500));
    }
}

/// Reads the clipboard, however long that takes; `None`: it could not be read.
type Read = Box<dyn FnOnce() -> Option<Contents> + Send>;

/// One way to a system's clipboard.
trait Board: Send {
    /// Whether the system took it.
    fn put(&mut self, text: &str) -> bool;
    /// `None`: there is no clipboard.
    fn reader(&mut self) -> Option<Read>;
}

/// Windows and X11. Opened at the first use, and again if that failed.
#[derive(Default)]
struct Desktop(Option<arboard::Clipboard>);

impl Desktop {
    fn open(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.0.is_none() {
            self.0 = arboard::Clipboard::new().map_err(|e| log::info!("no system clipboard: {e}")).ok();
        }
        self.0.as_mut()
    }
}

impl Board for Desktop {
    fn put(&mut self, text: &str) -> bool {
        let Some(c) = self.open() else { return false };
        // Another program may have it open on Windows, for a moment.
        for _ in 0..10 {
            match c.set_text(text) {
                Ok(()) => return true,
                Err(arboard::Error::ClipboardOccupied) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => {
                    log::warn!("the system clipboard took no text: {e}");
                    return false;
                }
            }
        }
        log::warn!("another program keeps the system clipboard open");
        false
    }

    fn reader(&mut self) -> Option<Read> {
        self.open()?;
        Some(Box::new(|| {
            // On X11 this shares the one above; on Windows it is only a name for it.
            let mut c = arboard::Clipboard::new().ok()?;
            match c.get_text() {
                Ok(text) => Some(text.into()),
                Err(arboard::Error::ContentNotAvailable) => Some(Contents::Nothing),
                Err(_) => None,
            }
        }))
    }
}

/// All of `from`, let go of as soon as it is too long.
#[cfg(target_os = "linux")]
fn read_text(from: impl std::io::Read) -> std::io::Result<Contents> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    from.take(MOST_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MOST_BYTES {
        return Ok(Contents::TooLong);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned().into())
}

/// The clipboard on Wayland, which is the one of the editor's own connection to the desktop:
/// only a window with the keyboard has it, and some desktops (Weston) serve only one clipboard
/// object of a program. So there is one, with a thread that hears what happens to it; each read
/// has a pipe of its own, so that a program that hangs holds up its own read only.
#[cfg(target_os = "linux")]
mod wayland {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::Write as _;
    use std::os::fd::AsFd as _;
    use std::ptr::NonNull;
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

    use wayland_client::backend::Backend;
    use wayland_client::protocol::wl_data_device::{self, EVT_DATA_OFFER_OPCODE, WlDataDevice};
    use wayland_client::protocol::wl_data_device_manager::{self, WlDataDeviceManager};
    use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
    use wayland_client::protocol::wl_data_source::{self, WlDataSource};
    use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
    use wayland_client::protocol::wl_pointer::{self, WlPointer};
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
    use wayland_client::{Connection, Dispatch, Proxy as _, QueueHandle, WEnum, event_created_child};

    use super::{Contents, LIMIT, Read, read_text};

    /// The names of text, the best first.
    const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

    /// The kinds of what another program offers.
    type Kinds = Mutex<Vec<String>>;

    /// A keyboard and mouse, and the clipboard that goes with them.
    struct Seat {
        name: u32,
        seat: WlSeat,
        keyboard: Option<WlKeyboard>,
        pointer: Option<WlPointer>,
        device: Option<WlDataDevice>,
        focus: bool,
        /// Its last key or click, by which the desktop knows that a copy is the user's.
        serial: u32,
        offer: Option<WlDataOffer>,
        /// Something dragged over the window, which is not for the clipboard.
        dragged: Option<WlDataOffer>,
    }

    #[derive(Default)]
    struct State {
        manager: Option<WlDataDeviceManager>,
        seats: Vec<Seat>,
    }

    #[derive(Default)]
    struct Shared {
        state: Mutex<State>,
        changed: Condvar,
    }

    impl Shared {
        fn state(&self) -> MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// Runs `f` on the seat whose keyboard is in the window, once there is one: at the start
        /// and after a change of windows that takes a moment. `None`: there is none in time.
        fn with_seat<T>(&self, f: impl FnOnce(&State, &Seat) -> T) -> Option<T> {
            let none = |s: &mut State| !s.seats.iter().any(|s| s.focus);
            let state = self.changed.wait_timeout_while(self.state(), LIMIT, none);
            let state = state.unwrap_or_else(PoisonError::into_inner).0;
            state.seats.iter().filter(|s| s.focus).max_by_key(|s| s.serial).map(|seat| f(&state, seat))
        }
    }

    pub struct Board {
        shared: Arc<Shared>,
        connection: Connection,
        queue: QueueHandle<Hears>,
    }

    impl Board {
        /// # Safety
        /// `display` must stay open until the process ends.
        pub unsafe fn new(display: NonNull<c_void>) -> Board {
            // SAFETY: the display is open and stays so.
            let backend = unsafe { Backend::from_foreign_display(display.as_ptr().cast()) };
            let connection = Connection::from_backend(backend);
            let mut events = connection.new_event_queue();
            let queue = events.handle();
            let shared = Arc::new(Shared::default());
            connection.display().get_registry(&queue, ());
            let mut hears = Hears(shared.clone());
            let hear = move || {
                loop {
                    if let Err(e) = events.blocking_dispatch(&mut hears) {
                        log::warn!("the clipboard's connection ended: {e}");
                        return;
                    }
                }
            };
            if let Err(e) = std::thread::Builder::new().name("clipboard events".into()).spawn(hear) {
                log::warn!("no clipboard: {e}");
            }
            Board { shared, connection, queue }
        }
    }

    impl super::Board for Board {
        fn put(&mut self, text: &str) -> bool {
            let put = self.shared.with_seat(|state, seat| {
                let (Some(manager), Some(device)) = (&state.manager, &seat.device) else { return false };
                let source = manager.create_data_source(&self.queue, Arc::from(text));
                TEXT.iter().for_each(|kind| source.offer(kind.to_string()));
                device.set_selection(Some(&source), seat.serial);
                let _ = self.connection.flush();
                true
            });
            if put.is_none() {
                log::warn!("the clipboard took no text: the window has no keyboard");
            }
            put.unwrap_or(true)
        }

        fn reader(&mut self) -> Option<Read> {
            let (shared, connection) = (self.shared.clone(), self.connection.clone());
            Some(Box::new(move || {
                let from = shared.with_seat(|_, seat| {
                    let Some(offer) = &seat.offer else { return Ok(None) };
                    let kinds = offer.data::<Kinds>().expect("made with it");
                    let kinds = kinds.lock().unwrap_or_else(PoisonError::into_inner);
                    let Some(kind) = TEXT.iter().find(|t| kinds.iter().any(|k| k == *t)) else { return Ok(None) };
                    let (from, to) = std::io::pipe()?;
                    offer.receive(kind.to_string(), to.as_fd());
                    let _ = connection.flush();
                    Ok(Some(from))
                })?;
                match from.and_then(|pipe| pipe.map_or(Ok(Contents::Nothing), read_text)) {
                    Ok(contents) => Some(contents),
                    Err(e) => {
                        log::warn!("the clipboard could not be read: {e}");
                        None
                    }
                }
            }))
        }
    }

    /// What the thread that hears the desktop's events does with them.
    struct Hears(Arc<Shared>);

    impl Hears {
        fn seat(&self, name: u32, f: impl FnOnce(&mut Seat)) {
            if let Some(seat) = self.0.state().seats.iter_mut().find(|s| s.name == name) {
                f(seat);
            }
            self.0.changed.notify_all();
        }
    }

    impl Dispatch<WlRegistry, ()> for Hears {
        fn event(
            hears: &mut Hears,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            queue: &QueueHandle<Hears>,
        ) {
            let mut state = hears.0.state();
            match event {
                wl_registry::Event::Global { name, interface, version } if interface == WlSeat::interface().name => {
                    state.seats.push(Seat {
                        name,
                        seat: registry.bind(name, version.min(5), queue, name),
                        keyboard: None,
                        pointer: None,
                        device: None,
                        focus: false,
                        serial: 0,
                        offer: None,
                        dragged: None,
                    });
                }
                wl_registry::Event::Global { name, interface, version }
                    if interface == WlDataDeviceManager::interface().name =>
                {
                    state.manager = Some(registry.bind(name, version.min(3), queue, ()));
                }
                wl_registry::Event::GlobalRemove { name } => state.seats.retain(|s| s.name != name),
                _ => {}
            }
        }
    }

    impl Dispatch<WlSeat, u32> for Hears {
        fn event(
            hears: &mut Hears,
            _: &WlSeat,
            event: wl_seat::Event,
            name: &u32,
            _: &Connection,
            queue: &QueueHandle<Hears>,
        ) {
            let wl_seat::Event::Capabilities { capabilities: WEnum::Value(has) } = event else { return };
            // (Every global has been told of by now.)
            let manager = hears.0.state().manager.clone();
            hears.seat(*name, |s| {
                // Before the keyboard: what is on the clipboard is told just before the focus.
                if s.device.is_none() {
                    s.device = manager.map(|m| m.get_data_device(&s.seat, queue, *name));
                }
                if !has.contains(Capability::Keyboard) {
                    s.focus = false;
                    if let Some(k) = s.keyboard.take().filter(|k| k.version() >= 3) {
                        k.release();
                    }
                } else if s.keyboard.is_none() {
                    s.keyboard = Some(s.seat.get_keyboard(queue, *name));
                }
                if !has.contains(Capability::Pointer) {
                    if let Some(p) = s.pointer.take().filter(|p| p.version() >= 3) {
                        p.release();
                    }
                } else if s.pointer.is_none() {
                    s.pointer = Some(s.seat.get_pointer(queue, *name));
                }
            });
        }
    }

    impl Dispatch<WlKeyboard, u32> for Hears {
        fn event(
            hears: &mut Hears,
            _: &WlKeyboard,
            event: wl_keyboard::Event,
            name: &u32,
            _: &Connection,
            _: &QueueHandle<Hears>,
        ) {
            hears.seat(*name, |s| match event {
                wl_keyboard::Event::Enter { serial, .. } => (s.focus, s.serial) = (true, serial),
                wl_keyboard::Event::Leave { .. } => s.focus = false,
                wl_keyboard::Event::Key { serial, .. } | wl_keyboard::Event::Modifiers { serial, .. } => {
                    s.serial = serial;
                }
                _ => {}
            });
        }
    }

    impl Dispatch<WlPointer, u32> for Hears {
        fn event(
            hears: &mut Hears,
            _: &WlPointer,
            event: wl_pointer::Event,
            name: &u32,
            _: &Connection,
            _: &QueueHandle<Hears>,
        ) {
            if let wl_pointer::Event::Button { serial, .. } = event {
                hears.seat(*name, |s| s.serial = serial);
            }
        }
    }

    impl Dispatch<WlDataDevice, u32> for Hears {
        fn event(
            hears: &mut Hears,
            _: &WlDataDevice,
            event: wl_data_device::Event,
            name: &u32,
            _: &Connection,
            _: &QueueHandle<Hears>,
        ) {
            hears.seat(*name, |s| {
                let gone = match event {
                    wl_data_device::Event::Selection { id } => std::mem::replace(&mut s.offer, id),
                    wl_data_device::Event::Enter { id, .. } => std::mem::replace(&mut s.dragged, id),
                    wl_data_device::Event::Leave | wl_data_device::Event::Drop => s.dragged.take(),
                    _ => None,
                };
                if let Some(offer) = gone {
                    offer.destroy();
                }
            });
        }

        event_created_child!(Hears, WlDataDevice, [EVT_DATA_OFFER_OPCODE => (WlDataOffer, Kinds::default())]);
    }

    impl Dispatch<WlDataOffer, Kinds> for Hears {
        fn event(
            _: &mut Hears,
            _: &WlDataOffer,
            event: wl_data_offer::Event,
            kinds: &Kinds,
            _: &Connection,
            _: &QueueHandle<Hears>,
        ) {
            if let wl_data_offer::Event::Offer { mime_type } = event {
                kinds.lock().unwrap_or_else(PoisonError::into_inner).push(mime_type);
            }
        }
    }

    /// Text copied in Splice, as another program asks for it.
    impl Dispatch<WlDataSource, Arc<str>> for Hears {
        fn event(
            _: &mut Hears,
            source: &WlDataSource,
            event: wl_data_source::Event,
            text: &Arc<str>,
            _: &Connection,
            _: &QueueHandle<Hears>,
        ) {
            match event {
                wl_data_source::Event::Send { fd, .. } => {
                    let text = text.clone();
                    // On a thread of its own: the program may not read it.
                    let _ = std::thread::Builder::new().spawn(move || File::from(fd).write_all(text.as_bytes()));
                }
                wl_data_source::Event::Cancelled => source.destroy(),
                _ => {}
            }
        }
    }

    impl Dispatch<WlDataDeviceManager, ()> for Hears {
        fn event(
            _: &mut Hears,
            _: &WlDataDeviceManager,
            _: wl_data_device_manager::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Hears>,
        ) {
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod wayland_test;

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    pub(super) fn read(threads: &mut Threads, wait: Duration) -> Result<Contents, RecvTimeoutError> {
        let (to, answer) = channel();
        threads.read(Reply { to, wake: egui::Context::default() });
        answer.recv_timeout(wait)
    }

    /// A clipboard whose first `hang` reads never come back.
    #[derive(Default)]
    struct Stub {
        text: Option<String>,
        hang: usize,
        absent: Arc<AtomicBool>,
    }

    impl Stub {
        fn is_absent(&self) -> bool {
            self.absent.load(Ordering::SeqCst)
        }
    }

    impl Board for Stub {
        fn put(&mut self, text: &str) -> bool {
            self.text = Some(text.into());
            !self.is_absent()
        }

        fn reader(&mut self) -> Option<Read> {
            if self.is_absent() {
                return None;
            }
            if self.hang > 0 {
                self.hang -= 1;
                return Some(Box::new(|| {
                    // (Not `park_timeout`, which may come back at any moment.)
                    std::thread::sleep(Duration::from_secs(600));
                    None
                }));
            }
            let text = self.text.clone();
            Some(Box::new(move || Some(text.map_or(Contents::Nothing, Contents::Text))))
        }
    }

    pub(super) const SOON: Duration = Duration::from_secs(20);

    #[test]
    fn a_read_that_hangs_holds_up_no_other_and_no_copy_and_no_exit() {
        let mut t = Threads::run(Stub { hang: 2, ..Default::default() });
        for _ in 0..2 {
            assert_eq!(read(&mut t, Duration::from_millis(30)), Err(RecvTimeoutError::Timeout));
        }
        t.put("copied".into());
        assert_eq!(read(&mut t, SOON), Ok(Contents::Text("copied".into())));
        let from = Instant::now();
        drop(t);
        assert!(from.elapsed() < Duration::from_millis(400), "{:?}", from.elapsed());
    }

    #[test]
    fn without_a_system_clipboard_the_text_copied_last_is_pasted() {
        let absent = Arc::new(AtomicBool::new(true));
        let mut t = Threads::run(Stub { absent: absent.clone(), ..Default::default() });
        assert_eq!(read(&mut t, SOON), Ok(Contents::Nothing));
        t.put("copied".into());
        assert_eq!(read(&mut t, SOON), Ok(Contents::Text("copied".into())));
        // And no longer once the system has taken a text.
        absent.store(false, Ordering::SeqCst);
        t.put("copied later".into());
        assert_eq!(read(&mut t, SOON), Ok(Contents::Text("copied later".into())));
    }

    #[test]
    fn reads_that_came_back_do_not_count_as_stuck_and_only_so_many_may_be() {
        let mut t = Threads::run(Stub { text: Some("copied".into()), ..Default::default() });
        for n in 0..MOST_STUCK * 3 {
            assert_eq!(read(&mut t, SOON), Ok(Contents::Text("copied".into())), "read {n}");
        }
        let mut t = Threads::run(Stub { hang: usize::MAX, ..Default::default() });
        for n in 0..MOST_STUCK {
            assert_eq!(read(&mut t, Duration::from_millis(30)), Err(RecvTimeoutError::Timeout), "read {n}");
        }
        // Refused at once, with no thread of its own.
        assert_eq!(read(&mut t, SOON), Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn closing_waits_until_the_clipboard_is_handed_over() {
        /// Hands over what was copied when it goes, as arboard does on X11.
        struct Manager(Arc<AtomicBool>);
        impl Board for Manager {
            fn put(&mut self, _: &str) -> bool {
                true
            }
            fn reader(&mut self) -> Option<Read> {
                None
            }
        }
        impl Drop for Manager {
            fn drop(&mut self) {
                std::thread::sleep(Duration::from_millis(100));
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let over = Arc::new(AtomicBool::new(false));
        let system = SystemClipboard::install(&egui::Context::default(), Threads::run(Manager(over.clone())));
        system.close();
        assert!(over.load(Ordering::SeqCst));
    }

    /// The real one, where a test may use it: a CI machine's.
    #[cfg(windows)]
    #[test]
    fn text_goes_on_the_windows_clipboard_and_comes_back() {
        // SAFETY: no Wayland display.
        let mut t = unsafe { Threads::start(None) };
        t.put("from Splice, žluť".into());
        assert_eq!(read(&mut t, SOON), Ok(Contents::Text("from Splice, žluť".into())));
    }
}
