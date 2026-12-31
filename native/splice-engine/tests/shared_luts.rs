//! A LUT on many items is held once and looked at once: an edit's cost does not grow with it.
//! Measured in bytes allocated, not in time. (Its own binary: a counting allocator, which counts
//! only on the thread that asks. It tests `splice-model`, which forbids the unsafe code that
//! takes.)

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use serde_json::{Value, json};
use splice_model::edit::ops::Ctx;
use splice_model::edit::project_ops::{ClipLook, MediaInput, set_clip_look, set_media_inputs};
use splice_model::input_color::InputColor;
use splice_model::migrate::{ImportOptions, import_reference, validate_native};
use splice_model::schema::Lut;
use splice_model::{MediaId, Time, ValidProject};

struct Counting;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: every call is forwarded unchanged to the system allocator; the counters are
// const-initialised thread locals, which never allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.with(|c| c.get()) {
            BYTES.with(|c| c.set(c.get() + layout.size()));
        }
        // SAFETY: the caller's layout contract is passed through.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System.alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn bytes<T>(f: impl FnOnce() -> T) -> (T, usize) {
    BYTES.with(|c| c.set(0));
    COUNTING.with(|c| c.set(true));
    let out = f();
    COUNTING.with(|c| c.set(false));
    (out, BYTES.with(|c| c.get()))
}

const ITEMS: usize = 12;

fn lut(size: usize) -> Lut {
    let n = size * size * size * 3;
    let data: Vec<f64> = (0..n).map(|i| i as f64 / n as f64).collect();
    serde_json::from_value(json!({"size": size, "data": data})).unwrap()
}

/// `ITEMS` picture files with a clip of each; `item` and `clip` are added to every one.
fn project(item: &Value, clip: &Value) -> Value {
    let merged = |mut v: Value, more: &Value| {
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v
    };
    let media: Vec<Value> = (0..ITEMS)
        .map(|i| {
            let m = json!({"id": format!("m{i}"), "name": format!("M{i}"), "src": format!("m{i}.mov"),
                           "type": "video", "duration": 60});
            merged(m, item)
        })
        .collect();
    let clips: Vec<Value> = (0..ITEMS)
        .map(|i| {
            let c = json!({"id": format!("c{i}"), "mediaId": format!("m{i}"), "type": "video", "track": 1,
                           "start": i * 2, "duration": 2, "in": 0});
            merged(c, clip)
        })
        .collect();
    json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "media": media, "clips": clips})
}

fn open(v: &Value) -> splice_model::Result<ValidProject> {
    import_reference(v, ImportOptions::default()).and_then(|i| i.valid())
}

fn ctx() -> Ctx<'static> {
    Ctx { time: Time::ZERO, selected: None, linking: true, block: None }
}

#[test]
fn an_edit_does_not_pay_for_the_luts_of_every_item() {
    let shared = Arc::new(lut(33));
    let sample_bytes = shared.data.len() * 8;
    let all: Vec<(MediaId, MediaInput)> =
        (0..ITEMS).map(|i| (MediaId::from(&*format!("m{i}")), MediaInput::Lut(shared.clone()))).collect();
    let p = open(&project(&json!({}), &json!({}))).unwrap();
    let (none, plain) = bytes(|| validate_native(&p));
    none.unwrap();
    let (set, first) = bytes(|| set_media_inputs(&p, &all, ctx()).unwrap().unwrap());
    let one = [(MediaId::from("m0"), MediaInput::Color(InputColor::new("sony-slog3")))];
    let (_, later) = bytes(|| set_media_inputs(&set, &one, ctx()).unwrap().unwrap());
    let (ok, checked) = bytes(|| validate_native(&set));
    ok.unwrap();
    // A clip of such an item, moved in the picture.
    let look = ClipLook { opacity: Some(50.0), ..Default::default() };
    // (With the LUT as its look too.)
    let looks = json!({"color": {"lut": *shared}});
    let opened = open(&project(&json!({"inputLut": *shared}), &looks)).unwrap();
    let (_, before) = bytes(|| set_clip_look(&p, "c0", &look, ctx()).unwrap().unwrap());
    let (_, clip) = bytes(|| set_clip_look(&opened, "c0", &look, ctx()).unwrap().unwrap());
    // The same work as with no LUT at all, and never as much as one LUT more.
    println!("{plain} bytes without LUTs, {checked} with; setting them {first}, then one item {later}");
    assert!(checked < plain + sample_bytes, "checking: {checked} bytes, {plain} without LUTs");
    assert!(clip < before + sample_bytes, "an edit of a clip: {clip} bytes, {before} without LUTs");
    for (what, n) in [("setting them", first), ("an edit of one item", later)] {
        assert!(n < 2 * plain + 2 * sample_bytes, "{what}: {n} bytes, {plain} for a check without LUTs");
    }
    assert!(set.media.iter().all(|m| Arc::ptr_eq(m.input_lut.as_ref().unwrap(), &shared)), "one copy");
}
