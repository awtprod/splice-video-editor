//! What the tests share: a small film, somebody who edits it, and numbers that look random.
#![allow(dead_code)]

use std::sync::Arc;

use serde_json::{Value, json};
use splice_model::change::Change;
use splice_model::edit::ops::{self, ClipPatch, Move};
use splice_model::edit::project_ops::{self, ClipLook, MediaPatch};
use splice_model::edit::session::Editor;
use splice_model::edit::{Ids, nest, titles};
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::{ClipId, MediaId, Time, ValidProject};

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

/// [`film`] with a camera's file in the bin that has two sound streams.
pub fn film_and_camera(n: i64) -> ValidProject {
    let mut q = film(n).to_project();
    let cam = json!({"id": "cam", "name": "Cam", "src": "/c.mxf", "type": "video", "duration": "20",
        "audioChannels": 2, "audioStreams": 2});
    q.media.push(Arc::new(serde_json::from_value(cam).expect("an item")));
    ValidProject::check(q).expect("valid")
}

/// Something that somebody might do, or an undo or redo of theirs.
pub fn anything(e: &mut Editor, dice: &mut Dice) {
    let n = e.project().clips.len();
    let clip = e.project().clips.iter().nth(dice.below(n)).map(|c| c.id.to_string()).unwrap_or_default();
    match dice.below(19) {
        0 | 1 => volume(e, &clip, dice.below(100) as f64 / 100.0),
        2 | 3 => opacity(e, &clip, dice.below(100) as f64),
        4 | 5 => put(e, &clip, dice.below(400) as i64, 1 + dice.below(3) as i32),
        6 => delete(e, &clip, false),
        7 => delete(e, &clip, true),
        8 | 9 => title(e, dice.below(300) as i64),
        10 => e.undo(),
        11 => e.redo(),
        12 => grade(e, &clip, dice.below(4)),
        13 => {
            e.time = Time::from_secs(dice.below(400) as i64);
            e.apply(|p, ctx, ids| ops::add_to_timeline(p, "cam", ctx, ids)).unwrap_or(false)
        }
        14 => nested(e, &clip),
        15 | 16 => in_a_nest(e, dice),
        17 => e
            .apply(|p, ctx, ids| {
                ops::toggle_link(p, &[ClipId::from(clip.as_str())], ctx, ids).map(|r| r.map(|(p, _)| p))
            })
            .unwrap_or(false),
        _ => {
            let patch = MediaPatch { name: Some(format!("Take {}", dice.below(9))), ..Default::default() };
            let which = if dice.below(2) == 0 { "m" } else { "cam" };
            e.apply(|p, ctx, _| project_ops::update_media(p, &[which.into()], &patch, ctx)).unwrap_or(false)
        }
    };
}

/// Puts one of three LUTs on a clip, or takes its off (0).
fn grade(e: &mut Editor, clip: &str, which: usize) -> bool {
    let data: Vec<f64> = (0..24).map(|i| ((i * which) % 5) as f64 / 5.0).collect();
    let lut = (which > 0).then(|| Arc::new(serde_json::from_value(json!({"size": 2, "data": data})).expect("a LUT")));
    e.apply(|p, _, _| {
        let mut q = p.to_project();
        let Some(i) = q.clips.position(clip) else { return Ok(None) };
        q.clips.make_mut(i).color.get_or_insert_with(Default::default).lut = lut;
        ValidProject::check(q).map(Some)
    })
    .unwrap_or(false)
}

pub fn nested(e: &mut Editor, clip: &str) -> bool {
    let (mut taken, clips) = (Default::default(), [ClipId::from(clip)]);
    nest::all_ids(e.project(), &mut taken);
    e.apply(|p, ctx, ids| nest::nest_selection(p, &clips, true, "Nest", 0, &taken, ids, &mut None, ctx))
        .unwrap_or(false)
}

/// The same inside of one of the sequences that are nested, written back at once.
fn in_a_nest(e: &mut Editor, dice: &mut Dice) -> bool {
    let nests: Vec<MediaId> = e.project().media.iter().filter(|m| nest::is_nest(m)).map(|m| m.id.clone()).collect();
    let Some(m) = nests.get(dice.below(nests.len())) else { return false };
    let within = e.project().media_by_id(m).and_then(|m| m.nested_project.as_deref().cloned()).expect("a nest");
    let mut inner = Editor::new(ValidProject::check(within).expect("valid"));
    inner.ids = std::mem::replace(&mut e.ids, Ids::counter(""));
    anything(&mut inner, dice);
    let did = e.apply(|p, ctx, _| nest::write_back(p, m, inner.project(), ctx)).unwrap_or(false);
    e.ids = inner.ids;
    did
}

/// Whether two states are the same but for the order of their lists.
pub fn alike(a: &ValidProject, b: &ValidProject) -> bool {
    Change::between(a, b).is_empty() && Change::between(b, a).is_empty()
}
