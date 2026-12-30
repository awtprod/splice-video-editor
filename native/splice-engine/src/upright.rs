//! What a project from before films stood upright has of ones that are to be turned
//! ([`splice_model::upright`]): which of its clips show such a film, in words and for the question
//! before an export.
//!
//! What a file says of itself is read once ([`look`]) and kept by where its media item says that it is: whoever
//! only wants to know what is known ([`lies`]) touches no file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use splice_media::Orientation;
use splice_model::maps::Click;
use splice_model::schema::{Clip, ClipKind, Media};
use splice_model::{Project, upright as model};

/// What is said of a clip that shows a film which stands now and lay when the project was made.
pub const STANDS: &str = "It stands upright now: when this project was last saved, Splice showed it on its side. Look \
    at its place and size and at every mask, blur, crop, track and 3D camera on it";

/// What is said of one whose file cannot be read.
const UNREAD: &str = "Splice cannot read its file, and so not tell whether it stands upright now. Try again when the \
    file is there and whole";

/// Where a media item says that its file is, relative names against the project's folder.
type Places = Vec<PathBuf>;

/// What was read, and how large and old the file was. (Of one that could not be opened nothing is known: it may be
/// half copied.)
struct Read {
    file: Stamp,
    stored: Option<Orientation>,
}

type Stamp = Option<(u64, SystemTime)>;

static KNOWN: Mutex<Option<HashMap<Places, Read>>> = Mutex::new(None);
static LOOKS: AtomicU64 = AtomicU64::new(0);

fn places(m: &Media, base: Option<&Path>) -> Places {
    let whole = |p: PathBuf| base.filter(|_| p.is_relative()).map(|b| b.join(&p)).unwrap_or(p);
    crate::media_paths(m, None).into_iter().map(whole).collect()
}

fn stamp(file: &Path) -> Stamp {
    let m = std::fs::metadata(file).ok()?;
    Some((m.len(), m.modified().ok()?))
}

fn known<T>(m: &Media, base: Option<&Path>, of: impl FnOnce(&Read) -> T) -> Option<T> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&places(m, base)).map(of)
}

/// How the pictures of `m`, of a project in the folder `base`, lie in its file, as far as somebody has looked.
pub fn lies(m: &Media, base: Option<&Path>) -> Option<Orientation> {
    known(m, base, |r| r.stored)?
}

/// Whether its file was looked at as it is now. (One that could not be read was not: a drive may have been slow, or
/// another program had it.)
pub fn is_looked_at(m: &Media, base: Option<&Path>, file: &Path) -> bool {
    let now = stamp(file);
    known(m, base, |r| r.file == now && r.stored.is_some()).unwrap_or(false)
}

/// Counts up with each file of which something new is known.
pub fn looks() -> u64 {
    LOOKS.load(Ordering::Relaxed)
}

/// Looks at the file of `m`, and says what it found. (A photo says it with its picture: that is read for it.)
pub fn look(m: &Media, base: Option<&Path>, file: &Path) -> Option<Orientation> {
    // (Before it is read: one that grows meanwhile is looked at again.)
    let stamp = stamp(file);
    // (Camera RAW is shown as it lies, whatever it says.)
    let stored = if splice_raw::vendor::detect(file).is_some() || m.raw == Some(true) {
        Some(Orientation::default())
    } else {
        stored(file, is_photo(m, file))
    };
    let mut all = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let was = all.get_or_insert_default().insert(places(m, base), Read { file: stamp, stored });
    drop(all);
    if was.is_none_or(|w| w.stored != stored) {
        LOOKS.fetch_add(1, Ordering::Relaxed);
    }
    stored
}

/// Whether how it lies is said with its picture, and not of the whole file. (Not every program's project says
/// that an item is a photo.)
fn is_photo(m: &Media, file: &Path) -> bool {
    let ending = file.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    crate::plan::is_still(m) || matches!(ending.as_str(), "webp" | "heic" | "heif" | "avif" | "jxl")
}

fn stored(file: &Path, still: bool) -> Option<Orientation> {
    if !still {
        return splice_media::video::stored(file);
    }
    let options = splice_media::VideoOptions { hw: splice_media::HwPreference::Software, ..Default::default() };
    let mut decoder = splice_media::VideoDecoder::open(file, &options).ok()?;
    decoder.next_frame().ok()??;
    Some(decoder.info().stored)
}

fn root<'a>(p: &'a Project, id: &str) -> Option<&'a Media> {
    Some(crate::plan::root_media(p, p.media_by_id(id)?).ok()?.0)
}

fn is_filmed(m: &&Media) -> bool {
    let made = m.nested_project.is_some() || m.multicam.is_some() || m.native_generator.is_some();
    !made && m.adjustment != Some(true)
}

/// The item whose film or photo clip `c` shows: of a multicam clip its angle's.
pub fn film<'a>(p: &'a Project, c: &Clip) -> Option<&'a Media> {
    let m = root(p, c.media_id.as_deref()?).filter(|_| c.kind == ClipKind::Video)?;
    let shown = match &m.multicam {
        Some(cam) => root(p, &cam.angles.get(c.multicam_angle.unwrap_or(0) as usize)?.media_id)?,
        None => m,
    };
    Some(shown).filter(is_filmed)
}

/// Whether [`STANDS`] is to be said of clip `c`, as far as its file is known.
pub fn stands(p: &Project, base: Option<&Path>, c: &Clip) -> bool {
    model::lay(c) && film(p, c).and_then(|m| lies(m, base)).is_some_and(Orientation::is_turned)
}

/// The items of `p` whose files matter for that, those of nested sequences and every angle too.
pub fn before(p: &Project) -> Vec<&Media> {
    fn each<'a>(p: &'a Project, seen: &mut HashSet<Places>, all: &mut Vec<&'a Media>) {
        let clicked =
            |c: &Clip| splice_model::maps::masks(c).filter_map(|m| m.clicks.as_ref()).flatten().any(model::click_lay);
        // (Many clips show one item, and the interface asks this after every edit.)
        let shown = p.clips.iter().filter(|c| c.kind == ClipKind::Video && (model::lay(c) || clicked(c)));
        let shown: HashSet<&str> = shown.filter_map(|c| c.media_id.as_deref()).collect();
        if !shown.is_empty() {
            let items: HashMap<&str, &'a Media> = p.media.iter().map(|m| (&*m.id, &**m)).collect();
            let root = |id: &str| -> Option<&'a Media> {
                let mut m = *items.get(id)?;
                for _ in 0..64 {
                    let Some(parent) = m.parent_media_id.as_deref() else { return Some(m) };
                    m = items.get(parent)?;
                }
                None
            };
            // (In the order of the project's items.)
            for m in p.media.iter().filter(|m| shown.contains(&*m.id)).filter_map(|m| root(&m.id)) {
                let angles = m.multicam.iter().flat_map(|c| &c.angles).filter_map(|a| root(&a.media_id));
                all.extend(angles.chain([m]).filter(is_filmed).filter(|m| seen.insert(places(m, None))));
            }
        }
        p.media.iter().filter_map(|m| m.nested_project.as_deref()).for_each(|nest| each(nest, seen, all));
    }
    let mut all = Vec::new();
    each(p, &mut HashSet::new(), &mut all);
    all
}

/// Looks at all files of `p` that were not looked at as they are. `find` gives an item's own file.
pub fn look_at_all(p: &Project, base: Option<&Path>, find: &dyn Fn(&Media) -> Option<PathBuf>) {
    for m in before(p) {
        if let Some(file) = find(m).filter(|f| !is_looked_at(m, base, f)) {
            look(m, base, &file);
        }
    }
}

/// [`told`] of the files as they are now: those that these frames show are looked at first, as far as they were not.
/// For the export itself: it reads them next. `Err`: what is said of clips whose files cannot be read, or not yet, so
/// that nobody knows whether they stand.
pub fn told_now(
    p: &Project,
    base: Option<&Path>,
    frames: (i64, i64),
    find: &dyn Fn(&Media) -> Option<PathBuf>,
) -> Result<Vec<String>, String> {
    // (By what is found here and now: another look may go on beside, and fail where this one did not.)
    let mut found: HashMap<Places, Option<Orientation>> = HashMap::new();
    let (mut unread, mut lines) = (Vec::new(), Vec::new());
    crate::maps::each_seen(p, frames, &mut |seq, c, _| {
        let Some(m) = film(seq, c).filter(|_| model::lay(c)) else { return };
        let (at, before) = (places(m, base), found.len());
        let its = *found.entry(at).or_insert_with(|| {
            let file = find(m)?;
            let known = lies(m, base).filter(|_| is_looked_at(m, base, &file));
            known.or_else(|| look(m, base, &file))
        });
        match its {
            // (One clip of each file is enough.)
            None if found.len() > before => add(&mut unread, seq, c, UNREAD),
            Some(lies) if lies.is_turned() => add(&mut lines, seq, c, STANDS),
            _ => {}
        }
    });
    if unread.is_empty() { Ok(lines) } else { Err(unread.join("\n")) }
}

/// A line that says `what` of clip `c`, once.
fn add(lines: &mut Vec<String>, seq: &Project, c: &Clip, what: &str) {
    let line = format!("{}: {what}.", crate::maps::named_in(seq, &c.id));
    if !lines.contains(&line) {
        lines.push(line);
    }
}

/// Gives `f` each clip of which it is to be said between these frames of `p`, and its sequence: `p` or one in it.
pub fn each_told(p: &Project, base: Option<&Path>, frames: (i64, i64), f: &mut dyn FnMut(&Project, &Clip)) {
    crate::maps::each_seen(p, frames, &mut |seq, c, _| {
        if stands(seq, base, c) {
            f(seq, c);
        }
    });
}

/// A line for each of them.
pub fn told(p: &Project, base: Option<&Path>, frames: (i64, i64)) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    each_told(p, base, frames, &mut |seq, c| add(&mut out, seq, c, STANDS));
    out
}

/// The user said of the clips `yes` that they are right as they stand, of those of nested sequences too. (`yes` gets
/// the sequence and the clip. One whose file nobody could look at is still to be asked about.)
pub fn agreed(p: &mut Project, yes: &dyn Fn(&Project, &Clip) -> bool) {
    let right: Vec<usize> = (0..p.clips.len()).filter(|i| model::lay(&p.clips[*i]) && yes(p, &p.clips[*i])).collect();
    right.into_iter().for_each(|i| model::looked_at(&mut p.clips.make_mut(i)));
    for m in p.media.iter_mut().filter(|m| m.nested_project.as_deref().is_some_and(model::any)) {
        if let Some(nest) = std::sync::Arc::make_mut(m).nested_project.as_mut() {
            agreed(nest, yes);
        }
    }
}

/// A click as it lies on the picture that is shown now, of a file whose pictures lie as `stored`.
pub fn click(c: &Click, stored: Orientation) -> (f64, f64) {
    if !model::click_lay(c) || !stored.is_turned() {
        return (c.x, c.y);
    }
    let (x, y) = stored.place(((c.x / 100.0) as f32, (c.y / 100.0) as f32));
    (f64::from(x) * 100.0, f64::from(y) * 100.0)
}
