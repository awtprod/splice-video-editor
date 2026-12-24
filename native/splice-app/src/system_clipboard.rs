//! The system's clipboard, for text, without ever waiting on another program.
//!
//! eframe can open the system clipboard itself (its `clipboard` feature), but it reads it on the
//! interface's thread: a program that has copied something and hangs would freeze the editor,
//! for 28 seconds on X11 and for as long as it hangs on Wayland. So eframe leaves the clipboard
//! keys alone (`clipboard_shortcuts: false`), and this plugin of egui turns them into egui's own
//! copy, cut and paste events, as eframe would, with threads of its own doing the reading and
//! writing. The keyboard waits for an answer, up to [`LIMIT`], so that what is typed after
//! Ctrl+V comes after the pasted text; drawing, playing and the mouse go on, and a click ends
//! the wait. Where there is no system clipboard, the text Splice copied last stands in for it.
//!
//! Copied clips are on it as a line of text. A paste that finds that line, or nothing, or gets
//! no answer reaches the application as [`Event::Paste`] with no text: nothing is known to have
//! been copied after the clips. Newer text arrives as itself, anything else (a picture, files)
//! as [`Event::PasteImage`].

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use egui::{Event, Key, Modifiers, OutputCommand};

use crate::keymap::Action;

/// How long a paste waits for the program that holds the clipboard.
pub const LIMIT: Duration = Duration::from_secs(1);
/// How long of it in the frame of the key press; nearly every answer comes within it.
const AT_ONCE: Duration = Duration::from_millis(20);
/// Reads that may be stuck in a program that hangs.
const MOST_STUCK: usize = 8;

/// What the system clipboard holds.
#[derive(Clone, Debug, PartialEq)]
pub enum Contents {
    Text(String),
    /// Something that is not text.
    Other,
    Nothing,
}

/// Whether something was copied after the clips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Newer {
    /// Not that anyone can tell.
    #[default]
    No,
    Text,
    Other,
}

impl Newer {
    /// What a paste event says.
    pub fn of(e: &Event) -> Newer {
        match e {
            Event::Paste(text) if !text.is_empty() => Newer::Text,
            Event::PasteImage(_) => Newer::Other,
            _ => Newer::No,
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

struct Waiting {
    answer: Receiver<Contents>,
    since: Instant,
    /// The command that asked; `None`: the paste key.
    action: Option<Action>,
}

struct State {
    backend: Option<Box<dyn Backend>>,
    /// The text that stands for the copied clips.
    clips: Option<String>,
    waiting: Option<Waiting>,
    /// A paste chosen from a menu, to be asked about.
    wanted: Option<Action>,
    /// Keys pressed while waiting.
    held: VecDeque<Event>,
    answers: Vec<(Action, Newer)>,
    notice: Option<&'static str>,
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
            answers: Vec::new(),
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

    pub(crate) fn answers(&self) -> Vec<(Action, Newer)> {
        std::mem::take(&mut self.state().answers)
    }

    /// Something to tell the user.
    pub(crate) fn notice(&self) -> Option<&'static str> {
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
    fn begin(&mut self, ctx: &egui::Context, action: Option<Action>) {
        if self.waiting.is_some() {
            return;
        }
        let (to, answer) = channel();
        if let Some(b) = &mut self.backend {
            b.read(Reply { to, wake: ctx.clone() });
        }
        self.waiting = Some(Waiting { answer, since: Instant::now(), action });
    }

    /// This frame's events with the clipboard's answers among them.
    fn step(&mut self, ctx: &egui::Context, events: Vec<Event>, typing: bool) -> Vec<Event> {
        let mut out = Vec::with_capacity(events.len());
        self.take_answer(Duration::ZERO, typing, &mut out);
        if let Some(a) = self.wanted.take() {
            self.begin(ctx, Some(a));
            self.take_answer(AT_ONCE, typing, &mut out);
        }
        let mut todo = std::mem::take(&mut self.held);
        todo.extend(events);
        while let Some(e) = todo.pop_front() {
            let key = clipboard_key(&e);
            if self.waiting.is_none() {
                match key {
                    Some(Key::Paste) => {
                        self.begin(ctx, None);
                        self.take_answer(AT_ONCE, typing, &mut out);
                    }
                    Some(Key::Copy) => out.push(Event::Copy),
                    Some(_) => out.push(Event::Cut),
                    None => out.push(e),
                }
                continue;
            }
            match e {
                // Pressed again meanwhile: the same paste.
                _ if key == Some(Key::Paste) => {}
                Event::Key { .. } | Event::Text(_) | Event::Ime(_) => self.held.push_back(e),
                // What is clicked must not be pasted on: the paste is over, then the keys that
                // waited for it, then the click.
                Event::PointerButton { pressed: true, .. } => {
                    self.answered(None, typing, &mut out);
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
    fn take_answer(&mut self, wait: Duration, typing: bool, out: &mut Vec<Event>) {
        let Some(w) = &self.waiting else { return };
        match w.answer.recv_timeout(wait) {
            Ok(contents) => self.answered(Some(contents), typing, out),
            Err(RecvTimeoutError::Timeout) if w.since.elapsed() < LIMIT => {}
            Err(_) => self.answered(None, typing, out),
        }
    }

    /// `None`: no answer came.
    fn answered(&mut self, contents: Option<Contents>, typing: bool, out: &mut Vec<Event>) {
        let Some(w) = self.waiting.take() else { return };
        let ours = matches!(&contents, Some(Contents::Text(t)) if self.clips.as_ref() == Some(t));
        if w.action.is_none() && typing {
            if ours {
                self.notice = Some("The clipboard holds clips: paste them on the timeline.");
            } else if contents.is_none() {
                self.notice =
                    Some("The program that holds the clipboard does not answer. Nothing was pasted; try again.");
            }
        }
        let event = match contents {
            Some(Contents::Text(t)) if !ours => Event::Paste(t.replace("\r\n", "\n")),
            Some(Contents::Other) => Event::PasteImage(Arc::default()),
            _ => Event::Paste(String::new()),
        };
        match w.action {
            Some(a) => self.answers.push((a, Newer::of(&event))),
            None => out.push(event),
        }
    }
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
            let mut kept = None;
            for job in todo {
                match job {
                    Job::Put(text) => kept = (!board.put(&text)).then_some(text),
                    Job::Read(reply) => match (&kept, board.reader()) {
                        (Some(text), _) => reply.send(Contents::Text(text.clone())),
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
            let missing = |e: &arboard::Error| matches!(e, arboard::Error::ContentNotAvailable);
            match c.get_text() {
                Ok(text) => return Some(Contents::Text(text)),
                Err(e) if !missing(&e) => return None,
                Err(_) => {}
            }
            // A picture that cannot be decoded is one all the same.
            let picture = !c.get_image().is_err_and(|e| missing(&e));
            let other = picture || c.get().file_list().is_ok();
            Some(if other { Contents::Other } else { Contents::Nothing })
        }))
    }
}

#[cfg(target_os = "linux")]
mod wayland {
    use std::ffi::c_void;
    use std::io::ErrorKind;
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex, PoisonError};

    use smithay_clipboard::Clipboard;

    use super::{Contents, Read};

    /// A `wl_display` that stays open until the process ends.
    #[derive(Clone, Copy)]
    struct Display(NonNull<c_void>);
    // SAFETY: libwayland's displays are made to be used from several threads.
    unsafe impl Send for Display {}

    impl Display {
        fn open(self) -> Clipboard {
            // SAFETY: the display stays open (see `Board::new`).
            unsafe { Clipboard::new(self.0.as_ptr()) }
        }
    }

    /// One connection to write with and one to read with, which a program that hangs may keep:
    /// the next read then takes a new one.
    pub struct Board {
        display: Display,
        write: Clipboard,
        read: Arc<Mutex<Option<Clipboard>>>,
    }

    impl Board {
        /// # Safety
        /// `display` must stay open until the process ends.
        pub unsafe fn new(display: NonNull<c_void>) -> Board {
            let display = Display(display);
            Board { display, write: display.open(), read: Arc::new(Mutex::new(Some(display.open()))) }
        }
    }

    impl super::Board for Board {
        fn put(&mut self, text: &str) -> bool {
            self.write.store(text);
            true
        }

        fn reader(&mut self) -> Option<Read> {
            let slot = self.read.clone();
            let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            let clipboard = taken.unwrap_or_else(|| self.display.open());
            Some(Box::new(move || {
                let contents = match clipboard.load() {
                    Ok(text) => Some(Contents::Text(text)),
                    // Something is there, but not as text.
                    Err(e) if e.kind() == ErrorKind::NotFound => Some(Contents::Other),
                    Err(e) => {
                        log::debug!("clipboard: {e}");
                        Some(Contents::Nothing)
                    }
                };
                *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(clipboard);
                contents
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(threads: &mut Threads, wait: Duration) -> Result<Contents, RecvTimeoutError> {
        let (to, answer) = channel();
        threads.read(Reply { to, wake: egui::Context::default() });
        answer.recv_timeout(wait)
    }

    /// A clipboard whose first `hang` reads never come back.
    #[derive(Default)]
    struct Stub {
        text: Option<String>,
        hang: usize,
        absent: bool,
    }

    impl Board for Stub {
        fn put(&mut self, text: &str) -> bool {
            self.text = Some(text.into());
            !self.absent
        }

        fn reader(&mut self) -> Option<Read> {
            if self.absent {
                return None;
            }
            if self.hang > 0 {
                self.hang -= 1;
                return Some(Box::new(|| {
                    std::thread::park_timeout(Duration::from_secs(600));
                    None
                }));
            }
            let text = self.text.clone();
            Some(Box::new(move || Some(text.map_or(Contents::Nothing, Contents::Text))))
        }
    }

    const SOON: Duration = Duration::from_secs(20);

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
        let mut t = Threads::run(Stub { absent: true, ..Default::default() });
        assert_eq!(read(&mut t, SOON), Ok(Contents::Nothing));
        t.put("copied".into());
        assert_eq!(read(&mut t, SOON), Ok(Contents::Text("copied".into())));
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
