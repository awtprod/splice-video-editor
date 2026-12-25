//! The Wayland clipboard against a desktop of the test's own, which speaks just enough of the
//! protocol (<https://wayland.freedesktop.org/docs/html/>) over a socket: a window, a keyboard
//! and the clipboard. Weston and sway themselves are tried by hand.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{IoSliceMut, Read as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, RawFd};
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, delegate_noop};

use super::tests::{SOON, read};
use super::{Contents, FIELD_LIMIT, MOST_BYTES, Threads, wayland};

/// What the desktop knows of the editor.
#[derive(Default)]
struct Told {
    /// The objects the editor has made, by what they are.
    made: HashMap<u32, String>,
    surface: u32,
    keyboard: u32,
    /// The clipboard objects; Weston serves only one.
    devices: Vec<u32>,
    /// What the editor copied last, and the input it says it copied at.
    selection: u32,
    serial: u32,
    /// What it has been told of the clipboard and of drags, and has let go of.
    destroyed: Vec<u32>,
    /// Where it waits for text to paste.
    pipes: VecDeque<File>,
}

struct Desk {
    socket: UnixStream,
    told: Arc<Mutex<Told>>,
    offers: u32,
}

/// The words of a message.
struct Words<'a>(&'a [u8]);

impl Words<'_> {
    fn number(&mut self) -> u32 {
        let (n, rest) = self.0.split_first_chunk().expect("a number");
        self.0 = rest;
        u32::from_ne_bytes(*n)
    }

    fn text(&mut self) -> String {
        let n = self.number() as usize;
        let text = String::from_utf8(self.0[..n - 1].to_vec()).unwrap();
        self.0 = &self.0[n.next_multiple_of(4)..];
        text
    }
}

fn words(text: &str) -> Vec<u8> {
    let mut b = (text.len() as u32 + 1).to_ne_bytes().to_vec();
    b.extend(text.as_bytes());
    b.resize(4 + (text.len() + 1).next_multiple_of(4), 0);
    b
}

/// Sends event `op` of object `id`, with a file where the event has one.
fn send(socket: &UnixStream, id: u32, op: u32, body: &[u8], file: Option<RawFd>) {
    let mut bytes = id.to_ne_bytes().to_vec();
    bytes.extend((((body.len() as u32 + 8) << 16) | op).to_ne_bytes());
    bytes.extend(body);
    let mut iov = libc::iovec { iov_base: bytes.as_mut_ptr().cast(), iov_len: bytes.len() };
    let mut room = [0u64; 4];
    // SAFETY: `msg` points at `iov` and `room`, which outlive the call, and `room` holds one file.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        (msg.msg_iov, msg.msg_iovlen) = (&mut iov, 1);
        if let Some(fd) = file {
            msg.msg_control = room.as_mut_ptr().cast();
            msg.msg_controllen = libc::CMSG_SPACE(4) as _;
            let c = libc::CMSG_FIRSTHDR(&msg);
            ((*c).cmsg_level, (*c).cmsg_type) = (libc::SOL_SOCKET, libc::SCM_RIGHTS);
            (*c).cmsg_len = libc::CMSG_LEN(4) as _;
            libc::CMSG_DATA(c).cast::<RawFd>().write_unaligned(fd);
        }
        assert_eq!(libc::sendmsg(socket.as_raw_fd(), &msg, 0), bytes.len() as isize);
    }
}

/// More of what the editor sends; `false` at the end.
fn receive(socket: &UnixStream, bytes: &mut Vec<u8>, files: &mut VecDeque<File>) -> bool {
    let mut buffer = [0u8; 4096];
    let mut iov = IoSliceMut::new(&mut buffer);
    let mut room = [0u64; 32];
    // SAFETY: as in `send` (`IoSliceMut` is an `iovec`); each file received is owned once.
    let n = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        (msg.msg_iov, msg.msg_iovlen) = ((&raw mut iov).cast(), 1);
        (msg.msg_control, msg.msg_controllen) = (room.as_mut_ptr().cast(), size_of_val(&room) as _);
        let n = libc::recvmsg(socket.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while n > 0 && !c.is_null() {
            for i in 0..((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / 4 {
                files.push_back(File::from_raw_fd(libc::CMSG_DATA(c).cast::<RawFd>().add(i).read_unaligned()));
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
        n
    };
    bytes.extend(&buffer[..n.max(0) as usize]);
    n > 0
}

impl Told {
    /// Request `op` of object `id`.
    fn hear(&mut self, socket: &UnixStream, id: u32, op: u32, mut w: Words<'_>, files: &mut VecDeque<File>) {
        let what = if id == 1 { "wl_display" } else { self.made[&id].as_str() };
        match (what, op) {
            ("wl_display", 1) => {
                let registry = w.number();
                self.made.insert(registry, "wl_registry".into());
                for (name, (what, version)) in
                    [("wl_compositor", 1u32), ("wl_seat", 5), ("wl_data_device_manager", 3)].into_iter().enumerate()
                {
                    let global = [&(name as u32).to_ne_bytes()[..], &words(what), &version.to_ne_bytes()].concat();
                    send(socket, registry, 0, &global, None);
                }
            }
            ("wl_registry", 0) => {
                let (_, what, _, new) = (w.number(), w.text(), w.number(), w.number());
                if what == "wl_seat" {
                    // It has a keyboard.
                    send(socket, new, 0, &2u32.to_ne_bytes(), None);
                }
                self.made.insert(new, what);
            }
            ("wl_compositor", 0) => {
                self.surface = w.number();
                self.made.insert(self.surface, "wl_surface".into());
            }
            ("wl_seat", 1) => {
                self.keyboard = w.number();
                self.made.insert(self.keyboard, "wl_keyboard".into());
            }
            ("wl_data_device_manager", 0) => drop(self.made.insert(w.number(), "wl_data_source".into())),
            ("wl_data_device_manager", 1) => {
                let device = w.number();
                self.devices.push(device);
                self.made.insert(device, "wl_data_device".into());
            }
            ("wl_data_device", 1) => (self.selection, self.serial) = (w.number(), w.number()),
            ("wl_data_offer", 2) => self.destroyed.push(id),
            ("wl_data_offer", 1) => self.pipes.push_back(files.pop_front().expect("a pipe")),
            _ => {}
        }
    }
}

impl Desk {
    /// A desktop with the editor's window, which does not have the keyboard yet, and the editor's
    /// clipboard. `None`: this machine has no Wayland library.
    fn new() -> Option<(Desk, Threads)> {
        let (editor, socket) = UnixStream::pair().unwrap();
        let told = Arc::new(Mutex::new(Told::default()));
        let (hears, ear) = (told.clone(), socket.try_clone().unwrap());
        std::thread::spawn(move || {
            let (mut bytes, mut files) = (Vec::new(), VecDeque::new());
            while receive(&ear, &mut bytes, &mut files) {
                while let Some((head, _)) = bytes.split_first_chunk::<8>() {
                    let mut head = Words(head);
                    let (id, size) = (head.number(), head.number());
                    let n = (size >> 16) as usize;
                    if bytes.len() < n {
                        break;
                    }
                    let message: Vec<u8> = bytes.drain(..n).collect();
                    hears.lock().unwrap().hear(&ear, id, size & 0xffff, Words(&message[8..]), &mut files);
                }
            }
        });
        let window = match Connection::from_socket(editor) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("not tried: {e}");
                return None;
            }
        };
        let queue = window.new_event_queue::<Window>();
        let registry = window.display().get_registry(&queue.handle(), ());
        registry.bind::<WlCompositor, _, _>(0, 1, &queue.handle(), ()).create_surface(&queue.handle(), ());
        window.flush().unwrap();
        let display = NonNull::new(window.backend().display_ptr()).unwrap();
        // SAFETY: the connection is left open.
        let threads = Threads::run(unsafe { wayland::Board::new(display.cast()) });
        std::mem::forget((window, queue));
        let desk = Desk { socket, told, offers: 0 };
        desk.once(|t| (t.surface > 0 && t.keyboard > 0 && !t.devices.is_empty()).then_some(()));
        Some((desk, threads))
    }

    /// What `f` finds, once it does.
    fn once<T>(&self, f: impl Fn(&mut Told) -> Option<T>) -> T {
        let from = Instant::now();
        loop {
            if let Some(found) = f(&mut self.told.lock().unwrap()) {
                return found;
            }
            assert!(from.elapsed() < SOON, "the editor does not ask");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn send(&self, id: u32, op: u32, body: &[u32]) {
        send(&self.socket, id, op, &body.iter().flat_map(|n| n.to_ne_bytes()).collect::<Vec<_>>(), None);
    }

    /// The clipboard object, the first, which alone hears of anything.
    fn device(&self) -> u32 {
        self.told.lock().unwrap().devices[0]
    }

    /// Something of `kind` is told of, as an object the editor has to let go of.
    fn offer(&mut self, kind: &str) -> u32 {
        // (An object let go of has its number used again.)
        let offer = 0xff00_0000 + self.offers;
        self.offers += 1;
        self.told.lock().unwrap().made.insert(offer, "wl_data_offer".into());
        self.send(self.device(), 0, &[offer]);
        send(&self.socket, offer, 0, &words(kind), None);
        offer
    }

    /// Another program copies something of `kind`.
    fn copy(&mut self, kind: &str) -> u32 {
        let offer = self.offer(kind);
        self.send(self.device(), 5, &[offer]);
        offer
    }

    /// The same, and the editor has heard of it: it lets go of what was copied just before.
    fn copy_heard(&mut self, kind: &str) {
        let before = self.copy(kind);
        self.copy(kind);
        self.lets_go(before);
    }

    /// The window gets the keyboard, at input 1.
    fn focus(&mut self) {
        let told = self.told.lock().unwrap();
        self.send(told.keyboard, 1, &[1, told.surface, 0]);
    }

    /// The editor lets go of `offer`.
    fn lets_go(&self, offer: u32) {
        self.once(|t| t.destroyed.contains(&offer).then_some(()));
    }

    /// Where the editor waits for the text it asked for.
    fn pipe(&self) -> File {
        self.once(|t| t.pipes.pop_front())
    }

    /// What another program pastes of what the editor copied.
    fn paste(&self) -> String {
        let source = self.once(|t| (t.selection > 0).then_some(t.selection));
        let (mut from, to) = std::io::pipe().unwrap();
        send(&self.socket, source, 1, &words("text/plain;charset=utf-8"), Some(to.as_raw_fd()));
        drop(to);
        let mut text = String::new();
        from.read_to_string(&mut text).unwrap();
        text
    }
}

struct Window;
delegate_noop!(Window: ignore WlRegistry);
delegate_noop!(Window: WlCompositor);
delegate_noop!(Window: ignore WlSurface);

const UTF8: &str = "text/plain;charset=utf-8";

/// A read on a thread of its own.
fn reading(threads: &mut Threads) -> std::sync::mpsc::Receiver<Contents> {
    let (to, answer) = std::sync::mpsc::channel();
    super::Backend::read(threads, super::Reply { to, wake: egui::Context::default() });
    answer
}

#[test]
fn text_is_pasted_and_copied_on_the_one_wayland_clipboard_beside_a_program_that_hangs() {
    let Some((mut desk, mut t)) = Desk::new() else { return };
    // Asked before the desktop has told the window what is on the clipboard: it waits for that.
    let first = reading(&mut t);
    assert!(first.recv_timeout(Duration::from_millis(100)).is_err());
    desk.copy(UTF8);
    desk.focus();
    desk.pipe().write_all("first, žluť".as_bytes()).unwrap();
    assert_eq!(first.recv_timeout(SOON), Ok(Contents::Text("first, žluť".into())));

    // The program hangs: it holds up its own read only.
    let hung = reading(&mut t);
    let mut kept = desk.pipe();
    let second = reading(&mut t);
    desk.pipe().write_all(b"second").unwrap();
    assert_eq!(second.recv_timeout(SOON), Ok(Contents::Text("second".into())));
    super::Backend::put(&mut t, "copied in Splice".into());
    assert_eq!(desk.paste(), "copied in Splice");
    kept.write_all(b"late").unwrap();
    drop(kept);
    assert_eq!(hung.recv_timeout(SOON), Ok(Contents::Text("late".into())));

    // A picture is no text.
    desk.copy("image/png");
    desk.copy("text/plain");
    desk.copy_heard("image/png");
    assert_eq!(read(&mut t, SOON), Ok(Contents::Nothing));
    assert_eq!(desk.told.lock().unwrap().devices.len(), 1, "Weston serves only one");
}

#[test]
fn a_long_text_is_let_go_of_while_it_is_read() {
    /// Counts what is read of an endless text.
    struct Endless(usize);
    impl std::io::Read for Endless {
        fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
            to.fill(b'a');
            self.0 += to.len();
            Ok(to.len())
        }
    }
    let mut endless = Endless(0);
    assert_eq!(super::read_text(&mut endless).unwrap(), Contents::TooLong);
    assert!(endless.0 <= MOST_BYTES + 1, "{} bytes", endless.0);
    for (text, contents) in [
        ("ž€".repeat(FIELD_LIMIT / 2), Contents::Text("ž€".repeat(FIELD_LIMIT / 2))),
        ("€".repeat(FIELD_LIMIT), Contents::Text("€".repeat(FIELD_LIMIT))),
        ("𝄞".repeat(FIELD_LIMIT / 2), Contents::Text("𝄞".repeat(FIELD_LIMIT / 2))),
        ("𝄞".repeat(FIELD_LIMIT / 2 + 1), Contents::TooLong),
        ("a".repeat(FIELD_LIMIT + 1), Contents::TooLong),
        (String::new(), Contents::Nothing),
    ] {
        assert_eq!(super::read_text(text.as_bytes()).unwrap(), contents);
    }
    // A program that goes on sending is not listened to.
    let Some((mut desk, mut t)) = Desk::new() else { return };
    desk.copy(UTF8);
    desk.focus();
    let long = reading(&mut t);
    let mut pipe = desk.pipe();
    let sent = std::thread::spawn(move || while pipe.write_all(&[b'a'; 4096]).is_ok() {});
    assert_eq!(long.recv_timeout(SOON), Ok(Contents::TooLong));
    sent.join().unwrap();
}

/// What is dragged over the window is not what is on the clipboard, and everything the desktop
/// tells of is let go of once it is replaced or gone; it would be kept for good otherwise.
#[test]
fn a_drag_over_the_window_leaves_the_clipboard_and_what_is_replaced_is_let_go_of() {
    let Some((mut desk, mut t)) = Desk::new() else { return };
    let paste = |desk: &Desk, t: &mut Threads, what: &str| {
        let answer = reading(t);
        desk.pipe().write_all(what.as_bytes()).unwrap();
        assert_eq!(answer.recv_timeout(SOON), Ok(Contents::Text(what.into())));
    };
    let clipboard = desk.copy(UTF8);
    desk.focus();
    // A picture comes over the window (at input 2, at its corner) and leaves; another is dropped.
    for gone in [2, 4] {
        let dragged = desk.offer("image/png");
        let surface = desk.told.lock().unwrap().surface;
        desk.send(desk.device(), 1, &[2, surface, 0, 0, dragged]);
        // (A copy goes round with the desktop's word, so the drag has been heard.)
        super::Backend::put(&mut t, "meanwhile".into());
        assert_eq!(desk.paste(), "meanwhile");
        paste(&desk, &mut t, "under a drag");
        desk.send(desk.device(), gone, &[]);
        desk.lets_go(dragged);
        paste(&desk, &mut t, "after a drag");
    }
    assert!(!desk.told.lock().unwrap().destroyed.contains(&clipboard));
    let next = desk.copy(UTF8);
    desk.lets_go(clipboard);
    paste(&desk, &mut t, "the next");
    // Nothing is on the clipboard any more.
    desk.send(desk.device(), 5, &[0]);
    desk.lets_go(next);
    assert_eq!(read(&mut t, SOON), Ok(Contents::Nothing));
}

/// The desktop takes a copy only for the window's last input.
#[test]
fn a_copy_names_the_last_key_pressed() {
    let Some((mut desk, mut t)) = Desk::new() else { return };
    desk.focus();
    super::Backend::put(&mut t, "at the start".into());
    assert_eq!((desk.paste(), desk.told.lock().unwrap().serial), ("at the start".into(), 1));
    let (keyboard, last) = desk.once(|told| Some((told.keyboard, told.selection)));
    // A key at input 7: serial, time, key, pressed.
    desk.send(keyboard, 3, &[7, 0, 46, 1]);
    // (Heard before what is copied then.)
    desk.copy_heard(UTF8);
    super::Backend::put(&mut t, "after a key".into());
    let serial = desk.once(|told| (told.selection != last).then_some(told.serial));
    assert_eq!((desk.paste(), serial), ("after a key".into(), 7));
}

/// A program that asks for what Splice copied and does not read it stops nothing.
#[test]
fn a_program_that_does_not_read_what_it_asked_for_holds_up_nothing() {
    let Some((mut desk, mut t)) = Desk::new() else { return };
    desk.focus();
    // More than a pipe holds.
    super::Backend::put(&mut t, "x".repeat(1 << 20));
    let source = desk.once(|t| (t.selection > 0).then_some(t.selection));
    let (_unread, to) = std::io::pipe().unwrap();
    send(&desk.socket, source, 1, &words(UTF8), Some(to.as_raw_fd()));
    drop(to);
    desk.copy_heard(UTF8);
    let answer = reading(&mut t);
    desk.pipe().write_all(b"still pasted").unwrap();
    assert_eq!(answer.recv_timeout(SOON), Ok(Contents::Text("still pasted".into())));
}
