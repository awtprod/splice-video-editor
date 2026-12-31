//! The scripted benchmark. Both spikes replay the same script: the driver turns each step
//! into synthetic input for the frame, in timeline-panel coordinates, and the spike feeds
//! it through its toolkit's own input path (egui's raw input, GPUI's window dispatch).
//!
//! Timing, as measured identically in both spikes:
//! - **frame time**: the interval between the starts of consecutive frames while the step
//!   keeps the window redrawing. It includes everything the toolkit does per frame (input,
//!   layout, paint, GPU submit, present), and is capped by vsync if the toolkit forces it.
//! - **input-to-present**: from handing an event to the toolkit to the start of the next
//!   frame after the one that applied it, i.e. that frame's work and present included.
//!   It is not photon latency: the compositor and display are not in it.
//! - **CPU**: process CPU time over wall time, all threads. With a software GPU the
//!   rasteriser runs on the CPU, so this is then CPU plus GPU work.

use crate::editor::{Button, Editor, HEADER_W, Mods, RULER_H, TRACK_H};
use crate::keymap::{KeyInput, KeyMods};
use crate::metrics::{Stats, memory_mb, process_cpu_seconds};
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Script {
    pub clips: usize,
    #[serde(default = "default_seed")]
    pub seed: u64,
    pub steps: Vec<Step>,
}

fn default_seed() -> u64 {
    42
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Step {
    /// Redraw continuously and discard the timings (shader compilation, glyph caches).
    Warmup { frames: usize },
    /// Ctrl+wheel in and out around a moving cursor.
    ZoomSweep { frames: usize },
    /// Large wheel deltas, alternating direction.
    FastScroll { frames: usize },
    /// Press on a clip, drag it across the timeline, release.
    DragClip { frames: usize },
    /// Rubber-band select until about `target` clips are selected.
    RubberBand { frames: usize, target: usize },
    /// Focus the note field, start playback, type text including J/K/L and spaces.
    TypeWhilePlaying { frames: usize, text: String },
    /// Nothing changes: the window must not redraw. Measures idle CPU.
    Idle { seconds: f64 },
    /// The viewer plays at 59.94 fps, nothing else changes.
    Playback { seconds: f64 },
}

impl Step {
    pub fn name(&self) -> &'static str {
        match self {
            Step::Warmup { .. } => "warmup",
            Step::ZoomSweep { .. } => "zoom_sweep",
            Step::FastScroll { .. } => "fast_scroll",
            Step::DragClip { .. } => "drag_clip",
            Step::RubberBand { .. } => "rubber_band",
            Step::TypeWhilePlaying { .. } => "type_while_playing",
            Step::Idle { .. } => "idle",
            Step::Playback { .. } => "playback",
        }
    }
}

/// One synthetic input, in timeline-panel logical pixels.
#[derive(Clone, Debug)]
pub enum Synth {
    Move {
        x: f32,
        y: f32,
    },
    Down {
        x: f32,
        y: f32,
        button: Button,
        mods: Mods,
    },
    Up {
        x: f32,
        y: f32,
    },
    Wheel {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        mods: Mods,
    },
    /// Give the note field keyboard focus (as a click on it would).
    FocusNote,
    /// Return focus to the timeline.
    FocusTimeline,
    /// A key press the toolkit should route like a real one (to the focused field or the keymap).
    Key(KeyInput),
    /// Committed text for the focused field.
    Text(String),
    SetPlaying(bool),
    /// Fixture: put the timeline view in a known state at the start of a step, so every
    /// step starts from the same place in both spikes.
    SetView {
        px_per_frame: f64,
        left: f64,
        top: f32,
    },
}

/// What the spike should do about redrawing after this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Redraw {
    /// Draw the next frame as soon as possible.
    Continuous,
    /// Draw only when something changes, but wake up after this many seconds.
    WakeAfter(f64),
    /// Playback cadence: next frame at this time from now.
    Playback(f64),
    Done,
}

#[derive(Default, Serialize)]
pub struct StepResult {
    pub op: String,
    pub frames: usize,
    pub seconds: f64,
    pub frame_ms: Stats,
    /// CPU time the toolkit reports for producing each frame (egui: `Frame::info().cpu_usage`;
    /// GPUI: its `ZED_MEASUREMENTS` "frame duration", merged in afterwards by bench/merge.py).
    pub work_ms: Stats,
    pub latency_ms: Stats,
    pub cpu_percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortcuts_fired_while_typing: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_received: Option<String>,
}

pub struct Driver {
    pub script: Script,
    started: Instant,
    step: usize,
    frame_in_step: usize,
    step_t0: f64,
    step_cpu0: f64,
    last_frame_t: Option<f64>,
    frame_ms: Vec<f64>,
    injected_at: Vec<f64>,
    latency_ms: Vec<f64>,
    pub results: Vec<StepResult>,
    pub first_frame_s: Option<f64>,
    drag_clip: Option<(f32, f32)>,
    speed_before_typing: f64,
    pub note_text: String,
    idle_sampler: Option<std::thread::JoinHandle<f64>>,
    work_ms: Vec<f64>,
}

/// Idle CPU is sampled by a thread over [0.5 s, seconds] of the step, so neither the frame
/// that started the step nor the one that ends it is counted.
const IDLE_SETTLE_S: f64 = 0.5;

impl Driver {
    pub fn new(script: Script, started: Instant) -> Self {
        Driver {
            script,
            started,
            step: 0,
            frame_in_step: 0,
            step_t0: 0.0,
            step_cpu0: 0.0,
            last_frame_t: None,
            frame_ms: Vec::new(),
            injected_at: Vec::new(),
            latency_ms: Vec::new(),
            results: Vec::new(),
            first_frame_s: None,
            drag_clip: None,
            speed_before_typing: 0.0,
            note_text: String::new(),
            idle_sampler: None,
            work_ms: Vec::new(),
        }
    }

    pub fn load(path: &str, started: Instant) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        let script: Script = serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
        Ok(Driver::new(script, started))
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn done(&self) -> bool {
        self.step >= self.script.steps.len()
    }

    /// Call at the start of every frame, before the toolkit processes input.
    /// Returns the inputs to inject this frame.
    pub fn begin_frame(&mut self, ed: &Editor) -> Vec<Synth> {
        let now = self.now();
        if self.first_frame_s.is_none() {
            self.first_frame_s = Some(now);
        }
        // Inputs injected in an earlier frame have now been processed and presented.
        for t in self.injected_at.drain(..) {
            self.latency_ms.push((now - t) * 1000.0);
        }
        if let Some(t) = self.last_frame_t {
            self.frame_ms.push((now - t) * 1000.0);
        }
        self.last_frame_t = Some(now);
        if self.done() {
            return Vec::new();
        }
        if self.frame_in_step == 0 {
            self.step_t0 = now;
            self.step_cpu0 = process_cpu_seconds();
            self.frame_ms.clear();
            self.latency_ms.clear();
            self.work_ms.clear();
            // Markers for toolkits whose per-frame timings arrive on stderr (GPUI).
            eprintln!(
                "SPLICE-BENCH step-start {}",
                self.script.steps[self.step].name()
            );
        }
        let step = self.script.steps[self.step].clone();
        let i = self.frame_in_step;
        self.frame_in_step += 1;
        let (w, h) = (ed.width, ed.height);
        let cx = HEADER_W + (w - HEADER_W) * 0.5;
        let mut out = Vec::new();
        if i == 0 {
            match &step {
                Step::ZoomSweep { .. } | Step::FastScroll { .. } | Step::DragClip { .. } => out
                    .push(Synth::SetView {
                        px_per_frame: 0.25,
                        left: 0.0,
                        top: 0.0,
                    }),
                Step::RubberBand { .. } => out.push(Synth::SetView {
                    px_per_frame: 0.05,
                    left: 0.0,
                    top: 0.0,
                }),
                _ => {}
            }
        }
        let finished = match &step {
            Step::Warmup { frames } => i + 1 >= *frames,
            Step::ZoomSweep { frames } => {
                let x = HEADER_W + (w - HEADER_W) * (0.2 + 0.6 * ((i as f32) * 0.05).sin().abs());
                let dir = if (i / 40) % 2 == 0 { -1.0 } else { 1.0 };
                out.push(Synth::Wheel {
                    x,
                    y: h * 0.5,
                    dx: 0.0,
                    dy: 60.0 * dir,
                    mods: Mods {
                        ctrl: true,
                        ..Default::default()
                    },
                });
                i + 1 >= *frames
            }
            Step::FastScroll { frames } => {
                let dir = if (i / 60) % 2 == 0 { 1.0 } else { -1.0 };
                out.push(Synth::Wheel {
                    x: cx,
                    y: h * 0.5,
                    dx: 0.0,
                    dy: 400.0 * dir,
                    mods: Mods::default(),
                });
                i + 1 >= *frames
            }
            Step::DragClip { frames } => {
                let last = *frames - 1;
                if i == 0 {
                    // The first clip that starts in the left fifth of the panel on V1.
                    let y = ed.track_y(0) + TRACK_H * 0.5;
                    let mut found = None;
                    ed.for_each_visible(|tr, c| {
                        let (x0, x1) = (ed.x_of(c.start as f64), ed.x_of(c.end() as f64));
                        if tr == 0 && found.is_none() && x0 > HEADER_W && x1 - x0 > 30.0 {
                            found = Some((x0 + 15.0, y));
                        }
                    });
                    let (x, y) = found.unwrap_or((HEADER_W + 20.0, y));
                    self.drag_clip = Some((x, y));
                    out.push(Synth::Move { x, y });
                    out.push(Synth::Down {
                        x,
                        y,
                        button: Button::Primary,
                        mods: Mods::default(),
                    });
                } else if let Some((x0, y)) = self.drag_clip {
                    let t = i as f32 / last as f32;
                    let x = x0 + (w - 40.0 - x0) * t;
                    out.push(Synth::Move { x, y });
                    if i == last {
                        out.push(Synth::Up { x, y });
                    }
                }
                i >= last
            }
            Step::RubberBand { frames, target } => {
                let last = *frames - 1;
                // Grow the band from the headers down all video tracks until `target` clips.
                let y0 = RULER_H + 2.0;
                let y1 = (RULER_H + TRACK_H * 12.0 - 2.0 - ed.top).min(h - 20.0);
                if i == 0 {
                    out.push(Synth::FocusTimeline);
                    out.push(Synth::Move { x: 8.0, y: y0 });
                    out.push(Synth::Down {
                        x: 8.0,
                        y: y0,
                        button: Button::Primary,
                        mods: Mods::default(),
                    });
                } else {
                    let t = i as f32 / last as f32;
                    let x = HEADER_W + (w - HEADER_W - 8.0) * t;
                    out.push(Synth::Move { x, y: y1 });
                    if ed.selected_count >= *target || i == last {
                        out.push(Synth::Up { x, y: y1 });
                        self.frame_in_step = *frames;
                    }
                }
                self.frame_in_step >= *frames
            }
            Step::TypeWhilePlaying { frames, text } => {
                if i == 0 {
                    out.push(Synth::FocusNote);
                    out.push(Synth::SetPlaying(true));
                    self.speed_before_typing = 1.0;
                } else if i % 2 == 0 {
                    let k = (i / 2 - 1) % text.chars().count().max(1);
                    if let Some(ch) = text.chars().nth(k) {
                        let s = ch.to_string();
                        out.push(Synth::Key(KeyInput {
                            mods: KeyMods::default(),
                            logical: Some(s.clone()),
                            physical: Some(if ch == ' ' { "space".into() } else { s.clone() }),
                        }));
                        out.push(Synth::Text(s));
                    }
                }
                if i + 1 >= *frames {
                    out.push(Synth::FocusTimeline);
                }
                i + 1 >= *frames
            }
            Step::Idle { seconds } | Step::Playback { seconds } => {
                if i == 0 && matches!(step, Step::Idle { .. }) {
                    out.push(Synth::SetPlaying(false));
                    out.push(Synth::FocusTimeline);
                    let secs = *seconds;
                    self.idle_sampler = Some(std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs_f64(IDLE_SETTLE_S));
                        let (t0, c0) = (Instant::now(), process_cpu_seconds());
                        std::thread::sleep(std::time::Duration::from_secs_f64(
                            secs - IDLE_SETTLE_S,
                        ));
                        (process_cpu_seconds() - c0) / t0.elapsed().as_secs_f64() * 100.0
                    }));
                }
                if i == 0 && matches!(step, Step::Playback { .. }) {
                    out.push(Synth::SetPlaying(true));
                }
                now - self.step_t0 >= *seconds
                    && (self.idle_sampler.is_none()
                        || self.idle_sampler.as_ref().is_some_and(|h| h.is_finished()))
            }
        };
        if !out.is_empty() {
            self.injected_at.push(now);
        }
        if finished {
            self.finish_step(ed, now);
        }
        out
    }

    fn finish_step(&mut self, ed: &Editor, now: f64) {
        let step = &self.script.steps[self.step];
        let secs = now - self.step_t0;
        let cpu = process_cpu_seconds() - self.step_cpu0;
        let mut r = StepResult {
            op: step.name().into(),
            frames: self.frame_ms.len(),
            seconds: secs,
            frame_ms: Stats::of(&self.frame_ms),
            work_ms: Stats::of(&self.work_ms),
            latency_ms: Stats::of(&self.latency_ms),
            cpu_percent: if secs > 0.0 { cpu / secs * 100.0 } else { 0.0 },
            ..Default::default()
        };
        if let Some(h) = self.idle_sampler.take() {
            r.cpu_percent = h.join().unwrap_or(f64::NAN);
        }
        match step {
            Step::RubberBand { .. } => r.selected = Some(ed.selected_count),
            Step::TypeWhilePlaying { .. } => {
                // Typing J, K, L or space must not have changed the transport.
                r.shortcuts_fired_while_typing =
                    Some(ed.speed != self.speed_before_typing || !ed.playing);
                r.text_received = Some(self.note_text.clone());
            }
            _ => {}
        }
        eprintln!("SPLICE-BENCH step-end {}", step.name());
        if !matches!(step, Step::Warmup { .. }) {
            self.results.push(r);
        }
        self.step += 1;
        self.frame_in_step = 0;
        self.injected_at.clear();
        self.frame_ms.clear();
        self.latency_ms.clear();
        self.last_frame_t = None;
    }

    /// Record the toolkit's own CPU time for the previous frame.
    pub fn record_work(&mut self, ms: f64) {
        if self.frame_in_step > 1 {
            self.work_ms.push(ms);
        }
    }

    /// How the spike should schedule the next frame.
    pub fn redraw(&self) -> Redraw {
        match self.script.steps.get(self.step) {
            None => Redraw::Done,
            Some(Step::Idle { seconds }) => {
                let left = if self.frame_in_step == 0 {
                    0.0
                } else {
                    (self.step_t0 + seconds + 0.02 - self.now()).max(0.0)
                };
                Redraw::WakeAfter(left)
            }
            Some(Step::Playback { .. }) => {
                if self.frame_in_step == 0 {
                    Redraw::Continuous
                } else {
                    let period = crate::model::FPS_DEN as f64 / crate::model::FPS_NUM as f64;
                    let since = self.now() - self.step_t0;
                    let next = (since / period).floor() + 1.0;
                    Redraw::Playback((next * period - since).max(0.0))
                }
            }
            Some(_) => Redraw::Continuous,
        }
    }

    /// Whether the current step needs frame-by-frame redraw (it is timing frames).
    pub fn is_timing_frames(&self) -> bool {
        matches!(self.redraw(), Redraw::Continuous)
    }

    pub fn report(
        &self,
        toolkit: &str,
        extra: serde_json::Value,
        startup_s: Option<f64>,
    ) -> serde_json::Value {
        let (rss, peak) = memory_mb();
        let mut v = serde_json::json!({
            "toolkit": toolkit,
            "clips": self.script.clips,
            "startup_ms": startup_s.or(self.first_frame_s).map(|s| s * 1000.0),
            "rss_mb": rss,
            "peak_rss_mb": peak,
            "os": std::env::consts::OS,
            "steps": self.results,
        });
        if let (Some(obj), Some(extra)) = (v.as_object_mut(), extra.as_object()) {
            for (k, val) in extra {
                obj.insert(k.clone(), val.clone());
            }
        }
        v
    }
}

/// Which display server we are on, for labelling results.
pub fn display_server() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::env::var_os("SPLICE_FORCE_X11").is_none()
    {
        "wayland"
    } else if std::env::var_os("DISPLAY").is_some() {
        "x11"
    } else {
        "unknown"
    }
}

/// `--bench <script> --out <file>` and the other spike flags.
#[derive(Clone, Debug, Default)]
pub struct Args {
    pub bench: Option<String>,
    pub out: Option<String>,
    pub clips: Option<usize>,
    pub size: Option<(f32, f32)>,
    pub screenshot: Option<String>,
    pub state_dir: Option<String>,
    pub viewer_copy: Option<String>,
    /// Open the detached viewer window at start.
    pub detach_viewer: bool,
}

impl Args {
    pub fn parse() -> Args {
        let mut a = Args::default();
        let mut it = std::env::args().skip(1);
        while let Some(k) = it.next() {
            let mut v = || it.next().unwrap_or_default();
            match k.as_str() {
                "--bench" => a.bench = Some(v()),
                "--out" => a.out = Some(v()),
                "--clips" => a.clips = v().parse().ok(),
                "--size" => {
                    let s = v();
                    a.size = s
                        .split_once('x')
                        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                }
                "--screenshot" => a.screenshot = Some(v()),
                "--state-dir" => a.state_dir = Some(v()),
                "--viewer-copy" => a.viewer_copy = Some(v()),
                "--detach-viewer" => a.detach_viewer = true,
                other => eprintln!("ignoring argument {other}"),
            }
        }
        a
    }

    pub fn state_dir(&self) -> std::path::PathBuf {
        self.state_dir
            .clone()
            .map(Into::into)
            .unwrap_or_else(|| std::env::temp_dir().join("splice-ui-spike"))
    }
}
