//! Camera RAW clips without a picture, looked at again: one still being copied when it was imported,
//! one whose decoder is installed while Splice runs. Only while there is such a clip, a thread looks
//! every [`EVERY`] at its file, its settings file and its decoder; when one of them has changed and
//! then stayed as it is for one look, the clip is read again, and its item gets the length, rate and
//! size that nobody could tell when it was imported.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use splice_model::schema::Media;
use splice_raw::sequence::{Stamp, stamp};
use splice_raw::{bridge, vendor};

use crate::app::SpliceApp;
use crate::notices;
use crate::probe::ProbeInfo;

/// How often it is looked, at most.
pub const EVERY: Duration = Duration::from_secs(2);

/// A clip its decoder could not open, though neither has changed since, is tried again after this,
/// then after twice as long each time: the computer may have been too busy for a decoder's process.
const TRY_AGAIN: Duration = Duration::from_secs(20);
const TRY_AGAIN_MOST: Duration = Duration::from_secs(600);

/// What reading a clip depends on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    file: Option<Stamp>,
    settings: Option<Stamp>,
    decoder: (bool, Option<PathBuf>, Option<PathBuf>),
}

impl Seen {
    /// As it is now (looks at the disk, and starts a decoder's library where that is new).
    pub fn of(path: &Path) -> Seen {
        let decoder = vendor::detect(path).map(|f| vendor::resolve(vendor::backend_for(f).id));
        Seen {
            file: stamp(path),
            settings: stamp(&bridge::settings_file(path)),
            decoder: decoder.map(|r| (r.available, r.path, r.sdk_path)).unwrap_or_default(),
        }
    }
}

/// What one look found.
type Looks = Vec<(PathBuf, Seen)>;

/// What the last looks found.
#[derive(Default)]
pub struct RawAgain {
    looking: Option<(Instant, Receiver<Looks>)>,
    next: Option<Instant>,
    /// The last look, and the one before it.
    last: HashMap<PathBuf, (Seen, Option<Seen>)>,
    /// The files being read again, as each was when that was asked.
    read: HashMap<PathBuf, Seen>,
    /// When one that has not changed is tried again, and how long that waits.
    tries: HashMap<PathBuf, (Instant, Duration)>,
}

impl RawAgain {
    /// `path` was read. (What the items know says from here on whether to read it again: a decoder
    /// may go, come back, go, and be the same again.)
    pub(crate) fn answered(&mut self, path: &Path) {
        self.read.remove(path);
    }

    /// Whether a clip that has not changed is due to be tried again.
    fn due(&mut self, path: &Path, now: Instant) -> bool {
        let (at, wait) = self.tries.entry(path.to_path_buf()).or_insert((now + TRY_AGAIN, TRY_AGAIN));
        let due = now >= *at;
        if due {
            *wait = (*wait * 2).min(TRY_AGAIN_MOST);
            *at = now + *wait;
        }
        due
    }
}

impl SpliceApp {
    /// Takes in a finished look and starts the next one when it is time.
    pub(crate) fn look_at_raw_again(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if let Some((since, rx)) = &self.raw_again.looking {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return ctx.request_repaint_after(EVERY / 4),
                got => {
                    // (A slow share is looked at less often.)
                    self.raw_again.next = Some(now + EVERY.max(since.elapsed() * 10));
                    self.raw_again.looking = None;
                    self.raw_looked_at(got.unwrap_or_default());
                }
            }
        }
        if let Some(wait) = self.raw_again.next.and_then(|t| t.checked_duration_since(now)) {
            return ctx.request_repaint_after(wait);
        }
        let paths = self.raw_without_picture();
        if paths.is_empty() {
            self.raw_again = RawAgain::default();
            return;
        }
        self.raw_again.last.retain(|p, _| paths.contains(p));
        self.raw_again.read.retain(|p, _| paths.contains(p));
        self.raw_again.tries.retain(|p, _| paths.contains(p));
        let (tx, rx) = channel();
        let look = move || {
            let all = paths.into_iter().map(|p| {
                let seen = Seen::of(&p);
                (p, seen)
            });
            let _ = tx.send(all.collect());
        };
        self.raw_again.next = Some(now + EVERY);
        if std::thread::Builder::new().name("raw-again".into()).spawn(look).is_ok() {
            self.raw_again.looking = Some((now, rx));
        }
        ctx.request_repaint_after(EVERY / 4);
    }

    /// The files of the items that had no picture when they were read; and every camera RAW file
    /// here while a monitor that stands still has none for a clip.
    fn raw_without_picture(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> =
            self.probed.values().filter(|i| i.no_picture.is_some()).map(|i| i.path.clone()).collect();
        if self.a_still_monitor_has_none() {
            let raw = self.doc.project().media.iter().filter(|m| m.raw == Some(true));
            out.extend(raw.filter_map(|m| self.probed.get(&m.id)).map(|i| i.path.clone()));
        }
        out.sort();
        out.dedup();
        out
    }

    fn a_still_monitor_has_none(&self) -> bool {
        let program = self.transport.rate == 0.0 && notices::no_picture(self.program.renderer.notices()).is_some();
        program || self.source.rate == 0.0 && self.source.engine.as_ref().is_some_and(|e| e.no_picture.is_some())
    }

    fn raw_looked_at(&mut self, looks: Looks) {
        let mut draw = false;
        for (path, seen) in looks {
            let (last, before) = match self.raw_again.last.remove(&path) {
                Some((a, b)) => (Some(a), b),
                None => (None, None),
            };
            let settled = last.as_ref() == Some(&seen);
            // (What the engine has open it looks at itself, once it draws again; a file that was
            // changing until now it may only take when it has rested.)
            draw |= !settled || before != last;
            if settled && self.raw_again.read.get(&path) != Some(&seen) {
                let due = seen.decoder.0 && self.raw_again.due(&path, Instant::now());
                let changed =
                    |i: &ProbeInfo| i.path == path && i.no_picture.is_some() && (due || i.seen.as_ref() != Some(&seen));
                let of: Vec<_> = self.probed.iter().filter(|(_, i)| changed(i)).map(|(id, _)| id.clone()).collect();
                if !of.is_empty() {
                    self.raw_again.read.insert(path.clone(), seen.clone());
                }
                of.into_iter().for_each(|id| self.prober.probe(path.clone(), Some(id)));
            }
            self.raw_again.last.insert(path, (seen, last));
        }
        if draw && self.a_still_monitor_has_none() {
            self.draw_raw_again();
        }
    }

    fn draw_raw_again(&mut self) {
        self.program.renderer.redraw();
        self.program_rerender();
        self.source.redraw_engine();
    }

    /// The file of an item was read again: `before` is what was known of it. What it can tell now goes
    /// into the items that lacked it, undone and redone states too (it is no edit).
    pub(crate) fn raw_read_again(&mut self, id: &splice_model::MediaId, before: Option<&ProbeInfo>, info: &ProbeInfo) {
        if info.raw.is_none() || info.no_picture.is_some() {
            return;
        }
        if info.fps().is_some() {
            let base = self.doc.base_dir().map(Path::to_path_buf);
            let learn = |m: &Media| {
                let lacks = m.raw == Some(true) && m.fps.is_none() && m.parent_media_id.is_none();
                (lacks && crate::input_colour::names(m, &info.path, base.as_deref())).then(|| learnt(m, info))
            };
            self.doc.editor.revise_media(&learn);
            for nest in &mut self.doc.nests {
                nest.parent.revise_media(&learn);
            }
        }
        if before.is_none_or(|b| b.no_picture.is_none()) {
            return;
        }
        self.notify(format!("{} can be read now.", info.name));
        // What it would have had when it was imported.
        self.strips.raw_again();
        self.proxies_on_import(std::slice::from_ref(id));
        let shown = self.source.media.as_ref().and_then(|m| self.doc.project().media_by_id(m));
        if shown.is_some_and(|m| {
            splice_model::edit::resolve_subclip(self.doc.project(), Some(m)).0.is_some_and(|r| r.id == *id)
        }) && let Some(m) = self.source.media.clone()
        {
            let _ = self.open_source(&m, None);
        }
        self.draw_raw_again();
    }
}

/// `m` with what its file told when it was read again.
fn learnt(m: &Media, info: &ProbeInfo) -> Media {
    let new = crate::app::media_item(&m.id, info, None);
    let mut m = m.clone();
    (m.fps, m.duration) = (new.fps, new.duration);
    m.audio_channels = new.audio_channels.or(m.audio_channels);
    for k in ["rawFormat", "width", "height", "rawDefaults"] {
        if let Some(v) = new.extra.get(k) {
            m.extra.insert(k.into(), v.clone());
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_that_did_not_change_is_tried_again_ever_more_seldom() {
        let (mut a, p, t) = (RawAgain::default(), Path::new("/gone/A001.braw"), Instant::now());
        let tried: Vec<u64> = (0..200).filter(|s| a.due(p, t + Duration::from_secs(*s))).collect();
        assert_eq!(tried, [20, 60, 140]);
        let late = t + Duration::from_secs(100_000);
        assert!(a.due(p, late) && !a.due(p, late + Duration::from_secs(300)));
        assert!(a.due(p, late + TRY_AGAIN_MOST));
    }
}
