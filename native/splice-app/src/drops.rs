//! Files dragged from the system's file manager: dropped on the bins they are imported, folders
//! too, into the bin under the pointer; dropped on a timeline track they are imported and placed
//! there one after another, as the source monitor's picture is, in one undo step.
//!
//! The window library says which files are dropped and not where, so [`pointer`] asks the system.
//! Where it cannot tell, the files go into the open bin, and the status bar says so. (On Wayland
//! the library passes on no drops at all.)

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use egui::{Rect, Stroke, StrokeKind, Ui};
use splice_model::edit::ops::{self, RowItem};
use splice_model::edit::project_ops;
use splice_model::schema::{Clip, Media, TrackRef};

use splice_model::{ClipId, MediaId, Time};

use crate::app::{SpliceApp, media_item};
use crate::background::Done;
use crate::commands::{Command, SelectMode};
use crate::probe::{ProbeInfo, ProbeResult};
use crate::theme;

/// Where files go.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target {
    /// The bin they are filed in (`None`: the top of the pool).
    pub bin: Option<String>,
    /// The track and time they are placed at too, and whether what is there makes room.
    pub place: Option<(TrackRef, Time, bool)>,
}

/// The sequence that was open: the nested ones entered, from the outermost.
pub type Sequence = Vec<MediaId>;

/// What can be asked about dropped files ([`Command::Files`]).
#[derive(Clone, Debug)]
pub enum Do {
    Drop(Vec<PathBuf>, Target),
    /// The dropped files, looked at: into the project.
    Land(Box<Landed>),
}

/// Dropped files that have been looked at.
#[derive(Clone)]
pub struct Landed {
    target: Target,
    on: Sequence,
    files: Vec<ProbeInfo>,
    /// Files dropped with them that are no media.
    others: usize,
}

impl std::fmt::Debug for Landed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} files, {:?}", self.files.len(), self.target)
    }
}

impl Landed {
    /// The first picture that would go on the timeline.
    pub(crate) fn first_picture(&self) -> Option<(&str, &ProbeInfo)> {
        let on_video = self.target.place.is_some_and(|p| !p.0.is_audio());
        self.files.iter().find(|i| on_video && i.video && !i.still).map(|i| (i.name.as_str(), i))
    }
}

/// Dropped files being looked at.
struct Landing {
    generation: u64,
    target: Target,
    on: Sequence,
    others: usize,
    /// In the order they were dropped, with what was found so far.
    files: Vec<(PathBuf, Option<Result<ProbeInfo, String>>)>,
    /// Where in `files` those not looked at yet are.
    waiting: HashMap<PathBuf, Vec<usize>>,
}

/// Files over the window, and those dropped and on their way into the project.
#[derive(Default)]
pub struct Drops {
    /// The system did not say where the pointer is.
    pub blind: bool,
    /// Ctrl is held, the system says.
    ctrl: bool,
    /// Bins drawn this frame.
    bins: Vec<(Rect, String)>,
    /// The dropped files went to the timeline this frame.
    taken: bool,
    landing: Vec<Landing>,
}

/// Files over the window or just dropped on it.
pub fn dragged(ctx: &egui::Context) -> bool {
    ctx.input(|i| !i.raw.hovered_files.is_empty() || !i.raw.dropped_files.is_empty())
}

/// The files dropped this frame.
fn dropped(ctx: &egui::Context) -> Vec<PathBuf> {
    ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect())
}

fn outline(ui: &Ui, r: Rect) {
    ui.painter().rect_stroke(r, 2.0, Stroke::new(2.0, theme::ACCENT), StrokeKind::Inside);
}

impl SpliceApp {
    /// A bin was drawn at `r`: files can be dropped on it.
    pub(crate) fn drop_bin(&mut self, ui: &Ui, r: Rect, bin: &str) {
        if !dragged(ui.ctx()) || self.drops.blind {
            return;
        }
        if ui.ctx().pointer_latest_pos().is_some_and(|p| r.contains(p)) {
            outline(ui, r);
        }
        self.drops.bins.push((r, bin.to_owned()));
    }

    /// Files dropped on the timeline at `to`: imported and placed there.
    pub(crate) fn drop_on_track(&mut self, ctx: &egui::Context, (lane, at): (TrackRef, Time), insert: bool) {
        let files = dropped(ctx);
        if files.is_empty() || self.dialog.is_some() {
            return;
        }
        self.drops.taken = true;
        let target = Target { bin: self.bins.current.clone(), place: Some((lane, at, insert || self.drops.ctrl)) };
        self.pending.push(Command::Files(Do::Drop(files, target)));
    }

    /// Whether files are over (or dropped on) a panel drawn at `r`.
    pub(crate) fn files_over(&self, ctx: &egui::Context, r: Rect) -> bool {
        let there = || ctx.pointer_latest_pos().is_some_and(|p| r.contains(p));
        !self.drops.blind && self.dialog.is_none() && dragged(ctx) && there()
    }

    /// Each frame, once the panels are drawn: files dropped anywhere but on a track.
    pub(crate) fn drops_frame(&mut self, ctx: &egui::Context) {
        let bins = std::mem::take(&mut self.drops.bins);
        let taken = std::mem::take(&mut self.drops.taken);
        if dragged(ctx) {
            // The pointer moves without a word from the window library.
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
        let files = dropped(ctx);
        if files.is_empty() || taken {
            return;
        }
        if self.dialog.is_some() {
            self.notify_error("Close the open dialog, then drop the files again.".to_string());
            return;
        }
        let at = ctx.pointer_latest_pos().filter(|_| !self.drops.blind);
        let over = at.and_then(|at| bins.into_iter().find(|(r, _)| r.contains(at))).map(|(_, bin)| bin);
        let bin = over.or_else(|| self.bins.current.clone());
        self.pending.push(Command::Files(Do::Drop(files, Target { bin, place: None })));
    }

    /// The sequence that is open now.
    pub(crate) fn open_sequence(&self) -> Sequence {
        self.doc.nests.iter().map(|n| n.media.clone()).collect()
    }

    pub(crate) fn files_do(&mut self, what: Do) -> Result<(), String> {
        match what {
            Do::Drop(dropped, target) => {
                self.notify(if self.drops.blind {
                    "The system does not say where files are dropped: importing them into the open bin…"
                } else {
                    "Importing the dropped files…"
                });
                let (generation, on) = (self.generation, self.open_sequence());
                self.background.spawn("dropped", move || {
                    let mut files = Vec::new();
                    let mut others = 0;
                    for p in dropped {
                        if p.is_dir() {
                            files.extend(crate::probe::media_in_folder(&p));
                        } else if crate::probe::is_media_file(&p) {
                            files.push(p);
                        } else {
                            others += 1;
                        }
                    }
                    Done::Dropped { generation, files, others, target, on }
                });
                Ok(())
            }
            Do::Land(landed) => self.land(*landed),
        }
    }

    /// The dropped files and folders were read: their media is looked at.
    pub(crate) fn dropped_listed(&mut self, files: Vec<PathBuf>, others: usize, target: Target, on: Sequence) {
        if files.is_empty() {
            let why = left_out(others).unwrap_or_else(|| "There is no media in what was dropped.".into());
            return self.notify_error(why);
        }
        let mut waiting: HashMap<PathBuf, Vec<usize>> = HashMap::new();
        for (i, f) in files.iter().enumerate() {
            waiting.entry(f.clone()).or_default().push(i);
            splice_media::redact::remember(f);
            self.prober.probe(f.clone(), None);
        }
        let files = files.into_iter().map(|f| (f, None)).collect();
        self.drops.landing.push(Landing { generation: self.generation, target, on, others, files, waiting });
    }

    /// Takes the dropped files' probes out of `results`; a drop goes on when its last is in.
    pub(crate) fn take_dropped(&mut self, results: Vec<ProbeResult>) -> Vec<ProbeResult> {
        self.drops.landing.retain(|l| l.generation == self.generation);
        let mut rest = Vec::new();
        for r in results {
            let of = |l: &&mut Landing| r.media.is_none() && l.waiting.contains_key(&r.path);
            let Some(l) = self.drops.landing.iter_mut().find(of) else {
                rest.push(r);
                continue;
            };
            let same = l.waiting.get_mut(&r.path).expect("found");
            let i = same.remove(0);
            if same.is_empty() {
                l.waiting.remove(&r.path);
            }
            l.files[i].1 = Some(r.result);
        }
        let (ready, waiting) =
            std::mem::take(&mut self.drops.landing).into_iter().partition(|l: &Landing| l.waiting.is_empty());
        self.drops.landing = waiting;
        for l in ready {
            let (mut files, mut failed) = (Vec::new(), Vec::new());
            for (path, found) in l.files {
                match found {
                    Some(Ok(i)) => files.push(i),
                    Some(Err(e)) => failed.push(format!("{}: {e}", path.display())),
                    None => {}
                }
            }
            if !failed.is_empty() {
                self.show_error("Some media could not be imported", failed.join("\n"));
            }
            if !files.is_empty() {
                self.pending.push(Command::Files(Do::Land(Box::new(Landed {
                    target: l.target,
                    on: l.on,
                    files,
                    others: l.others,
                }))));
            }
        }
        rest
    }

    /// Puts looked-at files into the project, and onto the timeline where they were dropped.
    fn land(&mut self, landed: Landed) -> Result<(), String> {
        let Landed { target, on, files, others } = landed;
        let same_sequence = on == self.open_sequence();
        let bins = self.doc.project().bins.clone().unwrap_or_default();
        // (Deleted since the drop: the top of the pool.)
        let bin = target.bin.filter(|b| bins.contains(b));
        let items: Vec<(Media, ProbeInfo)> = files
            .into_iter()
            .map(|info| (media_item(&self.doc.editor.ids.fresh(), &info, bin.clone()), info))
            .collect();
        let ids: Vec<MediaId> = items.iter().map(|(m, _)| m.id.clone()).collect();
        let media: Vec<Media> = items.iter().map(|(m, _)| m.clone()).collect();
        let sound = self.source.sound_target;
        let mut refused = None;
        let mut placed = 0;
        self.edit(|p, c, make| {
            let Some(mut now) = project_ops::add_media(p, media, c)? else { return Ok(None) };
            let Some((lane, at, insert)) = target.place else { return Ok(Some(now)) };
            let mut row = Vec::new();
            for (item, _) in &items {
                match crate::commands::drop_tracks(item, lane, sound) {
                    Ok((track, audio_track)) => row.push(RowItem { media: item.id.clone(), track, audio_track }),
                    Err(why) => refused = Some(why),
                }
            }
            if !same_sequence {
                refused = Some("another sequence is open than the one they were dropped on.".into());
                return Ok(Some(now));
            }
            // (Where the timeline takes none of them, they are imported all the same.)
            match ops::place_in_a_row(&now, &row, insert, at, c, make) {
                Ok(done) => {
                    placed = done.placed;
                    refused = done.refused.or(refused.take());
                    now = done.next.unwrap_or(now);
                }
                Err(why) => refused = Some(why.message),
            }
            Ok(Some(now))
        })?;
        let n = ids.len();
        let no_picture = crate::probe::without_picture(items.iter().map(|(_, i)| i));
        for ((_, info), id) in items.into_iter().zip(&ids) {
            self.probed.insert(id.clone(), info);
        }
        // (Not the halves of a clip an insert cut in two.)
        let dropped_ids: HashSet<&MediaId> = ids.iter().collect();
        let dropped = |c: &&std::sync::Arc<Clip>| c.media_id.as_ref().is_some_and(|m| dropped_ids.contains(m));
        let new: Vec<ClipId> = self.doc.project().clips.iter().filter(dropped).map(|c| c.id.clone()).collect();
        if !new.is_empty() {
            let end = new.iter().filter_map(|i| self.doc.project().clip(i)).map(|c| c.end()).max();
            self.doc.editor.time = end.unwrap_or(self.doc.editor.time);
            self.select(new, SelectMode::Replace);
        } else if self.source.media.is_none() {
            let _ = self.open_source(&ids[0], None);
        }
        let of = if n == 1 { "1 item".to_owned() } else { format!("{n} items") };
        let mut said = match &refused {
            Some(why) => format!("Imported {of}, placed {placed}: {why}"),
            None if placed > 0 => format!("Imported and placed {of}."),
            None if self.drops.blind => {
                format!("Imported {of} into the open bin: the system does not say where files are dropped.")
            }
            None => format!("Imported {of} into {}.", bin.as_deref().unwrap_or("the media pool")),
        };
        for more in left_out(others).iter().chain(&no_picture) {
            said.push(' ');
            said.push_str(more);
        }
        if refused.is_some() || others > 0 || no_picture.is_some() {
            self.notify_error(said)
        } else {
            self.notify(said)
        }
        self.proxies_on_import(&ids);
        Ok(())
    }
}

/// What is said of dropped files that are no media.
fn left_out(others: usize) -> Option<String> {
    let what = match others {
        0 => return None,
        1 => "1 file is".to_owned(),
        n => format!("{n} files are"),
    };
    Some(format!("{what} not video, sound or a picture, and not imported."))
}

/// Asks the system where the pointer is over the editor's window, in its pixels, and whether Ctrl
/// is held.
pub type Pointer = Box<dyn Fn() -> Option<((f32, f32), bool)>>;

/// [`Pointer`] for a window, where the system tells.
pub fn pointer(window: raw_window_handle::RawWindowHandle) -> Option<Pointer> {
    #[cfg(target_os = "linux")]
    {
        use raw_window_handle::RawWindowHandle;
        use x11rb::protocol::xproto::{ConnectionExt as _, KeyButMask};
        let id = match window {
            RawWindowHandle::Xlib(w) => u32::try_from(w.window).ok()?,
            RawWindowHandle::Xcb(w) => w.window.get(),
            _ => return None,
        };
        let (connection, _) = x11rb::connect(None).ok()?;
        Some(Box::new(move || {
            let r = connection.query_pointer(id).ok()?.reply().ok().filter(|r| r.same_screen)?;
            Some(((f32::from(r.win_x), f32::from(r.win_y)), r.mask.contains(KeyButMask::CONTROL)))
        }))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let raw_window_handle::RawWindowHandle::Win32(w) = window else { return None };
        let hwnd = w.hwnd.get();
        Some(Box::new(move || {
            let mut p = POINT { x: 0, y: 0 };
            // SAFETY: `p` is a place for one point; the window is the editor's own.
            let told = unsafe { GetCursorPos(&mut p) != 0 && ScreenToClient(hwnd as _, &mut p) != 0 };
            // SAFETY: a plain question about the keyboard.
            let ctrl = unsafe { GetAsyncKeyState(i32::from(VK_CONTROL)) } < 0;
            told.then_some(((p.x as f32, p.y as f32), ctrl))
        }))
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = window;
        None
    }
}

/// Files are over the window or dropped: tells egui where the pointer is.
pub fn aim(drops: &mut Drops, pointer: Option<&Pointer>, ctx: &egui::Context, raw: &mut egui::RawInput) {
    if raw.hovered_files.is_empty() && raw.dropped_files.is_empty() {
        return;
    }
    let told = pointer.and_then(|p| p());
    drops.blind = told.is_none();
    if let Some(((x, y), ctrl)) = told {
        raw.events.push(egui::Event::PointerMoved(egui::pos2(x, y) / ctx.pixels_per_point()));
        // (Not as an egui event: a window without the keyboard would not hear of its release.)
        drops.ctrl = ctrl;
    }
}
