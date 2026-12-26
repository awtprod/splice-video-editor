//! The library: objects whose first word is the address of a table of functions, as the published
//! interface describes them, for the releases in [`crate::Release`].
//!
//! Every place in a table that the bridge has no business with leads to [`trap`], which ends the
//! process: calling a wrong place never looks like success. So does using an object that is gone.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crate::{FAULTS, Fault, Release, release};

type P = *mut c_void;
type Hr = i32;

const OK: Hr = 0;
const UNEXPECTED: Hr = 0x8000_FFFFu32 as i32;
#[cfg(windows)]
mod hr {
    pub const INVALID: i32 = 0x8007_0057u32 as i32;
    pub const NO_INTERFACE: i32 = 0x8000_4002u32 as i32;
    pub const FAIL: i32 = 0x8000_4005u32 as i32;
}
#[cfg(not(windows))]
mod hr {
    pub const INVALID: i32 = 0x8000_0003u32 as i32;
    pub const NO_INTERFACE: i32 = 0x8000_0004u32 as i32;
    pub const FAIL: i32 = 0x8000_0008u32 as i32;
}

const fn cc(s: &[u8; 4]) -> u32 {
    (s[0] as u32) << 24 | (s[1] as u32) << 16 | (s[2] as u32) << 8 | s[3] as u32
}

// The names the documentation gives the gammas and gamuts.
pub const GAMMAS: [&str; 6] = [
    "Blackmagic Design Film",
    "Blackmagic Design Extended Video",
    "Blackmagic Design Video",
    "Blackmagic Design Custom",
    "Rec.709",
    "Linear",
];
pub const GAMUTS: [&str; 3] = ["Blackmagic Design", "Rec.709", "Rec.2020"];

/// What a picture was developed with.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub iso: u32,
    pub exposure: f32,
    pub kelvin: u32,
    pub tint: i16,
    pub gamut: String,
    pub gamma: String,
    pub highlights: u16,
    pub science: u16,
    pub afterwards: bool,
}

// --- system types -----------------------------------------------------------------------------

/// 16 bytes, as the system passes an interface identifier: its address on Windows, itself elsewhere.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Iid {
    bytes: [u8; 16],
}
#[cfg(windows)]
type IidArg = *const Iid;
#[cfg(not(windows))]
type IidArg = Iid;

/// An identifier's bytes in memory, from its written form.
fn iid(text: &str) -> [u8; 16] {
    let hex: Vec<u8> = text.bytes().filter(|c| *c != b'-').collect();
    let mut b: [u8; 16] = std::array::from_fn(|i| {
        u8::from_str_radix(std::str::from_utf8(&hex[2 * i..2 * i + 2]).unwrap_or("0"), 16).unwrap_or(0)
    });
    if cfg!(windows) {
        b.swap(0, 3);
        b.swap(1, 2);
        b.swap(4, 5);
        b.swap(6, 7);
    }
    b
}

#[cfg(windows)]
type Text = *const u16;
#[cfg(not(windows))]
type Text = *const std::ffi::c_char;

/// A string for the caller (Windows: theirs to free; elsewhere it stays the library's, for good).
fn text_out(s: &str) -> Text {
    #[cfg(windows)]
    {
        let w: Vec<u16> = s.encode_utf16().collect();
        // SAFETY: a live vector and its length.
        unsafe { windows_sys::Win32::Foundation::SysAllocStringLen(w.as_ptr(), w.len() as u32) }
    }
    #[cfg(not(windows))]
    std::ffi::CString::new(s).unwrap_or_default().into_raw()
}

/// # Safety
/// A string of this system's kind.
unsafe fn text_in(s: Text) -> std::ffi::OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        // SAFETY: as the caller promises: a BSTR knows its length.
        let w = unsafe { std::slice::from_raw_parts(s, windows_sys::Win32::Foundation::SysStringLen(s) as usize) };
        std::ffi::OsString::from_wide(w)
    }
    #[cfg(not(windows))]
    {
        // SAFETY: as the caller promises.
        let b = unsafe { std::ffi::CStr::from_ptr(s) }.to_bytes().to_vec();
        // SAFETY: the bytes of a string of the system's.
        unsafe { std::ffi::OsString::from_encoded_bytes_unchecked(b) }
    }
}

#[cfg(windows)]
#[repr(C)]
pub struct Variant {
    vt: u16,
    r: [u16; 3],
    v: Value,
    pad: u64,
}
#[cfg(not(windows))]
#[repr(C)]
pub struct Variant {
    vt: u32,
    v: Value,
}
#[repr(C)]
#[derive(Clone, Copy)]
union Value {
    all: u64,
    i2: i16,
    u2: u16,
    u4: u32,
    r4: f32,
    text: Text,
}
#[cfg(windows)]
type Vt = u16;
#[cfg(windows)]
const TYPES: (Vt, Vt, Vt, Vt, Vt) = (2, 18, 19, 4, 8);
#[cfg(not(windows))]
type Vt = u32;
#[cfg(not(windows))]
const TYPES: (Vt, Vt, Vt, Vt, Vt) = (2, 3, 5, 6, 7);

#[derive(Clone, Debug, PartialEq)]
enum Val {
    I16(i16),
    U16(u16),
    U32(u32),
    F32(f32),
    Text(String),
}

/// # Safety
/// `v` is a variant.
unsafe fn variant_in(v: *const Variant) -> Option<Val> {
    // SAFETY: as the caller promises; the type says which value it holds.
    unsafe {
        let v = &*v;
        let t = v.vt;
        Some(if t == TYPES.0 {
            Val::I16(v.v.i2)
        } else if t == TYPES.1 {
            Val::U16(v.v.u2)
        } else if t == TYPES.2 {
            Val::U32(v.v.u4)
        } else if t == TYPES.3 {
            Val::F32(v.v.r4)
        } else if t == TYPES.4 {
            Val::Text(text_in(v.v.text).into_string().ok()?)
        } else {
            return None;
        })
    }
}

/// # Safety
/// `out` is a variant to overwrite.
unsafe fn variant_out(out: *mut Variant, v: &Val) {
    // (The rest of the eight bytes is rubbish on purpose: a reader must go by the type.)
    let mut u = Value { all: 0xDEAD_BEEF_DEAD_BEEF };
    let t = match v {
        Val::I16(n) => {
            u.i2 = *n;
            TYPES.0
        }
        Val::U16(n) => {
            u.u2 = *n;
            TYPES.1
        }
        Val::U32(n) => {
            u.u4 = *n;
            TYPES.2
        }
        Val::F32(n) => {
            u.r4 = *n;
            TYPES.3
        }
        Val::Text(s) => {
            u.text = text_out(s);
            TYPES.4
        }
    };
    // SAFETY: as the caller promises.
    unsafe {
        (*out).vt = t;
        (*out).v = u;
    }
}

/// The library's own way to free what a variant holds (Windows has the system's).
///
/// # Safety
/// `v` is a variant this library filled in.
#[cfg(not(windows))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn VariantClear(v: *mut Variant) -> Hr {
    // SAFETY: as the caller promises: a string in it came from `text_out`.
    unsafe {
        if (*v).vt == TYPES.4 {
            drop(std::ffi::CString::from_raw((*v).v.text.cast_mut()));
        }
        (*v).vt = 0;
    }
    OK
}

// --- objects ----------------------------------------------------------------------------------

/// More places than any table has.
const PLACES: usize = 48;
type Table = [*const c_void; PLACES];

struct Shared(Table);
// SAFETY: addresses of functions.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

#[repr(C)]
struct Object {
    table: *const Table,
    refs: AtomicU32,
    /// The identifiers it answers to.
    names: Vec<[u8; 16]>,
    body: Body,
}

enum Body {
    Factory,
    Codec,
    Clip(&'static Clip),
    Frame { clip: &'static Clip, index: u64, scale: AtomicU32, format: AtomicU32 },
    ReadJob { clip: &'static Clip, index: u64, user: AtomicUsize },
    DevelopJob { clip: &'static Clip, index: u64, scale: u32, format: u32, seen: Seen, user: AtomicUsize },
    ClipLook { clip: &'static Clip, set: Mutex<BTreeMap<u32, Val>> },
    FrameLook { clip: &'static Clip, set: Mutex<BTreeMap<u32, Val>> },
    Image { width: u32, height: u32, format: u32, bytes: u32, data: Vec<u16> },
}

/// Jobs and pictures alive: a caller that forgets to give them back runs into [`MOST`].
static ALIVE: AtomicUsize = AtomicUsize::new(0);
const MOST: usize = 64;
const DEAD: u32 = 0xDEAD_0000;

fn counted(b: &Body) -> bool {
    matches!(b, Body::ReadJob { .. } | Body::DevelopJob { .. } | Body::Image { .. })
}

/// A new object with one reference, the caller's.
fn make(names: &[&str], places: &[(usize, *const c_void)], body: Body) -> P {
    // One table for each list of places (they are few).
    static TABLES: Mutex<BTreeMap<Vec<(usize, usize)>, &'static Shared>> = Mutex::new(BTreeMap::new());
    let key: Vec<(usize, usize)> = places.iter().map(|(i, f)| (*i, f.addr())).collect();
    let table = *TABLES.lock().unwrap_or_else(PoisonError::into_inner).entry(key).or_insert_with(|| {
        let mut t = [trap as unsafe extern "system" fn() as *const c_void; PLACES];
        t[0] = query as unsafe extern "system" fn(P, IidArg, *mut P) -> Hr as *const c_void;
        t[1] = add_ref as unsafe extern "system" fn(P) -> u32 as *const c_void;
        t[2] = give_back as unsafe extern "system" fn(P) -> u32 as *const c_void;
        for (i, f) in places {
            t[*i] = *f;
        }
        Box::leak(Box::new(Shared(t)))
    });
    if counted(&body) {
        ALIVE.fetch_add(1, Ordering::SeqCst);
    }
    let mut names: Vec<_> = names.iter().map(|n| iid(n)).collect();
    names.push(iid("00000000-0000-0000-C000-000000000046"));
    Box::into_raw(Box::new(Object { table: &table.0, refs: AtomicU32::new(1), names, body })).cast()
}

/// # Safety
/// `p` is an object of this library's.
unsafe fn at<'a>(p: P) -> &'a Object {
    // SAFETY: as the caller promises; one that is gone is found out by its count (its memory is
    // kept: `give_back`).
    let o = unsafe { &*p.cast::<Object>() };
    if o.refs.load(Ordering::SeqCst) >= DEAD {
        die("an object was used after it was given back");
    }
    o
}

fn die(why: &str) -> ! {
    eprintln!("stand-in: {why}");
    std::process::abort()
}

unsafe extern "system" fn trap() {
    die("a place in a table was called that is not the documented one");
}

unsafe extern "system" fn query(p: P, id: IidArg, out: *mut P) -> Hr {
    #[cfg(windows)]
    // SAFETY: the caller passes the identifier's address.
    let id = unsafe { *id };
    // SAFETY: an object of ours, and where to write.
    unsafe {
        if at(p).names.contains(&id.bytes) {
            add_ref(p);
            *out = p;
            OK
        } else {
            *out = std::ptr::null_mut();
            hr::NO_INTERFACE
        }
    }
}

unsafe extern "system" fn add_ref(p: P) -> u32 {
    // SAFETY: an object of ours.
    unsafe { at(p) }.refs.fetch_add(1, Ordering::SeqCst) + 1
}

unsafe extern "system" fn give_back(p: P) -> u32 {
    // SAFETY: an object of ours.
    let o = unsafe { at(p) };
    let left = o.refs.fetch_sub(1, Ordering::SeqCst) - 1;
    if left == 0 {
        if counted(&o.body) {
            ALIVE.fetch_sub(1, Ordering::SeqCst);
        }
        // A picture's memory is freed (it is large); the object stays, marked, to catch its use.
        // SAFETY: nobody has a reference to it any more.
        unsafe {
            let o = &mut *p.cast::<Object>();
            if let Body::Image { data, .. } = &mut o.body {
                data.fill(0x5555);
                *data = Vec::new();
            }
            o.refs.store(DEAD, Ordering::SeqCst);
        }
    }
    left
}

// --- clips ------------------------------------------------------------------------------------

struct Clip {
    width: u32,
    height: u32,
    rate: f32,
    frames: u64,
    iso: u32,
    kelvin: u32,
    exposure: f32,
    sidecar: bool,
    slow_ms: u64,
    shuffle: bool,
    chatty: bool,
    faults: HashMap<u64, Fault>,
    refuses: Vec<String>,
    bends: Vec<String>,
    eighth: bool,
}

fn open(path: &std::path::Path) -> Option<&'static Clip> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    v.get("standin")?;
    match v["open"].as_str() {
        Some("fail") => return None,
        Some("hang") => loop {
            std::thread::park();
        },
        Some("slow") => std::thread::sleep(std::time::Duration::from_millis(400)),
        Some("crash") => die("told to go down on opening"),
        _ => {}
    }
    let side: PathBuf = path.with_extension("sidecar");
    let side: Option<serde_json::Value> = std::fs::read(side).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let from = |k: &str, own: &serde_json::Value| side.as_ref().and_then(|s| s.get(k)).unwrap_or(own).clone();
    let list = |k: &str| {
        v[k].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_owned)).collect::<Vec<_>>()
    };
    let faults = v["faults"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, f)| Some((k.parse().ok()?, FAULTS.iter().find(|x| Some(x.1) == f.as_str())?.0)));
    Some(Box::leak(Box::new(Clip {
        width: v["width"].as_u64()? as u32,
        height: v["height"].as_u64()? as u32,
        rate: v["rate"].as_f64()? as f32,
        frames: v["frames"].as_u64()?,
        iso: from("iso", &v["iso"]).as_u64()? as u32,
        kelvin: from("kelvin", &v["kelvin"]).as_u64()? as u32,
        exposure: from("exposure", &0.0.into()).as_f64()? as f32,
        sidecar: side.is_some(),
        slow_ms: v["slowMs"].as_u64().unwrap_or(0),
        shuffle: v["shuffle"].as_bool().unwrap_or(false),
        chatty: v["chatty"].as_bool().unwrap_or(false),
        faults: faults.collect(),
        refuses: list("refuses"),
        bends: list("bends"),
        eighth: v["eighth"].as_bool().unwrap_or(false),
    })))
}

impl Clip {
    fn clip_look(&self) -> BTreeMap<u32, Val> {
        BTreeMap::from([
            (cc(b"csgn"), Val::U16(4)),
            (cc(b"gama"), Val::Text("Blackmagic Design Extended Video".into())),
            (cc(b"gamt"), Val::Text("Blackmagic Design".into())),
            (cc(b"hlry"), Val::U16(0)),
            // On, in the clip: a picture asked for as log must not have them.
            (cc(b"gace"), Val::U16(1)),
            (cc(b"lutm"), Val::Text("Embedded".into())),
        ])
    }

    fn frame_look(&self) -> BTreeMap<u32, Val> {
        BTreeMap::from([
            (cc(b"fiso"), Val::U32(self.iso)),
            (cc(b"wbkv"), Val::U32(self.kelvin)),
            (cc(b"wbtn"), Val::I16(10)),
            (cc(b"expo"), Val::F32(self.exposure)),
        ])
    }

    fn fault(&self, index: u64) -> Option<Fault> {
        self.faults.get(&index).copied()
    }
}

fn seen(clip: &BTreeMap<u32, Val>, frame: &BTreeMap<u32, Val>) -> Seen {
    let c = |k: &[u8; 4]| clip.get(&cc(k));
    let f = |k: &[u8; 4]| frame.get(&cc(k));
    let text = |v: Option<&Val>| if let Some(Val::Text(s)) = v { s.clone() } else { String::new() };
    let short = |v: Option<&Val>| if let Some(Val::U16(n)) = v { *n } else { 0 };
    let long = |v: Option<&Val>| if let Some(Val::U32(n)) = v { *n } else { 0 };
    let gamma = text(c(b"gama"));
    Seen {
        iso: long(f(b"fiso")),
        exposure: if let Some(Val::F32(n)) = f(b"expo") { *n } else { 0.0 },
        kelvin: long(f(b"wbkv")),
        tint: if let Some(Val::I16(n)) = f(b"wbtn") { *n } else { 0 },
        gamut: text(c(b"gamt")),
        highlights: short(c(b"hlry")),
        science: short(c(b"csgn")),
        // The table counts always; the squeezed gamut spoils a log picture only.
        afterwards: text(c(b"lutm")) != "Disabled" || (gamma == GAMMAS[0] && short(c(b"gace")) != 0),
        gamma,
    }
}

// --- the work, on threads of the library's own ---------------------------------------------------

struct Work(P);
// SAFETY: a job with a reference of its own.
unsafe impl Send for Work {}

static QUEUE: Mutex<VecDeque<Work>> = Mutex::new(VecDeque::new());
static MORE: Condvar = Condvar::new();
static CALLBACK: AtomicUsize = AtomicUsize::new(0);

fn workers() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        for _ in 0..4 {
            std::thread::spawn(|| {
                loop {
                    let mut q = QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
                    let job = loop {
                        match q.pop_front() {
                            Some(j) => break j,
                            None => q = MORE.wait(q).unwrap_or_else(PoisonError::into_inner),
                        }
                    };
                    drop(q);
                    // SAFETY: a live job; its reference (taken when it was submitted) ends here.
                    unsafe {
                        work(job.0);
                        give_back(job.0);
                    }
                }
            });
        }
    });
}

/// The callback's places: a finished picture, a prepared pipeline.
fn callback_places() -> (usize, usize) {
    match release().0 {
        Release::Five | Release::FiveUnnamed | Release::Two => (5, 10),
        Release::Moved => (7, 12),
        Release::MovedLate => (6, 12),
        _ => (6, 11),
    }
}

/// Calls the caller back at `place` with a job, a result and an object.
///
/// # Safety
/// The arguments are what that place takes.
unsafe fn call(place: usize, job: P, result: Hr, thing: P) {
    let cb = CALLBACK.load(Ordering::SeqCst) as P;
    if cb.is_null() {
        return;
    }
    // SAFETY: the callback the caller gave: an object, with the published table.
    unsafe {
        let table = *cb.cast::<*const *const c_void>();
        let f: unsafe extern "system" fn(P, P, Hr, P) = std::mem::transmute(*table.add(place));
        f(cb, job, result, thing);
    }
}

unsafe fn work(job: P) {
    let null = std::ptr::null_mut();
    // SAFETY: a live job; what is made here is given back here, as the caller may only borrow it.
    unsafe {
        match &at(job).body {
            Body::ReadJob { clip, index, .. } => match clip.fault(*index) {
                Some(Fault::Read) => call(3, job, hr::FAIL, null),
                Some(Fault::Dropped) => call(3, job, UNEXPECTED, null),
                Some(Fault::Hang) => loop {
                    std::thread::park();
                },
                f => {
                    let shown = if f == Some(Fault::Index) { index + 1 } else { *index };
                    let frame = frame(clip, shown);
                    call(3, job, OK, frame);
                    give_back(frame);
                }
            },
            Body::DevelopJob { clip, index, scale, format, seen, .. } => {
                let slow = if clip.shuffle && index % 2 == 1 { clip.slow_ms * 3 } else { clip.slow_ms };
                std::thread::sleep(Duration::from_millis(slow));
                if clip.chatty {
                    println!("SBR1 the library says something about frame {index}");
                }
                let place = callback_places().0;
                let fault = clip.fault(*index);
                match fault {
                    Some(Fault::Develop) => return call(place, job, hr::FAIL, null),
                    Some(Fault::Null) => return call(place, job, OK, null),
                    Some(Fault::Odd) => return call(place, job, UNEXPECTED, null),
                    Some(Fault::Crash) => die("told to go down at this frame"),
                    _ => {}
                }
                let image = picture(clip, *index, *scale, *format, seen, fault);
                call(place, job, OK, image);
                if fault == Some(Fault::Twice) {
                    call(place, job, OK, image);
                }
                give_back(image);
            }
            _ => die("a job of no kind"),
        }
    }
}

fn picture(clip: &Clip, index: u64, scale: u32, format: u32, seen: &Seen, fault: Option<Fault>) -> P {
    let divide = [(b"full", 1), (b"half", 2), (b"qrtr", 4), (b"eith", 8)]
        .iter()
        .find(|(n, _)| cc(n) == scale)
        .map_or_else(|| die("a size that is none"), |x| x.1)
        .min(if clip.eighth { 8 } else { 4 });
    let mut width = clip.width.div_ceil(divide);
    let height = clip.height.div_ceil(divide);
    if fault == Some(Fault::Size) {
        width += 16;
    }
    let (w, h) = (width as usize, height as usize);
    let bands = crate::bands(seen);
    let mut data = Vec::with_capacity(w * h * 3);
    let mut row = vec![0u16; w * 3];
    let mut last = usize::MAX;
    for y in 0..h {
        let band = y * bands.len() / h;
        if band != last {
            last = band;
            for x in 0..w {
                let v = if x < w / 2 {
                    let bit = x * 2 * crate::BITS as usize / w;
                    if index >> bit & 1 == 1 { 65535 } else { 0 }
                } else {
                    bands[band]
                };
                row[x * 3..x * 3 + 3].fill(v);
            }
        }
        data.extend_from_slice(&row);
    }
    let bytes = if fault == Some(Fault::Short) { 1000 } else { (data.len() * 2) as u32 };
    let format = if fault == Some(Fault::Format) { cc(b"rgba") } else { format };
    make(
        &["D87A0F72-A883-42BB-8488-0089411C5035"],
        &[
            (3, image_width as unsafe extern "system" fn(P, *mut u32) -> Hr as _),
            (4, image_height as unsafe extern "system" fn(P, *mut u32) -> Hr as _),
            (5, image_data as unsafe extern "system" fn(P, *mut *const u16) -> Hr as _),
            (6, image_kind as unsafe extern "system" fn(P, *mut u32) -> Hr as _),
            (7, image_format as unsafe extern "system" fn(P, *mut u32) -> Hr as _),
            (8, image_bytes as unsafe extern "system" fn(P, *mut u32) -> Hr as _),
        ],
        Body::Image { width, height, format, bytes, data },
    )
}

/// A method that writes one value of its object's.
macro_rules! getter {
    ($name:ident, $t:ty, $pattern:pat => $value:expr) => {
        unsafe extern "system" fn $name(p: P, out: *mut $t) -> Hr {
            // SAFETY: an object of ours, and where to write.
            unsafe {
                let $pattern = &at(p).body else { die("a method of another object") };
                *out = $value;
            }
            OK
        }
    };
}

getter!(image_width, u32, Body::Image { width, .. } => *width);
getter!(image_height, u32, Body::Image { height, .. } => *height);
getter!(image_data, *const u16, Body::Image { data, .. } => data.as_ptr());
getter!(image_kind, u32, Body::Image { .. } => cc(b"cpub"));
getter!(image_format, u32, Body::Image { format, .. } => *format);
getter!(image_bytes, u32, Body::Image { bytes, .. } => *bytes);

// --- jobs ---------------------------------------------------------------------------------------

const JOB: &str = "34C05ACF-7118-45EA-8B71-887E0515395D";

fn job(body: Body) -> Option<P> {
    if ALIVE.load(Ordering::SeqCst) > MOST {
        eprintln!("stand-in: jobs or pictures were not given back");
        return None;
    }
    Some(make(
        &[JOB],
        &[
            (3, job_submit as unsafe extern "system" fn(P) -> Hr as _),
            (5, job_set_user as unsafe extern "system" fn(P, usize) -> Hr as _),
            (6, job_user as unsafe extern "system" fn(P, *mut usize) -> Hr as _),
        ],
        body,
    ))
}

unsafe extern "system" fn job_submit(p: P) -> Hr {
    workers();
    // SAFETY: a job of ours; the queue has a reference of its own.
    unsafe { add_ref(p) };
    QUEUE.lock().unwrap_or_else(PoisonError::into_inner).push_back(Work(p));
    MORE.notify_one();
    OK
}

fn user(b: &Body) -> &AtomicUsize {
    match b {
        Body::ReadJob { user, .. } | Body::DevelopJob { user, .. } => user,
        _ => die("a method of another object"),
    }
}

unsafe extern "system" fn job_set_user(p: P, v: usize) -> Hr {
    // SAFETY: a job of ours.
    user(&unsafe { at(p) }.body).store(v, Ordering::SeqCst);
    OK
}

unsafe extern "system" fn job_user(p: P, out: *mut usize) -> Hr {
    // SAFETY: a job of ours, and where to write.
    unsafe { *out = user(&at(p).body).load(Ordering::SeqCst) };
    OK
}

// --- frames ------------------------------------------------------------------------------------

fn frame(clip: &'static Clip, index: u64) -> P {
    make(
        &["A500B253-1808-4EF2-8692-D23C692404EA"],
        &[
            (3, frame_index as unsafe extern "system" fn(P, *mut u64) -> Hr as _),
            (8, frame_look as unsafe extern "system" fn(P, *mut P) -> Hr as _),
            (9, frame_scale as unsafe extern "system" fn(P, u32) -> Hr as _),
            (11, frame_format as unsafe extern "system" fn(P, u32) -> Hr as _),
            (14, frame_develop as unsafe extern "system" fn(P, P, P, *mut P) -> Hr as _),
        ],
        Body::Frame { clip, index, scale: AtomicU32::new(cc(b"full")), format: AtomicU32::new(cc(b"rgba")) },
    )
}

getter!(frame_index, u64, Body::Frame { index, .. } => *index);
getter!(frame_look, P, Body::Frame { clip, .. } => look(
    "5F7C5C0F-7138-445A-9D0D-6111B6409D17",
    Body::FrameLook { clip, set: Mutex::new(clip.frame_look()) },
));

unsafe extern "system" fn frame_scale(p: P, v: u32) -> Hr {
    // SAFETY: an object of ours.
    let Body::Frame { scale, clip, .. } = &unsafe { at(p) }.body else { die("a method of another object") };
    scale.store(v, Ordering::SeqCst);
    let smaller = [cc(b"half"), cc(b"qrtr"), cc(b"eith")].contains(&v);
    let refused = smaller && clip.refuses.iter().any(|r| r == "smaller");
    if (smaller || v == cc(b"full")) && !refused { OK } else { hr::INVALID }
}

unsafe extern "system" fn frame_format(p: P, v: u32) -> Hr {
    // SAFETY: an object of ours.
    let Body::Frame { format, .. } = &unsafe { at(p) }.body else { die("a method of another object") };
    format.store(v, Ordering::SeqCst);
    if v == cc(b"16il") { OK } else { hr::INVALID }
}

unsafe extern "system" fn frame_develop(p: P, clip_look: P, frame_look: P, out: *mut P) -> Hr {
    // SAFETY: an object of ours; the looks are ours too, or null.
    unsafe {
        let Body::Frame { clip, index, scale, format } = &at(p).body else { die("a method of another object") };
        let c = match clip_look.is_null() {
            true => clip.clip_look(),
            false => match &at(clip_look).body {
                Body::ClipLook { set, .. } => set.lock().unwrap_or_else(PoisonError::into_inner).clone(),
                _ => return hr::INVALID,
            },
        };
        let f = match frame_look.is_null() {
            true => clip.frame_look(),
            false => match &at(frame_look).body {
                Body::FrameLook { set, .. } => set.lock().unwrap_or_else(PoisonError::into_inner).clone(),
                _ => return hr::INVALID,
            },
        };
        let made = job(Body::DevelopJob {
            clip,
            index: *index,
            scale: scale.load(Ordering::SeqCst),
            format: format.load(Ordering::SeqCst),
            seen: seen(&c, &f),
            user: AtomicUsize::new(0),
        });
        *out = made.unwrap_or(std::ptr::null_mut());
        if made.is_some() { OK } else { hr::FAIL }
    }
}

// --- looks -------------------------------------------------------------------------------------

fn look(name: &str, body: Body) -> P {
    make(
        &[name],
        &[
            (3, look_get as unsafe extern "system" fn(P, u32, *mut Variant) -> Hr as _),
            (4, look_set as unsafe extern "system" fn(P, u32, *mut Variant) -> Hr as _),
        ],
        body,
    )
}

fn set_of(b: &Body) -> (&'static Clip, &Mutex<BTreeMap<u32, Val>>) {
    match b {
        Body::ClipLook { clip, set } | Body::FrameLook { clip, set } => (clip, set),
        _ => die("a method of another object"),
    }
}

unsafe extern "system" fn look_get(p: P, what: u32, out: *mut Variant) -> Hr {
    // SAFETY: a look of ours, and a variant to fill in.
    unsafe {
        let (_, set) = set_of(&at(p).body);
        match set.lock().unwrap_or_else(PoisonError::into_inner).get(&what) {
            Some(v) => {
                variant_out(out, v);
                OK
            }
            None => hr::INVALID,
        }
    }
}

unsafe extern "system" fn look_set(p: P, what: u32, v: *mut Variant) -> Hr {
    // SAFETY: a look of ours, and the caller's variant.
    let (o, v) = unsafe { (at(p), variant_in(v)) };
    let (clip, set) = set_of(&o.body);
    let mut set = set.lock().unwrap_or_else(PoisonError::into_inner);
    // Only what it has, and only in the documented type.
    let (Some(v), Some(old)) = (v, set.get(&what)) else { return hr::INVALID };
    if std::mem::discriminant(&v) != std::mem::discriminant(old) {
        return hr::INVALID;
    }
    if let Val::Text(t) = &v {
        let known = match what {
            w if w == cc(b"gama") => GAMMAS.contains(&t.as_str()),
            w if w == cc(b"gamt") => GAMUTS.contains(&t.as_str()),
            _ => ["Disabled", "Embedded", "Sidecar"].contains(&t.as_str()),
        };
        if !known {
            return hr::INVALID;
        }
    }
    let name = [
        (b"fiso", "iso"),
        (b"expo", "exposure"),
        (b"wbkv", "kelvin"),
        (b"wbtn", "tint"),
        (b"gamt", "colorSpace"),
        (b"gama", "gamma"),
        (b"hlry", "highlightRecovery"),
        (b"lutm", "clipLut"),
        (b"gace", "gamutCompression"),
    ]
    .iter()
    .find(|(k, _)| cc(k) == what)
    .map_or("", |x| x.1);
    if clip.refuses.iter().any(|r| r == name) {
        return hr::INVALID;
    }
    if !clip.bends.iter().any(|b| b == name) {
        set.insert(what, v);
    }
    OK
}

// --- clip, codec, factory --------------------------------------------------------------------------

getter!(clip_width, u32, Body::Clip(c) => c.width);
getter!(clip_height, u32, Body::Clip(c) => c.height);
getter!(clip_rate, f32, Body::Clip(c) => c.rate);
getter!(clip_frames, u64, Body::Clip(c) => c.frames);
getter!(clip_camera, Text, Body::Clip(_) => text_out("Stand-in Camera Größe 6K"));
#[cfg(windows)]
getter!(clip_sidecar, i32, Body::Clip(c) => i32::from(c.sidecar));
#[cfg(not(windows))]
getter!(clip_sidecar, bool, Body::Clip(c) => c.sidecar);
#[cfg(windows)]
type Flag = i32;
#[cfg(not(windows))]
type Flag = bool;
getter!(clip_look, P, Body::Clip(c) => look(
    if matches!(release().0, Release::Five | Release::FiveUnnamed | Release::Two) {
        "1F53C8AE-2295-4C8E-B17F-5931F4F146AC"
    } else {
        "7E5806E1-40B3-4DAD-8D03-5E294E65AC61"
    },
    Body::ClipLook { clip: c, set: Mutex::new(c.clip_look()) },
));

unsafe extern "system" fn clip_timecode(p: P, n: u64, out: *mut Text) -> Hr {
    // SAFETY: an object of ours, and where to write.
    unsafe {
        let Body::Clip(c) = &at(p).body else { die("a method of another object") };
        let (n, r) = (n + 3600 * c.rate.round() as u64, c.rate.round() as u64);
        *out = text_out(&format!("{:02}:{:02}:{:02}:{:02}", n / r / 3600, n / r / 60 % 60, n / r % 60, n % r));
    }
    OK
}

unsafe extern "system" fn clip_read(p: P, index: u64, out: *mut P) -> Hr {
    // SAFETY: an object of ours, and where to write.
    unsafe {
        let Body::Clip(clip) = &at(p).body else { die("a method of another object") };
        let made =
            (index < clip.frames).then(|| job(Body::ReadJob { clip, index, user: AtomicUsize::new(0) })).flatten();
        *out = made.unwrap_or(std::ptr::null_mut());
        if made.is_some() { OK } else { hr::INVALID }
    }
}

unsafe extern "system" fn codec_open(p: P, path: Text, out: *mut P) -> Hr {
    // SAFETY: an object of ours, a string of the system's kind, and where to write.
    unsafe {
        at(p);
        *out = std::ptr::null_mut();
        let Some(clip) = open(std::path::Path::new(&text_in(path))) else { return hr::FAIL };
        *out = make(
            &["A2910203-787B-4BF2-A374-B1A459E2D351"],
            &[
                (3, clip_width as unsafe extern "system" fn(P, *mut u32) -> Hr as _),
                (4, clip_height as unsafe extern "system" fn(P, *mut u32) -> Hr as _),
                (5, clip_rate as unsafe extern "system" fn(P, *mut f32) -> Hr as _),
                (6, clip_frames as unsafe extern "system" fn(P, *mut u64) -> Hr as _),
                (7, clip_timecode as unsafe extern "system" fn(P, u64, *mut Text) -> Hr as _),
                (11, clip_camera as unsafe extern "system" fn(P, *mut Text) -> Hr as _),
                (12, clip_look as unsafe extern "system" fn(P, *mut P) -> Hr as _),
                (15, clip_sidecar as unsafe extern "system" fn(P, *mut Flag) -> Hr as _),
                (18, clip_read as unsafe extern "system" fn(P, u64, *mut P) -> Hr as _),
            ],
            Body::Clip(clip),
        );
    }
    OK
}

unsafe extern "system" fn codec_callback(p: P, cb: P) -> Hr {
    // SAFETY: an object of ours; the callback is an object: it must know its own interface.
    unsafe {
        at(p);
        let mut own = std::ptr::null_mut();
        let table = *cb.cast::<*const *const c_void>();
        let ask: unsafe extern "system" fn(P, IidArg, *mut P) -> Hr = std::mem::transmute(*table);
        let id = Iid { bytes: iid("E9F98FAC-33DB-4A65-BB94-8A82B027AED0") };
        #[cfg(windows)]
        let r = ask(cb, &id, &mut own);
        #[cfg(not(windows))]
        let r = ask(cb, id, &mut own);
        if r != OK || own.is_null() {
            return hr::INVALID;
        }
        CALLBACK.store(own as usize, Ordering::SeqCst);
    }
    OK
}

unsafe extern "system" fn codec_prepare(p: P, pipeline: u32, context: P, queue: P, user: P) -> Hr {
    // SAFETY: an object of ours.
    unsafe { at(p) };
    if pipeline != cc(b"cpub") || !context.is_null() || !queue.is_null() {
        return hr::INVALID;
    }
    if release().0 != Release::Mute {
        let user = user as usize;
        std::thread::spawn(move || {
            if release().0 == Release::MovedLate {
                std::thread::sleep(std::time::Duration::from_millis(1500));
            }
            // SAFETY: this place takes the caller's pointer and a result.
            unsafe { call(callback_places().1, user as P, OK, std::ptr::null_mut()) }
        });
    }
    OK
}

unsafe extern "system" fn config_pipeline(p: P, pipeline: u32, context: P, queue: P) -> Hr {
    // SAFETY: an object of ours.
    unsafe { at(p) };
    if pipeline == cc(b"cpub") && context.is_null() && queue.is_null() { OK } else { hr::INVALID }
}

getter!(config_version, Text, Body::Codec => text_out(release().1));
getter!(config_camera_version, Text, Body::Codec => text_out(release().2));

unsafe extern "system" fn codec_query(p: P, id: IidArg, out: *mut P) -> Hr {
    #[cfg(windows)]
    // SAFETY: the caller passes the identifier's address.
    let bytes = unsafe { (*id).bytes };
    #[cfg(not(windows))]
    let bytes = id.bytes;
    if bytes == iid("267E9866-FB40-4BFB-8BF8-96EA3F7DA36E") {
        // The codec's configuration: another table.
        let c = make(
            &["267E9866-FB40-4BFB-8BF8-96EA3F7DA36E"],
            &[
                (3, config_pipeline as unsafe extern "system" fn(P, u32, P, P) -> Hr as _),
                (12, config_version as unsafe extern "system" fn(P, *mut Text) -> Hr as _),
                (13, config_camera_version as unsafe extern "system" fn(P, *mut Text) -> Hr as _),
            ],
            Body::Codec,
        );
        // SAFETY: where to write.
        unsafe { *out = c };
        return OK;
    }
    // SAFETY: as called.
    unsafe { query(p, id, out) }
}

unsafe extern "system" fn factory_codec(p: P, out: *mut P) -> Hr {
    // SAFETY: an object of ours, and where to write.
    unsafe {
        at(p);
        let (name, callback, prepare) = match release().0 {
            Release::Five | Release::FiveUnnamed => ("558ABA39-B344-4E9B-A484-116CF2A4B5C6", 5, 6),
            Release::Two => ("5A540A06-1B62-4224-ACB0-A2385C6ED649", 4, 5),
            Release::Unknown => ("11111111-2222-3333-4444-555555555555", 9, 10),
            _ => ("C25C15E2-D1D0-4743-9EA8-F21F69751AF3", 7, 8),
        };
        *out = make(
            &[name],
            &[
                (0, codec_query as unsafe extern "system" fn(P, IidArg, *mut P) -> Hr as _),
                (3, codec_open as unsafe extern "system" fn(P, Text, *mut P) -> Hr as _),
                (callback, codec_callback as unsafe extern "system" fn(P, P) -> Hr as _),
                (prepare, codec_prepare as unsafe extern "system" fn(P, u32, P, P, P) -> Hr as _),
            ],
            Body::Codec,
        );
    }
    OK
}

/// The real library loads parts of itself by their bare names, which the system finds only when the
/// one who loads the library has seen to it: so does this one, and it does not start without.
fn loads_its_part() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
        let name: Vec<u16> = crate::part_name().encode_utf16().chain([0]).collect();
        // SAFETY: a zero-terminated name that outlives the call.
        !unsafe { LoadLibraryW(name.as_ptr()) }.is_null()
    }
    #[cfg(not(windows))]
    {
        unsafe extern "C" {
            fn dlopen(name: *const std::ffi::c_char, flags: std::ffi::c_int) -> *mut c_void;
        }
        let name = std::ffi::CString::new(crate::part_name()).unwrap_or_default();
        // SAFETY: a zero-terminated name that outlives the call; 2: everything at once.
        !unsafe { dlopen(name.as_ptr(), 2) }.is_null()
    }
}

/// The library's one entry point.
#[unsafe(no_mangle)]
pub extern "C" fn CreateBlackmagicRawFactoryInstance() -> *mut c_void {
    if release().0 == Release::Broken {
        die("told to go down when loaded");
    }
    while release().0 == Release::Hanging {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
    if !loads_its_part() {
        return std::ptr::null_mut();
    }
    let name = match release().0 {
        Release::Two => "74FEBEDC-12D6-490D-9A77-48F19E8F60CB",
        _ => "78DEEB84-98C9-434A-B7E5-7AACC2988399",
    };
    make(&[name], &[(3, factory_codec as unsafe extern "system" fn(P, *mut P) -> Hr as _)], Body::Factory)
}
