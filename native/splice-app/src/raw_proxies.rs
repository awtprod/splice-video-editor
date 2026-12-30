//! Proxies of camera RAW clips: which one is shown for which clip, making them, and the ones a
//! camera made, attached by the user.
//!
//! The RAW settings are the clip's and a proxy is a file's, so a proxy is of a file in one *look*:
//! the settings that change the developed numbers ([`splice_engine::raw_proxy::look`]). A monitor
//! shows a clip Splice's proxy in the clip's own look, else (for a clip in the file's own look) the
//! attached one, else the original. A proxy in another look is shown only where there is no original
//! to show, and that is said. [`StandIns::pick`] is that rule, for the engine and for the panels.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use splice_engine::raw_proxy::{self, StandIn, StandInFor, StandInOf};
use splice_media::proxy;
use splice_model::ClipId;
use splice_model::edit::ops::{Ctx, Outcome};
use splice_model::schema::{Clip, ClipKind, Media, MediaKind, Project, RawSettings};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::document::MediaFile;
use crate::media_files::Names;
use crate::proxies::{Do, Job, View};
use crate::raw_attached::{Attachment, KEY, Rests, State};
use crate::strips::RawOf;

/// As many looks of one file at most are made at once of what a project's clips have.
const LOOKS: usize = 4;

/// Whether an item is camera RAW that moves.
pub fn is_raw(m: &Media) -> bool {
    m.kind == MediaKind::Video && m.raw == Some(true) && m.still != Some(true) && m.multicam.is_none()
}

/// What can stand for a camera RAW item's original on a monitor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StandIns {
    /// Splice's, newest first, and the look each is in.
    made: Vec<(u64, PathBuf)>,
    pub attached: Option<PathBuf>,
    /// The original's files as last looked at ([`raw_proxy::version`]; for the panels only).
    pub version: Option<u64>,
}

impl StandIns {
    /// The one shown for a clip, with proxies on (`of.readable`) or for want of the original.
    pub fn pick(&self, of: StandInFor) -> Option<StandIn> {
        let made = |p: &(u64, PathBuf), of| StandIn { path: p.1.clone(), of };
        if let Some(p) = self.made.iter().find(|(l, _)| *l == of.look) {
            return Some(made(p, StandInOf::Same));
        }
        let attached = || self.attached.clone().map(|path| StandIn { path, of: StandInOf::Attached });
        if of.own && self.attached.is_some() {
            return attached();
        }
        if of.readable {
            return None;
        }
        attached().or_else(|| self.made.first().map(|p| made(p, StandInOf::Another)))
    }

    pub fn has(&self, look: u64) -> bool {
        self.made.iter().any(|(l, _)| *l == look)
    }

    pub fn any(&self) -> bool {
        !self.made.is_empty() || self.attached.is_some()
    }

    fn holds(&self, path: &Path) -> bool {
        self.made.iter().map(|(_, p)| p).chain(&self.attached).any(|p| p == path)
    }

    /// One that has the sound and a picture, where the original is missing.
    fn first(&self) -> Option<&PathBuf> {
        self.made.first().map(|(_, p)| p).or(self.attached.as_ref())
    }
}

impl MediaFile {
    /// The file is the item's own: its original, or the proxy the project came with.
    pub fn own(&self) -> bool {
        !self.raw.as_ref().is_some_and(|r| r.holds(&self.path))
    }

    /// Whether there is a proxy to show in place of the original, for some clip at least.
    pub fn has_proxy(&self) -> bool {
        self.made.is_some() || self.raw.as_ref().is_some_and(|r| r.any())
    }

    /// What a monitor shows for a clip of a RAW item in place of [`MediaFile::path`] (`readable`: the
    /// original's picture can be shown, as far as is known), as the engine asks for it.
    pub fn stand_in(&self, look: (u64, bool), readable: bool, on: bool) -> Option<StandIn> {
        let raw = self.raw.as_ref()?;
        let of = |readable| StandInFor { look: look.0, own: look.1, readable };
        let first = on.then(|| raw.pick(of(true))).flatten();
        first.or_else(|| (if self.proxy { !self.own() } else { !readable }).then(|| raw.pick(of(false))).flatten())
    }
}

/// The names of a folder's proxies of RAW clips, by the part that stands for the original's path.
type Listing = HashMap<String, Vec<(String, SystemTime)>>;

/// What was found of the RAW clips' proxies, for a moment.
#[derive(Debug, Default)]
pub struct Found {
    folder: Option<(PathBuf, Instant, Arc<Listing>)>,
    /// What the files of an original were ([`raw_proxy::version`]).
    versions: HashMap<PathBuf, Version>,
}

#[derive(Clone, Copy, Debug)]
struct Version {
    of: Option<u64>,
    /// When it was looked at, and how long it is good for: looking at every frame's file of a long
    /// clip takes a while, so it is not done often.
    at: Instant,
    good: Duration,
    asked: bool,
}

/// How long a folder's names are good for.
const LISTING: Duration = Duration::from_millis(500);

impl View {
    /// Looks at the disk again at the next question.
    pub(crate) fn look_again(&self) {
        if let Ok(mut f) = self.raw.lock() {
            f.folder = None;
            f.versions.clear();
        }
        if let Ok(mut k) = self.attached.lock() {
            k.look_again();
        }
    }

    /// What stands for the RAW item whose original is at `original` (there, or `missing`).
    pub(crate) fn raw_of(self: &View, original: &Path, missing: bool, attached: Option<PathBuf>) -> StandIns {
        let original = splice_model::paths::plain(original);
        let mut all = self.raw_made(&original);
        // (Which version of a missing file they are of cannot be said.)
        if !missing && !all.is_empty() {
            let now = self.raw_version(&original);
            let of = |look, h| now.map(|v| proxy::raw_name(&original, look, v, h));
            all.retain(|(look, name, _)| [1, 2].into_iter().any(|h| of(*look, h).as_ref() == Some(name)));
        }
        all.sort_by_key(|p| std::cmp::Reverse(p.2));
        let folder = self.folder();
        StandIns { made: all.into_iter().map(|(l, n, _)| (l, folder.join(n))).collect(), attached, version: None }
    }

    /// The proxies of a file in every look and version: look, name, and when it was made.
    fn raw_made(&self, original: &Path) -> Vec<(u64, String, SystemTime)> {
        let folder = self.folder();
        if folder.as_os_str().is_empty() {
            return Vec::new();
        }
        let known = self.raw.lock().ok().and_then(|f| {
            f.folder.as_ref().filter(|(p, at, _)| *p == folder && at.elapsed() < LISTING).map(|(_, _, l)| l.clone())
        });
        let listing = known.unwrap_or_else(|| {
            let l = Arc::new(listing(&folder));
            if let Ok(mut f) = self.raw.lock() {
                f.folder = Some((folder, Instant::now(), l.clone()));
            }
            l
        });
        let of = listing.get(proxy::path_part(original).as_str());
        let look = |(n, t): &(String, SystemTime)| Some((proxy::raw_look(n, original)?, n.clone(), *t));
        of.into_iter().flatten().filter_map(look).collect()
    }

    /// What a file's version was a moment ago. The first time it is looked at here and now; later
    /// on a thread, with the last answer good until then: a monitor asks this for every frame.
    pub(crate) fn raw_version(&self, original: &Path) -> Option<u64> {
        let known = self.raw.lock().ok().and_then(|mut f| {
            let v = f.versions.get_mut(original)?;
            let old = !v.asked && v.at.elapsed() > v.good;
            v.asked |= old;
            Some((v.of, old))
        });
        let look = |raw: &std::sync::Mutex<Found>, original: &Path| {
            let t = Instant::now();
            let of = raw_proxy::version(original);
            let good = (t.elapsed() * 100).max(Duration::from_secs(1));
            if let Ok(mut f) = raw.lock() {
                if f.versions.len() > 10_000 {
                    f.versions.clear();
                }
                let v = Version { of, at: Instant::now(), good, asked: false };
                f.versions.insert(original.to_path_buf(), v);
            }
            of
        };
        match known {
            None => look(&self.raw, original),
            Some((of, old)) => {
                if old {
                    let (raw, original) = (self.raw.clone(), original.to_path_buf());
                    let _ = std::thread::Builder::new()
                        .name("splice-raw-version".into())
                        .spawn(move || look(&raw, &original));
                }
                of
            }
        }
    }

    /// Finds the stand-ins of RAW clips for an engine that draws a monitor.
    pub fn stand_ins(
        self: &Arc<View>,
        base: crate::engine::SharedBase,
        on: impl Fn() -> bool + Send + Sync + 'static,
    ) -> raw_proxy::StandIns {
        let view = self.clone();
        Arc::new(move |m, of| {
            // (Off: only what is asked for want of the original.)
            if of.readable && !on() {
                return None;
            }
            let base = base.read().ok().and_then(|b| b.clone());
            view.find(m, base.as_deref())?.raw?.pick(of)
        })
    }
}

fn listing(folder: &Path) -> Listing {
    let mut all = Listing::new();
    let Ok(list) = std::fs::read_dir(folder) else { return all };
    for e in list.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(path) = proxy::raw_path_part(&name) {
            let made = e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            all.entry(path.to_owned()).or_default().push((name, made));
        }
    }
    all
}

/// What is found for a RAW item: its original (or what the project came with) and what can stand for
/// it. The stand-in's own file where there is nothing else.
pub(crate) fn find(view: &View, names: &Names, found: Option<MediaFile>) -> Option<MediaFile> {
    let attached = match view.attached(names) {
        Some(State::Here(film)) => Some(film),
        _ => None,
    };
    match found {
        Some(f) if !f.proxy => {
            let raw = view.raw_of(&f.path, false, attached);
            Some(MediaFile { raw: Some(raw), ..f })
        }
        other => {
            let paths = names.originals().filter_map(|n| crate::document::named_path(n, names.base()));
            let mut all = paths.map(|p| view.raw_of(&p, true, attached.clone()));
            let raw = all.find(|r| !r.made.is_empty()).unwrap_or(StandIns { attached, ..Default::default() });
            match other {
                Some(f) => Some(MediaFile { raw: Some(raw), ..f }),
                None => {
                    let path = raw.first()?.clone();
                    Some(MediaFile { path, proxy: true, made: None, raw: Some(raw) })
                }
            }
        }
    }
}

/// What a proxy of a RAW clip is made with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RawJob {
    /// The item, as reading it takes it.
    media: Media,
    /// The clip's own RAW settings (`None`: none).
    settings: Option<RawSettings>,
    pub look: u64,
}

impl RawJob {
    pub fn new(m: &Media, settings: Option<&RawSettings>) -> RawJob {
        let mut media = m.clone();
        media.thumb = None;
        media.input_lut = None;
        let look = raw_proxy::look(m, &splice_engine::camera_raw::settings_of(settings, m));
        RawJob { media, settings: settings.cloned(), look }
    }

    /// What tells it from another proxy of the clip.
    pub(crate) fn words(&self) -> String {
        crate::raw_ui::look_words(self.settings.as_ref(), &self.media)
    }

    /// Makes it of `original` (`cancel` ends what a decoder is at, `step` as [`proxy::make`]'s), and
    /// deletes those that are of no more use. `false`: given up.
    pub(crate) fn make(
        &self,
        original: &Path,
        folder: &Path,
        halvings: u8,
        threads: usize,
        cancel: Arc<AtomicBool>,
        step: &mut dyn FnMut(&Path, u64, u64) -> bool,
    ) -> Result<bool, String> {
        let settings = splice_engine::camera_raw::settings_of(self.settings.as_ref(), &self.media);
        if let Some(why) = raw_proxy::no_proxy(&settings) {
            return Err(why.into());
        }
        let look = raw_proxy::look(&self.media, &settings);
        let now = raw_proxy::version(original).ok_or("The original cannot be read.")?;
        let name = proxy::raw_name(original, look, now, halvings);
        let dest = folder.join(&name);
        if !dest.is_file() {
            crate::proxies::make_folder(folder)?;
            let mut step = |done, all| step(&dest, done, all);
            if !raw_proxy::make(&self.media, original, &settings, &dest, halvings, threads, cancel, &mut step)? {
                return Ok(false);
            }
            if raw_proxy::version(original) != Some(now) {
                let _ = std::fs::remove_file(&dest);
                return Err("The clip's file changed while its proxy was made.".into());
            }
        }
        // Those of the other size, and of an earlier version of the file, whatever their look.
        for n in listing(folder).remove(&proxy::path_part(original)).into_iter().flatten().map(|(n, _)| n) {
            let Some(l) = proxy::raw_look(&n, original) else { continue };
            let of_now = [1, 2].into_iter().any(|h| n == proxy::raw_name(original, l, now, h));
            if !of_now || l == look && n != name {
                let _ = std::fs::remove_file(folder.join(n));
            }
        }
        Ok(true)
    }
}

/// The RAW settings the clips of a project (and of those nested in it) have, by the files of their
/// items: a clip's picture for each look, with how many clips have it, the most used first.
pub(crate) fn looks_used(p: &Project, base: Option<&Path>) -> HashMap<Names, Vec<(Option<RawSettings>, u64, usize)>> {
    let mut all: HashMap<Names, Vec<(Option<RawSettings>, u64, usize)>> = HashMap::new();
    let mut projects = vec![p];
    while let Some(p) = projects.pop() {
        projects.extend(p.media.iter().filter_map(|m| m.nested_project.as_deref()));
        let mut names: HashMap<&str, Option<(Names, &Media)>> = HashMap::new();
        for c in p.clips.iter().filter(|c| c.kind == ClipKind::Video) {
            let Some(m) = c.media_id.as_ref().and_then(|m| p.media_by_id(m)) else { continue };
            for m in files_of(p, m) {
                // (The file's names, whatever is attached: the queue looks them up so.)
                let of = || is_raw(m).then(|| (Names::of_file(m, base), m));
                let Some((names, m)) = names.entry(m.id.as_str()).or_insert_with(of) else { continue };
                let (look, _) = raw_proxy::look_of(Some(c), m);
                let looks = all.entry(names.clone()).or_default();
                match looks.iter_mut().find(|(_, l, _)| *l == look) {
                    Some(l) => l.2 += 1,
                    None => looks.push((c.raw_settings.clone(), look, 1)),
                }
            }
        }
    }
    all.values_mut().for_each(|l| l.sort_by_key(|l| std::cmp::Reverse(l.2)));
    all
}

/// The items whose files a clip of `m` plays (a multicam clip's angles; a subclip's own).
fn files_of<'a>(p: &'a Project, m: &'a Media) -> Vec<&'a Media> {
    let own = |m| splice_model::edit::resolve_subclip(p, Some(m)).0.unwrap_or(m);
    match &m.multicam {
        Some(mc) => mc.angles.iter().filter_map(|a| p.media_by_id(&a.media_id)).map(|m| own(m)).collect(),
        None => vec![own(m)],
    }
}

/// The jobs that make proxies of RAW item `m` for the clips that show it, or in the file's own look
/// where none does; and how many clips are left with the original, as they have looks of their own.
pub(crate) fn jobs(m: &Media, used: Option<&Vec<(Option<RawSettings>, u64, usize)>>) -> (Vec<RawJob>, usize) {
    let Some(used) = used.filter(|u| !u.is_empty()) else { return (vec![RawJob::new(m, None)], 0) };
    let fits =
        |s: &Option<RawSettings>| raw_proxy::no_proxy(&splice_engine::camera_raw::settings_of(s.as_ref(), m)).is_none();
    let (some, none): (Vec<_>, Vec<_>) = used.iter().partition(|(s, ..)| fits(s));
    let left = some.iter().skip(LOOKS).chain(&none).map(|l| l.2).sum();
    (some.iter().take(LOOKS).map(|(s, ..)| RawJob::new(m, s.as_ref())).collect(), left)
}

/// How far a proxy's length may be from its original's, in pictures.
const OFF_BY: u64 = 1;

/// How long a Blackmagic camera's proxy may go on after its clip has ended. (Of 44 real ones three
/// did, by up to 100 pictures; from the first to the clip's last each was its clip's.)
const TAIL_SECONDS: f64 = 10.0;

/// Whether the file `proxy` can stand for the RAW item `m`, whose original is at `original` when
/// that is here: the same length, rate and shape of picture. (`over`: the project was closed.)
pub fn fits(m: &Media, original: Option<&Path>, proxy: &Path, over: &AtomicBool) -> Result<(), String> {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let it = name(proxy);
    if original.is_some_and(|o| same_file(o, proxy)) {
        return Err(format!("{it} is the clip itself."));
    }
    if splice_raw::vendor::detect(proxy).is_some() {
        return Err(format!("{it} is camera RAW itself: a proxy is an ordinary film."));
    }
    let options = splice_media::VideoOptions { hw: splice_media::HwPreference::Software, ..Default::default() };
    let film = splice_media::VideoDecoder::open(proxy, &options).map_err(|e| format!("{it} cannot be read: {e}"))?;
    let i = film.info();
    if i.developed.is_some() {
        return Err(format!("{it} is a proxy Splice made: it finds those by itself."));
    }
    if i.is_turned() {
        return Err(format!("{it} is to be turned upright, and Splice shows {} as it lies in its file.", m.name));
    }
    let of = original.map(|o| splice_raw::probe::probe_until(o, None, over)).and_then(Result::ok);
    let of = of.as_ref();
    let rate = of.and_then(|p| p.rate.as_deref()?.parse().ok()).or_else(|| raw_proxy::rate(m));
    let Some::<splice_model::FrameRate>(rate) = rate else {
        return Err(format!("The frame rate of {} is not known.", m.name));
    };
    let own = i.frame_rate.map(|r| r.to_f64());
    if !own.is_some_and(|r| (r - rate.as_f64()).abs() < 0.003) {
        let r = own.map_or("no steady rate".into(), |r| format!("{r:.3} pictures a second"));
        return Err(format!("{it} has {r}, {} has {:.3}.", m.name, rate.as_f64()));
    }
    let known = of.and_then(|p| p.frame_count).filter(|n| *n > 0);
    let long = known.unwrap_or(rate.frame_round(m.duration).max(0) as u64);
    // Blackmagic's cameras write a proxy themselves, and at times it goes on a little after the clip.
    let braw = original.is_some_and(|o| splice_raw::vendor::detect(o) == Some(splice_raw::RawFormat::Braw));
    let same_camera = braw && i.maker.as_deref() == Some("Blackmagic Design");
    let started = |t: &str| t.chars().filter(char::is_ascii_digit).collect::<String>();
    let together = i.timecode.as_ref().zip(of.and_then(|p| p.timecode.as_ref()));
    let tail = together.filter(|(a, b)| same_camera && started(&a.text) == started(b) && !started(b).is_empty());
    let tail = tail.map_or(OFF_BY, |_| (rate.as_f64() * TAIL_SECONDS) as u64);
    let pictures = i.frame_count as u64;
    if pictures + OFF_BY < long || pictures > long + tail {
        return Err(format!("{it} has {} pictures, {} has {long}.", i.frame_count, m.name));
    }
    let size = of.and_then(|p| p.width.zip(p.height)).or_else(|| raw_proxy::size(m));
    if let Some((w, h)) = size {
        // (Without the black such a camera puts above and below a wider picture, and says so.)
        let (pw, ph) = i.border.and_then(|b| b.inside((i.width, i.height))).unwrap_or((i.width, i.height));
        let (a, b) = (f64::from(w) / f64::from(h.max(1)), f64::from(pw) / f64::from(ph.max(1)));
        if (a / b - 1.0).abs() > 0.02 {
            return Err(format!("{it} has pictures of another shape ({pw} × {ph}, not as {w} × {h})."));
        }
    }
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).ok().is_some_and(|a| std::fs::canonicalize(b).ok() == Some(a))
}

/// The proxy a camera made of the clip at `original`: a film of the same name beside it, or in a
/// folder `Proxy` there.
pub fn camera_proxy(original: &Path) -> Option<PathBuf> {
    let (folder, stem) = (original.parent()?, original.file_stem()?.to_string_lossy().into_owned());
    let of = |folder: &Path| {
        let film = |p: &PathBuf| {
            let named = p.file_stem().is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case(&stem));
            let kind = p.extension().is_some_and(|e| ["mp4", "mov", "mxf"].iter().any(|k| e.eq_ignore_ascii_case(k)));
            named && kind && p != original && p.is_file()
        };
        let mut all: Vec<PathBuf> =
            std::fs::read_dir(folder).ok()?.flatten().take(100_000).map(|e| e.path()).filter(film).collect();
        all.sort();
        all.into_iter().next()
    };
    let proxies = || {
        let list = std::fs::read_dir(folder).ok()?;
        let named = |p: &PathBuf| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("proxy")) && p.is_dir();
        list.flatten().take(100_000).map(|e| e.path()).find(named)
    };
    proxies().and_then(|p| of(&p)).or_else(|| of(folder))
}

/// A proxy to attach: the item, the item's file as it was when this was asked, and what it keeps.
type Attaching = (splice_model::MediaId, Names, Attachment);

/// What is known of cameras' own proxies.
#[derive(Default)]
pub struct Offers {
    /// Films that fit an item, by the item's file.
    found: HashMap<Names, PathBuf>,
    /// The items' files looked for.
    asked: std::collections::HashSet<Names>,
    /// The project whose items were looked at last.
    seen: Option<splice_model::ValidProject>,
    looking: Option<std::sync::mpsc::Receiver<(Names, Option<PathBuf>)>>,
    /// Offered so far of the ones being looked for.
    new: usize,
    /// Films being checked, and the ones that fit with why others do not.
    checking: Option<std::sync::mpsc::Receiver<(Vec<Attaching>, Vec<String>)>>,
    /// The attached films a monitor may have open, in this project with proxies on or off, after so
    /// many turns of the attachments ([`View::attached_turns`]).
    in_use: std::collections::HashSet<PathBuf>,
    of: Option<(splice_model::ValidProject, bool, u64)>,
}

impl Offers {
    /// Another project: what its closing broke off is looked for again.
    pub(crate) fn look_anew(&mut self) {
        self.asked.clear();
        self.seen = None;
    }

    /// Nothing is being looked for or checked (tests).
    pub fn ready(&self) -> bool {
        self.looking.is_none() && self.checking.is_none()
    }
}

/// Attaches films to items as proxies, or takes them away (`None`): one undo step.
pub(crate) fn attached(
    p: &splice_model::ValidProject,
    to: &[(splice_model::MediaId, Option<Attachment>)],
    ctx: Ctx,
) -> Outcome {
    let mut next = p.to_project();
    let mut any = false;
    for (id, film) in to {
        let Some(item) = next.media.iter_mut().find(|m| m.id == *id).filter(|m| is_raw(m)) else { continue };
        let mut m = (**item).clone();
        match film.as_ref().and_then(|a| serde_json::to_value(a).ok()) {
            Some(a) => m.extra.insert(KEY.into(), a),
            None => m.extra.remove(KEY),
        };
        if m != **item {
            *item = Arc::new(m);
            any = true;
        }
    }
    if any { splice_model::edit::commit(p, next, ctx) } else { Ok(None) }
}

impl SpliceApp {
    /// Whether the original's picture of `m` can be shown, as far as is known.
    fn raw_readable(&self, m: &Media, f: &MediaFile) -> bool {
        use splice_engine::camera_raw::Decoder;
        match f.original().and_then(|p| self.raw.facts(p)).map(|f| &f.decoder) {
            Some(Decoder::Missing(_) | Decoder::Failing(_)) => false,
            Some(_) => true,
            None => self.probed.get(&m.id).is_none_or(|i| i.no_picture.is_none()),
        }
    }

    /// What a monitor shows a clip of RAW item `m`, whose file is `f`, in place of its original.
    pub(crate) fn raw_stand_in(&self, c: Option<&Clip>, m: &Media, f: &MediaFile, on: bool) -> Option<StandIn> {
        f.stand_in(raw_proxy::look_of(c, m), self.raw_readable(m, f), on)
    }

    /// What a thumbnail of clip `c` of RAW item `m` is made of, and the file it is told by, as last
    /// found (`None`: there is none).
    pub(crate) fn raw_thumb_of(&self, c: Option<&Arc<Clip>>, m: &Arc<Media>) -> Option<(PathBuf, Arc<RawOf>)> {
        let f = self.media_files.file(m, self.doc.base_dir())??;
        let here = !f.proxy && self.raw_readable(m, &f);
        // (With proxies on or off: a proxy in the clip's look has the same picture.)
        let shown = self.raw_stand_in(c.map(|c| &**c), m, &f, true);
        let own = f.proxy.then(|| StandIn { path: f.path.clone(), of: StandInOf::Attached });
        let version = f.raw.as_ref().and_then(|r| r.version);
        Some((f.path, Arc::new(RawOf::new(c.cloned(), m.clone(), shown.or(own), here, version))))
    }

    /// Queues proxies in the looks of these clips.
    pub(crate) fn raw_proxies_for(&mut self, ids: &[ClipId]) -> Result<(), String> {
        let p = self.doc.project().clone();
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let halvings = self.prefs.proxy_halvings.clamp(1, 2);
        let mut jobs = Vec::new();
        for c in ids.iter().filter_map(|id| p.clip(id)) {
            let Some(m) = crate::raw_ui::original(&p, c).filter(|m| is_raw(m)) else { continue };
            if let Some(why) = raw_proxy::no_proxy(&splice_engine::camera_raw::settings_of(c.raw_settings.as_ref(), m))
            {
                return Err(why.into());
            }
            jobs.push(Job::new(m, base.as_deref(), halvings, Some(RawJob::new(m, c.raw_settings.as_ref()))));
        }
        if jobs.is_empty() {
            return Err("Select camera RAW clips.".into());
        }
        self.proxies.queue(jobs);
        Ok(())
    }

    /// The film a camera made beside item `m`, where it fits and none is attached that counts.
    pub(crate) fn raw_offer(&self, m: &Media) -> Option<&PathBuf> {
        if !self.raw_wants_offer(m) {
            return None;
        }
        self.offers.found.get(&Names::of_file(m, self.doc.base_dir()))
    }

    fn raw_wants_offer(&self, m: &Media) -> bool {
        is_raw(m) && (!m.extra.contains_key(KEY) || Attachment::of(m).is_none() || self.raw_rests(m).is_some())
    }

    /// Why the proxy attached to `m` does not count, if it does not.
    pub(crate) fn raw_rests(&self, m: &Media) -> Option<Rests> {
        match self.proxies.view().attached_known(&Names::of(m, self.doc.base_dir()))? {
            State::Rests(r) => Some(r),
            _ => None,
        }
    }

    /// What the program monitor says of clips whose attached proxy it would show.
    pub(crate) fn raw_rests_words(&self) -> Option<String> {
        let (p, t) = (self.doc.project(), self.doc.editor.time);
        let at = p.clips.iter().filter(|c| c.kind == ClipKind::Video && c.start <= t && t < c.end());
        at.filter_map(|c| Some((c, crate::raw_ui::original(p, c)?))).find_map(|(c, m)| {
            let gone = || !self.media_files.peek(m, self.doc.base_dir()).flatten().is_some_and(|f| !f.proxy);
            let wanted = self.prefs.use_proxies && raw_proxy::look_of(Some(c), m).1 || gone();
            Some(format!("{}: {}", m.name, self.raw_rests(m).filter(|_| wanted)?.why))
        })
    }

    /// Checks films on a thread; those that fit are attached ([`SpliceApp::raw_proxies_frame`]).
    pub(crate) fn raw_attach(&mut self, to: Vec<(splice_model::MediaId, PathBuf)>) -> Result<(), String> {
        if self.offers.checking.is_some() {
            return Err("Other proxies are being looked at: try again in a moment.".into());
        }
        let p = self.doc.project();
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let all: Vec<(Media, Names, PathBuf)> = to
            .into_iter()
            .filter_map(|(id, film)| {
                let m = splice_model::edit::resolve_subclip(p, p.media_by_id(&id).map(|m| &**m)).0?;
                is_raw(m).then(|| (m.clone(), Names::of_file(m, base.as_deref()), splice_model::paths::plain(&film)))
            })
            .collect();
        if all.is_empty() {
            return Err("Proxies are attached to camera RAW clips only.".into());
        }
        let (to, from) = std::sync::mpsc::channel();
        let over = splice_raw::bridge::pool().until_ended();
        let check = move || {
            let (mut good, mut bad) = (Vec::new(), Vec::new());
            for (m, names, film) in all {
                let original = names.file().filter(|f| !f.proxy).map(|f| f.path);
                let new = || {
                    Attachment::new(
                        &m,
                        base.as_deref(),
                        original.as_deref().map(splice_model::paths::plain).as_deref(),
                        &film,
                    )
                };
                if over.load(Ordering::Relaxed) {
                    return;
                }
                match fits(&m, original.as_deref(), &film, &over)
                    .and_then(|()| new().ok_or("It cannot be read.".into()))
                {
                    Ok(a) => good.push((m.id.clone(), names, a)),
                    Err(why) => bad.push(why),
                }
            }
            let _ = to.send((good, bad));
        };
        std::thread::Builder::new()
            .name("splice-attach".into())
            .spawn(check)
            .map_err(|e| format!("The proxy cannot be looked at: {e}"))?;
        self.offers.checking = Some(from);
        Ok(())
    }

    pub(crate) fn raw_detach(&mut self, ids: &[splice_model::MediaId]) -> Result<(), String> {
        let to: Vec<_> = ids.iter().map(|id| (id.clone(), None)).collect();
        if !self.edit(|p, ctx, _| attached(p, &to, ctx))? {
            return Err("No proxy is attached.".into());
        }
        self.raw_attached_changed();
        Ok(())
    }

    fn raw_attached_changed(&mut self) {
        self.strips.raw_again();
        self.media_files.refresh();
        self.program.renderer.redraw();
        self.program_rerender();
        self.source.redraw_engine();
    }

    /// Items relinked to the same clip at another place keep their proxies by its name there. That
    /// joins the step that relinked them: what a thread found out of the files is no edit.
    fn raw_attached_moved(&mut self) {
        let moved: HashMap<Names, Names> = self.proxies.view().attached_moved().into_iter().collect();
        if moved.is_empty() {
            return;
        }
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let named = |m: &Media| {
            let now = moved.get(&Names::of(m, base.as_deref()))?.attached()?;
            let mut m = m.clone();
            m.extra.insert(KEY.into(), serde_json::to_value(now).ok()?);
            Some(m)
        };
        self.doc.editor.revise_media(&named);
        for nest in &mut self.doc.nests {
            nest.parent.revise_media(&named);
        }
    }

    /// The source monitor shows a copy of its item: it is opened again when another proxy is attached
    /// to that, or none any more.
    fn raw_source_follows(&mut self) {
        let Some(shown) = self.source.engine.as_ref().and_then(|e| e.project.media.iter().find(|m| is_raw(m))) else {
            return;
        };
        let p = self.doc.project();
        let Some(id) = self.source.media.clone() else { return };
        let Some(now) = splice_model::edit::resolve_subclip(p, p.media_by_id(&id).map(|m| &**m)).0 else { return };
        if now.extra.get(KEY) != shown.extra.get(KEY) {
            let clip = self.source.engine_clip();
            let _ = self.open_source_from(&id, None, clip.as_deref());
        }
    }

    /// Closes attached films that are not shown any more (proxies off, detached, undone, their item
    /// removed): they lie in the camera's folder, which Windows moves only while nothing in it is open.
    fn raw_attached_let_go(&mut self) {
        let (p, on, turns) = (self.doc.project(), self.prefs.use_proxies, self.proxies.view().attached_turns().1);
        let same = |(q, was, t): &(_, _, _)| *was == on && *t == turns && splice_model::ValidProject::ptr_eq(p, q);
        if self.offers.of.as_ref().is_some_and(same) {
            return;
        }
        let film = |m: &Arc<Media>| {
            let names = Names::of(m, self.doc.base_dir());
            // (A relinked one is looked at though nothing shows it: its original may be away next time.)
            if !names.attached()?.names(m) {
                self.proxies.view().attached(&names);
            }
            match self.proxies.view().attached_known(&names)? {
                State::Here(film) => Some(film),
                _ => None,
            }
        };
        let now = p.media.iter().filter_map(film).filter(|_| on).collect();
        let turned = self.offers.of.replace((p.clone(), on, turns)).is_none_or(|(_, _, t)| t != turns);
        let before = std::mem::replace(&mut self.offers.in_use, now);
        for gone in before.difference(&self.offers.in_use) {
            self.program.renderer.forget(gone);
            self.source.forget_film(gone);
        }
        self.raw_source_follows();
        if turned {
            // (One that rests now is offered another.)
            self.offers.seen = None;
            self.raw_attached_changed();
        } else if !before.is_subset(&self.offers.in_use) {
            self.program_rerender();
        }
    }

    /// Each frame: looks for cameras' proxies of items not looked at, and takes in what was found.
    pub(crate) fn raw_proxies_frame(&mut self, ctx: &egui::Context) {
        use std::sync::mpsc::TryRecvError;
        self.raw_attached_moved();
        self.raw_attached_let_go();
        let mut done = false;
        while let Some(from) = &self.offers.looking {
            match from.try_recv() {
                Ok((names, film)) => {
                    if let Some(f) = film {
                        self.offers.new += 1;
                        self.offers.found.insert(names, f);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.offers.looking = None;
                    done = true;
                }
            }
        }
        if done && std::mem::take(&mut self.offers.new) > 0 {
            let n = self.raw_offers().len();
            if n > 0 {
                let of =
                    if n == 1 { "A camera's proxy lies".into() } else { format!("Cameras' proxies of {n} clips lie") };
                self.notify(format!("{of} beside the RAW files: Window > Proxies attaches them."));
            }
        }
        match self.offers.checking.as_ref().map(|c| c.try_recv()) {
            None | Some(Err(TryRecvError::Empty)) => {}
            Some(Err(TryRecvError::Disconnected)) => self.offers.checking = None,
            Some(Ok((good, bad))) => {
                self.offers.checking = None;
                self.raw_attach_checked(good, bad);
            }
        }
        if self.offers.ready()
            && self.offers.seen.as_ref().is_none_or(|p| !splice_model::ValidProject::ptr_eq(p, self.doc.project()))
        {
            self.raw_look_for(ctx);
        }
        if !self.offers.ready() || self.proxies.view().attached_turns().0 {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn raw_attach_checked(&mut self, good: Vec<Attaching>, bad: Vec<String>) {
        let p = self.doc.project();
        let base = self.doc.base_dir();
        // (Of the item as it was checked: another project may be open by now.)
        let same = |(id, names, _): &Attaching| {
            p.media_by_id(id).is_some_and(|m| is_raw(m) && Names::of_file(m, base) == *names)
        };
        let to: Vec<_> = good.into_iter().filter(same).map(|(id, _, f)| (id, Some(f))).collect();
        let n = to.len();
        let made = if n > 0 { self.edit(|p, ctx, _| attached(p, &to, ctx)).map(|_| ()) } else { Ok(()) };
        self.raw_attached_changed();
        let more = if bad.len() > 1 { format!(" ({} more do not fit.)", bad.len() - 1) } else { String::new() };
        match (made, bad.first()) {
            (Err(e), _) => self.notify_error(e),
            (Ok(()), Some(why)) => self.notify_error(format!("Not attached: {why}{more}")),
            (Ok(()), None) if n > 0 => self.notify(format!(
                "Attached {}. Exports use the originals.",
                if n == 1 { "the proxy".into() } else { format!("{n} proxies") }
            )),
            _ => {}
        }
    }

    /// The items of the project cameras' proxies are found for and not attached.
    pub(crate) fn raw_offers(&self) -> Vec<(splice_model::MediaId, PathBuf)> {
        if self.offers.found.is_empty() {
            return Vec::new();
        }
        let p = self.doc.project();
        p.media.iter().filter_map(|m| Some((m.id.clone(), self.raw_offer(m)?.clone()))).collect()
    }

    fn raw_look_for(&mut self, ctx: &egui::Context) {
        let p = self.doc.project().clone();
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let new: Vec<(Media, Names)> = p
            .media
            .iter()
            .filter(|m| self.raw_wants_offer(m))
            .map(|m| ((**m).clone(), Names::of_file(m, base.as_deref())))
            .collect();
        let new: Vec<_> = new.into_iter().filter(|(_, n)| self.offers.asked.insert(n.clone())).collect();
        self.offers.seen = Some(p);
        if new.is_empty() {
            return;
        }
        let (to, from) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let over = splice_raw::bridge::pool().until_ended();
        let look = move || {
            for (m, names) in new {
                let original = names.file().filter(|f| !f.proxy).map(|f| f.path);
                let film = original.as_ref().and_then(|o| {
                    let film = camera_proxy(o)?;
                    match fits(&m, Some(o), &film, &over) {
                        Ok(()) => Some(film),
                        Err(why) => {
                            log::info!("a film beside a RAW clip is no proxy of it: {why}");
                            None
                        }
                    }
                });
                if over.load(Ordering::Relaxed) || to.send((names, film)).is_err() {
                    return;
                }
            }
            drop(to);
            ctx.request_repaint();
        };
        if std::thread::Builder::new().name("splice-camera-proxies".into()).spawn(look).is_ok() {
            self.offers.looking = Some(from);
        }
    }

    /// In the RAW section of clip `c`: which proxy its monitor shows, or why none.
    pub(crate) fn raw_proxy_words(&mut self, ui: &mut egui::Ui, c: &Clip, m: &Media, f: &MediaFile) {
        let on = self.prefs.use_proxies;
        let shown = self.raw_stand_in(Some(c), m, f, on);
        self.raw_rests_section(ui, m);
        let gone = if f.proxy { "The original is not here" } else { "The original cannot be shown" };
        let kept = "What is set here is kept for the original.";
        let missing = f.proxy || !self.raw_readable(m, f);
        let (warn, text) = match shown.as_ref().map(|s| s.of) {
            Some(StandInOf::Same) if missing => (false, format!("{gone}: you see the proxy made with these settings.")),
            Some(StandInOf::Same) => {
                (false, "The monitor shows a proxy made with these settings. Exports develop the original.".into())
            }
            Some(StandInOf::Attached) if missing => {
                (true, format!("{gone}: you see the attached proxy, in the look it was made with. {kept}"))
            }
            Some(StandInOf::Attached) => (
                false,
                "The monitor shows the attached proxy: the camera's own look, not quite the original's. \
                 Exports develop the original."
                    .into(),
            ),
            Some(StandInOf::Another) => (true, format!("{gone}: you see a proxy made with other RAW settings. {kept}")),
            None if f.proxy => {
                (true, format!("{gone}: you see the proxy the project came with, in the look it was made with. {kept}"))
            }
            None if !on || missing => return,
            None => {
                let settings = splice_engine::camera_raw::settings_of(c.raw_settings.as_ref(), m);
                let look = raw_proxy::look_of(Some(c), m).0;
                let names = Names::of_file(m, self.doc.base_dir());
                if let Some(why) = raw_proxy::no_proxy(&settings) {
                    (false, why.into())
                } else if self.proxies.making(&names, look) {
                    (false, "A proxy with these settings is being made: until then you see the original.".into())
                } else {
                    let none = "No proxy is made with these settings: the monitor shows the original.";
                    ui.add(egui::Label::new(egui::RichText::new(none).small().color(crate::theme::MUTED)).wrap());
                    if ui.button("Make a proxy").on_hover_text("With this clip's RAW settings").clicked() {
                        self.pending.push(Command::Proxies(Do::MakeFor(vec![c.id.clone()])));
                    }
                    return;
                }
            }
        };
        let color = if warn { crate::theme::WARN } else { crate::theme::MUTED };
        ui.add(egui::Label::new(egui::RichText::new(text).small().color(color)).wrap());
    }

    /// In the RAW section: that the proxy attached to `m` does not count, and what can be done.
    pub(crate) fn raw_rests_section(&mut self, ui: &mut egui::Ui, m: &Media) {
        let Some(rests) = self.raw_rests(m) else { return };
        ui.add(egui::Label::new(egui::RichText::new(rests.why).small().color(crate::theme::WARN)).wrap());
        ui.horizontal(|ui| {
            let film = self.raw_offer(m).cloned().or(rests.again);
            if let Some(f) = film
                && ui
                    .button(format!("Attach {}", f.file_name().unwrap_or_default().to_string_lossy()))
                    .on_hover_text(format!(
                        "{}\nIf it is this clip's: its length, rate and shape are looked at first.",
                        f.display()
                    ))
                    .clicked()
            {
                self.pending.push(Command::Proxies(Do::Attach(vec![(m.id.clone(), f)])));
            }
            if ui.button("Detach").on_hover_text("The film stays where it is").clicked() {
                self.pending.push(Command::Proxies(Do::Detach(vec![m.id.clone()])));
            }
        });
    }

    /// The menu entries of RAW items `ids`: `m` is the one clicked.
    pub(crate) fn raw_proxy_menu(&mut self, ui: &mut egui::Ui, m: &Media, ids: &[splice_model::MediaId]) {
        if !is_raw(m) {
            return;
        }
        let p = self.doc.project().clone();
        let items: Vec<&Media> = ids.iter().filter_map(|id| p.media_by_id(id)).map(|m| &**m).collect();
        let offers: Vec<_> = items.iter().filter_map(|m| Some((m.id.clone(), self.raw_offer(m)?.clone()))).collect();
        if !offers.is_empty() {
            let label = match offers.as_slice() {
                [(_, f)] => {
                    format!("Attach the camera's proxy ({})", f.file_name().unwrap_or_default().to_string_lossy())
                }
                all => format!("Attach the cameras' proxies ({})", all.len()),
            };
            let tip = "The monitors show it while proxies are on. Exports always use the original.";
            if ui.button(label).on_hover_text(tip).clicked() {
                self.pending.push(Command::Proxies(Do::Attach(offers)));
                ui.close();
            }
        }
        if ids.len() < 2 && ui.button("Attach a proxy…").on_hover_text("A film made of the clip already").clicked() {
            self.open_file_dialog(crate::dialogs::Purpose::AttachProxy(m.id.clone()));
            ui.close();
        }
        let have: Vec<_> = items.iter().filter(|m| m.extra.contains_key(KEY)).map(|m| m.id.clone()).collect();
        if !have.is_empty() && ui.button("Detach the proxy").on_hover_text("The file stays where it is").clicked() {
            self.pending.push(Command::Proxies(Do::Detach(have)));
            ui.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The looks proxies are made in are those of the clips that show the file: in a nest, as a
    /// subclip and as an angle of a multicam clip, too; at most four, and none in linear light.
    #[test]
    fn proxies_are_made_in_the_looks_of_the_clips() {
        let raw = |id: &str| {
            json!({"id": id, "name": id, "src": format!("/gone/{id}.braw"), "type": "video", "duration": 10,
                "raw": true, "rawFormat": "braw", "fps": 24})
        };
        let clip = |id: &str, m: &str, at: f64, more: serde_json::Value| {
            let mut c =
                json!({"id": id, "mediaId": m, "type": "video", "track": 1, "start": at, "duration": 1, "in": 0});
            c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            c
        };
        let iso = |n: u32| json!({"rawSettings": {"decodeUsing": "clip", "iso": n}});
        let nest = json!({"name": "n", "width": 64, "height": 36, "fps": 24, "media": [raw("a")],
            "clips": [clip("in", "a", 0.0, iso(200))]});
        let mut clips = vec![
            clip("one", "a", 0.0, json!({})),
            clip("two", "a", 1.0, iso(100)),
            clip("again", "a", 2.0, iso(100)),
            clip("sub", "s", 3.0, iso(100)),
            clip("nest", "n", 4.0, json!({})),
            clip("angles", "mc", 5.0, iso(300)),
        ];
        let v = |clips: &[serde_json::Value]| {
            let v = json!({"name": "p", "width": 64, "height": 36, "fps": 24, "clips": clips, "media": [raw("a"), raw("b"),
                {"id": "s", "name": "s", "src": "", "type": "video", "duration": 2, "parentMediaId": "a", "subclipIn": 1,
                 "subclipOut": 3},
                {"id": "n", "name": "n", "src": "", "type": "video", "duration": 1, "nestedSequence": "x", "nestedProject": nest},
                {"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 5,
                 "multicam": {"angles": [{"mediaId": "a"}, {"mediaId": "b"}]}}]});
            splice_model::migrate::open_any(&v.to_string()).unwrap().project
        };
        let jobs_of = |p: &Project, id: &str| {
            let used = looks_used(p, None);
            let m = p.media.iter().find(|m| m.id.as_str() == id).unwrap();
            let (jobs, left) = jobs(m, used.get(&Names::of_file(m, None)));
            let iso = |j: &RawJob| j.settings.as_ref().and_then(|s| s.iso).map_or(0, |v| v as u32);
            (jobs.iter().map(iso).collect::<Vec<_>>(), left)
        };
        let p = v(&clips);
        let (mut a, left) = jobs_of(&p, "a");
        assert_eq!(a.first(), Some(&100), "the most used first");
        a.sort_unstable();
        assert_eq!((a, left), (vec![0, 100, 200, 300], 0));
        // An angle nobody else shows, and an item in no clip: the file's own look.
        assert_eq!(jobs_of(&p, "b"), (vec![300], 0));
        clips.truncate(1);
        assert_eq!(jobs_of(&v(&clips), "b"), (vec![0], 0));
        // More than four, and one in linear light: counted, not made.
        clips.extend((1..=5).map(|i| clip(&format!("c{i}"), "a", f64::from(i), iso(i * 100))));
        clips.push(clip("light", "a", 7.0, json!({"rawSettings": {"gamma": "linear"}})));
        let (some, left) = jobs_of(&v(&clips), "a");
        assert_eq!((some.len(), left), (4, 3));
    }

    /// Splice's own in the clip's look, else the attached one for a clip in the file's own look, else the
    /// original; and what there is where it cannot be shown.
    #[test]
    fn the_one_that_fits_is_picked() {
        let path = |s: &str| PathBuf::from(s);
        let all =
            StandIns { made: vec![(1, path("new")), (2, path("old"))], attached: Some(path("own")), version: None };
        let of = |look, own, readable| StandInFor { look, own, readable };
        let pick = |s: &StandIns, w| s.pick(w).map(|s| (s.path.to_string_lossy().into_owned(), s.of));
        let is = |s: &str, of| Some((s.to_owned(), of));
        for readable in [true, false] {
            assert_eq!(pick(&all, of(2, false, readable)), is("old", StandInOf::Same));
            assert_eq!(pick(&all, of(1, true, readable)), is("new", StandInOf::Same));
            assert_eq!(pick(&all, of(3, true, readable)), is("own", StandInOf::Attached));
        }
        assert_eq!(pick(&all, of(3, false, true)), None);
        assert_eq!(pick(&all, of(3, false, false)), is("own", StandInOf::Attached));
        let made = StandIns { attached: None, ..all };
        assert_eq!(pick(&made, of(3, true, true)), None);
        assert_eq!(pick(&made, of(3, true, false)), is("new", StandInOf::Another));
        assert_eq!(pick(&StandIns::default(), of(3, true, false)), None);
    }
}
