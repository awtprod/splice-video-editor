//! What a project from before films stood upright has of ones that are to be turned
//! ([`splice_model::upright`]): which of its clips show such a film, in words and for the question
//! before an export.
//!
//! What a file says of itself is read once ([`look`]) and kept by the names its media item gives it: whoever
//! only wants to know what is known ([`lies`]) touches no file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use splice_media::Orientation;
use splice_model::maps::Click;
use splice_model::schema::{Clip, ClipKind, Media};
use splice_model::{Project, upright as model};

/// What is said of a clip that shows a film which stands now and lay when the project was made.
pub const STANDS: &str = "It stands upright now: when this project was last saved, Splice showed it on its side. Look \
    at its place and size and at every mask, blur, crop, track and 3D camera on it";

type Names = [Option<String>; 3];

static KNOWN: Mutex<Option<HashMap<Names, Orientation>>> = Mutex::new(None);
static LOOKS: AtomicU64 = AtomicU64::new(0);

fn names(m: &Media) -> Names {
    [m.path.clone(), Some(m.src.clone()), m.original_src.clone()]
}

/// How the pictures of `m` lie in its file, as far as somebody has looked.
pub fn lies(m: &Media) -> Option<Orientation> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&names(m)).copied()
}

/// Counts up with each file that was looked at.
pub fn looks() -> u64 {
    LOOKS.load(Ordering::Relaxed)
}

/// Looks at the file of `m`, once. (A photo says it with its picture: that is read for it.)
pub fn look(m: &Media, file: &Path) {
    if lies(m).is_some() {
        return;
    }
    // (Camera RAW is shown as it lies, whatever it says.)
    let stored = if splice_raw::vendor::detect(file).is_some() || m.raw == Some(true) {
        Some(Orientation::default())
    } else {
        stored(file, m.still == Some(true))
    };
    let Some(stored) = stored else { return };
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(names(m), stored);
    LOOKS.fetch_add(1, Ordering::Relaxed);
}

fn stored(file: &Path, still: bool) -> Option<Orientation> {
    let options = splice_media::VideoOptions { hw: splice_media::HwPreference::Software, ..Default::default() };
    if !still {
        let turned = file.is_file().then(|| splice_media::video::is_turned(file))?;
        if !turned {
            return Some(Orientation::default());
        }
    }
    let mut decoder = splice_media::VideoDecoder::open(file, &options).ok()?;
    if still {
        decoder.next_frame().ok()?;
    }
    Some(decoder.info().stored)
}

/// The items whose files clip `c` shows: its own, or a multicam clip's angles.
fn films<'a>(p: &'a Project, c: &Clip) -> Vec<&'a Media> {
    if c.kind != ClipKind::Video {
        return Vec::new();
    }
    let root = |id: &str| Some(crate::plan::root_media(p, p.media_by_id(id)?).ok()?.0);
    let Some(m) = c.media_id.as_deref().and_then(root) else { return Vec::new() };
    let shown = match &m.multicam {
        Some(cam) => cam.angles.iter().filter_map(|a| root(&a.media_id)).collect(),
        None => vec![m],
    };
    let filmed = |m: &&Media| m.nested_project.is_none() && m.multicam.is_none() && m.adjustment != Some(true);
    shown.into_iter().filter(filmed).collect()
}

/// Whether [`STANDS`] is to be said of clip `c`, as far as its file is known.
pub fn stands(p: &Project, c: &Clip) -> bool {
    model::lay(c) && films(p, c).into_iter().filter_map(lies).any(Orientation::is_turned)
}

/// The items of `p` whose files are still to be looked at for that, those of nested sequences too.
pub fn unknown(p: &Project) -> Vec<Media> {
    fn each(p: &Project, all: &mut Vec<Media>) {
        let clicked =
            |c: &Clip| splice_model::maps::masks(c).filter_map(|m| m.clicks.as_ref()).flatten().any(model::click_lay);
        // (Many clips show one item.)
        let mut asked = std::collections::HashSet::new();
        let before = p.clips.iter().filter(|c| model::lay(c) || clicked(c));
        for m in before.filter(|c| asked.insert(&c.media_id)).flat_map(|c| films(p, c)) {
            if lies(m).is_none() && !all.iter().any(|a| names(a) == names(m)) {
                all.push(m.clone());
            }
        }
        p.media.iter().filter_map(|m| m.nested_project.as_deref()).for_each(|nest| each(nest, all));
    }
    let mut all = Vec::new();
    each(p, &mut all);
    all
}

/// Looks at all files of `p` that are to be looked at. `find` gives an item's own file.
pub fn look_at_all(p: &Project, find: &dyn Fn(&Media) -> Option<PathBuf>) {
    for m in unknown(p) {
        if let Some(file) = find(&m) {
            look(&m, &file);
        }
    }
}

/// A line for each clip of which it is to be said between these frames of `p`, its nested sequences' too.
pub fn told(p: &Project, frames: (i64, i64)) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    crate::maps::each_seen(p, frames, &mut |seq, c, _| {
        if stands(seq, c) {
            let line = format!("{}: {STANDS}.", crate::maps::named_in(seq, &c.id));
            if !out.contains(&line) {
                out.push(line);
            }
        }
    });
    out
}

/// A click as it lies on the picture that is shown now, of a file whose pictures lie as `stored`.
pub fn click(c: &Click, stored: Orientation) -> (f64, f64) {
    if !model::click_lay(c) || !stored.is_turned() {
        return (c.x, c.y);
    }
    let (x, y) = stored.place(((c.x / 100.0) as f32, (c.y / 100.0) as f32));
    (f64::from(x) * 100.0, f64::from(y) * 100.0)
}
