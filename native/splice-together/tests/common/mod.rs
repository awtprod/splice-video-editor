//! What the tests share: a small film, somebody who edits it, and numbers that look random.
#![allow(dead_code)]

use serde_json::{Value, json};
use splice_model::change::Change;
use splice_model::edit::ops::{self, ClipPatch, Move};
use splice_model::edit::project_ops::{self, ClipLook};
use splice_model::edit::session::Editor;
use splice_model::edit::{Ids, titles};
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::{ClipId, Time, ValidProject};

/// `n` clips of ten seconds one after another on V1.
pub fn film(n: i64) -> ValidProject {
    of_clips((0..n).map(picture).collect())
}

/// The same, each clip linked with its sound on A1.
pub fn with_sound(n: i64) -> ValidProject {
    let both = |i: i64| {
        let mut sound = picture(i);
        (sound["id"], sound["type"], sound["track"]) = (json!(format!("s{i}")), json!("audio"), json!(-1));
        [picture(i), sound].map(|mut c| {
            c["linkGroup"] = json!(format!("l{i}"));
            c
        })
    };
    of_clips((0..n).flat_map(both).collect())
}

fn picture(i: i64) -> Value {
    json!({"id": format!("c{i}"), "mediaId": "m", "type": "video", "track": 1, "start": i * 10, "duration": 10, "in": 5})
}

fn of_clips(clips: Vec<Value>) -> ValidProject {
    let v = json!({"name": "Film", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "m", "name": "Interview", "src": "/a.mov", "type": "video", "duration": 60}],
        "clips": clips});
    import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

/// Somebody's own session of it, whose new ids nobody else makes.
pub fn editor(p: &ValidProject, ids: &str) -> Editor {
    let mut e = Editor::new(p.clone());
    e.ids = Ids::counter(ids);
    e
}

pub struct Dice(pub u64);

impl Dice {
    pub fn below(&mut self, n: usize) -> usize {
        // (xorshift64*)
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % n.max(1)
    }
}

pub fn volume(e: &mut Editor, clip: &str, v: f64) -> bool {
    let patch = ClipPatch { volume: Some(v), ..Default::default() };
    e.apply(|p, ctx, _| ops::update_clip(p, clip, &patch, ctx)).unwrap_or(false)
}

pub fn opacity(e: &mut Editor, clip: &str, v: f64) -> bool {
    let look = ClipLook { opacity: Some(v), ..Default::default() };
    e.apply(|p, ctx, _| project_ops::set_clip_look(p, clip, &look, ctx)).unwrap_or(false)
}

pub fn delete(e: &mut Editor, clip: &str, ripple: bool) -> bool {
    e.apply(|p, ctx, ids| ops::delete_clips(p, &[ClipId::from(clip)], ripple, ctx, ids)).unwrap_or(false)
}

pub fn put(e: &mut Editor, clip: &str, start: i64, track: i32) -> bool {
    let m = Move { id: ClipId::from(clip), start: Time::from_secs(start), track };
    e.apply(|p, ctx, _| ops::move_clips(p, std::slice::from_ref(&m), ctx)).unwrap_or(false)
}

pub fn title(e: &mut Editor, at: i64) -> bool {
    e.apply(|p, ctx, ids| titles::add_title(p, ids.fresh(), Time::from_secs(at), ctx)).unwrap_or(false)
}

/// Something that somebody might do, or an undo or redo of theirs.
pub fn anything(e: &mut Editor, dice: &mut Dice) {
    let n = e.project().clips.len();
    let clip = e.project().clips.iter().nth(dice.below(n)).map(|c| c.id.to_string()).unwrap_or_default();
    match dice.below(12) {
        0 | 1 => volume(e, &clip, dice.below(100) as f64 / 100.0),
        2 | 3 => opacity(e, &clip, dice.below(100) as f64),
        4 | 5 => put(e, &clip, dice.below(400) as i64, 1 + dice.below(3) as i32),
        6 => delete(e, &clip, false),
        7 => delete(e, &clip, true),
        8 | 9 => title(e, dice.below(300) as i64),
        10 => e.undo(),
        _ => e.redo(),
    };
}

/// Whether two states are the same but for the order of their lists.
pub fn alike(a: &ValidProject, b: &ValidProject) -> bool {
    Change::between(a, b).is_empty() && Change::between(b, a).is_empty()
}
