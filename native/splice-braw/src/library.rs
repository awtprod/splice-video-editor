//! The user's own `BlackmagicRawAPI` library, loaded at run time and called through declarations
//! written here from its published documentation. **Every `unsafe` of the bridge is in this file.**
//!
//! The library hands out objects in the shape of COM: a pointer to a table of functions, of which
//! the first three are `QueryInterface`, `AddRef` and `Release`. What sits where after them differs
//! between releases, so [`Library::load`] asks every object for an interface it knows by its
//! identifier before it calls anything, and refuses, in words, a library it does not know:
//!
//! | releases | the codec's interface | what moved |
//! |---|---|---|
//! | before 3.0 | `5A540A06…` | refused: too old |
//! | 3.0 to 5.x | `558ABA39…` | |
//! | 6.0 | `C25C15E2…` | the codec's methods after the fourth, and the callback's |
//!
//! The callback's own identifier did not change with its table, which is why the codec's decides: it
//! changed whenever either table did. The release's *number* decides nothing by itself, because
//! real libraries are known to answer `GetVersion` with "0.0" ([`version_of`]). Only a library that
//! names a number above those known is asked, too, where it calls: [`Library::prove`].

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use splice_raw::bridge::wire::{
    ClipInfo, LibraryInfo, Look, MAX_SIDE, Spare, UPDATE_SPLICE, fits, plain, release_number,
};

/// A result code: below zero is a failure (the numbers differ between systems).
type Code = i32;
type Raw = *mut c_void;

/// A frame the camera dropped while recording is read with this code (`E_UNEXPECTED`, the same
/// number on every system).
const UNEXPECTED: Code = 0x8000_FFFFu32 as i32;

// Interface identifiers, as they are written.
const UNKNOWN: u128 = 0x00000000_0000_0000_C000_000000000046;
const FACTORY: u128 = 0x78DEEB84_98C9_434A_B7E5_7AACC2988399;
const FACTORY_OLD: u128 = 0x74FEBEDC_12D6_490D_9A77_48F19E8F60CB;
const CODEC_3: u128 = 0x558ABA39_B344_4E9B_A484_116CF2A4B5C6;
const CODEC_6: u128 = 0xC25C15E2_D1D0_4743_9EA8_F21F69751AF3;
const CONFIGURATION: u128 = 0x267E9866_FB40_4BFB_8BF8_96EA3F7DA36E;
const CALLBACK: u128 = 0xE9F98FAC_33DB_4A65_BB94_8A82B027AED0;
const CLIP: u128 = 0xA2910203_787B_4BF2_A374_B1A459E2D351;
const FRAME: u128 = 0xA500B253_1808_4EF2_8692_D23C692404EA;
const CLIP_LOOK_3: u128 = 0x1F53C8AE_2295_4C8E_B17F_5931F4F146AC;
const CLIP_LOOK_6: u128 = 0x7E5806E1_40B3_4DAD_8D03_5E294E65AC61;
const FRAME_LOOK: u128 = 0x5F7C5C0F_7138_445A_9D0D_6111B6409D17;
const IMAGE: u128 = 0xD87A0F72_A883_42BB_8488_0089411C5035;

/// Four characters as the library writes them.
const fn four(c: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*c)
}
const CPU: u32 = four(b"cpub");
const RGB_16: u32 = four(b"16il");

/// What differs between the releases this module knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Kind {
    name: &'static str,
    codec: u128,
    clip_look: u128,
    /// The first release with this interface, and the last known to have it (its first two numbers;
    /// any second one for `u32::MAX`).
    generation: u32,
    last: (u32, u32),
    set_callback: usize,
    prepare: usize,
    /// Where the callback is called for a finished picture, and for a prepared pipeline.
    process_complete: usize,
    prepared: usize,
}

const KINDS: [Kind; 2] = [
    Kind {
        name: "6.0",
        codec: CODEC_6,
        clip_look: CLIP_LOOK_6,
        generation: 6,
        last: (6, 0),
        set_callback: 7,
        prepare: 8,
        process_complete: 6,
        prepared: 11,
    },
    Kind {
        name: "3.0 to 5.x",
        codec: CODEC_3,
        clip_look: CLIP_LOOK_3,
        generation: 3,
        last: (5, u32::MAX),
        set_callback: 5,
        prepare: 6,
        process_complete: 5,
        prepared: 10,
    },
];

impl Kind {
    /// Whether a library names a release later than the last known with this interface. One that
    /// names none does not: its codec's identifier says which interface it has.
    fn is_newer(&self, version: &str) -> bool {
        release_number(version).is_some_and(|n| (n[0], n.get(1).copied().unwrap_or(0)) > self.last)
    }
}

// Slots the same in every release known.
const CREATE_CODEC: usize = 3;
const OPEN_CLIP: usize = 3;
const CONFIG_SET_PIPELINE: usize = 3;
const CONFIG_VERSION: usize = 12;
const CONFIG_CAMERA_VERSION: usize = 13;
const CLIP_WIDTH: usize = 3;
const CLIP_HEIGHT: usize = 4;
const CLIP_RATE: usize = 5;
const CLIP_FRAMES: usize = 6;
const CLIP_TIMECODE: usize = 7;
const CLIP_CAMERA: usize = 11;
const CLIP_CLONE_LOOK: usize = 12;
const CLIP_SIDECAR: usize = 15;
const CLIP_READ_FRAME: usize = 18;
const FRAME_INDEX: usize = 3;
const FRAME_CLONE_LOOK: usize = 8;
const FRAME_SET_SCALE: usize = 9;
const FRAME_SET_FORMAT: usize = 11;
const FRAME_DEVELOP: usize = 14;
const JOB_SUBMIT: usize = 3;
const JOB_SET_USER_DATA: usize = 5;
const JOB_USER_DATA: usize = 6;
const LOOK_GET: usize = 3;
const LOOK_SET: usize = 4;
const IMAGE_WIDTH: usize = 3;
const IMAGE_HEIGHT: usize = 4;
const IMAGE_RESOURCE: usize = 5;
const IMAGE_TYPE: usize = 6;
const IMAGE_FORMAT: usize = 7;
const IMAGE_BYTES: usize = 8;

// ---------------------------------------------------------------------------------------------
// What differs between Windows and Linux: identifiers, strings, variants
// ---------------------------------------------------------------------------------------------

/// The 16 bytes of an identifier, in this system's order.
#[repr(C, align(4))]
#[derive(Clone, Copy, PartialEq)]
struct Id([u8; 16]);

impl Id {
    fn of(id: u128) -> Id {
        let mut b = id.to_be_bytes();
        if cfg!(windows) {
            // A GUID is a 32-bit and two 16-bit numbers (little-endian), then eight bytes.
            b[..4].reverse();
            b[4..6].reverse();
            b[6..8].reverse();
        }
        Id(b)
    }
}

/// `QueryInterface` takes the identifier's address on Windows and its bytes, by value, elsewhere.
#[cfg(windows)]
type IdArg = *const Id;
#[cfg(not(windows))]
type IdArg = Id;

#[cfg(windows)]
mod text {
    //! `BSTR`: UTF-16 with its length before it, from the system's allocator. One the library gives
    //! out is ours to free.
    use windows_sys::Win32::Foundation::{SysAllocStringLen, SysFreeString, SysStringLen};

    pub type Str = *const u16;
    pub struct Owned(Str);

    impl Owned {
        pub fn new(s: &std::ffi::OsStr) -> Option<Owned> {
            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<u16> = s.encode_wide().collect();
            // SAFETY: the pointer and length are of a live vector; the answer is checked.
            let p = unsafe { SysAllocStringLen(wide.as_ptr(), wide.len() as u32) };
            (!p.is_null()).then(|| Owned(p))
        }
        pub fn raw(&self) -> Str {
            self.0
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: a BSTR of our own, freed once.
            unsafe { SysFreeString(self.0) };
        }
    }

    /// # Safety
    /// `s` is null or a BSTR.
    pub unsafe fn peek(s: Str) -> String {
        if s.is_null() {
            return String::new();
        }
        // SAFETY: a BSTR holds `SysStringLen` units; no more than 4096 are looked at.
        let units = unsafe { std::slice::from_raw_parts(s, (SysStringLen(s) as usize).min(4096)) };
        String::from_utf16_lossy(units)
    }

    /// # Safety
    /// `s` is null or a BSTR given out by the library, not used afterwards.
    pub unsafe fn take(s: Str) -> String {
        // SAFETY: as the caller promises.
        let text = unsafe { peek(s) };
        // SAFETY: as above; a null pointer is allowed.
        unsafe { SysFreeString(s) };
        text
    }
}

#[cfg(not(windows))]
mod text {
    //! `const char*`: UTF-8 with a zero at the end. One the library gives out stays the library's.
    use std::ffi::{CString, OsStr, c_char};

    pub type Str = *const c_char;
    pub struct Owned(CString);

    impl Owned {
        pub fn new(s: &OsStr) -> Option<Owned> {
            CString::new(s.as_encoded_bytes()).ok().map(Owned)
        }
        pub fn raw(&self) -> Str {
            self.0.as_ptr()
        }
    }

    /// # Safety
    /// `s` is null or a string with a zero at the end.
    pub unsafe fn peek(s: Str) -> String {
        if s.is_null() {
            return String::new();
        }
        // SAFETY: reads up to the zero, and no more than 4096 bytes.
        let len = unsafe { libc::strnlen(s, 4096) };
        // SAFETY: the `len` bytes before the zero were just read.
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(s.cast::<u8>(), len) }).into_owned()
    }

    /// # Safety
    /// As [`peek`].
    pub unsafe fn take(s: Str) -> String {
        // SAFETY: as the caller promises.
        unsafe { peek(s) }
    }
}

#[cfg(windows)]
type Vt = u16;
#[cfg(not(windows))]
type Vt = u32;

/// The type numbers of a [`Variant`].
#[cfg(windows)]
mod vt {
    use super::Vt;
    pub const U8: Vt = 17;
    pub const I16: Vt = 2;
    pub const U16: Vt = 18;
    pub const I32: Vt = 3;
    pub const U32: Vt = 19;
    pub const F32: Vt = 4;
    pub const F64: Vt = 5;
    pub const TEXT: Vt = 8;
}
#[cfg(not(windows))]
mod vt {
    use super::Vt;
    pub const U8: Vt = 1;
    pub const I16: Vt = 2;
    pub const U16: Vt = 3;
    pub const I32: Vt = 4;
    pub const U32: Vt = 5;
    pub const F32: Vt = 6;
    pub const TEXT: Vt = 7;
    pub const F64: Vt = 9;
}

/// The library's value of changing type. On Windows the system's own `VARIANT` (a 16-bit type, three
/// reserved words, 16 bytes of value); elsewhere a 32-bit type and an 8-byte value, 8 bytes in.
#[repr(C)]
#[derive(Clone, Copy)]
struct Variant {
    vt: Vt,
    #[cfg(windows)]
    reserved: [u16; 3],
    #[cfg(not(windows))]
    reserved: u32,
    /// Little-endian, whatever the type: a smaller number is in the first bytes.
    value: u64,
    #[cfg(windows)]
    more: u64,
}

impl Variant {
    fn new(kind: Vt, value: u64) -> Variant {
        #[cfg(windows)]
        return Variant { vt: kind, reserved: [0; 3], value, more: 0 };
        #[cfg(not(windows))]
        Variant { vt: kind, reserved: 0, value }
    }
}

/// A processing attribute's value.
#[derive(Clone, Copy, Debug)]
enum Value<'a> {
    U16(u16),
    I16(i16),
    U32(u32),
    F32(f32),
    Text(&'a str),
}

/// What an attribute reads back as.
#[derive(Clone, Debug, PartialEq)]
enum Got {
    Number(f64),
    Text(String),
}

// ---------------------------------------------------------------------------------------------
// Objects
// ---------------------------------------------------------------------------------------------

/// One reference to an object of the library's, given back when dropped.
struct Object(Raw);

// SAFETY: the library answers on threads of its own and documents its objects for that use; a
// reference count is changed by the object's own functions.
unsafe impl Send for Object {}
// SAFETY: as above.
unsafe impl Sync for Object {}

/// Function `slot` of an object's table.
///
/// # Safety
/// `object` is a live object whose table has a function of type `F` at `slot`: the callers below
/// name slots of interfaces the object was asked for by identifier.
unsafe fn slot<F: Copy>(object: Raw, slot: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
    // SAFETY: an object begins with the address of its table.
    let table = unsafe { *object.cast::<*const *const c_void>() };
    // SAFETY: as the caller promises; a function's address has the size of a pointer (asserted).
    unsafe { std::mem::transmute_copy(&*table.add(slot)) }
}

type Out<T> = unsafe extern "system" fn(Raw, *mut T) -> Code;

impl Object {
    /// Takes over the reference a call gave out (`None`: it gave none).
    ///
    /// # Safety
    /// `p` is null or an object with a reference that is ours.
    unsafe fn own(p: Raw) -> Option<Object> {
        (!p.is_null()).then(|| Object(p))
    }

    /// The same object by another interface, if it has it.
    fn query(&self, id: u128) -> Option<Object> {
        // SAFETY: the borrowed object is live.
        unsafe { query(self.0, id) }
    }

    /// Calls a method that writes one value: `None` when it fails.
    ///
    /// # Safety
    /// The object's table has a function `(self, *mut T) -> Code` at `at`.
    unsafe fn get<T: Default>(&self, at: usize) -> Option<T> {
        // SAFETY: as the caller promises.
        unsafe { get(self.0, at) }
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: slot 2 of every object is `Release`; this reference is ours and ends here.
        unsafe { slot::<unsafe extern "system" fn(Raw) -> u32>(self.0, 2)(self.0) };
    }
}

/// # Safety
/// `object` is live.
unsafe fn query(object: Raw, id: u128) -> Option<Object> {
    let native = Id::of(id);
    #[cfg(windows)]
    let arg: IdArg = &native;
    #[cfg(not(windows))]
    let arg: IdArg = native;
    let mut out = null_mut();
    // SAFETY: slot 0 of every object is `QueryInterface`; `native` outlives the call.
    let code =
        unsafe { slot::<unsafe extern "system" fn(Raw, IdArg, *mut Raw) -> Code>(object, 0)(object, arg, &mut out) };
    // SAFETY: on success the call gave out a reference.
    if code >= 0 { unsafe { Object::own(out) } } else { None }
}

/// # Safety
/// As [`Object::get`], for a live object that is not ours.
unsafe fn get<T: Default>(object: Raw, at: usize) -> Option<T> {
    let mut out = T::default();
    // SAFETY: as the caller promises.
    (unsafe { slot::<Out<T>>(object, at)(object, &mut out) } >= 0).then_some(out)
}

/// A Boolean the library writes: four bytes on Windows, one elsewhere.
#[cfg(windows)]
type Bool = i32;
#[cfg(not(windows))]
type Bool = u8;

/// `VariantClear`, which frees what a variant holds.
type Clear = unsafe extern "system" fn(*mut Variant) -> Code;

// ---------------------------------------------------------------------------------------------
// Frames on their way
// ---------------------------------------------------------------------------------------------

/// A picture as the wire carries it.
pub struct Picture {
    pub index: u64,
    pub width: u32,
    pub height: u32,
    /// 16-bit RGBA, little-endian, opaque.
    pub rgba: Vec<u8>,
    pub unapplied: Vec<String>,
}

/// A frame asked for with [`Clip::ask`] is finished: its number there, and the picture or why not.
pub type Done = (u64, Result<Picture, Miss>);

/// Why there is no picture.
#[derive(Clone, Debug, PartialEq)]
pub enum Miss {
    /// The camera dropped the frame: nothing has failed.
    Dropped,
    Failed(String),
}

/// What the first frame is developed with when nothing is chosen.
#[derive(Clone, Debug, Default)]
struct AsShot {
    iso: Option<u32>,
    kelvin: Option<u32>,
    tint: Option<i32>,
    exposure: Option<f32>,
}

enum Purpose {
    Picture { id: u64, scale: u32, look: Look },
    AsShot(Sender<AsShot>),
}

/// One frame between being asked for and its answer. The library knows it by its number in
/// [`Jobs`], which it carries with its jobs, so the order it answers in does not matter.
struct Wanted {
    index: u64,
    purpose: Purpose,
    clip: ClipInfo,
    clip_look: Option<Arc<Developed>>,
    unapplied: Vec<String>,
    /// Kept until the library has answered: its job, and the look the job develops with.
    job: Option<Object>,
    frame_look: Option<Object>,
}

struct Jobs {
    wanted: Mutex<HashMap<usize, Wanted>>,
    next: AtomicUsize,
    done: Sender<Done>,
    clear: Option<Clear>,
    /// The callback slot a [`Library::prove`] call came back on.
    proof: Mutex<Option<usize>>,
    proved: Condvar,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Jobs {
    fn fail(&self, w: Wanted, why: String) {
        if let Purpose::Picture { id, .. } = w.purpose {
            let _ = self.done.send((id, Err(Miss::Failed(why))));
        }
    }

    fn dropped(&self, w: Wanted) {
        if let Purpose::Picture { id, .. } = w.purpose {
            let _ = self.done.send((id, Err(Miss::Dropped)));
        }
    }

    /// Whether the library has called back where this kind of it does not ([`Library::prove`]).
    fn elsewhere(&self, kind: &Kind) -> bool {
        lock(&self.proof).is_some_and(|at| at != kind.prepared)
    }
}

/// A result code, for words.
fn code(c: Code) -> String {
    format!("error {:08X}", c as u32)
}

// ---------------------------------------------------------------------------------------------
// The callback object
// ---------------------------------------------------------------------------------------------

/// What the library calls when a job is finished: an object in its own shape, made once per process
/// and never freed (the library may still hold it when the process ends).
#[repr(C)]
struct Callback {
    table: *const [*const c_void; SLOTS],
    jobs: Arc<Jobs>,
    kind: Kind,
}

/// More slots than any release known has: a call past the last known one does nothing.
const SLOTS: usize = 24;

/// A value only [`Library::prove`] passes.
static TOKEN: u8 = 0;

fn is_token(p: Raw) -> bool {
    std::ptr::eq(p.cast_const().cast::<u8>(), &raw const TOKEN)
}

/// The jobs behind a callback's `self`.
///
/// # Safety
/// `this` is the [`Callback`] given to the library.
unsafe fn behind<'a>(this: Raw) -> &'a Callback {
    // SAFETY: as the caller promises; it is never freed.
    unsafe { &*this.cast::<Callback>() }
}

unsafe extern "system" fn cb_query(this: Raw, id: IdArg, out: *mut Raw) -> Code {
    #[cfg(windows)]
    const NO_INTERFACE: Code = 0x8000_4002u32 as i32;
    #[cfg(not(windows))]
    const NO_INTERFACE: Code = 0x8000_0004u32 as i32;
    if out.is_null() {
        return NO_INTERFACE;
    }
    #[cfg(windows)]
    // SAFETY: the caller passes an identifier's address.
    let id = unsafe { if id.is_null() { Id::of(UNKNOWN) } else { *id } };
    let ours = id == Id::of(UNKNOWN) || id == Id::of(CALLBACK);
    // SAFETY: checked above; the caller passes where to write.
    unsafe { *out = if ours { this } else { null_mut() } };
    if ours { 0 } else { NO_INTERFACE }
}

/// `AddRef` and `Release`: the object lives as long as the process.
unsafe extern "system" fn cb_count(_this: Raw) -> u32 {
    1
}

/// A method Splice has no use for. (Only numbers are passed, never anything to give back, so
/// nothing is lost by leaving the other arguments unread.)
unsafe extern "system" fn cb_other<const SLOT: usize>(this: Raw, first: Raw) {
    if is_token(first) {
        // SAFETY: `this` is ours.
        let jobs = &unsafe { behind(this) }.jobs;
        *lock(&jobs.proof) = Some(SLOT);
        jobs.proved.notify_all();
    }
}

/// The number a job carries.
///
/// # Safety
/// `job` is null or a live job.
unsafe fn number(job: Raw) -> Option<usize> {
    if job.is_null() {
        return None;
    }
    // SAFETY: a job's `GetUserData` writes the pointer that `SetUserData` was given.
    unsafe { get::<usize>(job, JOB_USER_DATA) }
}

/// A frame has been read: ask for its picture (or note what it would be developed with).
unsafe extern "system" fn cb_read(this: Raw, job: Raw, result: Code, frame: Raw) {
    if is_token(job) {
        // SAFETY: `this` is ours.
        return unsafe { cb_other::<3>(this, job) };
    }
    // SAFETY: `this` is ours; the library passes the job it finished.
    let (cb, n) = unsafe { (behind(this), number(job)) };
    let Some((n, mut w)) = n.and_then(|n| Some((n, lock(&cb.jobs.wanted).remove(&n)?))) else { return };
    // The read job's reference is given back when this function ends.
    let _read = w.job.take();
    let index = w.index;
    if result < 0 || frame.is_null() {
        // (Only this answer, to reading, means a dropped frame: everything else is a failure.)
        if result == UNEXPECTED {
            return cb.jobs.dropped(w);
        }
        return cb.jobs.fail(w, format!("Frame {index} could not be read from the clip ({}).", code(result)));
    }
    // SAFETY: a live frame, borrowed for this call; it is asked for the interface first.
    let Some(frame) = (unsafe { query(frame, FRAME) }) else {
        return cb.jobs.fail(w, "The library gave a frame of a kind Splice does not know.".into());
    };
    // SAFETY: slots of the frame's interface.
    let shown = unsafe { frame.get::<u64>(FRAME_INDEX) };
    if shown != Some(index) {
        return cb.jobs.fail(w, format!("The library read another frame than the one asked for ({index})."));
    }
    let own_look = || {
        // SAFETY: `CloneFrameProcessingAttributes` gives out a new object.
        unsafe { frame.get::<usize>(FRAME_CLONE_LOOK).and_then(|p| Object::own(p as Raw)) }
            .and_then(|o| o.query(FRAME_LOOK))
    };
    let (scale, look) = match &w.purpose {
        Purpose::AsShot(to) => {
            let mut shot = AsShot::default();
            if let Some(l) = own_look() {
                let n = |what| match read_value(&cb.jobs, &l, what) {
                    Some(Got::Number(v)) if v.is_finite() => Some(v),
                    _ => None,
                };
                shot = AsShot {
                    iso: n(four(b"fiso")).map(|v| v as u32),
                    kelvin: n(four(b"wbkv")).map(|v| v as u32),
                    tint: n(four(b"wbtn")).map(|v| v as i32),
                    exposure: n(four(b"expo")).map(|v| v as f32),
                };
            }
            let _ = to.send(shot);
            return;
        }
        Purpose::Picture { scale, look, .. } => (*scale, look.clone()),
    };
    let size = match scale {
        1 => four(b"full"),
        2 => four(b"half"),
        4 => four(b"qrtr"),
        _ => four(b"eith"),
    };
    type Set = unsafe extern "system" fn(Raw, u32) -> Code;
    // SAFETY: slots of the frame's interface.
    let (a, b) = unsafe {
        (slot::<Set>(frame.0, FRAME_SET_SCALE)(frame.0, size), slot::<Set>(frame.0, FRAME_SET_FORMAT)(frame.0, RGB_16))
    };
    if a < 0 || b < 0 {
        let why = format!("Frame {index} cannot be developed at this size ({}).", code(a.min(b)));
        return cb.jobs.fail(w, why);
    }
    if look.clip {
        w.frame_look = own_look();
        let wants: [(&str, u32, Value); 4] = [
            ("iso", four(b"fiso"), Value::U32(look.iso.clamp(0, i64::from(u32::MAX)) as u32)),
            ("exposure", four(b"expo"), Value::F32(look.exposure as f32)),
            ("kelvin", four(b"wbkv"), Value::U32(look.kelvin.clamp(0, i64::from(u32::MAX)) as u32)),
            ("tint", four(b"wbtn"), Value::I16(look.tint.round().clamp(-32768.0, 32767.0) as i16)),
        ];
        for (name, what, value) in wants {
            if !w.frame_look.as_ref().is_some_and(|l| put(&cb.jobs, l, what, value)) {
                w.unapplied.push(name.into());
            }
        }
    }
    let clip_look = w.clip_look.as_ref().map_or(null_mut(), |l| l.look.0);
    let frame_look = w.frame_look.as_ref().map_or(null_mut(), |l| l.0);
    let mut made = null_mut();
    // SAFETY: a slot of the frame's interface; both looks are live objects of the kinds it takes, or
    // null, which it documents as optional.
    let c = unsafe {
        slot::<unsafe extern "system" fn(Raw, Raw, Raw, *mut Raw) -> Code>(frame.0, FRAME_DEVELOP)(
            frame.0, clip_look, frame_look, &mut made,
        )
    };
    // SAFETY: the call gave out a reference, or null.
    let made = unsafe { Object::own(made) };
    let Some(job) = made.filter(|_| c >= 0) else {
        return cb.jobs.fail(w, format!("Frame {index} could not be developed ({}).", code(c)));
    };
    submit(&cb.jobs, n, w, job, "developed");
}

/// Sends a job off. The library may answer before this returns, on another thread or on this one.
fn submit(jobs: &Jobs, n: usize, mut w: Wanted, job: Object, what: &str) {
    let index = w.index;
    let raw = job.0;
    // SAFETY: slots of a job's interface; the number is only ever read back.
    let set = unsafe { slot::<unsafe extern "system" fn(Raw, usize) -> Code>(raw, JOB_SET_USER_DATA)(raw, n) };
    // Kept alive by this reference while it is submitted, by the entry's until it is answered.
    // SAFETY: slot 1 of every object is `AddRef`.
    unsafe { slot::<unsafe extern "system" fn(Raw) -> u32>(raw, 1)(raw) };
    w.job = Some(Object(raw));
    lock(&jobs.wanted).insert(n, w);
    // SAFETY: as above.
    let c = if set < 0 { set } else { unsafe { slot::<unsafe extern "system" fn(Raw) -> Code>(raw, JOB_SUBMIT)(raw) } };
    if c < 0
        && let Some(w) = { lock(&jobs.wanted).remove(&n) }
    {
        jobs.fail(w, format!("Frame {index} could not be {what} ({}).", code(c)));
    }
    drop(job);
}

/// A picture is finished.
unsafe extern "system" fn cb_processed(this: Raw, job: Raw, result: Code, image: Raw) {
    if is_token(job) {
        // SAFETY: `this` is ours.
        let slot = unsafe { behind(this) }.kind.process_complete;
        // SAFETY: as above.
        return unsafe { if slot == 5 { cb_other::<5>(this, job) } else { cb_other::<6>(this, job) } };
    }
    // SAFETY: `this` is ours; the library passes the job it finished.
    let (cb, n) = unsafe { (behind(this), number(job)) };
    let Some(mut w) = n.and_then(|n| lock(&cb.jobs.wanted).remove(&n)) else { return };
    let Purpose::Picture { id, scale, .. } = w.purpose else { return };
    let picture = if result < 0 || image.is_null() {
        Err(format!("Frame {} could not be developed ({}).", w.index, code(result)))
    } else {
        // SAFETY: the image is the library's, live for this call.
        unsafe { copy(image, &w.clip, scale, w.index) }
    };
    let unapplied = std::mem::take(&mut w.unapplied);
    let _ = cb.jobs.done.send((id, picture.map(|p| Picture { unapplied, ..p }).map_err(Miss::Failed)));
}

/// Copies a finished picture out, once everything it says about itself is what was asked for.
///
/// # Safety
/// `image` is a live object.
unsafe fn copy(image: Raw, clip: &ClipInfo, scale: u32, index: u64) -> Result<Picture, String> {
    // SAFETY: as the caller promises; asked for the interface before anything else.
    let Some(image) = (unsafe { query(image, IMAGE) }) else {
        return Err("The library gave a picture of a kind Splice does not know.".into());
    };
    // SAFETY: slots of the picture's interface.
    let (w, h, kind, format, bytes, at) = unsafe {
        (
            image.get::<u32>(IMAGE_WIDTH).unwrap_or(0),
            image.get::<u32>(IMAGE_HEIGHT).unwrap_or(0),
            image.get::<u32>(IMAGE_TYPE).unwrap_or(0),
            image.get::<u32>(IMAGE_FORMAT).unwrap_or(0),
            image.get::<u32>(IMAGE_BYTES).unwrap_or(0),
            image.get::<usize>(IMAGE_RESOURCE).unwrap_or(0) as *const u8,
        )
    };
    // It can be larger than asked: from today's cameras there is no eighth, and the library gives a
    // quarter for it, without a word. (So say real clips; its documentation does not.)
    let by = [1, 2, 4, 8].into_iter().filter(|by| scale.is_multiple_of(*by)).find(|by| fits(clip, scale / by, w, h));
    let Some(by) = by else {
        return Err(format!(
            "Frame {index} came as a picture of {w}×{h}, which is not this clip's ({}×{}) at 1/{scale}.",
            clip.width, clip.height
        ));
    };
    let need = u64::from(w) * u64::from(h) * 6;
    if kind != CPU || format != RGB_16 || at.is_null() || u64::from(bytes) < need {
        return Err(format!("Frame {index} came in a form Splice did not ask for."));
    }
    // SAFETY: the library says its picture has at least `need` bytes there, in ordinary memory, and
    // it lives until this call ends.
    let rgb = unsafe { std::slice::from_raw_parts(at, need as usize) };
    let (width, height) = (w.div_ceil(by), h.div_ceil(by));
    let rgba = if by == 1 { opaque(rgb) } else { opaque(&smaller(rgb, w as usize, by as usize)) };
    Ok(Picture { index, width, height, rgba, unapplied: Vec::new() })
}

/// 16-bit RGB, `width` across, with each square of `by` pixels a side (at the right and at the bottom
/// what there is of one) made one pixel, their mean.
fn smaller(rgb: &[u8], width: usize, by: usize) -> Vec<u8> {
    let rows: Vec<&[u8]> = rgb.chunks_exact(width * 6).collect();
    let mut out = Vec::with_capacity(rows.len().div_ceil(by) * width.div_ceil(by) * 6);
    for rows in rows.chunks(by) {
        for x in (0..width).step_by(by) {
            let (across, mut sum) = ((width - x).min(by), [0u32; 3]);
            for row in rows {
                for pixel in row[x * 6..(x + across) * 6].as_chunks::<6>().0 {
                    for (sum, v) in sum.iter_mut().zip(pixel.as_chunks::<2>().0) {
                        *sum += u32::from(u16::from_le_bytes(*v));
                    }
                }
            }
            let of = (across * rows.len()) as u32;
            sum.iter().for_each(|s| out.extend_from_slice(&(((s + of / 2) / of) as u16).to_le_bytes()));
        }
    }
    out
}

/// The memory of the pictures that have been sent.
pub static SPARE: Spare = Spare::new(2);

/// 16-bit RGB with a full alpha beside it. A large picture is shared between a few threads: at 6K
/// this is the time of a frame on one.
fn opaque(rgb: &[u8]) -> Vec<u8> {
    const PART: usize = 1 << 20;
    let mut rgba = SPARE.take(rgb.len() / 6 * 8);
    let fill = |to: &mut [u8], from: &[u8]| {
        for (to, from) in to.as_chunks_mut::<8>().0.iter_mut().zip(from.as_chunks::<6>().0) {
            to[..6].copy_from_slice(from);
            to[6..].fill(0xFF);
        }
    };
    let threads = (rgb.len() / 6).div_ceil(PART).clamp(1, 6);
    let part = (rgb.len() / 6).div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (to, from) in rgba.chunks_mut(part * 8).zip(rgb.chunks(part * 6)) {
            if threads == 1 {
                fill(to, from);
            } else {
                s.spawn(move || fill(to, from));
            }
        }
    });
    rgba
}

// ---------------------------------------------------------------------------------------------
// Looks (processing attributes)
// ---------------------------------------------------------------------------------------------

type Attribute = unsafe extern "system" fn(Raw, u32, *mut Variant) -> Code;

/// An attribute's value now.
fn read_value(jobs: &Jobs, look: &Object, what: u32) -> Option<Got> {
    let mut v = Variant::new(0, 0);
    // SAFETY: slot 3 of both kinds of look reads one attribute into a variant.
    if unsafe { slot::<Attribute>(look.0, LOOK_GET)(look.0, what, &mut v) } < 0 {
        return None;
    }
    let b = v.value.to_le_bytes();
    let got = match v.vt {
        vt::U8 => Some(Got::Number(f64::from(b[0]))),
        vt::I16 => Some(Got::Number(f64::from(i16::from_le_bytes([b[0], b[1]])))),
        vt::U16 => Some(Got::Number(f64::from(u16::from_le_bytes([b[0], b[1]])))),
        vt::I32 => Some(Got::Number(f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])))),
        vt::U32 => Some(Got::Number(f64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])))),
        vt::F32 => Some(Got::Number(f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])))),
        vt::F64 => Some(Got::Number(f64::from_le_bytes(b))),
        // SAFETY: the library says the value is a string of this system's kind (still the
        // variant's: cleared below).
        vt::TEXT => Some(Got::Text(unsafe { text::peek(v.value as usize as text::Str) })),
        _ => None,
    };
    if let Some(clear) = jobs.clear {
        // SAFETY: a variant the library filled in, cleared once.
        unsafe { clear(&mut v) };
    }
    got
}

/// Sets an attribute; true only when it then reads back as what was set.
fn put(jobs: &Jobs, look: &Object, what: u32, value: Value) -> bool {
    let words = match value {
        Value::Text(t) => match text::Owned::new(std::ffi::OsStr::new(t)) {
            Some(o) => Some(o),
            None => return false,
        },
        _ => None,
    };
    let mut v = match value {
        Value::U16(n) => Variant::new(vt::U16, u64::from(n)),
        Value::I16(n) => Variant::new(vt::I16, u64::from(n as u16)),
        Value::U32(n) => Variant::new(vt::U32, u64::from(n)),
        Value::F32(n) => Variant::new(vt::F32, u64::from(n.to_bits())),
        Value::Text(_) => Variant::new(vt::TEXT, words.as_ref().map_or(0, |o| o.raw() as usize as u64)),
    };
    // SAFETY: slot 4 of both kinds of look sets one attribute from a variant; a string in it lives
    // until this function ends and stays ours.
    if unsafe { slot::<Attribute>(look.0, LOOK_SET)(look.0, what, &mut v) } < 0 {
        return false;
    }
    let near = |n: f64, want: f64| (n - want).abs() < 1e-3;
    match (read_value(jobs, look, what), value) {
        (Some(Got::Number(n)), Value::U16(w)) => near(n, f64::from(w)),
        (Some(Got::Number(n)), Value::I16(w)) => near(n, f64::from(w)),
        (Some(Got::Number(n)), Value::U32(w)) => near(n, f64::from(w)),
        (Some(Got::Number(n)), Value::F32(w)) => near(n, f64::from(w)),
        (Some(Got::Text(t)), Value::Text(w)) => t == w,
        _ => false,
    }
}

/// A clip's look with a colour space, gamma and highlight recovery set, and what it did not take.
struct Developed {
    look: Object,
    unapplied: Vec<String>,
}

/// The library's name for a colour space, and whether it means its fifth colour science.
fn gamut(space: &str) -> Option<(&'static str, bool)> {
    Some(match space {
        "bmd_wide_gamut_gen5" => ("Blackmagic Design", true),
        "rec709" | "linear" => ("Rec.709", false),
        "rec2020" => ("Rec.2020", false),
        _ => return None,
    })
}

fn gamma(name: &str) -> Option<(&'static str, bool)> {
    Some(match name {
        "bmd_film_gen5" => ("Blackmagic Design Film", true),
        "bmd_extended_video" => ("Blackmagic Design Extended Video", false),
        "rec709" => ("Rec.709", false),
        "linear" => ("Linear", false),
        _ => return None,
    })
}

fn develop(jobs: &Jobs, look: Object, want: &Look) -> Developed {
    let mut unapplied = Vec::new();
    let set = |what: &[u8; 4], v: Value| put(jobs, &look, four(what), v);
    let (space, curve) = (gamut(&want.color_space), gamma(&want.gamma));
    // The colour science first: which names the others take depends on it.
    let science = !(space.is_some_and(|s| s.1) || curve.is_some_and(|c| c.1)) || set(b"csgn", Value::U16(5));
    let curve_set = curve.is_some_and(|(name, five)| set(b"gama", Value::Text(name)) && (science || !five));
    let space_set = space.is_some_and(|(name, five)| set(b"gamt", Value::Text(name)) && (science || !five));
    // Whatever else would change the picture's colours after that is switched off where it is on: a
    // table (LUT) in the clip or its sidecar, and, for a log picture, the squeezing of its gamut.
    let table = match read_value(jobs, &look, four(b"lutm")) {
        Some(Got::Text(t)) if t != "Disabled" => set(b"lutm", Value::Text("Disabled")),
        _ => true,
    };
    let squeeze = match read_value(jobs, &look, four(b"gace")) {
        Some(Got::Number(n)) if n != 0.0 && want.gamma == "bmd_film_gen5" => set(b"gace", Value::U16(0)),
        _ => true,
    };
    for (taken, name) in
        [(space_set, "colorSpace"), (curve_set, "gamma"), (table, "clipLut"), (squeeze, "gamutCompression")]
    {
        if !taken {
            unapplied.push(name.to_owned());
        }
    }
    if want.clip && !set(b"hlry", Value::U16(u16::from(want.highlight_recovery))) {
        unapplied.push("highlightRecovery".to_owned());
    }
    Developed { look, unapplied }
}

// ---------------------------------------------------------------------------------------------
// The library and its clip
// ---------------------------------------------------------------------------------------------

/// The loaded library with one codec. It stays loaded, and its objects stay, until the process ends
/// ([`leave`]).
pub struct Library {
    codec: Object,
    kind: Kind,
    jobs: Arc<Jobs>,
    pub info: LibraryInfo,
}

pub struct Clip {
    clip: Object,
    pub info: ClipInfo,
    kind: Kind,
    jobs: Arc<Jobs>,
    /// The last looks made, newest last.
    looks: Vec<(Look, Arc<Developed>)>,
}

const TOO_OLD: &str = "This Blackmagic RAW library is from before version 3.0, which Splice does not use.";

impl Library {
    /// Loads the library at `path` (a full path) and makes sure of every table that will be called
    /// through. Finished frames go to `done`. `silent`: it is known not to answer [`Library::prove`],
    /// which is not waited for then.
    pub fn load(path: &Path, done: Sender<Done>, silent: bool) -> Result<Library, String> {
        if !path.is_absolute() {
            return Err("The Blackmagic RAW library must be named by its full path.".into());
        }
        // Said the same way on every system, whether the file is gone or its folder is.
        if std::fs::metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return Err("The Blackmagic RAW library cannot be loaded: it is not there any more.".into());
        }
        let (create, clear) = system::load(path)?;
        // SAFETY: the library's documented entry point: no arguments, gives out a factory or null.
        let factory =
            unsafe { Object::own(create()) }.ok_or("The Blackmagic RAW library did not start (it gave no factory).")?;
        let Some(factory) = factory.query(FACTORY) else {
            return Err(if factory.query(FACTORY_OLD).is_some() { TOO_OLD.into() } else { unknown("") });
        };
        // SAFETY: a slot of the factory's interface, the same in every release known.
        let codec = unsafe { factory.get::<usize>(CREATE_CODEC).and_then(|p| Object::own(p as Raw)) }
            .ok_or("The Blackmagic RAW library did not start (it gave no codec).")?;
        let config = codec.query(CONFIGURATION);
        let version = config.as_ref().map(version_of).unwrap_or_default();
        let found = KINDS.iter().find_map(|k| Some((*k, codec.query(k.codec)?)));
        let Some((kind, codec)) = found else {
            return Err(unknown(&version));
        };
        let config = config.ok_or_else(|| unknown(&version))?;
        // SAFETY: a slot of the configuration's interface. The processor needs neither a context nor
        // a queue (documented as null).
        let c = unsafe {
            slot::<unsafe extern "system" fn(Raw, u32, Raw, Raw) -> Code>(config.0, CONFIG_SET_PIPELINE)(
                config.0,
                CPU,
                null_mut(),
                null_mut(),
            )
        };
        if c < 0 {
            return Err(format!("The Blackmagic RAW library cannot develop on this processor ({}).", code(c)));
        }
        let jobs = Arc::new(Jobs {
            wanted: Mutex::default(),
            next: AtomicUsize::new(1),
            done,
            clear,
            proof: Mutex::new(None),
            proved: Condvar::new(),
        });
        let callback = Box::into_raw(Box::new(Callback { table: table(&kind), jobs: jobs.clone(), kind }));
        // SAFETY: the codec's `SetCallback`, at this release's slot, takes an object of the
        // callback's interface; this one is never freed.
        let c = unsafe {
            slot::<unsafe extern "system" fn(Raw, Raw) -> Code>(codec.0, kind.set_callback)(codec.0, callback.cast())
        };
        if c < 0 {
            return Err(format!("The Blackmagic RAW library did not start ({}).", code(c)));
        }
        let info = LibraryInfo {
            version: plain(&version),
            interface: kind.name.into(),
            generation: kind.generation,
            silent: false,
        };
        let mut library = Library { codec, kind, jobs, info };
        if kind.is_newer(&version) {
            library.info.silent = !library.prove(if silent { Duration::ZERO } else { Duration::from_secs(1) });
            if library.jobs.elsewhere(&kind) {
                return Err(unknown(&version));
            }
        }
        Ok(library)
    }

    /// A release later than those known is asked a harmless question first: preparing the processor
    /// (documented: nothing to pass) is answered through the callback's last method. An answer in any
    /// other place means that the callback's table has changed: [`Jobs::elsewhere`], and the library
    /// is not used.
    ///
    /// No answer, or a refusal, says nothing about the table, so it refuses nothing: the method is
    /// described for graphics processors, and no public program is known that calls it for this
    /// one. What stands against a changed table then is the codec's identifier, which has changed
    /// with every change so far; that every place of the callback's table has a function of ours
    /// which touches nothing; and that a picture is only taken for a job Splice has asked for. What
    /// is left to go wrong is a clip that gives no pictures, which is said, never a wrong one.
    ///
    /// False: no answer came within `wait`.
    fn prove(&self, wait: Duration) -> bool {
        *lock(&self.jobs.proof) = None;
        // SAFETY: `PreparePipeline` at this kind's slot, with the codec's current pipeline and null
        // for the context and queue, as documented; the last argument is only handed back.
        let c =
            unsafe {
                slot::<unsafe extern "system" fn(Raw, u32, Raw, Raw, *const u8) -> Code>(
                    self.codec.0,
                    self.kind.prepare,
                )(self.codec.0, CPU, null_mut(), null_mut(), &raw const TOKEN)
            };
        if c < 0 {
            // (Said at once every time: there is nothing to wait for.)
            return true;
        }
        let seen = lock(&self.jobs.proof);
        // (An answer that comes later still counts: every frame looks at it.)
        let got = self.jobs.proved.wait_timeout_while(seen, wait, |s| s.is_none());
        got.unwrap_or_else(PoisonError::into_inner).0.is_some()
    }

    /// Opens a clip. Its `.sidecar`, if there is one beside it, is read by the library itself.
    pub fn open(&self, path: &Path) -> Result<Clip, String> {
        let name = text::Owned::new(path.as_os_str()).ok_or("The clip's path cannot be passed on.")?;
        let mut out = null_mut();
        // SAFETY: the codec's `OpenClip`, the same slot in every release known; the string lives
        // until the call ends.
        let c = unsafe {
            slot::<unsafe extern "system" fn(Raw, text::Str, *mut Raw) -> Code>(self.codec.0, OPEN_CLIP)(
                self.codec.0,
                name.raw(),
                &mut out,
            )
        };
        // SAFETY: the call gave out a reference, or null.
        let clip = unsafe { Object::own(out) }.filter(|_| c >= 0);
        let clip = clip.ok_or_else(|| format!("The Blackmagic RAW library cannot open this clip ({}).", code(c)))?;
        let clip = clip.query(CLIP).ok_or("The library gave a clip of a kind Splice does not know.")?;
        // SAFETY: slots of the clip's interface.
        let (width, height, rate, frames, sidecar) = unsafe {
            (
                clip.get::<u32>(CLIP_WIDTH).unwrap_or(0),
                clip.get::<u32>(CLIP_HEIGHT).unwrap_or(0),
                clip.get::<f32>(CLIP_RATE).unwrap_or(0.0),
                clip.get::<u64>(CLIP_FRAMES).unwrap_or(0),
                clip.get::<Bool>(CLIP_SIDECAR).unwrap_or(0) != 0,
            )
        };
        if width > MAX_SIDE || height > MAX_SIDE {
            return Err(format!("Its pictures are {width}×{height}, larger than Splice can draw ({MAX_SIDE} a side)."));
        }
        if width < 16 || height < 16 || frames == 0 || frames > 1 << 32 || !(0.5..=2000.0).contains(&rate) {
            return Err("The clip says nothing usable about its size, rate or length.".into());
        }
        let words = |s: String| Some(plain(&s)).filter(|s| !s.is_empty());
        let mut at = null();
        // SAFETY: `GetTimecodeForFrame` takes a frame number and writes a string of the library's.
        let c = unsafe {
            slot::<unsafe extern "system" fn(Raw, u64, *mut text::Str) -> Code>(clip.0, CLIP_TIMECODE)(
                clip.0, 0, &mut at,
            )
        };
        // SAFETY: a string the library just gave out, or null.
        let timecode = (c >= 0).then(|| unsafe { text::take(at) }).and_then(words);
        // SAFETY: as above.
        let camera = unsafe { clip.get::<usize>(CLIP_CAMERA).map(|s| text::take(s as text::Str)) }.and_then(words);
        let info = ClipInfo { width, height, rate, frames, timecode, camera, sidecar, ..ClipInfo::default() };
        let mut clip = Clip { clip, info, kind: self.kind, jobs: self.jobs.clone(), looks: Vec::new() };
        let shot = clip.as_shot();
        clip.info =
            ClipInfo { iso: shot.iso, kelvin: shot.kelvin, tint: shot.tint, exposure: shot.exposure, ..clip.info };
        Ok(clip)
    }
}

fn unknown(version: &str) -> String {
    let v = plain(version);
    let what = if v.is_empty() { String::new() } else { format!(" ({v})") };
    format!(
        "This Blackmagic RAW library{what} is of a version Splice does not know yet, so it is not used. Splice knows 3.0 to 6.0. {UPDATE_SPLICE}"
    )
}

/// The release a library names, for people; empty when it names none. `GetVersion` is said to be
/// answered with "0.0" by the real 5.0 and 6.0 libraries (braw-rs, `src/lib.rs`), which is no
/// release: then the version of its camera support, whose number is the release's, counts.
fn version_of(config: &Object) -> String {
    let named = |slot| {
        // SAFETY: a slot of the configuration's interface, which writes a string; both methods are
        // the same in every release from 3.0 on.
        let v = unsafe { config.get::<usize>(slot).map(|s| text::take(s as text::Str)) }.unwrap_or_default();
        release_number(&v).is_some().then_some(v)
    };
    named(CONFIG_VERSION).or_else(|| named(CONFIG_CAMERA_VERSION)).unwrap_or_default()
}

/// The callback's functions, in the places this kind of library calls them at.
fn table(kind: &Kind) -> *const [*const c_void; SLOTS] {
    macro_rules! others {
        ($($n:literal)*) => { [$(cb_other::<$n> as unsafe extern "system" fn(Raw, Raw) as *const c_void),*] };
    }
    let mut t = others!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23);
    type Finished = unsafe extern "system" fn(Raw, Raw, Code, Raw);
    t[0] = cb_query as unsafe extern "system" fn(Raw, IdArg, *mut Raw) -> Code as *const c_void;
    t[1] = cb_count as unsafe extern "system" fn(Raw) -> u32 as *const c_void;
    t[2] = t[1];
    t[3] = cb_read as Finished as *const c_void;
    t[kind.process_complete] = cb_processed as Finished as *const c_void;
    Box::into_raw(Box::new(t))
}

impl Clip {
    fn read(&self, index: u64) -> Result<Object, String> {
        let mut out = null_mut();
        // SAFETY: a slot of the clip's interface.
        let c = unsafe {
            slot::<unsafe extern "system" fn(Raw, u64, *mut Raw) -> Code>(self.clip.0, CLIP_READ_FRAME)(
                self.clip.0,
                index,
                &mut out,
            )
        };
        // SAFETY: the call gave out a reference, or null.
        unsafe { Object::own(out) }
            .filter(|_| c >= 0)
            .ok_or_else(|| format!("Frame {index} could not be read from the clip ({}).", code(c)))
    }

    fn start(&self, index: u64, purpose: Purpose, clip_look: Option<Arc<Developed>>) -> Result<(), String> {
        let job = self.read(index)?;
        let n = self.jobs.next.fetch_add(1, Ordering::Relaxed);
        let unapplied = clip_look.as_ref().map(|l| l.unapplied.clone()).unwrap_or_default();
        let clip = self.info.clone();
        let w = Wanted { index, purpose, clip, clip_look, unapplied, job: None, frame_look: None };
        submit(&self.jobs, n, w, job, "read");
        Ok(())
    }

    fn as_shot(&self) -> AsShot {
        let (to, from) = std::sync::mpsc::channel();
        if self.start(0, Purpose::AsShot(to), None).is_err() {
            return AsShot::default();
        }
        // (A clip whose first frame cannot be read says nothing about itself, and opens.)
        from.recv_timeout(Duration::from_secs(10)).unwrap_or_default()
    }

    /// Asks for a frame; [`Done`] `id` answers.
    pub fn ask(&mut self, id: u64, index: u64, scale: u32, look: &Look) -> Result<(), String> {
        if index >= self.info.frames {
            return Err(format!("The clip has no frame {index}."));
        }
        if self.jobs.elsewhere(&self.kind) {
            return Err(unknown(""));
        }
        if ![1, 2, 4, 8].contains(&scale) {
            return Err("There is no such picture size.".into());
        }
        // The frame's own values make no other clip look.
        let key = Look { iso: 0, exposure: 0.0, kelvin: 0, tint: 0.0, ..look.clone() };
        let clip_look = match self.looks.iter().find(|(k, _)| *k == key) {
            Some((_, l)) => l.clone(),
            None => {
                // SAFETY: `CloneClipProcessingAttributes` gives out a new object, asked for this
                // kind's interface before it is used.
                let own = unsafe { self.clip.get::<usize>(CLIP_CLONE_LOOK).and_then(|p| Object::own(p as Raw)) }
                    .and_then(|o| o.query(self.kind.clip_look))
                    .ok_or("The library gave no settings for this clip.")?;
                let made = Arc::new(develop(&self.jobs, own, &key));
                if self.looks.len() >= 4 {
                    self.looks.remove(0);
                }
                self.looks.push((key, made.clone()));
                made
            }
        };
        self.start(index, Purpose::Picture { id, scale, look: look.clone() }, Some(clip_look))
    }
}

// ---------------------------------------------------------------------------------------------
// The process
// ---------------------------------------------------------------------------------------------

pub use system::{leave, take_output};

type Create = unsafe extern "C" fn() -> Raw;

#[cfg(windows)]
mod system {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsHandle, AsRawHandle};
    use std::path::Path;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    use windows_sys::Win32::System::Console::{STD_OUTPUT_HANDLE, SetStdHandle};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        AddDllDirectory, GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LOAD_LIBRARY_SEARCH_USER_DIRS, LoadLibraryExW, SetDefaultDllDirectories,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

    use super::{Clear, Code, Create, Variant};

    fn wide(p: &std::ffi::OsStr) -> Vec<u16> {
        p.encode_wide().chain([0]).collect()
    }

    /// The system's own `VariantClear`, for the library's variants (they are the system's).
    unsafe extern "system" fn clear(v: *mut Variant) -> Code {
        // SAFETY: `Variant` is laid out as the system's (see it); the caller passes a live one.
        unsafe { windows_sys::Win32::System::Variant::VariantClear(v.cast()) }
    }

    /// Loads the library with a closed search list: what it needs, and the parts it loads later,
    /// come from its own folder or the system's, never from the current folder, `PATH` or Splice's.
    pub fn load(path: &Path) -> Result<(Create, Option<Clear>), String> {
        let folder = path.parent().ok_or("The Blackmagic RAW library is in no folder.")?;
        let (file, folder) = (wide(path.as_os_str()), wide(folder.as_os_str()));
        // SAFETY: plain calls on zero-terminated strings that outlive them; every answer that
        // matters is checked. The entry point's type is the documented one.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
            if SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_USER_DIRS) == 0
                || AddDllDirectory(folder.as_ptr()).is_null()
            {
                return Err(format!("Windows refused the library's folder (error {}).", GetLastError()));
            }
            CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32);
            let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;
            let module = LoadLibraryExW(file.as_ptr(), null_mut(), flags);
            if module.is_null() {
                return Err(format!("The Blackmagic RAW library cannot be loaded (Windows error {}).", GetLastError()));
            }
            let create = GetProcAddress(module, c"CreateBlackmagicRawFactoryInstance".as_ptr().cast())
                .ok_or("This is not a Blackmagic RAW library (it has no CreateBlackmagicRawFactoryInstance).")?;
            Ok((std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(create), Some(clear)))
        }
    }

    /// The standard output, for this program alone: what the library may print goes to the standard
    /// error from here on, never between two messages.
    pub fn take_output() -> std::io::Result<std::fs::File> {
        let own = std::io::stdout().as_handle().try_clone_to_owned()?;
        // SAFETY: the C runtime's output is pointed at its error output, and so is the system's
        // record of it (a runtime of the library's own reads that when it starts).
        unsafe {
            libc::dup2(2, 1);
            SetStdHandle(STD_OUTPUT_HANDLE, std::io::stderr().as_raw_handle());
        }
        Ok(own.into())
    }

    /// Ends the process at once, without the library's own ending (its threads may still run).
    pub fn leave(code: i32) -> ! {
        // SAFETY: ends this very process.
        unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
        std::process::abort()
    }
}

#[cfg(unix)]
mod system {
    use std::ffi::CStr;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use super::{Clear, Create};

    fn last_error() -> String {
        // SAFETY: `dlerror` gives a string that lives until the next call of its kind.
        let s = unsafe { libc::dlerror() };
        // SAFETY: as above.
        if s.is_null() { String::new() } else { unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned() }
    }

    /// Loads the library. Its folder is this process's only library path (Splice starts the bridge
    /// so), where it finds the parts it loads later by name.
    pub fn load(path: &Path) -> Result<(Create, Option<Clear>), String> {
        if cfg!(not(target_os = "linux")) {
            return Err("Splice uses the Blackmagic RAW library on Windows and Linux only so far.".into());
        }
        let file =
            std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| "The library's path is unusable.")?;
        // SAFETY: a zero-terminated full path; the answer is checked. Its symbols are shown to the
        // parts it loads, as its publisher's own loader does.
        let module = unsafe { libc::dlopen(file.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
        if module.is_null() {
            // The system's words say what is missing; they need not say where the user keeps it.
            let folder = path.parent().map(|p| format!("{}/", p.display())).unwrap_or_default();
            let why = last_error().replace(&folder, "");
            return Err(format!("The Blackmagic RAW library cannot be loaded: {why}"));
        }
        // SAFETY: a live module and zero-terminated names.
        let (create, clear) = unsafe {
            (
                libc::dlsym(module, c"CreateBlackmagicRawFactoryInstance".as_ptr()),
                libc::dlsym(module, c"VariantClear".as_ptr()),
            )
        };
        if create.is_null() {
            return Err("This is not a Blackmagic RAW library (it has no CreateBlackmagicRawFactoryInstance).".into());
        }
        // SAFETY: the documented types of the two functions; a null `VariantClear` becomes `None`.
        unsafe {
            Ok((
                std::mem::transmute::<*mut libc::c_void, Create>(create),
                std::mem::transmute::<*mut libc::c_void, Option<Clear>>(clear),
            ))
        }
    }

    /// The standard output, for this program alone: what the library may print goes to the standard
    /// error from here on, never between two messages.
    pub fn take_output() -> std::io::Result<std::fs::File> {
        let own: OwnedFd = std::io::stdout().as_fd().try_clone_to_owned()?;
        // SAFETY: two standard descriptors of this process. No crash dump is left behind either: it
        // would hold the user's pictures.
        unsafe {
            libc::dup2(2, 1);
            let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            libc::setrlimit(libc::RLIMIT_CORE, &none);
            // Whoever started it (Splice's watcher) goes: so does this, even while the library hangs.
            #[cfg(target_os = "linux")]
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            // A picture is up to hundreds of megabytes: fewer, longer steps through the pipe. (The
            // system may say no: then it stays as it was.)
            #[cfg(target_os = "linux")]
            libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&own), libc::F_SETPIPE_SZ, 1 << 20);
        }
        Ok(own.into())
    }

    /// Ends the process at once, without the library's own ending (its threads may still run).
    pub fn leave(code: i32) -> ! {
        // SAFETY: ends this very process.
        unsafe { libc::_exit(code) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_gets_its_alpha_whole_or_in_parts() {
        for pixels in [1usize, 1000, (1 << 20) + 7, (3 << 20) + 1] {
            let rgb: Vec<u8> = (0..pixels * 6).map(|i| (i % 251) as u8).collect();
            let rgba = opaque(&rgb);
            assert_eq!(rgba.len(), pixels * 8);
            let right =
                |i: usize| rgba[i * 8..i * 8 + 6] == rgb[i * 6..i * 6 + 6] && rgba[i * 8 + 6..i * 8 + 8] == [255; 2];
            assert!((0..pixels).all(right), "{pixels}");
        }
    }

    #[test]
    fn identifiers_are_laid_out_as_the_system_reads_them() {
        let id = Id::of(0x78DEEB84_98C9_434A_B7E5_7AACC2988399);
        let want: [u8; 16] = if cfg!(windows) {
            [0x84, 0xEB, 0xDE, 0x78, 0xC9, 0x98, 0x4A, 0x43, 0xB7, 0xE5, 0x7A, 0xAC, 0xC2, 0x98, 0x83, 0x99]
        } else {
            [0x78, 0xDE, 0xEB, 0x84, 0x98, 0xC9, 0x43, 0x4A, 0xB7, 0xE5, 0x7A, 0xAC, 0xC2, 0x98, 0x83, 0x99]
        };
        assert_eq!(id.0, want);
        assert_eq!(
            (size_of::<Variant>(), std::mem::offset_of!(Variant, value)),
            (if cfg!(windows) { 24 } else { 16 }, 8)
        );
        assert_eq!((four(b"16il"), four(b"qrtr")), (0x3136_696C, 0x7172_7472));
    }

    #[test]
    fn only_a_release_above_the_known_ones_is_asked_for_a_proof() {
        for (version, six, three) in [
            ("6.0", false, true),
            ("6.0.1", false, true),
            ("6.1", true, true),
            ("7.0", true, true),
            ("5.1", false, false),
            ("5.99", false, false),
            ("3.0.1", false, false),
            ("2.8", false, false),
            // No number: the codec's identifier is what is believed.
            ("", false, false),
            ("0.0", false, false),
            ("beta", false, false),
        ] {
            assert_eq!((KINDS[0].is_newer(version), KINDS[1].is_newer(version)), (six, three), "{version:?}");
        }
    }
}
