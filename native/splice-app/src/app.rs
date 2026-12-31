//! The application: docked panels, menus, the frame loop, playback of the program, probing
//! results, status messages and the keyboard.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Id, Ui, WidgetText};
use egui_dock::{DockArea, DockState, NodeIndex, Style, TabViewer};
use serde::{Deserialize, Serialize};
use splice_model::schema::{Media, MediaKind};
use splice_model::{ClipId, FrameRate, MediaId, Time};

use crate::commands::Command;
use crate::dialogs::Dialog;
use crate::document::{Document, RecoveryEntry};
use crate::input_colour::Reading;
use crate::keymap::{Action, Keymap};
use crate::monitor::{GpuContext, MonitorView};
use crate::panels::{BinsView, InspectorState};
use crate::prefs::Prefs;
use crate::probe::{ProbeInfo, Prober};
use crate::program::{AudioMonitor, Drawn, Meters, NullRenderer, ProgramRenderer, RenderRequest};
use crate::source::SourceMonitor;
use crate::timeline::TimelineView;

/// The docked panels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tab {
    Bins,
    Source,
    Program,
    Timeline,
    Inspector,
    Colour,
    Scopes,
    Markers,
    /// Timed text on the caption track.
    Captions,
    Mixer,
    Multicam,
    /// The effect controls (crop, masks, key, blend, stabilisation).
    Effects,
    /// The sound effects of a clip, a track or the master bus.
    SoundFx,
    /// The render queue.
    Queue,
    /// The chat that edits.
    Assistant,
    /// What is said, as text ([`crate::speech`]).
    Text,
}

impl Tab {
    /// Every panel.
    pub const ALL: [Tab; 16] = [
        Tab::Bins,
        Tab::Source,
        Tab::Program,
        Tab::Timeline,
        Tab::Inspector,
        Tab::Colour,
        Tab::Scopes,
        Tab::Markers,
        Tab::Captions,
        Tab::Mixer,
        Tab::Multicam,
        Tab::Effects,
        Tab::SoundFx,
        Tab::Queue,
        Tab::Assistant,
        Tab::Text,
    ];
    /// The panel's title.
    pub fn title(self) -> &'static str {
        match self {
            Tab::Bins => "Bins",
            Tab::Source => "Source",
            Tab::Program => "Program",
            Tab::Timeline => "Timeline",
            Tab::Inspector => "Inspector",
            Tab::Colour => "Colour",
            Tab::Scopes => "Scopes",
            Tab::Markers => "Markers",
            Tab::Captions => "Captions",
            Tab::Mixer => "Mixer",
            Tab::Multicam => "Multicam",
            Tab::Effects => "Effect controls",
            Tab::SoundFx => "Sound effects",
            Tab::Queue => "Render queue",
            Tab::Assistant => "Assistant",
            Tab::Text => "Text",
        }
    }
}

/// The default layout: source and program monitors side by side with the inspector, bins and
/// timeline below. The multicam angles and the scopes are tabs beside the source monitor; the
/// effect controls, colour page, markers and mixer beside the inspector.
pub fn default_layout() -> DockState<Tab> {
    let mut d = DockState::new(vec![Tab::Source, Tab::Multicam, Tab::Scopes]);
    let s = d.main_surface_mut();
    let [top, bottom] = s.split_below(NodeIndex::root(), 0.52, vec![Tab::Timeline]);
    let [source, right] = s.split_right(top, 0.40, vec![Tab::Program]);
    let _ = source;
    s.split_right(
        right,
        0.68,
        vec![
            Tab::Inspector,
            Tab::Assistant,
            Tab::Text,
            Tab::Effects,
            Tab::Colour,
            Tab::Markers,
            Tab::Captions,
            Tab::Mixer,
            Tab::SoundFx,
        ],
    );
    s.split_left(bottom, 0.26, vec![Tab::Bins, Tab::Queue]);
    d
}

/// A layout saved before the sound effects panel existed gets it beside the mixer.
fn with_sound_fx(mut d: DockState<Tab>) -> DockState<Tab> {
    if d.find_tab(&Tab::SoundFx).is_none()
        && let Some(at) = d.find_tab(&Tab::Mixer)
        && let Ok(leaf) = d.leaf_mut(at.node_path())
    {
        // (Behind the tab the user left in front.)
        leaf.tabs.push(Tab::SoundFx);
    }
    d
}

/// A layout saved before the assistant existed gets it beside the inspector.
fn with_assistant(mut d: DockState<Tab>) -> DockState<Tab> {
    if d.find_tab(&Tab::Assistant).is_none()
        && let Some(at) = d.find_tab(&Tab::Inspector)
        && let Ok(leaf) = d.leaf_mut(at.node_path())
    {
        leaf.tabs.push(Tab::Assistant);
    }
    d
}

/// A layout saved before the text panel existed gets it beside the inspector.
fn with_text(mut d: DockState<Tab>) -> DockState<Tab> {
    if d.find_tab(&Tab::Text).is_none()
        && let Some(at) = d.find_tab(&Tab::Inspector)
        && let Ok(leaf) = d.leaf_mut(at.node_path())
    {
        leaf.tabs.push(Tab::Text);
    }
    d
}

/// The timeline tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Razor,
}

/// Which monitor the transport keys drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Source,
    Program,
}

/// Program playback.
#[derive(Default)]
pub struct Transport {
    /// 0 paused; otherwise sequence seconds per second (±1, 2, 4, 8).
    pub rate: f64,
    pub(crate) anchor: Option<(Instant, Time)>,
    /// Pictures shown and dropped since playback started
    /// ([`crate::program::ProgramRenderer::counted`]).
    pub shown: u64,
    pub dropped: u64,
}

/// Meter levels as drawn: peaks held and falling back (about 20 dB per second).
#[derive(Clone, Debug, Default)]
pub struct Levels {
    /// Per device channel, linear.
    pub master: Vec<f32>,
    /// Per track key (`-1` is A1), linear.
    pub tracks: HashMap<i32, f32>,
    last: Option<Instant>,
}

impl Levels {
    /// Takes in new peaks; returns whether anything is still showing (to draw again).
    pub fn update(&mut self, m: Option<Meters>) -> bool {
        let now = Instant::now();
        let dt = self.last.replace(now).map_or(0.0, |t| (now - t).as_secs_f32());
        let fall = 10f32.powf(-dt);
        for v in self.master.iter_mut() {
            *v *= fall;
        }
        for v in self.tracks.values_mut() {
            *v *= fall;
        }
        if let Some(m) = m {
            if self.master.len() != m.master.len() {
                self.master.resize(m.master.len(), 0.0);
            }
            for (v, (peak, _)) in self.master.iter_mut().zip(m.master) {
                *v = v.max(peak);
            }
            for (k, peak) in m.tracks {
                let v = self.tracks.entry(k).or_insert(0.0);
                *v = v.max(peak);
            }
        }
        let live = |v: &f32| *v > 0.001;
        if !(self.master.iter().any(live) || self.tracks.values().any(live)) {
            self.master.iter_mut().for_each(|v| *v = 0.0);
            self.tracks.clear();
            self.last = None;
            return false;
        }
        true
    }
}

/// The program monitor.
pub struct ProgramMonitor {
    pub view: MonitorView,
    pub renderer: Box<dyn ProgramRenderer>,
    pub audio: Box<dyn AudioMonitor>,
    pub last: Drawn,
    pub(crate) rendered: Option<(Time, splice_model::ValidProject, (u32, u32))>,
    /// The second picture the panels asked for (a multicam grid, the colour page's "before").
    pub extra_view: MonitorView,
    /// What was asked of the renderer beside the frame, last time.
    pub(crate) aux: Option<AuxKey>,
    /// The "before" picture is being drawn (the colour page's split is on).
    pub aux_before: Option<()>,
}

/// What the panels asked for beside the program frame (to notice a change).
#[derive(Clone)]
pub(crate) struct AuxKey {
    scopes: bool,
    multicam: Option<(splice_engine::MulticamPosition, (u32, u32))>,
    before: Option<splice_model::ValidProject>,
    /// The eyedropper's picture: the clip alone, without its grade and effects.
    pub(crate) sample: Option<(ClipId, splice_model::ValidProject)>,
    /// The clip whose alpha matte the monitor shows.
    matte: Option<ClipId>,
    /// The secondary correction whose selection it shows.
    selection: Option<(ClipId, u8)>,
    /// The clip whose noise it shows.
    noise: Option<ClipId>,
}

impl PartialEq for AuxKey {
    fn eq(&self, o: &AuxKey) -> bool {
        let same = |a: &Option<splice_model::ValidProject>, b: &Option<splice_model::ValidProject>| match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => splice_model::ValidProject::ptr_eq(a, b),
            _ => false,
        };
        self.scopes == o.scopes
            && self.multicam == o.multicam
            && same(&self.before, &o.before)
            && self.sample.as_ref().map(|s| &s.0) == o.sample.as_ref().map(|s| &s.0)
            && same(&self.sample.as_ref().map(|s| s.1.clone()), &o.sample.as_ref().map(|s| s.1.clone()))
            && self.matte == o.matte
            && self.selection == o.selection
            && self.noise == o.noise
    }
}

/// Notes the paths a document names (its file, its media) so that what is logged names only
/// their file names ([`splice_media::redact`]).
pub fn remember_document_paths(d: &Document) {
    use splice_media::redact::remember;
    if let Some(p) = &d.path {
        remember(p);
    }
    for m in &d.project().media {
        for s in [Some(m.src.as_str()), m.path.as_deref(), m.original_src.as_deref()].into_iter().flatten() {
            let s = s.strip_prefix("file://").or_else(|| s.strip_prefix("file:")).unwrap_or(s);
            if !s.is_empty() {
                remember(std::path::Path::new(s));
            }
        }
    }
}

/// A status-bar message.
#[derive(Clone, Debug)]
pub struct Status {
    pub text: String,
    pub error: bool,
    /// An edit was refused: gone after the next edit that is made (a failure stays).
    pub refusal: bool,
    pub at: Instant,
}

/// Frame-time samples of the interface (ms), for the frame-time measurements.
#[derive(Default)]
pub struct FrameStats {
    /// The latest samples only ([`FrameStats::MOST`]): a session can run for days.
    pub ui_ms: Vec<f64>,
    last: Option<Instant>,
    pub intervals_ms: Vec<f64>,
    /// Where the last frame's time went (phase, ms), and the slowest frame's.
    pub phases: Vec<(&'static str, f64)>,
    pub slowest: (f64, Vec<(&'static str, f64)>),
}

impl FrameStats {
    /// How many samples of each kind are kept.
    pub const MOST: usize = 10_000;

    /// Adds a sample, dropping the oldest half when full.
    fn keep(samples: &mut Vec<f64>, ms: f64) {
        if samples.len() >= Self::MOST {
            samples.drain(..Self::MOST / 2);
        }
        samples.push(ms);
    }
}

/// Times the phases of one frame.
struct Phases {
    at: Instant,
    out: Vec<(&'static str, f64)>,
}

impl Phases {
    fn new() -> Phases {
        Phases { at: Instant::now(), out: Vec::with_capacity(8) }
    }
    fn mark(&mut self, name: &'static str) {
        let now = Instant::now();
        self.out.push((name, (now - self.at).as_secs_f64() * 1e3));
        self.at = now;
    }
}

/// The editor application.
///
/// It is handed on by value, and an unoptimised build keeps a copy in every call it goes through: a
/// panel's state of more than a kilobyte is in a box.
pub struct SpliceApp {
    pub doc: Document,
    pub prefs: Prefs,
    pub config_dir: PathBuf,
    pub keymap: Arc<Keymap>,
    pub keymap_text: String,
    pub dock: DockState<Tab>,
    /// The panel to bring to the front when the panels are drawn.
    pub(crate) to_front: Option<Tab>,
    pub gpu: Option<GpuContext>,
    pub prober: Prober,
    /// What probing found, by media item.
    pub probed: HashMap<MediaId, ProbeInfo>,
    /// The bins' thumbnails as last shown.
    pub thumbs: HashMap<MediaId, egui::TextureHandle>,
    pub selection: BTreeSet<ClipId>,
    pub timeline: Box<TimelineView>,
    pub last_grab: Option<ClipId>,
    pub transport: Transport,
    pub full_screen: crate::full_screen::FullScreen,
    /// Where on the desktop the middle of the editor's window is, if the window system says.
    pub(crate) window_centre: Option<(i32, i32)>,
    pub program: ProgramMonitor,
    /// Meter levels as drawn (program sound).
    pub levels: Levels,
    /// Thumbnails and waveforms for the timeline.
    pub strips: crate::strips::Strips,
    /// A track fader or pan being dragged: the project with it applied, which the sound plays
    /// until the drag ends and the change is made (one undo step).
    pub mix_preview: Option<(u16, splice_model::edit::project_ops::MixPatch)>,
    pub sound_jobs: crate::sound_jobs::State,
    pub speech: Box<crate::speech::State>,
    pub models: crate::models_ui::State,
    /// Others who work in the same project.
    pub together: Box<crate::together::State>,
    pub separate: Box<crate::separate::State>,
    /// A multicam sound sync being listened to.
    pub multicam_listening: Option<crate::multicam::Listening>,
    pub voice: crate::voice::State,
    /// The sound of a control being dragged ([`Self::hear`]).
    pub(crate) hearing: Option<crate::hear::Hearing>,
    /// The playhead time the sound last heard while paused (a change scrubs).
    scrubbed: Option<Time>,
    /// Sound output devices (listed when the preferences are first opened).
    pub audio_devices: Option<Vec<(String, String)>>,
    /// The export running in the background, if any.
    pub export: Option<crate::export::ExportJob>,
    /// Every export: running, waiting and finished.
    pub queue: crate::queue::Queue,
    /// A turnover or project conversion running in the background, if any.
    pub interchange: Option<crate::interchange::Job>,
    pub source: Box<SourceMonitor>,
    pub bins: BinsView,
    pub inspector: InspectorState,
    pub dialog: Option<Dialog>,
    pub status: Option<Status>,
    pub tool: Tool,
    pub focus: Focus,
    pub recoveries: Vec<RecoveryEntry>,
    /// The logs folder: the log file and crash reports ([`crate::crashlog`]).
    pub log_dir: PathBuf,
    /// Failures to show in a dialog once no other dialog is open (title, reason).
    pub errors: std::collections::VecDeque<(String, String)>,
    /// A save that found another version in the project's file: asked about as soon as no other
    /// dialog is open.
    pub changed_file: Option<crate::writer::ChangedFile>,
    /// Why the last save did not write the project's file.
    pub(crate) unsaved: Option<String>,
    /// The project file marked as open in this window ([`crate::document::hold_open`]).
    open_mark: Option<(PathBuf, Option<std::fs::File>)>,
    /// Tests: folders and addresses to open are recorded here instead of opened.
    pub record_opens: Option<Vec<String>>,
    /// Commands queued by panels this frame.
    pub pending: Vec<Command>,
    /// The copied clips.
    pub clips: crate::clipboard::ClipClipboard,
    /// The system's clipboard (`None` in tests and without a window: egui's events are taken as
    /// they come).
    pub system: Option<crate::system_clipboard::SystemClipboard>,
    /// The timeline's right-click menu.
    pub clip_menu: crate::clip_menu::ClipMenu,
    /// The document that was asked whether to match its first clip.
    pub match_asked: Option<u64>,
    pub frame_stats: FrameStats,
    saved_layout: Option<String>,
    /// Set when the window may close (after the unsaved-changes prompt).
    pub allow_close: bool,
    /// This frame's request to close was dealt with before the frame was drawn.
    pub(crate) close_heard: bool,
    /// Close the window at the end of this frame.
    pub close_now: bool,
    /// Draw the program picture again on the next update.
    pub program_force: bool,
    /// Where each panel was drawn last frame (tests crop screenshots with them).
    pub panel_rects: HashMap<Tab, egui::Rect>,
    /// The panels drawn this frame (the front tab of each group).
    pub visible: std::collections::HashSet<Tab>,
    /// The panels drawn the frame before (a panel drawn before another this frame asks it).
    pub visible_before: std::collections::HashSet<Tab>,
    /// Where the program picture was drawn last frame.
    pub program_rect: Option<egui::Rect>,
    pub colour: Box<crate::colour::ColourPage>,
    pub effects: Box<crate::effects::EffectsPanel>,
    pub secondaries: Box<crate::secondaries::SecondariesPanel>,
    /// The clips whose thumbnails are covered.
    pub hidden: crate::finish_ui::Hidden,
    pub following: crate::following::FollowPanel,
    pub tracking: Box<crate::tracking::TrackingPanel>,
    pub camera: Box<crate::camera::CameraPanel>,
    /// The corner pin's group and its handles.
    pub pin: Box<crate::pin_ui::PinPanel>,
    pub maps: crate::maps_ui::MapsPanel,
    pub depth: crate::depth::DepthPanel,
    pub subject: crate::subject::SubjectPanel,
    /// The settings of camera RAW clips.
    pub raw: crate::raw_ui::RawPanel,
    /// Cameras' own proxies of RAW clips.
    pub offers: crate::raw_proxies::Offers,
    /// The selected transition.
    pub joins: crate::transitions::State,
    /// The tracks' volume and pan curves on the timeline.
    pub automation: crate::automation::State,
    /// The sound effects panel and the loudness meter.
    pub sound_fx: crate::sound_fx::State,
    /// The chat that edits.
    pub agent: Box<crate::agent::Agent>,
    pub proxies: crate::proxies::Queue,
    pub drops: crate::drops::Drops,
    /// Where each media item's file is, found off the interface thread (the bins read it).
    pub raw_again: crate::raw_again::RawAgain,
    pub upright: crate::upright::Looking,
    pub media_files: crate::media_files::MediaFiles,
    pub scopes: crate::scopes::ScopesView,
    /// Trim mode, when on.
    pub trim: Option<crate::trim::TrimMode>,
    pub markers: crate::markers::MarkersView,
    pub captions: crate::captions::CaptionsView,
    /// The title and action safe areas show on the program monitor.
    pub safe_areas: bool,
    pub titles: crate::title_drag::TitlesView,
    pub(crate) typing: crate::typing::Typing,
    /// Where the source picture was drawn last frame.
    pub source_rect: Option<egui::Rect>,
    /// Saves, autosaves and folder listings running off the interface thread.
    pub background: crate::background::Background,
    /// Counts documents: work started for an earlier one is ignored.
    pub generation: u64,
    /// The panels before they were last laid out anew, and whether that was the classic way.
    pub(crate) layout_before: Option<(egui_dock::DockState<Tab>, bool)>,
    /// The user chose "Don't save" before quitting: the autosave goes at exit.
    pub discard_on_exit: bool,
    /// The save prompt the session's end asked for is showing.
    pub session_prompt: bool,
    /// The project the session-end recovery write was made for.
    session_recovery_for: Option<splice_model::ValidProject>,
    /// A Premiere or Resolve project chosen in File → Open, after the unsaved-changes prompt was
    /// already answered: choosing its timeline does not ask again.
    pub open_settled: Option<PathBuf>,
    /// The window title last sent.
    title: String,
    /// Holds project writes at chosen points (tests only; see [`SpliceApp::set_write_hook`]).
    pub write_hook: Option<crate::prefs::WriteHook>,
    /// The open document's writer: every save and autosave of it, in order.
    pub writer: crate::writer::Writer,
}

/// The process exit status: 1 when a save made on the way out failed (its recovery file is
/// kept).
pub static EXIT_CODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// See [`EXIT_CODE`].
pub fn exit_code() -> i32 {
    EXIT_CODE.load(std::sync::atomic::Ordering::Acquire)
}

/// How the application starts.
#[derive(Default)]
pub struct Startup {
    /// A project to open.
    pub project: Option<PathBuf>,
    /// Settings folder (default: [`crate::prefs::config_dir`]).
    pub config_dir: Option<PathBuf>,
    /// Do not look for autosaves to recover.
    pub no_recovery: bool,
    /// Opens the sound output (default: the device in the preferences through `cpal`; tests
    /// use a paced null device).
    pub audio: Option<crate::sound::DeviceOpener>,
    /// The logs folder (default: [`crate::crashlog::logs_dir_for`] the settings folder).
    pub log_dir: Option<PathBuf>,
    /// Without a window, for another program ([`crate::mcp::alone`]): whether that may be shown
    /// pictures.
    pub alone: Option<bool>,
}

const _: () = assert!(size_of::<SpliceApp>() <= 16 * 1024, "SpliceApp is large: put its new state in a box");

impl SpliceApp {
    /// Brings a panel to the front of its group.
    pub fn show_tab(&mut self, tab: Tab) {
        match self.dock.find_tab(&tab) {
            Some(path) => drop(self.dock.set_active_tab(path)),
            // (From inside a panel: once they are drawn.)
            None => self.to_front = Some(tab),
        }
    }

    /// The application, with or without a GPU (without one, the monitors show nothing).
    pub fn new(startup: Startup, gpu: Option<GpuContext>) -> SpliceApp {
        let log_dir =
            startup.log_dir.clone().unwrap_or_else(|| crate::crashlog::logs_dir_for(startup.config_dir.as_deref()));
        let config_dir = startup.config_dir.unwrap_or_else(crate::prefs::config_dir);
        let speech = crate::speech::State::new(&config_dir);
        let models = crate::models_ui::State::new(&config_dir);
        let _ = std::fs::create_dir_all(&config_dir);
        let prefs = Prefs::load(&config_dir);
        // A shortcuts file that cannot be read is not replaced here: it stays as it is until the
        // user applies new shortcuts, and they are told once.
        let (keymap_text, keymap_problem) = match std::fs::read_to_string(config_dir.join("keymap.txt")) {
            Ok(t) => match Keymap::parse(&t) {
                Ok(_) => (crate::keymap::with_added_actions(t), None),
                Err(e) => (crate::keymap::DEFAULT_KEYMAP.to_string(), Some(e)),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (crate::keymap::DEFAULT_KEYMAP.to_string(), None),
            Err(e) => (crate::keymap::DEFAULT_KEYMAP.to_string(), Some(e.to_string())),
        };
        let keymap = Keymap::parse(&keymap_text).unwrap_or_default();
        let dock = std::fs::read_to_string(config_dir.join("layout.ron"))
            .ok()
            .and_then(|t| ron::from_str::<DockState<Tab>>(&t).ok())
            .map(with_sound_fx)
            .map(crate::queue::with_panel)
            .map(with_assistant)
            .map(with_text)
            .filter(|d| Tab::ALL.iter().all(|t| d.find_tab(t).is_some()))
            .unwrap_or_else(|| crate::workspace::layout(prefs.classic));
        let renderer: Box<dyn ProgramRenderer> = if gpu.is_some() {
            Box::new(crate::engine::EngineRenderer::new(prefs.cache_mib / 2))
        } else {
            Box::new(NullRenderer)
        };
        let opener = startup.audio.unwrap_or_else(|| match std::env::var("SPLICE_AUDIO_DEVICE").as_deref() {
            Ok("null") => crate::sound::null_opener(48_000, 2),
            _ => crate::sound::cpal_opener(),
        });
        let separate = crate::separate::State::new(crate::separate::State::folder(&config_dir));
        let view = crate::proxies::View::new(SpliceApp::proxy_folder(&prefs, &config_dir));
        let view = Arc::new(view.with_parts(separate.store.clone()));
        let base = crate::engine::SharedBase::default();
        let mut audio = crate::sound::MixAudio::with_provider(base.clone(), opener, view.sound(base));
        audio.set_device(prefs.audio_device.clone());
        let mut source = SourceMonitor::new(prefs.cache_mib);
        source.audio_enabled = prefs.audio;
        let proxies = crate::proxies::Queue::new(view.clone(), &config_dir);
        let mut strips = crate::strips::Strips::default();
        strips.raw_with(view.clone(), SpliceApp::usual_folder(&config_dir, "raw-thumbnails"));
        let mut app = SpliceApp {
            doc: Document::new("Untitled", 1920, 1080, FrameRate::new(24000, 1001).expect("23.976")),
            prefs,
            config_dir,
            keymap: Arc::new(keymap),
            keymap_text,
            dock,
            gpu,
            prober: Prober::new(2),
            probed: HashMap::new(),
            thumbs: HashMap::new(),
            selection: BTreeSet::new(),
            timeline: Default::default(),
            last_grab: None,
            transport: Transport::default(),
            program: ProgramMonitor {
                view: MonitorView::default(),
                renderer,
                audio: Box::new(audio),
                last: Drawn::Black,
                rendered: None,
                extra_view: MonitorView::default(),
                aux: None,
                aux_before: None,
            },
            levels: Levels::default(),
            full_screen: Default::default(),
            window_centre: None,
            strips,
            mix_preview: None,
            sound_jobs: Default::default(),
            speech: Box::new(speech),
            models,
            together: Default::default(),
            separate: Box::new(separate),
            multicam_listening: None,
            voice: Default::default(),
            hearing: None,
            scrubbed: None,
            audio_devices: None,
            export: None,
            queue: crate::queue::Queue::default(),
            interchange: None,
            source: Box::new(source),
            bins: BinsView::default(),
            inspector: InspectorState::default(),
            dialog: None,
            status: None,
            tool: Tool::Select,
            focus: Focus::Program,
            recoveries: Vec::new(),
            log_dir,
            errors: std::collections::VecDeque::new(),
            changed_file: None,
            unsaved: None,
            open_mark: None,
            record_opens: None,
            pending: Vec::new(),
            clips: Default::default(),
            system: None,
            clip_menu: Default::default(),
            match_asked: None,
            frame_stats: FrameStats::default(),
            saved_layout: None,
            allow_close: false,
            close_heard: false,
            close_now: false,
            program_force: true,
            panel_rects: HashMap::new(),
            visible: Default::default(),
            visible_before: Default::default(),
            program_rect: None,
            colour: Default::default(),
            effects: Default::default(),
            secondaries: Default::default(),
            raw: Default::default(),
            offers: Default::default(),
            hidden: Default::default(),
            following: Default::default(),
            tracking: Default::default(),
            camera: Default::default(),
            pin: Default::default(),
            maps: Default::default(),
            depth: Default::default(),
            subject: Default::default(),
            joins: Default::default(),
            automation: Default::default(),
            sound_fx: Default::default(),
            agent: Default::default(),
            to_front: None,
            proxies,
            drops: Default::default(),
            raw_again: Default::default(),
            upright: Default::default(),
            media_files: crate::media_files::MediaFiles::with(view),
            scopes: Default::default(),
            trim: None,
            markers: Default::default(),
            captions: Default::default(),
            safe_areas: false,
            titles: Default::default(),
            typing: Default::default(),
            source_rect: None,
            background: Default::default(),
            generation: 0,
            layout_before: None,
            discard_on_exit: false,
            session_prompt: false,
            session_recovery_for: None,
            open_settled: None,
            title: String::new(),
            write_hook: None,
            writer: crate::writer::Writer::new(None),
        };
        app.agent.outside.alone = startup.alone;
        app.agent.outside.switch = app.prefs.assistant.outside;
        if app.agent.outside.alone.is_none() {
            let wake = app.agent.wake();
            app.agent.shelf.open(&app.config_dir.join("chats"), wake);
        }
        app.program.audio.set_enabled(app.prefs.audio);
        app.doc.autosave_dir = app.config_dir.join("autosave");
        if !startup.no_recovery {
            app.recoveries = crate::document::find_recoveries(&app.doc.autosave_dir);
            if !app.recoveries.is_empty() {
                app.dialog = Some(Dialog::Recover);
            }
            app.offer_crash_report();
            app.find_kept_exports();
        }
        if let Some(why) = keymap_problem {
            app.show_error(
                "Your keyboard shortcuts could not be read",
                format!(
                    "{why}. The standard shortcuts are used. The file is left as it is until you apply new \
                     shortcuts in Keyboard shortcuts."
                ),
            );
        }
        if let Some(p) = startup.project
            && let Err(e) = app.run(Command::Open(p))
        {
            app.show_error("Could not open the project", e);
        }
        // Kept Resolve projects no project refers to any more are bounded in age and size.
        // (Not without a window, where the project to be opened is not known yet.)
        if startup.alone.is_none() {
            app.prune_kept();
        }
        app
    }

    /// The folders Help > About lists, with what they hold.
    pub fn about_folders(&self) -> Vec<String> {
        let folder = self.resolve_originals();
        let refs = self.kept_references();
        let u = crate::kept::usage(&folder, &refs.shas);
        let mut lines = vec![
            format!("Settings: {}", self.config_dir.display()),
            format!("Autosaves: {}", self.doc.autosave_dir.display()),
            format!(
                "Resolve projects kept as opened (for Save to Resolve library): {}, {} cop{} ({} referred to by a project), {} of {}; others go after {} days",
                folder.display(),
                u.files,
                if u.files == 1 { "y" } else { "ies" },
                u.referenced,
                crate::kept::size_text(u.bytes),
                crate::kept::size_text(crate::kept::KEEP_CAP),
                crate::kept::KEEP_DAYS
            ),
        ];
        if !refs.unreadable.is_empty() {
            lines.push(format!(
                "None of them is removed while {} recent project{} or autosave{} cannot be read: {}",
                refs.unreadable.len(),
                if refs.unreadable.len() == 1 { "" } else { "s" },
                if refs.unreadable.len() == 1 { "" } else { "s" },
                refs.unreadable.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
            ));
        }
        lines
    }

    /// Shows a message in the status bar.
    pub fn notify(&mut self, text: impl Into<String>) {
        self.status = Some(Status { text: text.into(), error: false, refusal: false, at: Instant::now() });
    }

    /// The same beside what was said a moment ago: what is found when Splice starts comes from several places.
    pub(crate) fn notify_too(&mut self, text: impl Into<String>) {
        let text = text.into();
        match &mut self.status {
            Some(s) if !s.refusal && s.at.elapsed() < Duration::from_secs(10) => {
                // (A long line is cut short: a failure comes first.)
                let all = if s.error { format!("{} {text}", s.text) } else { format!("{text} {}", s.text) };
                (s.text, s.at) = (all, Instant::now());
            }
            _ => self.notify(text),
        }
    }

    /// Shows a refusal in the status bar, until the next edit.
    pub fn notify_error(&mut self, text: impl Into<String>) {
        self.status = Some(Status { text: text.into(), error: true, refusal: true, at: Instant::now() });
    }

    /// Shows a failure in the status bar.
    pub fn notify_failure(&mut self, text: impl Into<String>) {
        self.status = Some(Status { text: text.into(), error: true, refusal: false, at: Instant::now() });
    }

    /// A failed operation (a project that would not open or save, media that would not import,
    /// an export or turnover that failed): in the status bar and in a dialog with the reason,
    /// shown at once or as soon as the dialog open now closes.
    pub fn show_error(&mut self, title: &str, reason: impl Into<String>) {
        let reason = reason.into();
        log::warn!("{title}: {reason}");
        self.notify_failure(format!("{title}: {reason}"));
        self.errors.push_back((title.to_string(), reason));
        if matches!(self.dialog, None | Some(Dialog::Busy(_)) | Some(Dialog::Saving(_)))
            && let Some((t, r)) = self.errors.pop_front()
        {
            self.dialog = Some(Dialog::Error(t, r));
        }
    }

    /// A crash report the last session left (see [`crate::crashlog`]): offered once, before the
    /// autosaves (closing it shows them).
    pub fn offer_crash_report(&mut self) {
        if let Some(report) = crate::crashlog::pending_report(&self.log_dir) {
            crate::crashlog::clear_pending(&self.log_dir);
            // Read once here, at the start: the dialog shows exactly what Copy report copies.
            // Redacted again: a report written by an older version may name folders.
            let text = std::fs::read_to_string(&report)
                .map(|t| crate::crashlog::redact(&t))
                .unwrap_or_else(|e| format!("(could not read the report: {e})"));
            self.dialog = Some(Dialog::Crashed(report, text));
        }
    }

    /// Opens a folder or web address with the system (recorded instead in tests).
    pub fn open_external(&mut self, target: &str) {
        if let Some(r) = self.record_opens.as_mut() {
            r.push(target.to_string());
            return;
        }
        if let Err(e) = crate::crashlog::open_external(target) {
            self.show_error("Could not open it", format!("{e}. Open {target} yourself."));
        }
    }

    /// Help → Report a bug…: the logs folder (crash reports) and a pre-filled GitHub issue in
    /// the browser. Nothing is sent: the person writes and submits the issue.
    pub fn report_bug(&mut self, ctx: &egui::Context) {
        let _ = std::fs::create_dir_all(&self.log_dir);
        let folder = self.log_dir.display().to_string();
        self.open_external(&folder);
        // The page is opened with headings only; the machine's details go on the clipboard, for
        // the person to paste (and see).
        let gpu = self.gpu.as_ref().map(|g| format!("{} ({})", g.gpu.summary.name, g.gpu.summary.backend));
        ctx.copy_text(crate::crashlog::details_text(gpu.as_deref()));
        self.open_external(&crate::crashlog::issue_url());
        self.notify(format!(
            "Opened the logs folder ({folder}) and a new GitHub issue. Splice's details are copied: paste them into it."
        ));
    }

    /// Writes the preferences (without a window they stay as the user has them).
    pub fn save_prefs(&mut self) {
        if self.agent.outside.alone.is_some() {
            return;
        }
        let mut prefs = self.prefs.clone();
        let o = &mut prefs.assistant.outside;
        if *o == self.agent.outside.switch {
            // (Another window may have switched it since: what is saved here is no word on it.)
            *o = crate::prefs::Prefs::load(&self.config_dir).assistant.outside;
        }
        self.agent.outside.switch = self.prefs.assistant.outside;
        if let Err(e) = prefs.save(&self.config_dir) {
            log::warn!("preferences: {e}");
        }
    }

    /// Writes the layout and keymap if they changed.
    pub fn save_layout(&mut self) {
        if self.agent.outside.alone.is_none()
            && let Ok(t) = ron::to_string(&self.dock)
            && self.saved_layout.as_deref() != Some(t.as_str())
        {
            let _ = crate::prefs::write_atomic(&self.config_dir.join("layout.ron"), t.as_bytes());
            self.saved_layout = Some(t);
        }
    }

    /// Makes `d` the open document (the caller has dealt with unsaved changes).
    pub fn replace_document(&mut self, d: Document) {
        remember_document_paths(&d);
        self.together_ends();
        self.upright_anew();
        self.stop_program();
        // Only this run's own autosaves of the old document go (another run's recovered file
        // stays until saved or discarded).
        self.doc.discard_autosave();
        self.changed_file = None;
        self.open_mark = None;
        // Work queued for the old document (imports, listings) must not land in the new one,
        // nor a frame of its picture.
        self.prober.cancel_all();
        self.program.renderer.reset();
        self.program.aux = None;
        // The second picture (multicam angles, the colour page's "before") held the old
        // document's frame: black until the new one draws its own.
        if let Some(g) = self.gpu.clone() {
            self.program.extra_view.clear(&g);
        }
        self.trim = None;
        self.colour.preview = None;
        self.secondaries.let_go();
        self.raw.let_go();
        self.tracking.forget();
        self.camera.forget();
        self.pin.forget();
        self.maps.forget();
        self.depth.forget();
        self.subject.forget();
        self.effects.preview = None;
        self.effects.denoise.forget();
        self.colour.balance = Default::default();
        self.hearing = None;
        self.sound_jobs.forget();
        self.multicam_listening = None;
        self.speech.leave();
        self.models.leave();
        self.separate.leave();
        self.generation += 1;
        // (Files on their way to the other project.)
        self.agent.coming = Default::default();
        // What was going on in the old project goes on no more.
        self.status = self.status.take().filter(|s| s.error);
        // The old writer finishes what it was given; the new document gets its own.
        self.writer = crate::writer::Writer::new(self.write_hook.clone());
        // The monitors show nothing of the old project.
        if let Some(gpu) = self.gpu.clone() {
            self.source.view.clear(&gpu);
            self.program.view.clear(&gpu);
        }
        let autosave_dir = self.config_dir.join("autosave");
        self.doc = d;
        if self.doc.origin != crate::document::Origin::Recovered {
            self.doc.autosave_dir = autosave_dir;
        }
        self.selection.clear();
        self.joins = Default::default();
        self.automation = Default::default();
        self.sound_fx = Default::default();
        self.program.audio.reset_loudness();
        self.source.close();
        // The old project's clips are open nowhere any more: they can be renamed, their card ejected.
        self.strips.closed();
        splice_raw::bridge::pool().end_all();
        *self.timeline = TimelineView::default();
        self.inspector = InspectorState::default();
        self.bins = BinsView::default();
        self.captions = Default::default();
        self.markers.edit_on(None);
        self.probed.clear();
        self.raw_again = Default::default();
        self.offers.look_anew();
        self.thumbs.clear();
        self.program.rendered = None;
        let media: Vec<(MediaId, PathBuf)> = self
            .doc
            .project()
            .media
            .iter()
            .filter_map(|m| self.resolve_media(m).map(|f| (m.id.clone(), f.path)))
            .collect();
        for (id, f) in media {
            self.prober.probe(f, Some(id));
        }
        self.ask_in_nests(&|_| true);
        self.timeline.zoom_to_fit(self.doc.project().timeline_end());
    }

    /// A media file changed: forget decoders opened from it.
    pub fn forget_media(&mut self, path: &Path) {
        self.program.renderer.forget(path);
        self.strips.forget(path);
        self.program.rendered = None;
        // Stabilisation answers and the bins' files are worked out again.
        self.refresh_analyses();
        self.effects.denoise.file_changed(path);
        self.media_files.refresh();
        self.speech.look_again();
    }

    /// Opens a media item in the source monitor (at `at`, or where it was).
    pub fn open_source(&mut self, id: &MediaId, at: Option<Time>) -> Result<(), String> {
        self.open_source_from(id, at, None)
    }

    /// Opens a source as [`SpliceApp::open_source`]; from a timeline clip (Match Frame) a RAW
    /// original is developed with that clip's RAW settings.
    pub fn open_source_from(
        &mut self,
        id: &MediaId,
        at: Option<Time>,
        from: Option<&splice_model::schema::Clip>,
    ) -> Result<(), String> {
        let p = self.doc.project().clone();
        let m = p.media_by_id(id).ok_or("Media is unavailable.")?;
        // A subclip plays from its root file (positions are the root's own time).
        let (item, shift) = splice_model::edit::resolve_subclip(&p, Some(m));
        let item = item.unwrap_or(m);
        let resolved = self.resolve_media(item);
        let proxy = resolved.as_ref().is_some_and(|f| f.proxy);
        let made = resolved.as_ref().is_some_and(|f| !f.proxy && self.prefs.use_proxies && f.made.is_some());
        let file = resolved.map(|f| f.seen(self.prefs.use_proxies).to_path_buf());
        let info = self.probed.get(&item.id).or_else(|| self.probed.get(id));
        // (One without a picture is read again when it is asked for: that may have been put right.)
        if let Some(i) = info.filter(|i| i.no_picture.is_some()) {
            self.prober.probe(i.path.clone(), Some(item.id.clone()));
        }
        let rate =
            info.and_then(|i| i.rate()).or_else(|| item.fps.and_then(FrameRate::from_fps)).or(Some(p.frame_rate));
        let video = m.kind == MediaKind::Video && item.still != Some(true) || info.is_some_and(|i| i.video);
        let duration = if item.duration > Time::ZERO { item.duration } else { info.map_or(Time::ZERO, |i| i.duration) };
        let keep = self.source.media.as_ref() == Some(id);
        // `at` is in the item's own time; the monitor runs in its playable file's time.
        let at = at.map(|t| t + shift).unwrap_or(if keep { self.source.pos } else { shift });
        self.source.open(id.clone(), file, m.name.clone(), video, duration, rate, at);
        self.source.shift = shift;
        self.source.proxy = proxy;
        self.source.made = made;
        // Camera RAW originals have no FFmpeg decoder: the engine develops them, in a project of
        // this one clip (its RAW settings and colour reading as the program would use them).
        let raw = self.source.file.as_deref().is_some_and(|f| splice_raw::vendor::detect(f).is_some())
            || item.raw == Some(true);
        let engine = if raw && video {
            match self.source_project(
                item,
                rate.unwrap_or(p.frame_rate),
                duration,
                from.and_then(|c| c.raw_settings.clone()),
            ) {
                Ok(sp) => Some(sp),
                Err(e) => {
                    self.source.status = e;
                    None
                }
            }
        } else {
            None
        };
        self.source.use_engine(engine, self.doc.base_dir().map(Path::to_path_buf));
        self.frame_sync();
        Ok(())
    }

    /// A project of one clip showing a media item whole, at its own rate and size (the source
    /// monitor draws RAW originals through the engine with it).
    pub fn source_project(
        &self,
        item: &Media,
        rate: FrameRate,
        duration: Time,
        raw_settings: Option<splice_model::schema::RawSettings>,
    ) -> Result<splice_model::ValidProject, String> {
        let full = splice_model::migrate::export_reference(self.doc.project());
        let m = full
            .get("media")
            .and_then(|v| v.as_array())
            .and_then(|a| a.iter().find(|x| x.get("id").and_then(|i| i.as_str()) == Some(item.id.as_str())))
            .cloned()
            .ok_or("Media is unavailable.")?;
        let probed = self.probed.get(&item.id);
        let dim = |k: &str, probed: Option<u32>, fallback: u32| {
            probed
                .filter(|v| *v > 0)
                .or_else(|| item.extra.get(k).and_then(|v| v.as_u64()).map(|v| v as u32))
                .unwrap_or(fallback)
        };
        let p = self.doc.project();
        let (w, h) =
            (dim("width", probed.map(|i| i.width), p.width), dim("height", probed.map(|i| i.height), p.height));
        let (d, n) = rate.frame().as_ratio();
        let frames = rate.frame_round(duration).max(1);
        let json = serde_json::json!({
            "name": item.name, "width": w, "height": h, "fps": rate.as_f64(), "frameRate": format!("{n}/{d}"),
            "media": [m],
            "clips": [{"id": "source", "mediaId": item.id.as_str(), "type": "video", "track": 1, "start": 0,
                       "duration": rate.frames(frames).as_secs_f64(), "in": 0}],
        });
        let imported = splice_model::migrate::import_reference(&json, splice_model::migrate::ImportOptions::default())
            .map_err(|e| format!("{}: {}", item.name, e.message))?;
        let mut project = imported.valid().map_err(|e| format!("{}: {}", item.name, e.message))?.into_project();
        if raw_settings.is_some()
            && let Some(i) = project.clips.position("source")
        {
            project.clips.make_mut(i).raw_settings = raw_settings;
        }
        splice_model::ValidProject::check(project).map_err(|e| format!("{}: {}", item.name, e.message))
    }

    /// Waits until every probe and background job has finished and been taken in (tests, and
    /// the final save at exit).
    pub fn wait_background(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            self.take_probes(None);
            self.take_background();
            self.take_writes();
            self.take_interchange();
            let idle = self.prober.pending() == 0
                && self.background.pending == 0
                && self.writer.pending == 0
                && self.interchange.is_none();
            if idle || Instant::now() > deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Starts saving to `path` (or the document's own file) through the document's writer;
    /// `then` runs after it succeeds. Refuses the reference project the document was migrated
    /// from. Saving into another folder writes relative media paths rewritten to name the same
    /// files (the open document takes them once the write succeeds). With a continuation (quit, new, open) no edit is accepted until it is
    /// done, and the final state also goes to the recovery file in case the save fails.
    pub fn start_save(&mut self, path: Option<PathBuf>, then: Option<crate::dialogs::Then>) -> Result<(), String> {
        let target = self.doc.save_target(path.as_deref())?;
        // Never over a file the project reads or was opened from (its own file is its own), and
        // written as the file the system resolves the path to.
        let target = match self.guard().check(&target, self.doc.path.as_deref())? {
            crate::guard::Dest::New(p) | crate::guard::Dest::Replaces(p) => p,
        };
        if let Some(then) = &then {
            // (What others do while it is written would be lost with what is left. Until now it is in it.)
            self.together_waits(then);
        }
        // Made before anything else: work that cannot be written back is refused, never
        // replaced by an older state.
        if let Err(e) = self.doc.root_project() {
            return Err(format!("{e} {}", self.recovery_note()));
        }
        if then.is_some() {
            self.together_settled();
            self.doc.editor.edit_block = Some("Saving before continuing…".into());
            self.start_autosave();
            self.dialog = Some(Dialog::Saving(target.clone()));
        }
        let job = self.doc.save_job(target.clone(), then)?;
        self.unsaved = None;
        self.notify(format!("Saving {}…", target.display()));
        self.writer.send(job);
        Ok(())
    }

    /// Saves over what another window or program left in the project's file: the user has read that
    /// it would be lost. (Only over that: a version saved there meanwhile is asked about again.)
    pub fn replace_changed(&mut self, changed: crate::writer::ChangedFile) -> Result<(), String> {
        if !self.doc.path.as_deref().is_some_and(|own| crate::document::same_file(own, &changed.path)) {
            return Err(format!("{} is not this project's file any more.", changed.path.display()));
        }
        self.doc.disk = Some(changed.found);
        self.start_save(None, changed.then)
    }

    /// Marks the open project's file as open here, and says whether another window has it open.
    pub fn mark_open(&mut self) -> bool {
        // (Without a mark of its own it asks again: the window that had it may be gone.)
        if self.open_mark.as_ref().is_some_and(|(p, mark)| mark.is_some() && Some(p) == self.doc.path.as_ref()) {
            return false;
        }
        // (The old mark goes first: it may be the same file by another name.)
        self.open_mark = None;
        let Some(path) = self.doc.path.clone() else { return false };
        let (mark, elsewhere) = crate::document::hold_open(&self.doc.autosave_dir, &path);
        self.open_mark = Some((path, mark));
        elsewhere
    }

    /// Writes an autosave of the current state through the writer, if one is needed.
    /// What a refusal says about the work it could not write: kept in recovery (written now and
    /// checked on disk), and what to do; or, if it could not be kept, that too.
    pub fn recovery_note(&mut self) -> String {
        match self.doc.keep_in_recovery_now() {
            Ok(files) => format!(
                "Your work is kept in recovery ({} file{}, every open sequence as it is). Undo the edit that \
                 blocks it, or fix it and then step out with Back.",
                files.len(),
                if files.len() == 1 { "" } else { "s" }
            ),
            Err(e) => format!(
                "Your work could NOT be kept in recovery ({e}): do not quit. Undo the edit that blocks it, or \
                 fix it and then step out with Back."
            ),
        }
    }

    /// Open nests that do not write back are kept in recovery whenever their levels are not on
    /// disk: checked on every state change (each command, edit and frame), not only when the
    /// failure first happens, so an undo, save and redo back into it is kept too.
    pub fn keep_unmergeable_work(&mut self) {
        if self.doc.needs_level_recovery() {
            self.start_autosave();
        }
    }

    pub fn start_autosave(&mut self) {
        for job in self.doc.take_autosave() {
            self.writer.send(job);
        }
    }

    /// Installs a hook that holds writes at chosen points (tests): a new writer that uses it.
    pub fn set_write_hook(&mut self, hook: crate::prefs::WriteHook) {
        self.write_hook = Some(hook);
        self.writer = crate::writer::Writer::new(self.write_hook.clone());
    }

    fn end_blocking_save(&mut self) {
        self.doc.editor.edit_block = None;
        if matches!(self.dialog, Some(Dialog::Saving(_))) {
            self.dialog = None;
        }
    }

    /// Takes in finished writes.
    pub fn take_writes(&mut self) {
        use crate::writer::WriteDone;
        for done in self.writer.drain() {
            match done {
                WriteDone::Saved { path, generation, project, result, then } => match result {
                    Ok(disk) => {
                        self.doc.saved_as(&path, project, generation, disk);
                        self.mark_open();
                        // (Saved otherwise, under another name perhaps: the question is answered.)
                        self.changed_file = None;
                        self.unsaved = None;
                        if matches!(self.dialog, Some(Dialog::Changed(_))) {
                            self.dialog = None;
                        }
                        self.prefs.add_recent(&path);
                        self.save_prefs();
                        self.notify(format!("Saved {}", path.display()));
                        self.together_saved(Ok(()));
                        if let Some(then) = then {
                            self.end_blocking_save();
                            self.continue_with(then);
                        }
                    }
                    Err(e) => {
                        self.show_error("Could not save the project", e.clone());
                        self.unsaved = Some(e.clone());
                        self.together_saved(Err(e.clone()));
                        self.doc.save_failed();
                        if let Some(then) = then {
                            self.save_kept_it(&then, &e);
                            self.end_blocking_save();
                            if then == crate::dialogs::Then::Quit {
                                if self.doc.recovery_holds_current() {
                                    // Quit anyway, reporting failure; the recovery file keeps
                                    // the work.
                                    EXIT_CODE.store(1, std::sync::atomic::Ordering::Release);
                                    self.continue_with(then);
                                } else {
                                    // Neither the project nor its recovery copy could be
                                    // written: closing would lose the work. Stay open.
                                    self.show_error(
                                        "Could not save the project",
                                        "The project could not be saved and no recovery copy could be written. \
                                         Splice stays open: save to another folder before quitting.",
                                    );
                                }
                            }
                        }
                    }
                },
                WriteDone::Autosaved { generation, result: Err(e) } => {
                    log::warn!("{e}");
                    self.doc.autosave_failed(generation);
                }
                WriteDone::Autosaved { generation, .. } => self.doc.autosave_answered(generation),
                WriteDone::Changed(mut changed) => {
                    self.doc.save_failed();
                    let why = changed.why();
                    self.notify_failure(format!("Could not save the project: {why}"));
                    self.unsaved = Some(why.clone());
                    self.together_saved(Err(why.clone()));
                    if let Some(then) = changed.then.take() {
                        // (What was called off while the save was on its way does not follow a later one.)
                        let off = self.agent.called_off.take().is_some_and(|c| c == then);
                        self.save_kept_it(&then, &why);
                        self.end_blocking_save();
                        changed.then = (!off).then_some(then);
                    }
                    // (Asked once for all: what an earlier save was to go on with still follows.)
                    changed.then = changed.then.or(self.changed_file.take().and_then(|c| c.then));
                    self.changed_file = Some(changed);
                }
                WriteDone::Superseded { .. } => {}
            }
        }
    }

    /// Takes in finished background jobs.
    pub fn take_background(&mut self) {
        use crate::background::{Done, Listing};
        for done in self.background.drain() {
            match done {
                Done::Dropped { generation, files, others, target, on } => {
                    if generation == self.generation {
                        self.dropped_listed(files, others, target, on);
                    }
                }
                Done::Listed { generation, purpose, dir, files } => {
                    if generation != self.generation {
                        continue;
                    }
                    match purpose {
                        Listing::Import if files.is_empty() => {
                            self.show_error("Nothing to import", format!("No media files in {}", dir.display()))
                        }
                        Listing::Import => self.import(files),
                        Listing::Relink => self.relink_from(&files),
                    }
                }
            }
        }
    }

    /// Lists a folder's media files on a worker, then imports or relinks them.
    pub fn list_folder(&mut self, dir: PathBuf, purpose: crate::background::Listing) {
        let generation = self.generation;
        self.background.spawn("list", move || {
            let files = crate::probe::media_in_folder(&dir);
            crate::background::Done::Listed { generation, purpose, dir, files }
        });
    }

    /// File > Recover unsaved work…: offers the recovery files of other runs again (those left
    /// with "Decide later"), except one already recovered into the open document.
    pub fn offer_recoveries(&mut self) {
        self.find_recoveries();
        if self.recoveries.is_empty() {
            self.notify("There is no unsaved work from another session to recover.");
        } else {
            self.dialog = Some(Dialog::Recover);
        }
    }

    pub(crate) fn find_recoveries(&mut self) {
        let adopted = self.doc.adopted().to_vec();
        self.recoveries = crate::document::find_recoveries(&self.doc.autosave_dir)
            .into_iter()
            .filter(|r| !crate::document::is_own(&r.file) && !adopted.contains(&r.file))
            .collect();
    }

    /// Asks before quitting with unsaved changes; quits otherwise.
    pub fn request_quit(&mut self) {
        self.leave_for(crate::dialogs::Then::Quit);
    }

    /// Brings per-frame state in line with the project: the source monitor shows its item's
    /// stored In and Out (they change with marking, undo and redo) and reads it as the program does;
    /// a subclip begins where it does now, as its edges can be changed.
    pub fn frame_sync(&mut self) {
        let Some(id) = self.source.media.clone() else { return };
        let p = self.doc.project();
        if let (Some(_), shift) = splice_model::edit::resolve_subclip(p, p.media_by_id(&id).map(|m| &**m)) {
            self.source.shift = shift;
        }
        let marks = p.media_by_id(&id).and_then(|m| m.source_marks.clone()).unwrap_or_default();
        let shift = self.source.shift;
        self.source.mark_in = marks.mark_in.map(|t| t + shift);
        self.source.mark_out = marks.mark_out.map(|t| t + shift);
        let p = self.doc.project();
        self.source.set_reading(p.media_by_id(&id).map(|m| Reading::of(p, m)).unwrap_or_default());
    }

    /// Where a media item's file is, and its proxy (relative paths against the project's folder).
    pub fn resolve_media(&self, m: &Media) -> Option<crate::document::MediaFile> {
        self.proxies.view().find(m, self.doc.base_dir())
    }

    /// Where the source monitor's picture is (for dragging it to the timeline).
    pub fn source_picture_rect(&self) -> Option<egui::Rect> {
        self.source_rect
    }

    /// Plays the program at `rate` (0 stops).
    pub fn play_program(&mut self, rate: f64) {
        if rate == 0.0 {
            self.stop_program();
            return;
        }
        let p = self.doc.project();
        let end = p.timeline_end();
        if rate > 0.0 && self.doc.editor.time >= end {
            self.doc.editor.time = Time::ZERO;
        }
        if self.transport.rate == 0.0 {
            self.transport.shown = 0;
            self.transport.dropped = 0;
        }
        self.transport.rate = rate;
        self.transport.anchor = Some((Instant::now(), self.doc.editor.time));
        self.focus = Focus::Program;
    }

    /// Stops program playback.
    pub fn stop_program(&mut self) {
        if self.transport.rate != 0.0 {
            self.transport.rate = 0.0;
            self.transport.anchor = None;
            self.program.renderer.stop();
            self.program.audio.stop();
        }
    }

    /// Advances the program playhead during playback.
    pub fn tick_transport(&mut self) {
        let sound = self.heard_project();
        let Some((at, from)) = self.transport.anchor else { return };
        let p = self.doc.project().clone();
        // The sound device's clock leads when the audio monitor has one; else the wall clock.
        let secs = match self.program.audio.clock() {
            Some(t) => {
                // Where the wall clock would carry on from if the sound stops leading.
                self.transport.anchor = Some((Instant::now(), t));
                t.as_secs_f64()
            }
            None => from.as_secs_f64() + at.elapsed().as_secs_f64() * self.transport.rate,
        };
        let end = p.timeline_end();
        let t = Time::from_secs_f64(secs.max(0.0)).unwrap_or(Time::ZERO);
        let t = p.frame_rate.frames(p.frame_rate.frame_floor(t));
        if (self.transport.rate > 0.0 && t >= end) || (self.transport.rate < 0.0 && secs <= 0.0) {
            self.doc.editor.time = if self.transport.rate > 0.0 { end } else { Time::ZERO };
            self.stop_program();
            return;
        }
        self.doc.editor.time = t;
        if self.timeline.follow {
            self.timeline.reveal(t);
        }
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let req = RenderRequest { project: &sound, time: t, playing: Some(self.transport.rate), base: base.as_deref() };
        self.program.audio.play(&req);
        self.scrubbed = Some(t);
    }

    /// A track fader or pan is being dragged: the sound plays the project with `patch` applied
    /// to track `n` until the drag ends (when it becomes one edit).
    pub fn preview_mix(&mut self, n: u16, patch: splice_model::edit::project_ops::MixPatch) {
        let mut merged = self.mix_preview.as_ref().filter(|(t, _)| *t == n).map(|(_, p)| *p).unwrap_or_default();
        if patch.gain.is_some() {
            merged.gain = patch.gain;
        }
        if patch.pan.is_some() {
            merged.pan = patch.pan;
        }
        let mix =
            self.doc.project().track_mix.as_ref().and_then(|m| m.get(&format!("-{n}"))).cloned().unwrap_or_default();
        let gain = merged.gain.unwrap_or(mix.gain.unwrap_or(100.0));
        let pan = merged.pan.unwrap_or(mix.pan.unwrap_or(0.0));
        // Heard at once as a realtime trim on the track (no new mix is built while dragging).
        self.program.audio.preview_track(n, gain, pan);
        self.mix_preview = Some((n, merged));
    }

    /// Runs the scrub step now (tests; the frame loop runs it every frame).
    pub fn scrub_now(&mut self) {
        self.scrub_sound();
    }

    /// A playhead moved while paused plays a short grain of the sound there (scrubbing).
    fn scrub_sound(&mut self) {
        if self.transport.rate != 0.0 {
            return;
        }
        let t = self.doc.editor.time;
        if self.scrubbed.replace(t).is_none_or(|before| before == t) {
            return;
        }
        let p = self.doc.project().clone();
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let req = RenderRequest { project: &p, time: t, playing: None, base: base.as_deref() };
        self.program.audio.seek(&req);
    }

    /// Draws the program picture if the time, project or size changed.
    pub fn update_program(&mut self) -> bool {
        let Some(gpu) = self.gpu.clone() else { return false };
        let Some(size) = self.program.view.size() else { return false };
        let stabilizer = self.shared_stabilizer();
        self.program.renderer.set_stabilizer(&stabilizer);
        let maps = self.shared_maps();
        self.program.renderer.set_maps(&maps);
        self.effects_housekeeping();
        // The eyedropper reads the second picture's alpha.
        let pick = self.secondary_picking();
        self.program.extra_view.keep_alpha = self.effects.picking || pick.is_some();
        let p = self.shown_project();
        let t = self.doc.editor.time;
        // What the open panels want beside the frame.
        let scopes = self.visible.contains(&Tab::Scopes);
        let multicam = self.multicam_ask(&p);
        let before = if multicam.is_none() && pick.is_none() { self.before_project(&p) } else { None };
        // The eyedropper draws the selected clip alone as the second picture.
        let effects_open = self.visible.contains(&Tab::Effects) || self.visible_before.contains(&Tab::Effects);
        let sample = match (&multicam, self.effects.picking && effects_open, self.effects_clip()) {
            (None, _, _) if pick.is_some() => {
                pick.and_then(|(clip, id)| Some((clip.clone(), self.secondary_sample(&p, &clip, id)?)))
            }
            (None, true, Some(c)) => self.sample_project(&p, &c.id).map(|s| (c.id.clone(), s)),
            _ => None,
        };
        let matte = if self.effects.matte && effects_open { self.effects_clip().map(|c| c.id.clone()) } else { None };
        if (before.is_some() || sample.is_some())
            && let Err(e) = self.program.extra_view.ensure(&gpu, size.0, size.1)
        {
            log::warn!("before/after picture: {e}");
        }
        let key = AuxKey {
            scopes,
            multicam: multicam.clone(),
            before: before.clone(),
            sample: sample.clone(),
            matte: matte.clone(),
            selection: self.selection_shown(),
            noise: self.noise_shown().filter(|_| effects_open),
        };
        if self.program.aux.as_ref() != Some(&key) {
            let extra = match (multicam, sample, before) {
                (Some((position, size)), ..) => Some(crate::engine::Extra::Multicam { position, size }),
                (None, Some((_, project)), _) => Some(crate::engine::Extra::Before { project }),
                (None, None, Some(project)) => Some(crate::engine::Extra::Before { project }),
                _ => None,
            };
            self.program.aux_before = key.before.as_ref().map(|_| ());
            let (selection, noise) = (key.selection.clone(), key.noise.clone());
            self.program.renderer.set_aux(crate::engine::Aux { scopes, extra, matte, selection, noise });
            self.program.aux = Some(key);
            self.program_force = true;
        }
        let same = self
            .program
            .rendered
            .as_ref()
            .is_some_and(|(rt, rp, rs)| *rt == t && splice_model::ValidProject::ptr_eq(rp, &p) && *rs == size);
        // (Drawn again, too, once the fonts its titles were not drawn in have been read.)
        let fonts = splice_engine::title::waiting(self.program.renderer.notices());
        let again = self.program.renderer.tries_again().is_some_and(|after| after.is_zero());
        let still = self.transport.rate == 0.0 && self.program.last != Drawn::Waiting;
        if same && !self.program_force && still && !fonts && !again {
            return false;
        }
        self.program_force = false;
        let playing = (self.transport.rate != 0.0).then_some(self.transport.rate);
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let req = RenderRequest { project: &p, time: t, playing, base: base.as_deref() };
        self.program.renderer.set_resolution(self.prefs.playback_resolution, self.paused_resolution());
        self.program.renderer.set_proxies(self.proxies.view(), self.proxies_shown());
        let drawn =
            self.program.renderer.render_with(&gpu, &req, &mut self.program.view, Some(&mut self.program.extra_view));
        let waiting = drawn == Drawn::Waiting;
        self.program.last = drawn;
        if playing.is_some() {
            (self.transport.shown, self.transport.dropped) = self.program.renderer.counted();
        }
        // While playing the picture on screen may be an earlier frame than `t` (the newest one
        // finished): only a paused frame counts as drawn, so pausing, stepping or seeking keeps
        // asking until the monitor shows the playhead's own frame.
        self.program.rendered = (!waiting && playing.is_none()).then_some((t, p, size));
        waiting
    }

    /// Takes in finished probes: new imports become media items (one undo step per batch),
    /// known items get thumbnails, metadata and the reference colour rule.
    pub fn take_probes(&mut self, _ctx: Option<&egui::Context>) {
        let results = self.prober.drain();
        if results.is_empty() {
            return;
        }
        let results = self.take_dropped(results);
        // (Those brought in for the assistant or another program apart from the user's.)
        let mut new_items: [Vec<Media>; 2] = Default::default();
        let mut failures = Vec::new();
        for r in results {
            let for_agent = r.media.is_none() && self.agent.coming.take(&r.path);
            match r.result {
                Ok(info) => {
                    self.raw_again.answered(&r.path);
                    if let Some(shape) = &info.shape {
                        self.program.renderer.know(&r.path, shape);
                    }
                    let id = match r.media {
                        Some(id) => {
                            self.file_read(&r.path, &info);
                            // An item that plays another file by now keeps what is known of that.
                            let item = self.doc.project().media_by_id(&id).cloned();
                            if item.is_some_and(|m| !self.plays(&m, &r.path)) {
                                continue;
                            }
                            if let Some(colour) = info.colour
                                && self.doc.apply_colour_rule(&id, colour)
                            {
                                self.program.rendered = None;
                            }
                            id
                        }
                        None => {
                            let id: MediaId = self.doc.editor.ids.fresh();
                            new_items[usize::from(!for_agent)].push(media_item(&id, &info, self.bins.current.clone()));
                            id
                        }
                    };
                    let before = self.probed.insert(id.clone(), info.clone());
                    self.raw_read_again(&id, before.as_ref(), &info);
                }
                Err(e) => {
                    if for_agent {
                        let name = r.path.file_name().unwrap_or_default().to_string_lossy();
                        self.agent.coming.failed.push(format!("{name}: {e}"));
                    }
                    failures.push(format!("{}: {e}", r.path.display()));
                }
            }
        }
        for (i, new_items) in new_items.into_iter().enumerate().filter(|(_, n)| !n.is_empty()) {
            let n = new_items.len();
            let ids: Vec<MediaId> = new_items.iter().map(|m| m.id.clone()).collect();
            let no_picture = crate::probe::without_picture(ids.iter().filter_map(|i| self.probed.get(i)));
            let add =
                |app: &mut SpliceApp| app.edit(|p, c, _| splice_model::edit::project_ops::add_media(p, new_items, c));
            let added = if i > 0 {
                add(self)
            } else {
                self.agent.coming.items.extend(ids.iter().cloned());
                self.as_assistant(|app| {
                    app.doc.editor.join(true);
                    let added = add(app);
                    app.doc.editor.join(false);
                    added
                })
            };
            match added {
                Ok(_) => {
                    let said = format!("Imported {n} item{}", if n == 1 { "" } else { "s" });
                    match no_picture {
                        Some(why) => self.notify_error(format!("{said}. {why}")),
                        None => self.notify(said),
                    }
                    self.proxies_on_import(&ids);
                    if self.source.media.is_none()
                        && let Some(first) = ids.first()
                    {
                        let _ = self.open_source(first, None);
                    }
                }
                Err(e) => failures.push(e),
            }
        }
        if !failures.is_empty() {
            self.show_error("Some media could not be imported", failures.join("\n"));
        }
    }

    /// What comes before each frame, also before one that is not drawn.
    pub fn logic(&mut self, ctx: &egui::Context) {
        // (Of a hidden window the pointer is as it was when it was last shown.)
        let hands_off = ctx.input(|i| i.viewport().visible() != Some(false) && hands_on(i));
        self.unseen_frame(ctx, hands_off);
    }

    /// One frame of the interface.
    pub fn frame(&mut self, ui: &mut Ui) {
        let started = Instant::now();
        let ctx = ui.ctx().clone();
        if let Some(last) = self.frame_stats.last.replace(started) {
            FrameStats::keep(&mut self.frame_stats.intervals_ms, last.elapsed().as_secs_f64() * 1e3);
        }
        let mut phases = Phases::new();
        self.take_probes(Some(&ctx));
        self.raw_frame(&ctx);
        phases.mark("probes");
        self.take_background();
        self.look_at_raw_again(&ctx);
        self.take_upright(&ctx);
        self.take_writes();
        self.take_export();
        self.take_interchange();
        let hands_off = ctx.input(hands_on);
        self.together_frame(Some(&ctx), hands_off);
        self.take_assistant(Some(&ctx), hands_off);
        self.take_outside(hands_off);
        phases.mark("background results");
        self.strips.hold(self.transport.rate != 0.0 || self.source.rate != 0.0 || self.export.is_some());
        self.strips.take(&ctx);
        phases.mark("thumbnails and waveforms");
        self.take_clipboard_answers();
        self.handle_keys(&ctx);
        self.run_pending();
        self.take_tracking(&ctx);
        self.take_camera(&ctx);
        self.take_pin(&ctx);
        self.take_map(&ctx);
        self.take_subject(&ctx);
        self.denoise_housekeeping(&ctx);
        self.balance_housekeeping(&ctx);
        self.hold_effects();
        self.hold_secondary();
        self.frame_sync();
        phases.mark("input and commands");
        self.tick_transport();
        self.scrub_sound();
        let metering = self.levels.update(self.program.audio.meters());
        self.sound_fx.loudness = self.program.audio.loudness();
        if self.program.audio.measuring() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        phases.mark("transport and sound");

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        self.visible_before = std::mem::take(&mut self.visible);
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let mut dock = std::mem::replace(&mut self.dock, DockState::new(vec![]));
            DockArea::new(&mut dock)
                .style(Style::from_egui(ui.style().as_ref()))
                .show_close_buttons(false)
                .show_leaf_close_all_buttons(false)
                .show_leaf_collapse_buttons(false)
                .show_inside(ui, &mut Tabs { app: self });
            self.dock = dock;
            self.after_panels();
        });
        self.proxies_frame(&ctx);
        self.drops_frame(&ctx);
        self.sound_jobs_frame(&ctx);
        self.speech_frame(&ctx);
        self.models_frame(&ctx);
        self.together_window(&ctx);
        self.separate_frame(&ctx);
        self.multicam_frame(&ctx);
        self.voice_frame(&ctx);
        phases.mark("panels");
        self.show_dialog(&ctx);
        self.leave_fields(&ctx);
        self.run_pending();
        self.hold_effects();
        self.release_effects(&ctx);
        self.hold_secondary();
        self.announce_copy(&ctx);
        phases.mark("dialogs");

        // Monitors: decode and draw after the panels have sized them.
        let mut busy = self.transport.rate != 0.0 || metering;
        busy |= self.queue.unfinished() > 0 || self.queue.kept.reading() || self.interchange.is_some();
        self.program.renderer.set_waker(&ctx);
        busy |= self.update_program();
        self.show_full_screen(&ctx);
        if splice_engine::title::waiting(self.program.renderer.notices()) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        phases.mark("program monitor");
        self.source.set_proxies(self.proxies.view(), self.prefs.use_proxies);
        busy |= self.source.update(self.gpu.as_ref());
        for after in [self.program.renderer.tries_again(), self.source.tries_again()].into_iter().flatten() {
            ctx.request_repaint_after(after.max(Duration::from_millis(100)));
        }
        phases.mark("source monitor");
        busy |= self.prober.pending() > 0 || self.background.pending > 0 || self.writer.pending > 0;
        if busy {
            ctx.request_repaint();
        }
        if ctx.input(|i| i.pointer.any_released()) {
            self.save_layout();
        }
        let heard = std::mem::take(&mut self.close_heard);
        self.keep_work(&ctx, !heard);
        let title = format!("{} — Splice", self.doc.title());
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        self.note_typing(&ctx);
        phases.mark("end of frame");
        let total = started.elapsed().as_secs_f64() * 1e3;
        FrameStats::keep(&mut self.frame_stats.ui_ms, total);
        if total > self.frame_stats.slowest.0 {
            self.frame_stats.slowest = (total, phases.out.clone());
        }
        self.frame_stats.phases = phases.out;
    }

    /// What unsaved work needs of every frame, also of one that is not drawn: autosaves, and the
    /// question before the editor closes (`asks`: unless this frame has heard it already).
    pub(crate) fn keep_work(&mut self, ctx: &egui::Context, asks: bool) {
        let every = Duration::from_secs(u64::from(self.prefs.autosave_seconds));
        if self.doc.autosave_due(every) {
            self.start_autosave();
        }
        self.keep_unmergeable_work();
        if self.prefs.autosave_seconds != 0 && self.doc.dirty() {
            ctx.request_repaint_after(every);
        }
        self.session_end(ctx);
        if asks {
            self.handle_close(ctx);
        }
        self.close_if_done(ctx);
    }

    /// The Windows session ending, or an installer closing the editor (`session_end`): kept up
    /// to date with the unsaved state and its recovery write every frame; the save prompt when
    /// asked while there is unsaved work; a quit without asking when the session ends (the work
    /// already in its recovery file); the reason not to end withdrawn once the work is saved or
    /// discarded, or the prompt dismissed.
    pub fn session_end(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::Ordering;
        let end = crate::session_end::SessionEnd::get();
        end.set_repaint(ctx);
        let dirty = self.doc.dirty();
        end.dirty.store(dirty, Ordering::Release);
        let project = self.doc.project().clone();
        if !dirty {
            if self.session_recovery_for.take().is_some() {
                end.set_recovery(Vec::new());
            }
            end.release();
        } else if !self.session_recovery_for.as_ref().is_some_and(|p| splice_model::ValidProject::ptr_eq(p, &project)) {
            end.set_recovery(self.doc.recovery_job());
            self.session_recovery_for = Some(project);
        }
        if end.committed.swap(false, Ordering::AcqRel) {
            // A committed end: no prompt and no failure waiting to be shown (any open dialog
            // closes); the unsaved work stays in its recovery file.
            self.dialog = None;
            self.errors.clear();
            self.session_prompt = false;
            self.close_now = true;
            return;
        }
        if end.prompt.swap(false, Ordering::AcqRel) {
            self.session_prompt = true;
            if !matches!(self.dialog, Some(Dialog::Unsaved(crate::dialogs::Then::Quit))) {
                self.request_quit();
            }
        }
        if self.session_prompt && self.dialog.is_none() && !self.voice.recording() {
            // The prompt was dismissed (or saved and quitting): the veto is over.
            self.session_prompt = false;
            end.release();
        }
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            self.raw_settle();
            if ctx.egui_wants_keyboard_input() || self.marker_typed().is_some() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.typing.after.push(Command::Quit);
                ctx.request_repaint();
            } else if self.doc.dirty() || self.voice.recording() || self.shares() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.request_quit();
            } else if self.queue_holds_quit() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            } else {
                self.on_exit();
            }
        }
    }

    fn close_if_done(&mut self, ctx: &egui::Context) {
        if self.close_now {
            self.close_now = false;
            self.allow_close = true;
            self.on_exit();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Clean exit: preferences, layout, keymap; the autosave goes when nothing is unsaved.
    pub fn on_exit(&mut self) {
        if let Some(s) = self.system.take() {
            s.close();
        }
        self.together_exit();
        self.shut_outside();
        self.end_speech();
        // An export still running is stopped: its temporary file is removed and the destination
        // is left as it was.
        if let Some(job) = self.export.take() {
            job.cancel();
            match job.wait(Duration::from_secs(60)) {
                None => log::warn!("the export did not stop within a minute"),
                // (It was done just then.)
                Some(Ok(_)) => self.queue.jobs.retain(|j| j.state != crate::queue::State::Running),
                Some(Err(_)) => {}
            }
        }
        self.close_queue();
        // (Closed by something that asks nothing: the work is offered at the next start.)
        if self.doc.dirty() && !self.discard_on_exit {
            self.start_autosave();
        }
        // (What a tool began is waited for as the user's own is: nobody else takes it now.)
        self.interchange.iter_mut().for_each(|j| j.for_tool = false);
        // Saves still being written finish first.
        self.wait_background(Duration::from_secs(20));
        self.save_prefs();
        self.save_layout();
        if !self.doc.dirty() || self.discard_on_exit {
            self.doc.discard_autosave();
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if !self.hold_keys(ctx) {
            return;
        }
        // (Escape that gives up a drag is not for deselecting as well.)
        let gave_up = self.cancel_timeline_drag(ctx);
        // (Nor is Escape that closes a list, or a window.)
        let gave_up = gave_up || egui::Popup::is_any_open(ctx) || self.escape_closes(ctx);
        let mut full = self.full_screen.take_keys();
        let dialog = self.dialog.is_some();
        if dialog {
            // (Keys pressed in the other window meanwhile are dropped, not kept for afterwards.)
            full.clear();
        }
        let typing = ctx.egui_wants_keyboard_input();
        // (And a control let go with it: that takes back the drag, not the selection as well.)
        let left =
            (self.typing.keyboard && !typing) || (self.timeline.drag.is_none() && ctx.drag_stopped_id().is_some());
        if !full.is_empty() {
            // What they are meant for is the picture they were pressed over.
            self.focus = Focus::Program;
        }
        // (With what a paste event says of the clipboard, which is then read already, as it is
        // for the other keys that paste clips.)
        let presses: Vec<(_, Option<Option<u64>>)> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Key { key, physical_key, pressed: true, repeat, modifiers } => {
                        Some(((*key, *physical_key, *modifiers, *repeat), None))
                    }
                    egui::Event::Paste(text) => crate::clipboard::as_key(e, i.modifiers)
                        .map(|(k, p, m)| ((k, p, m, false), Some(crate::clipboard::clips_id(text)))),
                    e => crate::clipboard::as_key(e, i.modifiers).map(|(k, p, m)| ((k, p, m, false), None)),
                })
                .collect()
        });
        // Escape in a field only leaves it: what was typed is still to be taken from it.
        let presses =
            presses.into_iter().filter(|p| !((left || gave_up) && p.0.0 == egui::Key::Escape)).map(|p| (p, typing));
        let full = full.into_iter().map(|(k, p, m)| (((k, p, m, false), None), false));
        for (((key, physical, mods, repeat), read), typing) in presses.chain(full) {
            // Keys of a mode (multicam angles, trim mode) come first.
            if !typing
                && !dialog
                && let Some(c) = self.mode_key(key, mods)
            {
                // (A held key goes on trimming by frames; the rest of a mode's keys act once.)
                if !repeat || matches!(c, Command::TrimBy(_)) {
                    self.pending.push(c);
                }
                continue;
            }
            let Some(action) = self.keymap.lookup(key, physical, mods) else { continue };
            if !self.dialog_allows(action) {
                continue;
            }
            // A key held down acts once, except where doing it again is the point.
            if repeat && !action.repeats() {
                continue;
            }
            // While a text field has the keyboard only the project commands with Ctrl work.
            let anywhere = matches!(
                action,
                Action::SaveProject | Action::SaveProjectAs | Action::OpenProject | Action::NewProject
            );
            // (An entry of a menu or a button has no undo of its own.)
            let undo = matches!(action, Action::Undo | Action::Redo) && !ctx.text_edit_focused();
            if typing && !anywhere && !undo {
                continue;
            }
            let others = if action.pastes_clips() {
                read.or_else(|| Some(crate::clipboard::clips_id(&self.system.as_ref()?.read()?)))
            } else {
                None
            };
            let command = match others {
                Some(others) => Command::Paste(action, others),
                None => Command::Action(action),
            };
            if anywhere && (typing || self.markers.editing.is_some()) {
                self.typing.after.push(command);
            } else {
                self.pending.push(command);
            }
        }
    }

    /// A key a mode takes before the keymap.
    fn mode_key(&mut self, key: egui::Key, mods: egui::Modifiers) -> Option<Command> {
        self.trim_key(key, mods).or_else(|| self.multicam_key(key, mods)).or_else(|| self.text_key(key, mods))
    }

    fn menu_bar(&mut self, ui: &mut Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                self.menu_item(ui, "New project…", Action::NewProject);
                self.menu_item(ui, "Open project…", Action::OpenProject);
                ui.menu_button("Open recent", |ui| {
                    if self.prefs.recent.is_empty() {
                        ui.label("No recent projects");
                    }
                    for p in self.prefs.recent.clone() {
                        if ui.button(p.display().to_string()).clicked() {
                            self.request_open(Some(p));
                            ui.close();
                        }
                    }
                });
                ui.separator();
                self.menu_item(ui, "Save", Action::SaveProject);
                self.menu_item(ui, "Save as…", Action::SaveProjectAs);
                if ui.button("Recover unsaved work…").clicked() {
                    self.offer_recoveries();
                    ui.close();
                }
                ui.separator();
                self.menu_item(ui, "Sequence settings…", Action::SequenceSettings);
                ui.separator();
                self.menu_item(ui, "Import media…", Action::Import);
                if ui.button("Import folder…").clicked() {
                    self.open_folder_dialog(crate::dialogs::Purpose::ImportFolder);
                    ui.close();
                }
                if ui.button("Relink offline media from a folder…").clicked() {
                    self.open_folder_dialog(crate::dialogs::Purpose::RelinkFolder);
                    ui.close();
                }
                ui.separator();
                if ui.button("Open Premiere project…").clicked() {
                    self.request_foreign_open(crate::dialogs::Purpose::OpenPremiere);
                    ui.close();
                }
                if ui.button("Open Resolve project or library…").clicked() {
                    self.request_foreign_open(crate::dialogs::Purpose::OpenResolve);
                    ui.close();
                }
                let premiere = self.doc.premiere_original().is_some();
                if ui.add_enabled(premiere, egui::Button::new("Save back to Premiere")).clicked() {
                    self.pending.push(Command::SavePremiere);
                    ui.close();
                }
                ui.separator();
                if ui.button("Export…").clicked() {
                    self.open_export_dialog();
                    ui.close();
                }
                if ui.add_enabled(self.interchange.is_none(), egui::Button::new("AAF turnover for sound…")).clicked()
                {
                    self.open_aaf_dialog();
                    ui.close();
                }
                ui.separator();
                if ui.add_enabled(self.interchange.is_none(), egui::Button::new("Import timeline…")).clicked() {
                    self.open_file_dialog(crate::dialogs::Purpose::ImportTimeline);
                    ui.close();
                }
                if ui.add_enabled(self.interchange.is_none(), egui::Button::new("Export timeline…")).clicked() {
                    self.open_timeline_export();
                    ui.close();
                }
                if ui.add_enabled(self.interchange.is_none(), egui::Button::new("Save to Resolve library…")).clicked()
                {
                    self.open_resolve_save();
                    ui.close();
                }
                ui.separator();
                if ui.button("RAW decoders…").clicked() {
                    self.open_raw_decoders(ui.ctx());
                    ui.close();
                }
                if ui.button("Preferences…").clicked() {
                    if self.audio_devices.is_none() {
                        self.audio_devices = Some(crate::sound::devices());
                    }
                    self.dialog = Some(Dialog::Preferences(Box::new(self.prefs.clone())));
                    ui.close();
                }
                if ui.button("Keyboard shortcuts…").clicked() {
                    self.dialog = Some(Dialog::Keymap(self.keymap_text.clone(), None));
                    ui.close();
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    self.request_quit();
                    ui.close();
                }
            });
            ui.menu_button("Edit", |ui| {
                self.menu_item(ui, "Undo", Action::Undo);
                self.menu_item(ui, "Redo", Action::Redo);
                ui.separator();
                self.menu_item(ui, "Cut", Action::Cut);
                self.menu_item(ui, "Copy", Action::Copy);
                self.menu_item(ui, "Paste", Action::Paste);
                self.menu_item(ui, "Paste insert", Action::PasteInsert);
                self.menu_item(ui, "Paste attributes…", Action::PasteAttributes);
                self.menu_item(ui, "Duplicate", Action::Duplicate);
                ui.separator();
                self.menu_item(ui, "Delete", Action::Delete);
                self.menu_item(ui, "Ripple delete", Action::RippleDelete);
                self.menu_item(ui, "Select all", Action::SelectAll);
                self.menu_item(ui, "Deselect", Action::Deselect);
                ui.separator();
                self.menu_item(ui, "Link / unlink", Action::ToggleLink);
                self.menu_item(ui, "Enable / disable", Action::ToggleEnabled);
                self.menu_item(ui, "Add edit", Action::AddEdit);
                self.menu_item(ui, "Add edit on all tracks", Action::AddEditAll);
                self.menu_item(ui, "Lift", Action::Lift);
                self.menu_item(ui, "Extract", Action::Extract);
                self.menu_item(ui, "Add default transition", Action::DefaultTransition);
                self.menu_item(ui, "Transitions…", Action::Transitions);
                self.menu_item(ui, "Add default sound transition", Action::DefaultAudioTransition);
                ui.separator();
                self.menu_item(ui, "Nest…", Action::Nest);
                self.menu_item(ui, "Make subclip…", Action::MakeSubclip);
                ui.separator();
                self.menu_item(ui, "New title", Action::NewTitle);
                self.menu_item(ui, "New adjustment clip", Action::NewAdjustmentClip);
            });
            ui.menu_button("Sequence", |ui| {
                self.menu_item(ui, "Insert", Action::Insert);
                self.menu_item(ui, "Overwrite", Action::Overwrite);
                self.menu_item(ui, "Append", Action::Append);
                self.menu_item(ui, "Replace selected clip", Action::ReplaceClip);
                self.menu_item(ui, "Freeze frame from playhead", Action::FreezeFrame);
                self.menu_item(ui, "Insert 2 s freeze frame", Action::InsertFreezeFrame);
                ui.separator();
                self.menu_item(ui, "Mark In", Action::MarkIn);
                self.menu_item(ui, "Mark Out", Action::MarkOut);
                self.menu_item(ui, "Mark clip", Action::MarkClip);
                self.menu_item(ui, "Clear In and Out", Action::ClearMarks);
                self.menu_item(ui, "Add marker", Action::AddMarker);
                self.menu_item(ui, "Match frame", Action::MatchFrame);
                ui.separator();
                for (label, cmd) in [
                    ("Add video track", Command::AddTrack(splice_model::schema::TrackKind::Video)),
                    ("Remove top video track", Command::RemoveTrack(splice_model::schema::TrackKind::Video)),
                    ("Add audio track", Command::AddTrack(splice_model::schema::TrackKind::Audio)),
                    ("Remove bottom audio track", Command::RemoveTrack(splice_model::schema::TrackKind::Audio)),
                ] {
                    if ui.button(label).clicked() {
                        self.pending.push(cmd);
                        ui.close();
                    }
                }
                ui.separator();
                self.sound_menu(ui);
                self.speech_menu(ui);
                ui.separator();
                let mut snap = self.prefs.snapping;
                if ui.checkbox(&mut snap, "Snapping").changed() {
                    self.prefs.snapping = snap;
                }
                let mut ripple = self.prefs.ripple;
                if ui.checkbox(&mut ripple, "Ripple").changed() {
                    self.prefs.ripple = ripple;
                }
                let mut linked = self.prefs.linked_selection;
                if ui.checkbox(&mut linked, "Linked selection").changed() {
                    self.prefs.linked_selection = linked;
                }
            });
            ui.menu_button("Window", |ui| {
                for tab in Tab::ALL {
                    if ui.button(format!("Show {}", tab.title())).clicked() {
                        if let Some(found) = self.dock.find_tab(&tab) {
                            let _ = self.dock.set_active_tab(found);
                        }
                        ui.close();
                    }
                }
                ui.separator();
                self.workspace_menu(ui);
                if ui.button("Proxies…").clicked() {
                    self.open_proxies();
                    ui.close();
                }
                if ui.button("Models…").clicked() {
                    self.pending.push(Command::Models(crate::models_ui::Do::Show));
                    ui.close();
                }
                if ui.button("Work together…").clicked() {
                    self.pending.push(Command::Together(crate::together::Do::Show));
                    ui.close();
                }
                self.menu_item(ui, "Zoom in", Action::ZoomIn);
                self.menu_item(ui, "Zoom out", Action::ZoomOut);
                self.menu_item(ui, "Zoom to fit", Action::ZoomFit);
                ui.separator();
                self.full_screen_menu(ui);
                ui.checkbox(&mut self.safe_areas, crate::title_ui::SAFE_AREAS);
            });
            ui.menu_button("Help", |ui| {
                if ui.button("Report a bug…").clicked() {
                    self.report_bug(ui.ctx());
                    ui.close();
                }
                if ui.button("Keyboard shortcuts…").clicked() {
                    self.dialog = Some(Dialog::Keymap(self.keymap_text.clone(), None));
                    ui.close();
                }
                if ui.button("About Splice").clicked() {
                    self.dialog = Some(Dialog::About);
                    ui.close();
                }
                if ui.button("Licences…").clicked() {
                    let dir = crate::about::licenses_dir();
                    self.dialog = Some(Dialog::Licences(Box::new(crate::about::LicenceViewer::open(dir))));
                    ui.close();
                }
            });
            self.together_chips(ui);
        });
    }

    pub(crate) fn menu_item(&mut self, ui: &mut Ui, label: &str, action: Action) {
        let keys = self.keymap.keys_of(action);
        let b = egui::Button::new(label).shortcut_text(keys);
        if ui.add(b).clicked() {
            self.pending.push(Command::Action(action));
            ui.close();
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            // The project's figures on the right; the message fills what is left, cut short
            // (the whole text on hover) rather than running under them.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let p = self.doc.project();
                ui.label(
                    egui::RichText::new(format!(
                        "{}×{} · {:.3} fps · {} clips · undo {}",
                        p.width,
                        p.height,
                        p.frame_rate.as_f64(),
                        p.clips.len(),
                        self.doc.editor.undo_depth()
                    ))
                    .color(crate::theme::MUTED)
                    .small(),
                );
                if let Some(job) = &self.export {
                    let (done, total) = job.progress();
                    let waiting = self.queue.waiting();
                    let more = if waiting > 0 { format!(", {waiting} waiting") } else { String::new() };
                    ui.label(format!("Exporting {}%{more}", done * 100 / total.max(1)));
                }
                self.proxies_status(ui);
                if let Some(p) = self.speech.progress() {
                    ui.label(format!("{} {:.0}%", p.what, p.done * 100.0));
                }
                if let Some((what, done)) = self.models.progress() {
                    ui.label(format!("{what} {:.0}%", done * 100.0));
                }
                if let Some((what, done)) = self.separate.progress() {
                    ui.label(format!("{what} {:.0}%", done * 100.0));
                }
                if self.prober.pending() > 0 {
                    ui.spinner();
                    ui.label(format!("probing {}", self.prober.pending()));
                }
                if let Some(s) = &self.status {
                    let color = if s.error { crate::theme::WARN } else { crate::theme::MUTED };
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(&s.text).color(color)).truncate())
                            .on_hover_text(&s.text);
                    });
                }
            });
        });
    }

    /// Asks before replacing unsaved work, then opens `path` (or the open dialog).
    pub fn request_open(&mut self, path: Option<PathBuf>) {
        let then = match path {
            Some(p) => crate::dialogs::Then::Open(p),
            None => crate::dialogs::Then::OpenDialog,
        };
        self.leave_for(then);
    }
}

/// Whether the user is in the middle of something with the pointer: nobody else changes anything then.
/// (A button that was let go now is so too: what it drops is still to be done.)
fn hands_on(i: &egui::InputState) -> bool {
    i.pointer.any_down() || i.pointer.any_released()
}

/// A media item for a probed file.
pub fn media_item(id: &MediaId, info: &ProbeInfo, bin: Option<String>) -> Media {
    let src = info.path.to_string_lossy().into_owned();
    let value = serde_json::json!({
        "id": id.as_str(),
        "name": info.name,
        "src": src,
        "path": src,
        "type": if info.video { "video" } else { "audio" },
        "duration": time_text(info.duration),
    });
    let mut m: Media = serde_json::from_value(value).expect("a well-formed media item");
    if info.still {
        m.still = Some(true);
    }
    if info.audio_channels > 0 {
        m.audio_channels = Some(info.audio_channels);
    }
    m.fps = info.fps();
    m.bin = bin;
    m.input_color = crate::input_colour::detected(info);
    if let Some((format, defaults)) = &info.raw {
        // A camera original: the engine develops it (`splice-raw`), with these as the clip's
        // RAW settings until changed.
        m.raw = Some(true);
        m.extra.insert("rawFormat".into(), format.clone().into());
        let mut defaults = defaults.clone();
        if defaults.is_null() {
            defaults = serde_json::json!({});
        }
        if let Some(d) = defaults.as_object_mut() {
            // A camera's own log comes out in the sequence's colours.
            d.insert(splice_model::camera_raw::TRANSFORM.into(), true.into());
        }
        m.extra.insert("rawDefaults".into(), defaults);
        if info.width > 0 && info.height > 0 {
            m.extra.insert("width".into(), info.width.into());
            m.extra.insert("height".into(), info.height.into());
        }
    }
    m
}

fn time_text(t: Time) -> String {
    let (n, d) = t.as_ratio();
    if d == 1 { n.to_string() } else { format!("{n}/{d}") }
}

struct Tabs<'a> {
    app: &'a mut SpliceApp,
}

impl TabViewer for Tabs<'_> {
    type Tab = Tab;

    fn id(&mut self, tab: &mut Tab) -> Id {
        Id::unique(("splice-tab", *tab))
    }

    fn title(&mut self, tab: &mut Tab) -> WidgetText {
        tab.title().into()
    }

    fn scroll_bars(&self, tab: &Tab) -> [bool; 2] {
        match tab {
            Tab::Inspector | Tab::Markers | Tab::Captions | Tab::SoundFx | Tab::Queue => [false, true],
            // The effect controls scroll themselves.
            Tab::Effects => [false, false],
            Tab::Assistant | Tab::Text => [false, false],
            Tab::Mixer => [true, false],
            _ => [false, false],
        }
    }

    fn ui(&mut self, ui: &mut Ui, tab: &mut Tab) {
        self.app.panel_rects.insert(*tab, ui.max_rect());
        self.app.visible.insert(*tab);
        match tab {
            Tab::Bins => self.app.bins_ui(ui),
            Tab::Source => self.app.source_ui(ui),
            Tab::Program => self.app.program_ui(ui),
            Tab::Timeline => self.app.timeline_ui(ui),
            Tab::Inspector => self.app.inspector_ui(ui),
            Tab::Colour => self.app.colour_ui(ui),
            Tab::Scopes => self.app.scopes_ui(ui),
            Tab::Markers => self.app.markers_ui(ui),
            Tab::Captions => self.app.captions_ui(ui),
            Tab::Mixer => self.app.mixer_ui(ui),
            Tab::Multicam => self.app.multicam_ui(ui),
            Tab::Effects => self.app.effects_ui(ui),
            Tab::SoundFx => self.app.sound_fx_ui(ui),
            Tab::Queue => self.app.queue_ui(ui),
            Tab::Assistant => self.app.assistant_ui(ui),
            Tab::Text => self.app.text_ui(ui),
        }
    }
}

#[cfg(test)]
mod frame_stats_tests {
    use super::FrameStats;

    /// The frame-time samples are the latest ones, however long the session runs.
    #[test]
    fn frame_times_keep_only_the_latest_samples() {
        let mut v = Vec::new();
        for i in 0..3 * FrameStats::MOST {
            FrameStats::keep(&mut v, i as f64);
            assert!(v.len() <= FrameStats::MOST);
        }
        assert_eq!(v.last(), Some(&((3 * FrameStats::MOST - 1) as f64)), "the newest is kept");
        assert!(v.len() > FrameStats::MOST / 2, "most of the recent ones are there");
        assert!(v.windows(2).all(|w| w[1] == w[0] + 1.0), "in order, none missing between");
    }
}
