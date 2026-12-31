//! Dialogs: the file browser (open, save, import, relink), the unsaved-changes prompt, a new
//! project, preferences, the keyboard shortcuts editor, crash recovery and about.
//!
//! The file browser is Splice's own (no system dialog), so it looks the same on Windows and
//! Linux and the interface tests can drive it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use egui::{Id, RichText};
use splice_model::{FrameRate, MediaId};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::keymap::{Action, Keymap};
use crate::prefs::Prefs;
use crate::theme;

/// What happens once unsaved changes are dealt with.
#[derive(Clone, Debug, PartialEq)]
pub enum Then {
    Quit,
    Open(PathBuf),
    OpenDialog,
    NewProject,
    /// A new project with these settings, without asking for them.
    New {
        name: String,
        width: u32,
        height: u32,
        rate: FrameRate,
    },
    /// Recover the offered recovery file at this index.
    Recover(usize),
    /// Open sequence or timeline `index` of a Premiere or Resolve project.
    OpenForeign(PathBuf, i64),
    /// Import a timeline file as a new project.
    ImportTimeline(PathBuf),
    /// Join a project that somebody else shares.
    Join(Box<splice_together::line::Invitation>),
}

impl Then {
    /// The command that puts another project in place of the open one, if it is one.
    pub(crate) fn command(&self) -> Option<Command> {
        Some(match self.clone() {
            Then::Open(p) => Command::Open(p),
            Then::Recover(i) => Command::Recover(i),
            Then::OpenForeign(p, i) => Command::OpenForeign(p, i),
            Then::ImportTimeline(p) => Command::ImportTimeline(p),
            Then::New { name, width, height, rate } => Command::NewProject { name, width, height, rate },
            Then::Quit | Then::OpenDialog | Then::NewProject | Then::Join(_) => return None,
        })
    }

    /// Whether `c` is that command.
    pub(crate) fn is(&self, c: &Command) -> bool {
        match (self, c) {
            (Then::Open(a), Command::Open(b)) | (Then::ImportTimeline(a), Command::ImportTimeline(b)) => a == b,
            (Then::Recover(a), Command::Recover(b)) => a == b,
            (Then::OpenForeign(a, i), Command::OpenForeign(b, j)) => a == b && i == j,
            (Then::New { name: a, .. }, Command::NewProject { name: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// What a file browser is choosing.
#[derive(Clone, Debug, PartialEq)]
pub enum Purpose {
    Open,
    SaveAs,
    Import,
    ImportFolder,
    RelinkFolder,
    Relink(MediaId),
    /// A film to attach to a camera RAW item as its proxy.
    AttachProxy(MediaId),
    /// A Premiere project (`.prproj`).
    OpenPremiere,
    /// A Resolve project (`.drp`) or a library's `Project.db`.
    OpenResolve,
    /// A `.cube` look for a clip.
    Lut(splice_model::ClipId),
    /// A `.cube` input LUT for media items.
    InputLut(Vec<MediaId>),
    /// A folder of `.cube` looks to browse.
    LutFolder,
    /// Where proxies go.
    ProxyFolder,
    VoiceFolder,
    /// Where to write the markers list.
    ExportMarkers,
    /// A clip's grade as a `.cube`.
    ExportCube(splice_model::ClipId),
    /// A timeline file to import (FCPXML, FCP 7 XML, EDL, OTIO).
    ImportTimeline,
    /// A SubRip file of captions to add.
    ImportCaptions,
    /// A text file for a title.
    TitleText(splice_model::ClipId),
    /// Where to write the captions.
    ExportCaptions,
    /// The Export dialog's Browse…: the file to export (goes back to that dialog).
    ExportFile,
    /// The FFmpeg program for H.264, HEVC and AV1 (goes back to the preferences).
    FfmpegProgram,
    /// The program or library that reads a camera RAW format (goes back to its window).
    RawDecoder(String),
    /// One of Whisper's models, for speech to text.
    SpeechModel,
}

impl Purpose {
    /// Names the kind of browser for the folder it last used (preferences).
    pub fn key(&self) -> &'static str {
        match self {
            Purpose::Open => "open",
            Purpose::SaveAs => "save",
            Purpose::Import => "import",
            Purpose::ImportFolder => "import-folder",
            Purpose::RelinkFolder => "relink-folder",
            Purpose::Relink(_) => "relink",
            Purpose::AttachProxy(_) => "attach-proxy",
            Purpose::OpenPremiere => "premiere",
            Purpose::OpenResolve => "resolve",
            Purpose::Lut(_) | Purpose::InputLut(_) => "lut",
            Purpose::LutFolder => "lut-folder",
            Purpose::ProxyFolder => "proxy-folder",
            Purpose::VoiceFolder => "voice-folder",
            Purpose::ExportMarkers => "markers",
            Purpose::ExportCube(_) => "lut",
            Purpose::ImportTimeline => "timeline",
            Purpose::ImportCaptions => "captions-import",
            Purpose::TitleText(_) => "title-text",
            Purpose::ExportCaptions => "captions-export",
            Purpose::ExportFile => "export",
            Purpose::FfmpegProgram => "ffmpeg",
            Purpose::RawDecoder(_) => "raw-decoder",
            Purpose::SpeechModel => "speech-model",
        }
    }
    fn title(&self) -> &'static str {
        match self {
            Purpose::Open => "Open project",
            Purpose::SaveAs => "Save project as",
            Purpose::Import => "Import media",
            Purpose::ImportFolder => "Import a folder",
            Purpose::RelinkFolder => "Relink offline media from a folder",
            Purpose::Relink(_) => "Relink media",
            Purpose::AttachProxy(_) => "Attach a proxy",
            Purpose::OpenPremiere => "Open a Premiere project",
            Purpose::OpenResolve => "Open a Resolve project or library",
            Purpose::Lut(_) => "Choose a look LUT",
            Purpose::InputLut(_) => "Choose an input LUT",
            Purpose::LutFolder => "Choose a folder of LUTs",
            Purpose::ProxyFolder => "Choose a folder for proxies",
            Purpose::VoiceFolder => "Choose a folder for recordings",
            Purpose::ExportMarkers => "Export markers",
            Purpose::ExportCube(_) => "Export the grade as a LUT",
            Purpose::ImportTimeline => "Import a timeline",
            Purpose::ImportCaptions => "Import SubRip captions",
            Purpose::TitleText(_) => "Load a title's text",
            Purpose::ExportCaptions => "Export captions",
            Purpose::ExportFile => "Export to",
            Purpose::FfmpegProgram => "Choose the FFmpeg program",
            Purpose::RawDecoder(_) => "Choose the RAW decoder",
            Purpose::SpeechModel => "Choose a speech model",
        }
    }
    /// A file is written under a typed name (asks before replacing one).
    pub fn saves(&self) -> bool {
        matches!(
            self,
            Purpose::SaveAs
                | Purpose::ExportMarkers
                | Purpose::ExportCube(_)
                | Purpose::ExportCaptions
                | Purpose::ExportFile
        )
    }
    /// Whether a folder that is a Resolve library project (it holds a `Project.db`) is offered
    /// as that project.
    fn opens_projects(&self) -> bool {
        matches!(self, Purpose::Open | Purpose::OpenResolve)
    }
    /// What this browser chooses, said under its title.
    fn hint(&self) -> Option<&'static str> {
        Some(match self {
            Purpose::Open => {
                "Splice projects, Premiere projects (.prproj), Resolve projects (.drp, or a project in a Resolve library) and FCPXML, XML, EDL or OTIO timelines."
            }
            Purpose::OpenResolve => {
                "A Resolve project exported as .drp, or a project in a Resolve library (each is a folder holding Project.db; see Resolve projects under Places)."
            }
            Purpose::OpenPremiere => "A Premiere Pro project (.prproj).",
            Purpose::ImportTimeline => "An FCPXML, FCP 7 XML, EDL or OTIO timeline.",
            Purpose::AttachProxy(_) => {
                "A film of the clip in the same length and rate, as cameras write beside RAW files."
            }
            Purpose::Import => "Video, sound and still files. Ctrl+click to choose several.",
            Purpose::RawDecoder(id) if id == "braw" => {
                "Blackmagic's library (BlackmagicRawAPI.dll, libBlackmagicRawAPI.so), or a program that speaks the Splice RAW decoder contract."
            }
            Purpose::RawDecoder(_) => "The maker's decoder program.",
            Purpose::SpeechModel => {
                "One of whisper.cpp's own model files, unchanged (ggml-tiny.bin to ggml-large-v3-turbo.bin)."
            }
            Purpose::TitleText(_) => "A text file (.txt), or a spreadsheet saved as tab-separated text (.txt or .tsv).",
            _ => return None,
        })
    }
    fn folders_only(&self) -> bool {
        matches!(
            self,
            Purpose::ImportFolder
                | Purpose::RelinkFolder
                | Purpose::LutFolder
                | Purpose::ProxyFolder
                | Purpose::VoiceFolder
        )
    }
    fn shows(&self, path: &Path) -> bool {
        match self {
            Purpose::Open => crate::interchange::OpenAs::of(path).is_some(),
            Purpose::SaveAs => path.extension().is_some_and(|e| e == crate::document::EXTENSION || e == "json"),
            Purpose::Import | Purpose::Relink(_) | Purpose::AttachProxy(_) => crate::probe::is_media_file(path),
            Purpose::ImportFolder
            | Purpose::RelinkFolder
            | Purpose::LutFolder
            | Purpose::ProxyFolder
            | Purpose::VoiceFolder => false,
            Purpose::Lut(_) | Purpose::InputLut(_) | Purpose::ExportCube(_) => {
                path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cube"))
            }
            Purpose::ExportMarkers => {
                path.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv") || e.eq_ignore_ascii_case("txt"))
            }
            Purpose::SpeechModel => path.extension().is_some_and(|e| e.eq_ignore_ascii_case("bin")),
            Purpose::ImportCaptions => path.extension().is_some_and(|e| e.eq_ignore_ascii_case("srt")),
            Purpose::TitleText(_) => {
                path.extension().is_some_and(|e| ["txt", "tsv", "tab"].iter().any(|x| e.eq_ignore_ascii_case(x)))
            }
            Purpose::ExportCaptions => {
                path.extension().is_some_and(|e| e.eq_ignore_ascii_case("srt") || e.eq_ignore_ascii_case("vtt"))
            }
            Purpose::ExportFile => {
                path.extension().is_some_and(|e| ["mov", "mp4", "mxf", "mkv"].iter().any(|x| e.eq_ignore_ascii_case(x)))
            }
            Purpose::FfmpegProgram => path.file_stem().is_some_and(|n| n.to_string_lossy().starts_with("ffmpeg")),
            // Programs have any name, or none that says so.
            Purpose::RawDecoder(_) => {
                !cfg!(windows)
                    || path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("dll"))
            }
            Purpose::ImportTimeline => path
                .extension()
                .is_some_and(|e| ["fcpxml", "xml", "edl", "otio"].iter().any(|x| e.eq_ignore_ascii_case(x))),
            Purpose::OpenPremiere => path.extension().is_some_and(|e| e.eq_ignore_ascii_case("prproj")),
            Purpose::OpenResolve => {
                path.extension().is_some_and(|e| e.eq_ignore_ascii_case("drp"))
                    || path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("project.db"))
            }
        }
    }
}

/// A folder's listing, made off the interface thread ([`FileBrowser`]).
pub struct Listing {
    /// The folder listed (`None`: a typed path that is not there; the browser stays put).
    pub dir: Option<PathBuf>,
    pub entries: Vec<Entry>,
    pub error: Option<String>,
    /// A typed file: selected once its folder is listed.
    pub select: Option<PathBuf>,
}

/// What a listed file or folder is, for its icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Folder,
    Project,
    Timeline,
    Media,
    Other,
}

/// A row of a folder's listing.
#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    /// The name in lower case (the filter and the order by name).
    key: String,
    pub dir: bool,
    /// A file this browser can choose (folders can always be gone into).
    pub usable: bool,
    /// A folder that is a Resolve library project: the `Project.db` it opens.
    pub opens: Option<PathBuf>,
    pub group: Group,
    /// What it is, in words ("Resolve project", "MOV media", "Folder").
    pub kind: String,
    /// Bytes (files) and seconds since 1970 it was changed, for ordering.
    pub bytes: u64,
    pub mtime: i64,
    /// The size and the change time as shown ("" when unknown).
    pub size: String,
    pub modified: String,
}

/// What a file or folder is, in words, and its group.
fn describe(path: &Path, dir: bool, project: bool) -> (Group, String) {
    if project {
        return (Group::Project, "Resolve library project".into());
    }
    if dir {
        return (Group::Folder, "Folder".into());
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("project.db")) {
        return (Group::Project, "Resolve library project".into());
    }
    let (group, kind) = match ext.as_str() {
        e if e == crate::document::EXTENSION => (Group::Project, "Splice project"),
        "prproj" => (Group::Project, "Premiere project"),
        "drp" => (Group::Project, "Resolve project"),
        "json" => (Group::Project, "Splice project (JSON)"),
        "fcpxml" => (Group::Timeline, "FCPXML timeline"),
        "xml" => (Group::Timeline, "XML timeline"),
        "edl" => (Group::Timeline, "EDL timeline"),
        "otio" => (Group::Timeline, "OTIO timeline"),
        "cube" => (Group::Other, "Look (LUT)"),
        "srt" | "vtt" => (Group::Other, "Captions"),
        _ if crate::probe::is_media_file(path) => return (Group::Media, format!("{} media", ext.to_ascii_uppercase())),
        "" => return (Group::Other, "File".into()),
        _ => return (Group::Other, format!("{} file", ext.to_ascii_uppercase())),
    };
    (group, kind.into())
}

/// A size in bytes as people read it.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v < 10.0 { format!("{v:.1} {}", UNITS[unit]) } else { format!("{v:.0} {}", UNITS[unit]) }
}

/// A time (seconds since 1970) as a local date and time, `offset` seconds east of UTC.
pub fn time_text(t: i64, offset: i64) -> String {
    let local = t + offset;
    let (y, m, d) = splice_nleprojects::resolve::rows::civil_from_days(local.div_euclid(86_400));
    let secs = local.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", secs / 3600, (secs / 60) % 60)
}

/// The places and the recent folders that still exist, as read in the background.
type Found = (Vec<crate::places::Place>, Vec<PathBuf>);

/// What to list.
enum Want {
    /// The first of these folders that can be read (the start folder and its fall-backs).
    First(Vec<PathBuf>),
    /// A path typed in the Folder box: a folder, or a file to select in its folder.
    Typed(PathBuf),
}

/// Folder reads not yet answered, across every browser: a drive that does not answer keeps its
/// reads waiting, and clicking on it again does not start more past this many.
static READS_WAITING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const MAX_READS_WAITING: usize = 8;

/// Runs `read` on a thread of its own (named `name`), counted in [`READS_WAITING`], and wakes the
/// window when it answers, as the bins' file worker does (`media_files`): the interface never
/// waits on it, and closing never waits for it. `None` when too many reads are still waiting.
fn read_off_thread<T: Send + 'static>(
    name: &str,
    repaint: Option<egui::Context>,
    read: impl FnOnce() -> T + Send + 'static,
) -> Option<std::sync::mpsc::Receiver<T>> {
    use std::sync::atomic::Ordering;
    if READS_WAITING.fetch_add(1, Ordering::AcqRel) >= MAX_READS_WAITING {
        READS_WAITING.fetch_sub(1, Ordering::AcqRel);
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
        let _ = tx.send(read());
        READS_WAITING.fetch_sub(1, Ordering::AcqRel);
        if let Some(ctx) = repaint {
            ctx.request_repaint();
        }
    });
    match spawned {
        Ok(_) => Some(rx),
        Err(_) => {
            READS_WAITING.fetch_sub(1, Ordering::AcqRel);
            None
        }
    }
}

/// A column of the listing, to order it by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Name,
    Kind,
    Size,
    Modified,
}

/// After this long a folder or the places still loading are said to be slow; after
/// [`GIVE_UP`] they are given up as unavailable (the late answer is dropped).
const SLOW: std::time::Duration = std::time::Duration::from_millis(1500);
const GIVE_UP: std::time::Duration = std::time::Duration::from_secs(10);

/// The file browser's state. Nothing here touches the file system on the interface thread:
/// folders, places and the recent folders are read by short-lived threads and taken in when
/// they answer ([`FileBrowser::poll`]); a slow or disconnected drive shows "Loading…", then
/// "not responding", and never holds up the window.
pub struct FileBrowser {
    pub purpose: Purpose,
    pub dir: PathBuf,
    pub dir_text: String,
    /// The file name typed (save) or chosen.
    pub name: String,
    pub entries: Vec<Entry>,
    pub selected: BTreeSet<PathBuf>,
    /// The row the keyboard is on (a folder can be on it without being chosen).
    pub cursor: Option<PathBuf>,
    /// Only rows whose name holds this (any case).
    pub filter: String,
    /// Files of kinds this browser cannot choose are listed too (dimmed).
    pub show_all: bool,
    /// The listing's order: by which column, and whether reversed.
    pub sort: (Column, bool),
    /// The rows' scroll position and visible height last frame (to keep the cursor in view).
    scroll_y: f32,
    view_h: f32,
    /// Move the scroll to this offset next frame.
    scroll_to: Option<f32>,
    pub error: Option<String>,
    /// What to do after a successful save.
    pub then: Option<Then>,
    /// The dialog this browser was opened from: it takes the choice and shows again.
    pub back: Option<Box<Dialog>>,
    /// Save As chose an existing file: replace it only after the user says so.
    pub confirm_replace: Option<PathBuf>,
    /// Places to jump to (home, its usual folders, volumes or drives).
    pub places: Vec<crate::places::Place>,
    /// Folders files were last chosen in, newest first.
    pub recent: Vec<PathBuf>,
    /// The listing on its way (and when it was asked for).
    listing: Option<(std::sync::mpsc::Receiver<Listing>, Instant)>,
    /// The listing on its way was asked for by typing a path (its answer may replace the text).
    typed: bool,
    /// What the browser last put in the Folder box: text that differs is the person's typing,
    /// which a listing arriving meanwhile never overwrites.
    shown_text: String,
    /// The places and the recent folders that exist, on their way.
    places_rx: Option<(std::sync::mpsc::Receiver<Found>, Instant)>,
    /// The places could not be read in time.
    pub places_unavailable: bool,
    /// The folder the listing on its way is for (a second ask for it waits for that one).
    asked: Option<PathBuf>,
    /// Wakes the window when a read answers.
    repaint: Option<egui::Context>,
    /// A read is waiting that was asked for before there was a window to wake (looked at on
    /// a short timer instead).
    unwoken: bool,
}

impl FileBrowser {
    /// A browser in the first of `dirs` that can be read (listed in the background).
    pub fn new(purpose: Purpose, dirs: Vec<PathBuf>) -> FileBrowser {
        let dir = dirs.first().cloned().unwrap_or_else(|| PathBuf::from("."));
        let mut b = FileBrowser {
            purpose,
            dir_text: dir.display().to_string(),
            shown_text: dir.display().to_string(),
            typed: false,
            dir,
            name: String::new(),
            entries: Vec::new(),
            selected: BTreeSet::new(),
            cursor: None,
            filter: String::new(),
            show_all: false,
            sort: (Column::Name, false),
            scroll_y: 0.0,
            view_h: 0.0,
            scroll_to: None,
            error: None,
            then: None,
            back: None,
            confirm_replace: None,
            places: Vec::new(),
            recent: Vec::new(),
            listing: None,
            places_rx: None,
            places_unavailable: false,
            asked: None,
            repaint: None,
            unwoken: false,
        };
        b.ask(Want::First(dirs));
        b
    }

    /// Wakes the window when a read answers (set when the browser is first drawn; the reads
    /// already asked for are taken in on the next frame).
    pub fn set_repaint(&mut self, ctx: &egui::Context) {
        if self.repaint.is_none() {
            self.repaint = Some(ctx.clone());
        }
    }

    /// Lists the folders it has: the places and which `recent` folders still exist (in the
    /// background).
    pub fn find_places(&mut self, recent: Vec<PathBuf>) {
        let read = move || {
            let places = crate::places::places();
            let recent: Vec<PathBuf> = recent.into_iter().filter(|d| d.is_dir()).collect();
            (places, recent)
        };
        self.unwoken |= self.repaint.is_none();
        match read_off_thread("splice-places", self.repaint.clone(), read) {
            Some(rx) => self.places_rx = Some((rx, Instant::now())),
            None => self.places_unavailable = true,
        }
    }

    fn ask(&mut self, want: Want) {
        let target = match &want {
            Want::First(dirs) => dirs.first().cloned(),
            Want::Typed(p) => Some(p.clone()),
        };
        // The same folder asked for again while its read is still waiting: that read answers.
        if self.listing.is_some() && target.is_some() && self.asked == target {
            return;
        }
        let purpose = self.purpose.clone();
        self.unwoken |= self.repaint.is_none();
        match read_off_thread("splice-list-folder", self.repaint.clone(), move || list(want, &purpose)) {
            Some(rx) => {
                self.listing = Some((rx, Instant::now()));
                self.asked = target;
            }
            None => {
                self.listing = None;
                self.error = Some(
                    "Too many folders are not answering (slow or disconnected drives). Choose another place, or wait."
                        .into(),
                );
            }
        }
    }

    /// Takes in what has been read since the last frame; gives up on what is too slow.
    pub fn poll(&mut self) {
        if let Some((rx, at)) = &self.listing {
            match rx.try_recv() {
                Ok(l) => {
                    self.listing = None;
                    self.asked = None;
                    // The Folder box follows the folder shown, unless the person has typed in it
                    // since (a slow folder arriving while they type must not take their text);
                    // an answer to their own typing replaces it.
                    let follow = (self.typed || self.dir_text == self.shown_text) && l.dir.is_some();
                    self.typed = false;
                    match l.dir {
                        Some(dir) => {
                            self.dir = dir;
                            self.entries = l.entries;
                            self.selected.clear();
                            self.cursor = None;
                            self.scroll_to = Some(0.0);
                            if let Some(p) = l.select {
                                self.cursor = Some(p.clone());
                                self.selected.insert(p);
                            }
                            self.error = l.error;
                        }
                        None => self.error = l.error,
                    }
                    if follow {
                        self.dir_text = self.dir.display().to_string();
                        self.shown_text = self.dir_text.clone();
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) if at.elapsed() > GIVE_UP => {
                    self.listing = None;
                    self.error = Some(format!(
                        "{} is not responding (a slow or disconnected drive?). Choose another place.",
                        self.dir.display()
                    ));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.listing = None;
                    self.error = Some(format!("Could not list {}.", self.dir.display()));
                }
            }
        }
        if let Some((rx, at)) = &self.places_rx {
            match rx.try_recv() {
                Ok((places, recent)) => {
                    self.places = places;
                    self.recent = recent;
                    self.places_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) if at.elapsed() > GIVE_UP => {
                    self.places_rx = None;
                    self.places_unavailable = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.places_rx = None;
                    self.places_unavailable = true;
                }
            }
        }
    }

    /// Whether the folder is still being read, and for how long.
    pub fn loading(&self) -> Option<std::time::Duration> {
        self.listing.as_ref().map(|(_, at)| at.elapsed())
    }

    /// Whether the places are still being read, and for how long.
    pub fn places_loading(&self) -> Option<std::time::Duration> {
        self.places_rx.as_ref().map(|(_, at)| at.elapsed())
    }

    /// Whether `p` is a folder (`Some(true)`) or a file in the listing (`None`: not listed).
    pub fn entry_kind(&self, p: &Path) -> Option<bool> {
        self.entries.iter().find(|e| e.path == p).map(|e| e.dir)
    }

    /// The project file a listed row opens: a file this browser can choose, or the
    /// `Project.db` of a folder that is a Resolve library project.
    pub fn file_to_open(&self, p: &Path) -> Option<PathBuf> {
        let e = self.entries.iter().find(|e| e.path == p)?;
        if e.dir { e.opens.clone() } else { e.usable.then(|| e.path.clone()) }
    }

    /// The rows shown, in order: indices into [`FileBrowser::entries`].
    pub fn visible(&self) -> Vec<usize> {
        let needle = self.filter.trim().to_lowercase();
        let mut rows: Vec<usize> = (0..self.entries.len())
            .filter(|&i| {
                let e = &self.entries[i];
                (e.dir || e.usable || self.show_all) && (needle.is_empty() || e.key.contains(&needle))
            })
            .collect();
        let (column, reversed) = self.sort;
        rows.sort_by(|&a, &b| {
            let (a, b) = (&self.entries[a], &self.entries[b]);
            let by = match column {
                Column::Name => a.key.cmp(&b.key),
                Column::Kind => a.kind.cmp(&b.kind).then_with(|| a.key.cmp(&b.key)),
                Column::Size => a.bytes.cmp(&b.bytes).then_with(|| a.key.cmp(&b.key)),
                Column::Modified => a.mtime.cmp(&b.mtime).then_with(|| a.key.cmp(&b.key)),
            };
            // Folders stay above files whichever way the rows are ordered.
            b.dir.cmp(&a.dir).then(if reversed { by.reverse() } else { by })
        });
        rows
    }

    /// How many files of kinds this browser cannot choose are not shown.
    pub fn hidden(&self) -> usize {
        if self.show_all { 0 } else { self.entries.iter().filter(|e| !e.dir && !e.usable).count() }
    }

    /// Lists the current folder again.
    pub fn refresh(&mut self) {
        self.enter(self.dir.clone());
    }

    /// Goes into a folder (shown at once, listed in the background).
    pub fn enter(&mut self, dir: PathBuf) {
        self.dir_text = dir.display().to_string();
        self.shown_text = self.dir_text.clone();
        self.typed = false;
        self.dir = dir.clone();
        self.entries.clear();
        self.selected.clear();
        self.cursor = None;
        self.filter.clear();
        self.error = None;
        self.ask(Want::First(vec![dir]));
    }

    /// Goes to a typed path: a folder, or a file selected in its folder.
    pub fn go_to(&mut self, typed: PathBuf) {
        self.ask(Want::Typed(typed));
        self.typed = self.listing.is_some();
    }
}

/// Reads what a browser asked for (on its own thread).
fn list(want: Want, purpose: &Purpose) -> Listing {
    match want {
        Want::Typed(p) => {
            if p.is_dir() {
                read_folder(&p, purpose, None)
            } else if p.is_file() {
                let dir = p.parent().map(Path::to_path_buf).unwrap_or_default();
                read_folder(&dir, purpose, Some(p))
            } else {
                Listing {
                    dir: None,
                    entries: Vec::new(),
                    error: Some(format!("{} does not exist.", p.display())),
                    select: None,
                }
            }
        }
        Want::First(dirs) => {
            for d in &dirs {
                if d.is_dir() {
                    return read_folder(d, purpose, None);
                }
            }
            let d = dirs.first().cloned().unwrap_or_else(|| PathBuf::from("."));
            read_folder(&d, purpose, None)
        }
    }
}

fn read_folder(dir: &Path, purpose: &Purpose, select: Option<PathBuf>) -> Listing {
    // A folder browsed: logged from now on as "<folder>" (a drive's error may name it).
    splice_media::redact::remember_folder(dir);
    match std::fs::read_dir(dir) {
        Ok(rd) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let offset = splice_nleprojects::resolve::facts::local_offset(now).unwrap_or(0);
            let mut v: Vec<Entry> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
                .map(|p| {
                    let meta = std::fs::metadata(&p).ok();
                    let dir = meta.as_ref().is_some_and(std::fs::Metadata::is_dir);
                    let opens = if dir && purpose.opens_projects() {
                        Some(p.join("Project.db")).filter(|db| db.is_file())
                    } else {
                        None
                    };
                    let (group, kind) = describe(&p, dir, opens.is_some());
                    let bytes = if dir { 0 } else { meta.as_ref().map_or(0, std::fs::Metadata::len) };
                    let mtime = meta
                        .as_ref()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs() as i64);
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    Entry {
                        key: name.to_lowercase(),
                        name,
                        usable: !dir && purpose.shows(&p),
                        opens,
                        group,
                        kind,
                        size: if dir { String::new() } else { size_text(bytes) },
                        modified: if mtime > 0 { time_text(mtime, offset) } else { String::new() },
                        bytes,
                        mtime,
                        dir,
                        path: p,
                    }
                })
                .collect();
            v.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.key.cmp(&b.key)));
            Listing { dir: Some(dir.to_path_buf()), entries: v, error: None, select }
        }
        Err(e) => Listing {
            dir: Some(dir.to_path_buf()),
            entries: Vec::new(),
            error: Some(format!("{}: {e}", dir.display())),
            select: None,
        },
    }
}

/// An offline item with several equally good replacements.
#[derive(Clone, Debug)]
pub struct RelinkChoice {
    pub media: MediaId,
    pub name: String,
    pub candidates: Vec<PathBuf>,
    pub chosen: usize,
}

/// An open dialog.
pub enum Dialog {
    RelinkChoices(Vec<RelinkChoice>),
    /// A save that must finish before the next step (quit, new, open); edits wait.
    Saving(PathBuf),
    Recover,
    Unsaved(Then),
    /// The project's file was saved by another window or program since: save over it?
    Changed(Box<crate::writer::ChangedFile>),
    NewProject {
        name: String,
        width: u32,
        height: u32,
        rate: usize,
    },
    Preferences(Box<Prefs>),
    Keymap(String, Option<String>),
    About,
    /// File → RAW decoders.
    RawDecoders(Box<crate::raw_decoders::RawDecoders>),
    /// Help → Licences: the licence files installed beside the program.
    Licences(Box<crate::about::LicenceViewer>),
    File(Box<FileBrowser>),
    /// A Premiere or Resolve project inspected: choose the sequence or timeline to open.
    ForeignPick(Box<crate::interchange::Inspected>, usize),
    /// A list to read (title, lines): what did not carry over, an export's warnings.
    Notes(String, Vec<String>),
    /// The export settings (and why the last start was refused).
    Export(Box<crate::export::ExportSettings>, Option<String>),
    /// An export running: progress and Cancel.
    ExportRunning,
    /// Quit with exports unfinished in the render queue?
    QueueQuit,
    /// An export finished (summary, warnings, whether it succeeded).
    ExportDone(String, Vec<String>, bool),
    /// This export of the render queue was not made: it asks something that the user can say yes to.
    ExportAsks(u64, String),
    /// The AAF turnover settings (and why the last start was refused).
    Aaf(Box<crate::interchange::AafSettings>, Option<String>),
    /// A turnover finished: its report text.
    TurnoverDone(String),
    /// Save back into this Premiere project?
    ConfirmPremiereSave(PathBuf),
    /// Work that replaces the document is running: nothing can be edited meanwhile.
    Busy(String),
    /// Make a multicam clip: sources, name, sync, sound (and why the last try was refused).
    Multicam(Box<crate::multicam::CreateMulticam>),
    /// Export timeline settings (and why the last start was refused, or which files exist).
    TimelineExport(Box<crate::timeline_io::TimelineExport>, Option<String>),
    /// Save to Resolve library: settings, the last check and the save.
    ResolveSave(Box<crate::timeline_io::ResolveSave>),
    /// The last session ended in a crash: its report (offered before the autosaves).
    Crashed(PathBuf, String),
    /// A failed operation: title and reason.
    Error(String, String),
    /// Paste attributes, rename or speed, for clips on the timeline.
    Clip(crate::clip_menu::ClipDialog),
    /// The sequence's size, rate and timecode.
    Sequence(Box<crate::sequence_ui::SequenceForm>),
    /// Match an empty sequence to the first clip placed in it?
    MatchSequence(Box<crate::sequence_ui::MatchOffer>),
    /// A subclip being made or changed.
    Subclip(Box<crate::subclips::SubclipForm>),
    /// Choosing a transition by eye.
    Transition(Box<crate::transition_gallery::Gallery>),
    /// Nest the selected clips: the name (and why the last try was refused).
    Nest {
        name: String,
        error: Option<String>,
    },
}

impl Dialog {
    /// It only says something: nothing the user decides in it depends on the project as it is.
    pub fn only_tells(&self) -> bool {
        matches!(
            self,
            Dialog::Notes(..)
                | Dialog::Error(..)
                | Dialog::ExportDone(..)
                | Dialog::ExportAsks(..)
                | Dialog::ExportRunning
                | Dialog::TurnoverDone(_)
                | Dialog::About
                | Dialog::Licences(_)
        )
    }
}

/// The frame rates offered for new projects.
pub const RATES: &[(&str, u32, u32)] = &[
    ("23.976", 24000, 1001),
    ("24", 24, 1),
    ("25", 25, 1),
    ("29.97", 30000, 1001),
    ("30", 30, 1),
    ("50", 50, 1),
    ("59.94", 60000, 1001),
    ("60", 60, 1),
];

impl SpliceApp {
    /// Projects open and save beside the current project (or the reference project it was
    /// migrated from), else where that kind of browser was last; other browsers start where that
    /// kind was last, else where any was last.
    /// The folders to start in, best first (the browser opens in the first that can be read;
    /// nothing is checked here, on the interface thread).
    fn start_dirs_for(&self, purpose: &Purpose) -> Vec<PathBuf> {
        let project_dir = self.doc.base_dir().map(Path::to_path_buf);
        let mine = self.prefs.last_folders.get(purpose.key()).cloned();
        let last = self.prefs.last_folder.clone();
        let order = if matches!(purpose, Purpose::Open | Purpose::SaveAs) {
            [project_dir, mine, last]
        } else {
            [mine, last, project_dir]
        };
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
        let mut dirs: Vec<PathBuf> = order.into_iter().flatten().chain(home).collect();
        dirs.push(PathBuf::from("."));
        dirs.dedup();
        dirs
    }

    /// The file browser for a purpose.
    pub fn open_file_dialog(&mut self, purpose: Purpose) {
        let dirs = self.start_dirs_for(&purpose);
        let mut b = FileBrowser::new(purpose, dirs);
        b.find_places(self.prefs.recent_folders.clone());
        if b.purpose == Purpose::SaveAs {
            b.name = self.doc.suggested_name();
        }
        if b.purpose == Purpose::ExportMarkers {
            b.name = format!("{} markers.csv", self.doc.project().name);
        }
        if let Purpose::ExportCube(id) = &b.purpose {
            let p = self.doc.project();
            let name = p.clip(id).and_then(|c| p.media_of(c)).map(|m| m.name.clone()).unwrap_or_default();
            let name = Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            b.name = format!("{} grade.cube", name.replace(['/', '\\'], " "));
        }
        if b.purpose == Purpose::ExportCaptions {
            b.name = format!("{}.srt", self.doc.project().name);
        }
        self.dialog = Some(Dialog::File(Box::new(b)));
    }

    /// The folder browser for a purpose.
    pub fn open_folder_dialog(&mut self, purpose: Purpose) {
        self.open_file_dialog(purpose);
    }

    /// Save As.
    pub fn open_save_dialog(&mut self) {
        self.open_file_dialog(Purpose::SaveAs);
    }

    /// Open (asks about unsaved changes first).
    pub fn open_open_dialog(&mut self) {
        self.request_open(None);
    }

    /// Import.
    pub fn open_import_dialog(&mut self) {
        self.open_file_dialog(Purpose::Import);
    }

    /// New project (asks about unsaved changes first).
    /// Goes over to these preferences and keeps them.
    pub(crate) fn use_prefs(&mut self, prefs: Prefs) {
        self.prefs = prefs;
        self.source.audio_enabled = self.prefs.audio;
        self.program.audio.set_enabled(self.prefs.audio);
        self.program.audio.set_device(self.prefs.audio_device.clone());
        self.save_prefs();
    }

    /// Goes over to these shortcuts and keeps them.
    pub(crate) fn use_keymap(&mut self, map: Keymap, text: String) -> Result<(), String> {
        self.keymap = Arc::new(map);
        self.keymap_text = text;
        if self.agent.outside.alone.is_some() {
            return Ok(());
        }
        let kept = crate::prefs::write_atomic(&self.config_dir.join("keymap.txt"), self.keymap_text.as_bytes());
        // (They work now; they would be gone at the next start.)
        kept.map_err(|e| {
            format!(
                "The shortcuts are in use now, but could not be saved, so they will be gone when Splice is \
                 closed: {e}. Apply again to retry."
            )
        })
    }

    pub fn ask_new_project(&mut self) {
        self.leave_for(Then::NewProject);
    }

    /// Carries on after the unsaved-changes prompt.
    pub fn continue_with(&mut self, then: Then) {
        if self.agent.called_off.take().is_some_and(|c| c == then) {
            return;
        }
        // (That question may stay open for long.)
        if then == Then::Quit && self.queue_holds_quit() {
            return;
        }
        if !self.together_lets_go(&then) {
            return self.leave_for(then);
        }
        match then {
            Then::Quit => self.close_now = true,
            Then::OpenDialog => self.open_file_dialog(Purpose::Open),
            Then::Join(to) => self.start_joining(*to),
            Then::NewProject => {
                let p = self.doc.project();
                let rate = RATES.iter().position(|(_, n, d)| FrameRate::new(*n, *d) == Some(p.frame_rate)).unwrap_or(0);
                self.dialog =
                    Some(Dialog::NewProject { name: "Untitled".into(), width: p.width, height: p.height, rate });
            }
            other => self.pending.extend(other.command()),
        }
    }

    fn choose(&mut self, b: &mut FileBrowser, replace: bool) -> bool {
        let chosen: Vec<PathBuf> = if b.selected.is_empty() {
            if b.name.is_empty() { Vec::new() } else { vec![b.dir.join(&b.name)] }
        } else {
            b.selected.iter().cloned().collect()
        };
        self.prefs.last_folder = Some(b.dir.clone());
        self.prefs.last_folders.insert(b.purpose.key().to_string(), b.dir.clone());
        splice_media::redact::remember_folder(&b.dir);
        // A folder chosen as such is the recent one; else the folder the files are in.
        let recent = if b.purpose.folders_only() {
            chosen.iter().find(|p| b.entry_kind(p) == Some(true)).cloned().unwrap_or_else(|| b.dir.clone())
        } else {
            b.dir.clone()
        };
        crate::places::remember(&mut self.prefs.recent_folders, &recent, 8);
        self.save_prefs();
        match &b.purpose {
            Purpose::Open => {
                let Some(p) = chosen.iter().find_map(|p| b.file_to_open(p)) else {
                    b.error = Some("Choose a project or timeline file.".into());
                    return false;
                };
                // The unsaved-changes prompt was answered before this browser opened.
                if crate::interchange::OpenAs::for_path(&p) == crate::interchange::OpenAs::Foreign {
                    self.open_settled = Some(p.clone());
                    self.pending.push(Command::Open(p));
                } else {
                    self.chosen_for(Then::Open(p));
                }
            }
            Purpose::SaveAs => {
                let name = b.name.trim();
                if name.is_empty() {
                    b.error = Some("Type a file name.".into());
                    return false;
                }
                let target = match self.doc.save_target(Some(&b.dir.join(name))) {
                    Ok(t) => t,
                    Err(e) => {
                        b.error = Some(e);
                        b.confirm_replace = None;
                        return false;
                    }
                };
                // The file the system will write for that name (a trailing separator, "..", a
                // linked folder are resolved as it resolves them, or refused).
                let target = match crate::guard::resolve(&target) {
                    Ok(t) => t,
                    Err(e) => {
                        b.error = Some(e);
                        b.confirm_replace = None;
                        return false;
                    }
                };
                // An existing file is replaced only after the user confirms it.
                // The Replace button is the only consent: Save again just asks again.
                if target.exists() && !(replace && b.confirm_replace.as_ref() == Some(&target)) {
                    b.confirm_replace = Some(target);
                    b.error = None;
                    return false;
                }
                if let Err(e) = self.start_save(Some(target), b.then.take()) {
                    b.error = Some(e);
                    return false;
                }
            }
            Purpose::Import => {
                let files: Vec<PathBuf> = chosen.into_iter().filter(|p| b.entry_kind(p) == Some(false)).collect();
                if files.is_empty() {
                    b.error = Some("Choose one or more media files (Ctrl+click for several).".into());
                    return false;
                }
                self.pending.push(Command::Import(files));
            }
            Purpose::ImportFolder => {
                let dir = chosen.into_iter().find(|p| b.entry_kind(p) == Some(true)).unwrap_or_else(|| b.dir.clone());
                self.pending.push(Command::ImportFolder(dir));
            }
            Purpose::RelinkFolder => {
                let dir = chosen.into_iter().find(|p| b.entry_kind(p) == Some(true)).unwrap_or_else(|| b.dir.clone());
                self.pending.push(Command::RelinkFolder(dir));
            }
            Purpose::Relink(id) => {
                let Some(p) = chosen.into_iter().find(|p| b.entry_kind(p) == Some(false)) else {
                    b.error = Some("Choose the file.".into());
                    return false;
                };
                self.pending.push(Command::Relink(id.clone(), p));
            }
            Purpose::AttachProxy(id) => {
                let Some(p) = chosen.into_iter().find(|p| b.entry_kind(p) == Some(false)) else {
                    b.error = Some("Choose the film.".into());
                    return false;
                };
                self.pending.push(Command::Proxies(crate::proxies::Do::Attach(vec![(id.clone(), p)])));
            }
            Purpose::Lut(_) | Purpose::InputLut(_) => {
                let Some(p) = chosen.into_iter().find(|p| b.entry_kind(p) == Some(false)) else {
                    b.error = Some("Choose a .cube file.".into());
                    return false;
                };
                self.pending.push(match &b.purpose {
                    Purpose::InputLut(ids) => Command::SetInput(ids.clone(), crate::input_colour::InputChoice::Lut(p)),
                    Purpose::Lut(id) => Command::LoadLut(id.clone(), p),
                    _ => return false,
                });
            }
            Purpose::LutFolder => {
                let dir = chosen.into_iter().find(|p| b.entry_kind(p) == Some(true)).unwrap_or_else(|| b.dir.clone());
                self.pending.push(Command::BrowseLuts(dir));
            }
            Purpose::ProxyFolder => {
                let dir = chosen.into_iter().find(|p| b.entry_kind(p) == Some(true)).unwrap_or_else(|| b.dir.clone());
                self.pending.push(Command::Proxies(crate::proxies::Do::Folder(Some(dir))));
            }
            Purpose::VoiceFolder => {
                let dir = chosen.into_iter().find(|p| b.entry_kind(p) == Some(true)).unwrap_or_else(|| b.dir.clone());
                self.pending.push(Command::Voice(crate::voice::Do::Folder(Some(dir))));
            }
            Purpose::ImportTimeline => {
                let Some(p) = chosen.into_iter().find(|p| b.entry_kind(p) == Some(false)) else {
                    b.error = Some("Choose an .fcpxml, .xml, .edl or .otio timeline file.".into());
                    return false;
                };
                self.leave_for(Then::ImportTimeline(p));
            }
            Purpose::ImportCaptions => {
                let Some(p) = chosen.into_iter().find(|p| b.entry_kind(p) == Some(false)) else {
                    b.error = Some("Choose a SubRip (.srt) file.".into());
                    return false;
                };
                if let Err(e) = self.run(Command::ImportCaptions(p)) {
                    b.error = Some(e);
                    return false;
                }
            }
            Purpose::SpeechModel => {
                let Some(p) = chosen.into_iter().find(|p| b.entry_kind(p) == Some(false)) else {
                    b.error = Some("Choose a model's file.".into());
                    return false;
                };
                if let Err(e) = self.run(Command::Speech(crate::speech::Do::UseFile(p))) {
                    b.error = Some(e);
                    return false;
                }
            }
            Purpose::TitleText(id) => {
                let Some(p) = chosen.into_iter().find(|p| b.entry_kind(p) == Some(false)) else {
                    b.error = Some("Choose a text file.".into());
                    return false;
                };
                if let Err(e) = self.run(Command::TitleText(id.clone(), p)) {
                    b.error = Some(e);
                    return false;
                }
            }
            Purpose::ExportCaptions => {
                let name = b.name.trim();
                if name.is_empty() {
                    b.error = Some("Type a file name.".into());
                    return false;
                }
                let mut target = b.dir.join(name);
                if target.extension().is_none() {
                    target.set_extension("srt");
                }
                let target = match self.guard().check(&target, None) {
                    Ok(crate::guard::Dest::New(t)) => t,
                    Ok(crate::guard::Dest::Replaces(t)) => {
                        if !(replace && b.confirm_replace.as_ref() == Some(&t)) {
                            b.confirm_replace = Some(t);
                            b.error = None;
                            return false;
                        }
                        t
                    }
                    Err(e) => {
                        b.error = Some(e);
                        b.confirm_replace = None;
                        return false;
                    }
                };
                let consent = b.confirm_replace.take().filter(|_| replace);
                if let Err(e) = self.run(Command::ExportCaptions(target, consent)) {
                    b.error = Some(e);
                    return false;
                }
            }
            Purpose::ExportMarkers | Purpose::ExportCube(_) => {
                let name = b.name.trim();
                if name.is_empty() {
                    b.error = Some("Type a file name.".into());
                    return false;
                }
                let mut target = b.dir.join(name);
                if target.extension().is_none() {
                    target.set_extension(if b.purpose == Purpose::ExportMarkers { "csv" } else { "cube" });
                }
                let target = match self.guard().check(&target, None) {
                    Ok(crate::guard::Dest::New(t)) => t,
                    Ok(crate::guard::Dest::Replaces(t)) => {
                        if !(replace && b.confirm_replace.as_ref() == Some(&t)) {
                            b.confirm_replace = Some(t);
                            b.error = None;
                            return false;
                        }
                        t
                    }
                    Err(e) => {
                        b.error = Some(e);
                        b.confirm_replace = None;
                        return false;
                    }
                };
                let consent = b.confirm_replace.take().filter(|_| replace);
                let command = match &b.purpose {
                    Purpose::ExportCube(id) => Command::ExportCube(id.clone(), target, consent),
                    _ => Command::ExportMarkers(target, consent),
                };
                if let Err(e) = self.run(command) {
                    b.error = Some(e);
                    return false;
                }
            }
            Purpose::ExportFile => {
                let name = b.name.trim();
                if name.is_empty() {
                    b.error = Some("Type a file name.".into());
                    return false;
                }
                // An existing file is asked about by the Export dialog, as for a typed path.
                if let Some(Dialog::Export(s, error)) = b.back.as_deref_mut() {
                    s.path = b.dir.join(name);
                    s.with_extension();
                    s.asked = None;
                    *error = None;
                }
            }
            Purpose::FfmpegProgram => {
                let Some(p) = chosen.into_iter().find(|p| b.entry_kind(p) == Some(false)) else {
                    b.error = Some("Choose the ffmpeg program.".into());
                    return false;
                };
                if let Some(Dialog::Preferences(prefs)) = b.back.as_deref_mut() {
                    prefs.ffmpeg = Some(p);
                }
            }
            Purpose::RawDecoder(id) => {
                let Some(p) = chosen.into_iter().find(|p| b.entry_kind(p) == Some(false)) else {
                    b.error = Some("Choose a program or a library.".into());
                    return false;
                };
                if let Some(Dialog::RawDecoders(w)) = b.back.as_deref_mut() {
                    w.look(Some((id.clone(), p.display().to_string())));
                }
            }
            Purpose::OpenPremiere | Purpose::OpenResolve => {
                let Some(p) = chosen.iter().find_map(|p| b.file_to_open(p)) else {
                    b.error = Some("Choose a project file.".into());
                    return false;
                };
                self.inspect_foreign(p);
            }
        }
        true
    }

    /// Draws the open dialog, if any.
    pub fn show_dialog(&mut self, ctx: &egui::Context) {
        if self.dialog.is_none()
            && let Some(changed) = self.changed_file.take()
        {
            self.dialog = Some(Dialog::Changed(Box::new(changed)));
        }
        if self.dialog.is_none()
            && let Some((title, reason)) = self.errors.pop_front()
        {
            self.dialog = Some(Dialog::Error(title, reason));
        }
        let Some(dialog) = self.dialog.take() else { return };
        let mut keep = true;
        // Escape closes an open list first, and only that.
        if egui::Popup::is_any_open(ctx) && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            egui::Popup::close_all(ctx);
        }
        let dialog = match dialog {
            d @ (Dialog::ForeignPick(..)
            | Dialog::Notes(..)
            | Dialog::Export(..)
            | Dialog::ExportRunning
            | Dialog::QueueQuit
            | Dialog::ExportDone(..)
            | Dialog::ExportAsks(..)
            | Dialog::Aaf(..)
            | Dialog::TurnoverDone(..)
            | Dialog::ConfirmPremiereSave(..)
            | Dialog::Busy(..)) => self.delivery_dialog(ctx, d, &mut keep),
            d @ Dialog::Multicam(..) => self.pro_dialog(ctx, d, &mut keep),
            d @ (Dialog::TimelineExport(..) | Dialog::ResolveSave(..)) => self.timeline_dialog(ctx, d, &mut keep),
            Dialog::Clip(d) => self.clip_dialog(ctx, d, &mut keep),
            Dialog::Subclip(f) => self.subclip_dialog(ctx, f, &mut keep),
            Dialog::Transition(g) => self.transition_dialog(ctx, g, &mut keep),
            Dialog::Sequence(f) => self.sequence_dialog(ctx, f, &mut keep),
            Dialog::MatchSequence(o) => self.match_dialog(ctx, o, &mut keep),
            Dialog::Saving(path) => {
                egui::Modal::new(Id::unique("saving")).show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Saving {}…", path.display()));
                    });
                });
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                Dialog::Saving(path)
            }
            Dialog::RelinkChoices(mut choices) => {
                egui::Modal::new(Id::unique("relink-choices")).show(ctx, |ui| {
                    ui.set_width(640.0);
                    ui.heading("Choose the files to relink");
                    ui.label("These offline items match more than one file equally well. Choose each one's file:");
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for c in choices.iter_mut() {
                            ui.horizontal(|ui| {
                                ui.label(&c.name);
                                let shown =
                                    c.candidates.get(c.chosen).map(|p| p.display().to_string()).unwrap_or_default();
                                egui::ComboBox::from_id_salt(("relink", c.media.as_str()))
                                    .selected_text(shown)
                                    .show_ui(ui, |ui| {
                                        for (i, p) in c.candidates.iter().enumerate() {
                                            ui.selectable_value(&mut c.chosen, i, p.display().to_string());
                                        }
                                        ui.selectable_value(&mut c.chosen, usize::MAX, "Leave offline");
                                    });
                            });
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Relink").clicked() {
                            for c in &choices {
                                if let Some(p) = c.candidates.get(c.chosen) {
                                    self.pending.push(Command::Relink(c.media.clone(), p.clone()));
                                }
                            }
                            keep = false;
                        }
                        if ui.button("Leave them offline").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            keep = false;
                        }
                    });
                });
                Dialog::RelinkChoices(choices)
            }
            Dialog::File(mut b) => {
                self.file_browser(ctx, &mut b, &mut keep);
                if !keep && self.dialog.is_none() {
                    self.dialog = b.back.take().map(|d| *d);
                }
                Dialog::File(b)
            }
            Dialog::Unsaved(then) => {
                egui::Modal::new(Id::unique("unsaved")).show(ctx, |ui| {
                    ui.heading("Save changes?");
                    ui.label(format!("{} has changes that are not saved.", self.doc.title().trim_start_matches("• ")));
                    let more = self.others_since_asked();
                    if more > 0 {
                        // (The user may have been away.)
                        let times = if more == 1 { "once".into() } else { format!("{more} times") };
                        ui.strong(format!(
                            "Others have changed it {times} since this was asked. That is lost too if you do not save."
                        ));
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            keep = false;
                            if self.doc.path.is_some() {
                                // The next step runs once the save has been written.
                                if let Err(e) = self.start_save(None, Some(then.clone())) {
                                    self.show_error("Could not save the project", e);
                                }
                            } else {
                                let mut b = FileBrowser::new(Purpose::SaveAs, self.start_dirs_for(&Purpose::SaveAs));
                                b.name = self.doc.suggested_name();
                                b.find_places(self.prefs.recent_folders.clone());
                                b.then = Some(then.clone());
                                self.dialog = Some(Dialog::File(Box::new(b)));
                                return;
                            }
                        }
                        if ui.button("Don't save").clicked() {
                            keep = false;
                            // Nothing is discarded yet: the work stays protected (and autosaved)
                            // until the replacement or the quit actually happens.
                            if then == Then::Quit {
                                self.discard_on_exit = true;
                            }
                            self.together_settled();
                            self.continue_with(then.clone());
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            keep = false;
                        }
                    });
                });
                Dialog::Unsaved(then)
            }
            Dialog::Changed(changed) => {
                egui::Modal::new(Id::unique("changed-file")).show(ctx, |ui| {
                    ui.set_width(480.0);
                    ui.heading("Save over the other version?");
                    let name = changed.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    ui.label(format!(
                        "{name} was changed by another window or program since it was opened here. Nothing is \
                         saved yet."
                    ));
                    ui.label("Save this version under another name to keep both, or replace the other one.");
                    ui.horizontal(|ui| {
                        if ui.button("Save under another name…").clicked() {
                            keep = false;
                            let mut b = FileBrowser::new(Purpose::SaveAs, self.start_dirs_for(&Purpose::SaveAs));
                            let stem = changed.path.file_stem().map(|n| n.to_string_lossy().into_owned());
                            b.name = format!("{} copy.{}", stem.unwrap_or_default(), crate::document::EXTENSION);
                            b.find_places(self.prefs.recent_folders.clone());
                            b.then = changed.then.clone();
                            self.dialog = Some(Dialog::File(Box::new(b)));
                            return;
                        }
                        if ui.button("Replace it").clicked() {
                            keep = false;
                            if let Err(e) = self.replace_changed((*changed).clone()) {
                                self.show_error("Could not save the project", e);
                            }
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            keep = false;
                        }
                    });
                });
                Dialog::Changed(changed)
            }
            Dialog::NewProject { mut name, mut width, mut height, mut rate } => {
                egui::Modal::new(Id::unique("new-project")).show(ctx, |ui| {
                    ui.heading("New project");
                    egui::Grid::new("new-project-grid").num_columns(2).show(ui, |ui| {
                        ui.label("Name");
                        ui.text_edit_singleline(&mut name);
                        ui.end_row();
                        ui.label("Frame size");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut width).range(16..=16384));
                            ui.label("×");
                            ui.add(egui::DragValue::new(&mut height).range(16..=16384));
                            for (w, h) in [(1920, 1080), (3840, 2160), (1080, 1920)] {
                                if ui.small_button(format!("{w}×{h}")).clicked() {
                                    (width, height) = (w, h);
                                }
                            }
                        });
                        ui.end_row();
                        ui.label("Frame rate");
                        egui::ComboBox::from_id_salt("rate").selected_text(RATES[rate].0).show_ui(ui, |ui| {
                            for (i, (label, _, _)) in RATES.iter().enumerate() {
                                ui.selectable_value(&mut rate, i, *label);
                            }
                        });
                        ui.end_row();
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Create").clicked() {
                            let (_, n, d) = RATES[rate];
                            if let Some(r) = FrameRate::new(n, d) {
                                self.chosen_for(Then::New { name: name.clone(), width, height, rate: r });
                            }
                            keep = false;
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            keep = false;
                        }
                    });
                });
                Dialog::NewProject { name, width, height, rate }
            }
            Dialog::Preferences(mut p) => {
                egui::Modal::new(Id::unique("preferences")).show(ctx, |ui| {
                    ui.heading("Preferences");
                    egui::Grid::new("prefs-grid").num_columns(2).show(ui, |ui| {
                        ui.label("Autosave every");
                        ui.add(egui::DragValue::new(&mut p.autosave_seconds).range(0..=3600).suffix(" s"));
                        ui.end_row();
                        ui.label("Playback frame cache")
                            .on_hover_text("The most memory that pictures decoded for playback take.");
                        ui.add(egui::DragValue::new(&mut p.cache_mib).range(128..=16384).suffix(" MiB"));
                        ui.end_row();
                        ui.label("Sound");
                        ui.checkbox(&mut p.audio, "Play the program's sound");
                        ui.end_row();
                        ui.label("Output device");
                        let shown = p.audio_device.clone().unwrap_or_else(|| "Default".into());
                        egui::ComboBox::from_id_salt("audio-device").selected_text(shown).width(320.0).show_ui(
                            ui,
                            |ui| {
                                ui.selectable_value(&mut p.audio_device, None, "Default");
                                for (name, desc) in self.audio_devices.clone().unwrap_or_default() {
                                    ui.selectable_value(&mut p.audio_device, Some(name), desc);
                                }
                            },
                        );
                        ui.end_row();
                        ui.label("Timeline");
                        ui.vertical(|ui| {
                            ui.checkbox(&mut p.snapping, "Snapping");
                            ui.checkbox(&mut p.ripple, "Ripple trims and deletes");
                            ui.checkbox(&mut p.linked_selection, "Linked selection");
                        });
                        ui.end_row();
                    });
                    if self.ffmpeg_preference(ui, &mut p) {
                        keep = false;
                    }
                    ui.label(
                        RichText::new(format!("Settings folder: {}", self.config_dir.display()))
                            .small()
                            .color(theme::MUTED),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            let recent = std::mem::take(&mut self.prefs.recent);
                            self.use_prefs(Prefs { recent, ..(*p).clone() });
                            keep = false;
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            keep = false;
                        }
                    });
                });
                Dialog::Preferences(p)
            }
            Dialog::Keymap(mut text, mut error) => {
                egui::Modal::new(Id::unique("keymap")).show(ctx, |ui| {
                    ui.set_width(620.0);
                    ui.heading("Keyboard shortcuts");
                    ui.label(
                        RichText::new("One line per action: action = keys. Separate several bindings with commas.")
                            .small(),
                    );
                    egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                        ui.add(egui::TextEdit::multiline(&mut text).code_editor().desired_width(f32::INFINITY));
                    });
                    if let Some(e) = &error {
                        ui.colored_label(theme::WARN, e);
                    }
                    ui.collapsing("What each action does", |ui| {
                        egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                            for a in Action::ALL {
                                ui.label(format!("{} — {} ({})", a.name(), a.label(), self.keymap.keys_of(*a)));
                            }
                        });
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Apply").clicked() {
                            match Keymap::parse(&text) {
                                Ok(k) => match self.use_keymap(k, text.clone()) {
                                    Ok(()) => keep = false,
                                    Err(why) => {
                                        self.notify_failure(why.clone());
                                        error = Some(why);
                                    }
                                },
                                Err(e) => error = Some(e),
                            }
                        }
                        if ui.button("Restore defaults").clicked() {
                            text = crate::keymap::DEFAULT_KEYMAP.to_string();
                            error = None;
                        }
                        if ui.button("Close").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            keep = false;
                        }
                    });
                });
                Dialog::Keymap(text, error)
            }
            Dialog::Recover => {
                egui::Modal::new(Id::unique("recover")).show(ctx, |ui| {
                    ui.heading("Recover unsaved work?");
                    ui.label("Splice did not close cleanly. These autosaves have changes that were not saved:");
                    ui.label("\"Decide later\" keeps them: they are offered at the next start and from File > Recover unsaved work….");
                    let mut chosen = None;
                    let now = crate::document::unix_now();
                    for (i, r) in self.recoveries.iter().enumerate() {
                        let name = if r.info.name.is_empty() { "Untitled".to_string() } else { r.info.name.clone() };
                        let from = r.info.project.as_ref().map(|p| format!(" ({})", p.display())).unwrap_or_default();
                        let from = if r.older_than_saved {
                            format!("{from}: older than the project saved after it")
                        } else {
                            from
                        };
                        let kept = crate::document::ago(now, r.info.saved_at);
                        if ui.button(format!("Recover {name}{from}, kept {kept}")).clicked() {
                            chosen = Some(i);
                        }
                    }
                    if let Some(i) = chosen {
                        self.leave_for(Then::Recover(i));
                        keep = false;
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Discard them").clicked() {
                            self.pending.push(Command::DiscardRecoveries);
                            keep = false;
                        }
                        if ui.button("Decide later").clicked() {
                            keep = false;
                        }
                    });
                });
                Dialog::Recover
            }
            Dialog::Crashed(report, text) => {
                let mut open_folder = false;
                let mut copied = false;
                egui::Modal::new(Id::unique("crashed")).show(ctx, |ui| {
                    ui.set_width(640.0);
                    ui.heading("Splice closed unexpectedly");
                    ui.label(
                        "Splice crashed the last time it ran and wrote this report. Below is exactly what \
                         Copy report copies, to paste into a bug report (Help > Report a bug...). File and \
                         folder names are removed where Splice can detect them. Read the report before \
                         you share it.",
                    );
                    egui::ScrollArea::both().max_height(260.0).auto_shrink([false, true]).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(&text).monospace()).selectable(true).extend());
                    });
                    ui.label(RichText::new(report.display().to_string()).weak());
                    if !self.recoveries.is_empty() {
                        ui.label("Unsaved work from that session is offered next.");
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Open the report folder").clicked() {
                            open_folder = true;
                        }
                        if ui.button("Copy report").clicked() {
                            ui.ctx().copy_text(text.clone());
                            copied = true;
                        }
                        if ui.button("Close").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            keep = false;
                        }
                    });
                });
                if copied {
                    self.notify("Copied the crash report: paste it into the bug report.");
                }
                if open_folder {
                    let folder = report.parent().map(|p| p.display().to_string()).unwrap_or_default();
                    self.open_external(&folder);
                }
                if !keep && !self.recoveries.is_empty() {
                    self.dialog = Some(Dialog::Recover);
                }
                Dialog::Crashed(report, text)
            }
            Dialog::Error(title, reason) => {
                egui::Modal::new(Id::unique("error")).show(ctx, |ui| {
                    ui.set_max_width(560.0);
                    ui.heading(RichText::new(&title).color(theme::WARN));
                    ui.add_space(4.0);
                    // A long reason scrolls; the buttons stay in reach below it.
                    let room = (ui.ctx().content_rect().height() * 0.6).clamp(80.0, 420.0);
                    egui::ScrollArea::vertical().max_height(room).auto_shrink([false, true]).show(ui, |ui| {
                        ui.add(egui::Label::new(&reason).wrap().selectable(true));
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(format!("{title}\n{reason}"));
                        }
                        if ui.button("OK").clicked()
                            || ui.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Enter))
                        {
                            keep = false;
                        }
                    });
                });
                Dialog::Error(title, reason)
            }
            Dialog::Nest { mut name, mut error } => {
                egui::Modal::new(Id::unique("nest")).show(ctx, |ui| {
                    ui.heading("Nest selected clips");
                    ui.horizontal(|ui| {
                        let l = ui.label("Nested sequence name");
                        let r = ui.text_edit_singleline(&mut name).labelled_by(l.id);
                        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            match self.run(Command::Nest(name.clone())) {
                                Ok(()) => keep = false,
                                Err(e) => error = Some(e),
                            }
                        }
                    });
                    if let Some(e) = &error {
                        ui.colored_label(theme::WARN, e);
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Create nest").clicked() {
                            match self.run(Command::Nest(name.clone())) {
                                Ok(()) => keep = false,
                                Err(e) => error = Some(e),
                            }
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            keep = false;
                        }
                    });
                });
                Dialog::Nest { name, error }
            }
            Dialog::About => {
                let gpu = self.gpu.as_ref().map(|g| format!("{} ({})", g.gpu.summary.name, g.gpu.summary.backend));
                let rows = crate::about::details(
                    &self.config_dir,
                    &self.doc.autosave_dir,
                    &self.log_dir,
                    gpu.as_deref(),
                    self.program.renderer.name(),
                );
                // What the kept Resolve copies hold (the settings and autosave folders are rows).
                let kept: Vec<String> = self.about_folders().into_iter().skip(2).collect();
                let mut licences = false;
                egui::Modal::new(Id::unique("about")).show(ctx, |ui| {
                    ui.heading("Splice");
                    ui.label("The native editor (preview).");
                    ui.add_space(6.0);
                    egui::Grid::new("about-details").num_columns(2).spacing([12.0, 2.0]).show(ui, |ui| {
                        for (k, v) in &rows {
                            ui.label(RichText::new(k).weak());
                            ui.label(v);
                            ui.end_row();
                        }
                    });
                    for line in &kept {
                        ui.label(RichText::new(line).small());
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Licences…").clicked() {
                            licences = true;
                        }
                        if ui.button("Copy details").clicked() {
                            let text: Vec<String> = rows.iter().map(|(k, v)| format!("{k}\t{v}")).collect();
                            ui.ctx().copy_text(text.join("\n"));
                        }
                        if ui.button("Close").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            keep = false;
                        }
                    });
                });
                if licences {
                    keep = false;
                    self.dialog = Some(Dialog::Licences(Box::new(crate::about::LicenceViewer::open(
                        crate::about::licenses_dir(),
                    ))));
                }
                Dialog::About
            }
            Dialog::RawDecoders(w) => self.raw_decoders_dialog(ctx, w, &mut keep),
            Dialog::Licences(mut viewer) => {
                egui::Modal::new(Id::unique("licences")).show(ctx, |ui| {
                    ui.heading("Licences");
                    if let Some(d) = &viewer.dir {
                        ui.label(RichText::new(d.display().to_string()).weak());
                    }
                    let size = ui.ctx().content_rect().size();
                    ui.set_width((size.x * 0.8).clamp(480.0, 1100.0));
                    let height = (size.y * 0.7).clamp(240.0, 800.0);
                    ui.allocate_ui(egui::vec2(ui.available_width(), height), |ui| viewer.ui(ui));
                    ui.add_space(6.0);
                    if ui.button("Close").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        keep = false;
                    }
                });
                Dialog::Licences(viewer)
            }
        };
        // A list opened in the dialog goes on top of it. (A press raises the dialog in the same
        // frame, and egui then leaves the two in the order they last had.)
        let (modal, layers) = ctx.memory(|m| (m.top_modal_layer(), m.areas().visible_layer_ids()));
        for list in layers.into_iter().filter(|l| egui::Popup::is_id_open(ctx, l.id)) {
            if let Some(modal) = modal.filter(|m| m.order == list.order) {
                ctx.set_sublayer(modal, list);
            }
        }
        if keep && self.dialog.is_none() {
            self.dialog = Some(dialog);
        }
    }
}

/// The browser's row height, and its columns' widths (the name takes the rest).
const ROW_H: f32 = 24.0;
const KIND_W: f32 = 150.0;
const SIZE_W: f32 = 80.0;
const MODIFIED_W: f32 = 128.0;

/// Paints a listed row's icon in `r`.
fn paint_entry_icon(p: &egui::Painter, r: egui::Rect, group: Group, dim: bool) {
    use egui::{Stroke, pos2};
    let color = match group {
        Group::Folder => egui::Color32::from_rgb(0xc9, 0xa8, 0x55),
        Group::Project => theme::ACCENT,
        Group::Timeline => theme::CLIP_TITLE,
        Group::Media => theme::CLIP_VIDEO,
        Group::Other => theme::MUTED,
    };
    let color = if dim { color.gamma_multiply(0.45) } else { color };
    if group == Group::Folder {
        crate::icons::paint(p, r, crate::icons::Icon::Folder, color);
        return;
    }
    // A page with a folded corner (a project's is filled).
    let c = r.center();
    let (w, h) = (r.height() * 0.30, r.height() * 0.38);
    let fold = w * 0.7;
    let pts = vec![
        pos2(c.x - w, c.y - h),
        pos2(c.x + w - fold, c.y - h),
        pos2(c.x + w, c.y - h + fold),
        pos2(c.x + w, c.y + h),
        pos2(c.x - w, c.y + h),
    ];
    if group == Group::Project {
        p.add(egui::Shape::convex_polygon(pts, color.gamma_multiply(0.35), Stroke::new(1.2, color)));
    } else {
        p.add(egui::Shape::closed_line(pts, Stroke::new(1.2, color)));
    }
}

/// Paints a place's icon in `r`: a drive for a volume's root, else a folder.
fn paint_place_icon(p: &egui::Painter, r: egui::Rect, place: &crate::places::Place) {
    use egui::{Stroke, pos2};
    if place.label == crate::places::RESOLVE_PROJECTS {
        paint_entry_icon(p, r, Group::Project, false);
    } else if place.path.parent().is_none() {
        let c = r.center();
        let (w, h) = (r.height() * 0.36, r.height() * 0.22);
        let body = egui::Rect::from_center_size(c, egui::vec2(w * 2.0, h * 2.0));
        p.rect_stroke(body, 2.0, Stroke::new(1.2, theme::MUTED), egui::StrokeKind::Inside);
        p.circle_filled(pos2(body.right() - 4.0, c.y), 1.6, theme::ACCENT);
    } else {
        crate::icons::paint(p, r, crate::icons::Icon::Folder, egui::Color32::from_rgb(0xc9, 0xa8, 0x55));
    }
}

/// A row in the browser's side bar: icon and label, the whole width clickable.
fn place_row(ui: &mut egui::Ui, place: &crate::places::Place, label: &str, selected: bool) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), egui::Sense::click());
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    if ui.is_rect_visible(rect) {
        let p = ui.painter_at(rect);
        if selected {
            p.rect_filled(rect, 3.0, theme::ACCENT_DARK);
        } else if r.hovered() {
            p.rect_filled(rect, 3.0, ui.visuals().widgets.hovered.weak_bg_fill);
        }
        let icon = egui::Rect::from_min_size(rect.min + egui::vec2(4.0, 3.0), egui::vec2(18.0, 18.0));
        paint_place_icon(&p, icon, place);
        p.text(
            egui::pos2(rect.left() + 28.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::TextStyle::Body.resolve(ui.style()),
            if selected { theme::ACCENT } else { theme::TEXT },
        );
    }
    r.on_hover_text(place.path.display().to_string())
}

impl SpliceApp {
    /// Draws the file browser (from [`SpliceApp::show_dialog`]).
    fn file_browser(&mut self, ctx: &egui::Context, b: &mut FileBrowser, keep: &mut bool) {
        // What the background reads found since the last frame (never a wait here); a read
        // wakes the window when it answers, and a slow one is looked at again when it is due to
        // be called slow or given up.
        b.set_repaint(ctx);
        b.poll();
        if let Some(waited) = b.loading().or(b.places_loading()) {
            let next = if b.unwoken {
                std::time::Duration::from_millis(30)
            } else if waited < SLOW {
                SLOW - waited
            } else {
                GIVE_UP.saturating_sub(waited)
            };
            ctx.request_repaint_after(next.max(std::time::Duration::from_millis(30)));
        } else {
            b.unwoken = false;
        }
        let screen = ctx.content_rect();
        let width = (screen.width() - 80.0).clamp(560.0, 1120.0);
        let list_h = (screen.height() - 330.0).clamp(160.0, 560.0);
        let mut go_into: Option<PathBuf> = None;
        let mut confirm = false;
        let mut replace = false;

        // The keyboard, when no text field has it: arrows move, Enter opens, Backspace goes up.
        let visible = b.visible();
        let typing = ctx.memory(|m| m.focused().is_some());
        if !typing && b.loading().is_none() {
            let (down, up, enter, back, home, end) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowDown),
                    i.key_pressed(egui::Key::ArrowUp),
                    i.key_pressed(egui::Key::Enter),
                    i.key_pressed(egui::Key::Backspace),
                    i.key_pressed(egui::Key::Home),
                    i.key_pressed(egui::Key::End),
                )
            });
            let at = b.cursor.as_ref().and_then(|c| visible.iter().position(|&i| &b.entries[i].path == c));
            let target = match (at, down, up, home, end) {
                (_, _, _, true, _) => Some(0),
                (_, _, _, _, true) => visible.len().checked_sub(1),
                (None, true, _, _, _) | (None, _, true, _, _) => Some(0),
                (Some(a), true, _, _, _) => Some((a + 1).min(visible.len().saturating_sub(1))),
                (Some(a), _, true, _, _) => Some(a.saturating_sub(1)),
                _ => None,
            };
            if let Some(t) = target.filter(|_| !visible.is_empty()) {
                let e = &b.entries[visible[t]];
                b.cursor = Some(e.path.clone());
                b.selected.clear();
                if (!e.dir && e.usable) || e.opens.is_some() || (e.dir && b.purpose.folders_only()) {
                    b.selected.insert(e.path.clone());
                }
                if !e.dir && e.usable && b.purpose.saves() {
                    b.name = e.name.clone();
                    b.selected.clear();
                }
                let top = t as f32 * ROW_H;
                if top < b.scroll_y {
                    b.scroll_to = Some(top);
                } else if top + ROW_H > b.scroll_y + b.view_h {
                    b.scroll_to = Some(top + ROW_H - b.view_h);
                }
            }
            if enter {
                let on = b.cursor.as_ref().and_then(|c| b.entries.iter().find(|e| &e.path == c));
                // Enter on a folder goes into it; on a file or a Resolve project, chooses it.
                match on {
                    Some(e) if e.dir && e.opens.is_none() => go_into = Some(e.path.clone()),
                    _ => confirm = true,
                }
            }
            if back && let Some(parent) = b.dir.parent() {
                go_into = Some(parent.to_path_buf());
            }
        }

        egui::Modal::new(Id::unique("file-browser")).show(ctx, |ui| {
            ui.set_width(width);
            ui.heading(b.purpose.title());
            if let Some(hint) = b.purpose.hint() {
                ui.label(RichText::new(hint).weak());
            }
            ui.add_space(4.0);
            // Up, the path as buttons, and the path to type.
            ui.horizontal(|ui| {
                let up = ui.add_enabled(b.dir.parent().is_some(), egui::Button::new("Up"));
                if up.on_hover_text("The folder above (Backspace)").clicked()
                    && let Some(parent) = b.dir.parent().map(Path::to_path_buf)
                {
                    go_into = Some(parent);
                }
                if ui.button("Refresh").on_hover_text("List this folder again").clicked() {
                    go_into = Some(b.dir.clone());
                }
                let l = ui.label("Folder");
                // (No hint text: egui names a text field by its hint, and this one is "Folder".)
                let r = ui
                    .add(egui::TextEdit::singleline(&mut b.dir_text).desired_width(f32::INFINITY))
                    .labelled_by(l.id)
                    .on_hover_text("Type or paste a folder or file path, then press Enter");
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    b.go_to(PathBuf::from(b.dir_text.trim()));
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let parts: Vec<PathBuf> = b.dir.ancestors().map(Path::to_path_buf).collect();
                for (n, part) in parts.iter().rev().enumerate() {
                    if n > 0 {
                        ui.label(RichText::new("›").weak());
                    }
                    let name = part
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| part.display().to_string().trim_end_matches(['\\', '/']).to_string());
                    let name = if name.is_empty() { "/".to_string() } else { name };
                    let here = *part == b.dir;
                    let text = if here { RichText::new(name).color(theme::ACCENT) } else { RichText::new(name) };
                    if ui.add(egui::Button::new(text).frame(false)).clicked() && !here {
                        go_into = Some(part.clone());
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal_top(|ui| {
                // Places and recent folders: one click to another drive, card or project.
                ui.vertical(|ui| {
                    ui.set_width(190.0);
                    ui.set_min_height(list_h + ROW_H + 6.0);
                    egui::ScrollArea::vertical()
                        .id_salt("places")
                        .max_height(list_h + ROW_H + 6.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(RichText::new("Places").weak());
                            if b.places_loading().is_some() {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(RichText::new("Loading…").weak());
                                });
                            } else if b.places_unavailable {
                                ui.label(RichText::new("Unavailable: a drive is not responding").color(theme::WARN));
                            }
                            for p in b.places.clone() {
                                if place_row(ui, &p, &p.label, b.dir == p.path).clicked() {
                                    go_into = Some(p.path.clone());
                                }
                            }
                            if !b.recent.is_empty() {
                                ui.add_space(8.0);
                                ui.label(RichText::new("Recent folders").weak());
                                for d in b.recent.clone() {
                                    let name = d
                                        .file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| d.display().to_string());
                                    let place = crate::places::Place { label: name.clone(), path: d.clone() };
                                    if place_row(ui, &place, &name, b.dir == d).clicked() {
                                        go_into = Some(d.clone());
                                    }
                                }
                            }
                        });
                });
                // (Not a separator: in a row it takes the row's whole height, which re-sizes the
                // dialog every frame.)
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    let w = ui.available_width();
                    let name_w = (w - KIND_W - SIZE_W - MODIFIED_W - 12.0).max(120.0);
                    // The column headings: click to order by one, again to reverse.
                    let (head, _) = ui.allocate_exact_size(egui::vec2(w, ROW_H), egui::Sense::hover());
                    ui.painter().rect_filled(head, 3.0, theme::PANEL);
                    let columns = [
                        (Column::Name, "Name", head.left() + 30.0, name_w - 30.0),
                        (Column::Kind, "Kind", head.left() + name_w, KIND_W),
                        (Column::Size, "Size", head.left() + name_w + KIND_W, SIZE_W),
                        (Column::Modified, "Modified", head.left() + name_w + KIND_W + SIZE_W, MODIFIED_W),
                    ];
                    for (column, title, x, cw) in columns {
                        let rect = egui::Rect::from_min_size(egui::pos2(x, head.top()), egui::vec2(cw, ROW_H));
                        let r = ui.interact(rect, Id::unique(("file-browser-column", title)), egui::Sense::click());
                        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Order by {title}")));
                        let color = if r.hovered() || b.sort.0 == column { theme::TEXT } else { theme::MUTED };
                        let shown = ui.painter().text(
                            egui::pos2(x, head.center().y),
                            egui::Align2::LEFT_CENTER,
                            title,
                            egui::TextStyle::Small.resolve(ui.style()),
                            color,
                        );
                        // The order's direction, drawn (the interface font has no arrows).
                        if b.sort.0 == column {
                            let c = egui::pos2(shown.right() + 8.0, head.center().y);
                            let (dx, dy) = (3.5, if b.sort.1 { 2.5 } else { -2.5 });
                            let points =
                                vec![egui::pos2(c.x - dx, c.y - dy), egui::pos2(c.x + dx, c.y - dy), egui::pos2(c.x, c.y + dy)];
                            ui.painter().add(egui::Shape::convex_polygon(points, theme::ACCENT, egui::Stroke::NONE));
                        }
                        if r.clicked() {
                            b.sort = (column, b.sort.0 == column && !b.sort.1);
                        }
                    }
                    let mut area = egui::ScrollArea::vertical()
                        .id_salt("file-browser-rows")
                        .max_height(list_h)
                        .auto_shrink([false, false]);
                    if let Some(y) = b.scroll_to.take() {
                        area = area.vertical_scroll_offset(y);
                    }
                    let empty = visible.is_empty();
                    // The list takes its full height from the first frame: a modal's first frame
                    // measures it, and a scroll area then shrinks to what it holds, so the dialog
                    // would grow and move under the pointer once the folder is listed.
                    let list_top = ui.cursor().top();
                    let out = area.show_rows(ui, ROW_H, visible.len().max(1), |ui, range| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        if empty {
                            if let Some(waited) = b.loading() {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    if waited < SLOW {
                                        ui.label(RichText::new("Loading…").weak());
                                    } else {
                                        ui.label(
                                            RichText::new(format!(
                                                "Still waiting for {} (a slow or disconnected drive?). You can choose another place.",
                                                b.dir.display()
                                            ))
                                            .color(theme::WARN),
                                        );
                                    }
                                });
                            } else if b.error.is_none() {
                                let text = if !b.filter.trim().is_empty() {
                                    "Nothing here matches the filter."
                                } else if b.purpose.folders_only() {
                                    "No folders here. Choose this folder, or go to another."
                                } else {
                                    "Nothing here Splice can use: no folders and no files of this kind."
                                };
                                ui.label(RichText::new(text).weak());
                            }
                            return;
                        }
                        for &i in &visible[range] {
                            let e = &b.entries[i];
                            let chosen = b.selected.contains(&e.path);
                            let on = b.cursor.as_ref() == Some(&e.path);
                            let enabled = e.dir || e.usable;
                            let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
                            let (rect, r) = ui.allocate_exact_size(egui::vec2(w, ROW_H), sense);
                            let label = e.name.clone();
                            r.widget_info(|| {
                                egui::WidgetInfo::selected(egui::Role::Button, enabled, chosen, &label)
                            });
                            if ui.is_rect_visible(rect) {
                                let p = ui.painter_at(rect);
                                if chosen {
                                    p.rect_filled(rect, 3.0, theme::ACCENT_DARK);
                                } else if on {
                                    p.rect_stroke(rect.shrink(0.5), 3.0, egui::Stroke::new(1.0, theme::LINE), egui::StrokeKind::Inside);
                                } else if r.hovered() && enabled {
                                    p.rect_filled(rect, 3.0, ui.visuals().widgets.hovered.weak_bg_fill);
                                }
                                let icon = egui::Rect::from_min_size(rect.min + egui::vec2(6.0, 3.0), egui::vec2(18.0, 18.0));
                                paint_entry_icon(&p, icon, e.group, !enabled);
                                let body = egui::TextStyle::Body.resolve(ui.style());
                                let small = egui::TextStyle::Small.resolve(ui.style());
                                let text = if !enabled {
                                    theme::MUTED.gamma_multiply(0.7)
                                } else if chosen {
                                    theme::ACCENT
                                } else {
                                    theme::TEXT
                                };
                                let cell = |x: f32, cw: f32| {
                                    egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(cw - 8.0, ROW_H))
                                };
                                let name_cell = cell(rect.left() + 30.0, name_w - 30.0);
                                let galley = ui.painter().layout(e.name.clone(), body, text, f32::INFINITY);
                                let clipped = galley.size().x > name_cell.width();
                                p.with_clip_rect(name_cell).galley(
                                    egui::pos2(name_cell.left(), rect.center().y - galley.size().y / 2.0),
                                    galley,
                                    text,
                                );
                                let muted = if enabled { theme::MUTED } else { theme::MUTED.gamma_multiply(0.6) };
                                for (x, cw, value) in [
                                    (rect.left() + name_w, KIND_W, &e.kind),
                                    (rect.left() + name_w + KIND_W, SIZE_W, &e.size),
                                    (rect.left() + name_w + KIND_W + SIZE_W, MODIFIED_W, &e.modified),
                                ] {
                                    let c = cell(x, cw);
                                    p.with_clip_rect(c).text(
                                        egui::pos2(c.left(), rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        value,
                                        small.clone(),
                                        muted,
                                    );
                                }
                                if clipped && r.hovered() {
                                    r.clone().on_hover_text(e.name.clone());
                                }
                            }
                            if !enabled {
                                r.on_hover_text("Splice cannot use this kind of file here.");
                                continue;
                            }
                            if r.clicked() {
                                let multi =
                                    ui.input(|i| i.modifiers.command || i.modifiers.ctrl) && b.purpose == Purpose::Import;
                                if !multi {
                                    b.selected.clear();
                                }
                                b.cursor = Some(e.path.clone());
                                if chosen && multi {
                                    b.selected.remove(&e.path);
                                } else if !e.dir || e.opens.is_some() || b.purpose.folders_only() {
                                    b.selected.insert(e.path.clone());
                                }
                                if !e.dir && b.purpose.saves() {
                                    b.name = e.name.clone();
                                    b.selected.clear();
                                    b.confirm_replace = None;
                                }
                            }
                            if r.double_clicked() {
                                if e.dir && e.opens.is_none() {
                                    go_into = Some(e.path.clone());
                                } else {
                                    b.selected.clear();
                                    b.selected.insert(e.path.clone());
                                    confirm = true;
                                }
                            }
                        }
                    });
                    let used = ui.cursor().top() - list_top;
                    if used < list_h {
                        ui.add_space(list_h - used);
                    }
                    b.scroll_y = out.state.clamped_offset().y;
                    b.view_h = out.inner_rect.height();
                    // The filter, and what is not shown.
                    ui.horizontal(|ui| {
                        let l = ui.label("Filter");
                        ui.add(egui::TextEdit::singleline(&mut b.filter).desired_width(200.0))
                            .labelled_by(l.id)
                            .on_hover_text("Only names holding this text (any case)");
                        if !b.purpose.folders_only() {
                            let hidden = b.hidden();
                            ui.checkbox(&mut b.show_all, "Show all files").on_hover_text(
                                "List files of other kinds too (dimmed): they show what is in the folder, but cannot be chosen here.",
                            );
                            if hidden > 0 {
                                ui.label(RichText::new(format!(
                                    "{hidden} {} of other kinds not shown",
                                    if hidden == 1 { "file" } else { "files" }
                                ))
                                .weak());
                            }
                        }
                    });
                });
            });
            if let Some(d) = go_into.take() {
                b.enter(d);
            }
            if b.purpose.saves() {
                ui.horizontal(|ui| {
                    let l = ui.label("File name");
                    ui.add(egui::TextEdit::singleline(&mut b.name).desired_width(f32::INFINITY)).labelled_by(l.id);
                });
            }
            if let Some(e) = &b.error {
                ui.colored_label(theme::WARN, e);
            }
            if let Some(target) = b.confirm_replace.clone() {
                ui.horizontal(|ui| {
                    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    ui.colored_label(theme::WARN, format!("{name} already exists. Replace it?"));
                    if ui.button("Replace").clicked() {
                        confirm = true;
                        replace = true;
                    }
                    if ui.button("Don't replace").clicked() {
                        b.confirm_replace = None;
                    }
                });
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let ok = match b.purpose {
                    Purpose::SaveAs => "Save",
                    Purpose::Open => "Open",
                    Purpose::ImportFolder => "Import this folder",
                    Purpose::RelinkFolder => "Search this folder",
                    Purpose::Relink(_) => "Relink",
                    Purpose::AttachProxy(_) => "Attach",
                    Purpose::Import => "Import",
                    Purpose::OpenPremiere | Purpose::OpenResolve => "Read",
                    Purpose::Lut(_) | Purpose::InputLut(_) => "Apply",
                    Purpose::LutFolder => "Browse this folder",
                    Purpose::ProxyFolder | Purpose::VoiceFolder => "Use this folder",
                    Purpose::ExportMarkers | Purpose::ExportCube(_) | Purpose::ExportCaptions => "Export",
                    Purpose::ExportFile | Purpose::FfmpegProgram | Purpose::RawDecoder(_) | Purpose::SpeechModel => {
                        "Choose"
                    }
                    Purpose::ImportCaptions => "Import",
                    Purpose::TitleText(_) => "Load",
                    Purpose::ImportTimeline => "Import",
                };
                // What will be chosen, in words.
                let summary = match b.selected.len() {
                    0 if b.purpose.folders_only() => format!("This folder: {}", b.dir.display()),
                    0 if b.purpose.saves() => String::new(),
                    0 => "Nothing chosen: click a file (double-click opens it).".into(),
                    1 => b.selected.iter().next().map(|p| p.display().to_string()).unwrap_or_default(),
                    n => format!("{n} files chosen"),
                };
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        *keep = false;
                    }
                    let ready = !b.selected.is_empty() || b.purpose.folders_only() || b.purpose.saves();
                    let text = if ready { RichText::new(ok).strong().color(theme::ACCENT) } else { RichText::new(ok) };
                    let mut button = egui::Button::new(text).min_size(egui::vec2(84.0, 0.0));
                    if ready {
                        button = button.fill(theme::ACCENT_DARK).stroke(egui::Stroke::new(1.0, theme::ACCENT));
                    }
                    if ui.add(button).clicked() {
                        confirm = true;
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(RichText::new(summary).weak()).truncate());
                    });
                });
            });
            if confirm {
                // Open on a folder (not a project) goes into it.
                let folder = b
                    .selected
                    .is_empty()
                    .then(|| b.cursor.as_ref().and_then(|c| b.entries.iter().find(|e| &e.path == c)))
                    .flatten()
                    .filter(|e| e.dir && e.opens.is_none() && !b.purpose.folders_only() && !b.purpose.saves())
                    .map(|e| e.path.clone());
                if let Some(d) = folder {
                    b.enter(d);
                } else if self.choose(b, replace) {
                    *keep = false;
                }
            }
        });
        if let Some(d) = go_into {
            b.enter(d);
        }
    }
}
