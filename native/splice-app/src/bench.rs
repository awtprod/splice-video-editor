//! `--bench-timeline N`: frame times of the real window with an N-clip sequence, under a
//! scripted session (idle, zoom out and in around the pointer, scroll, drag a clip and drop it,
//! scrub the ruler, play), driven through egui's raw input like a user. Writes JSON.

use std::path::{Path, PathBuf};
use std::time::Instant;

use egui::{Event, Modifiers, PointerButton, pos2};
use splice_app::app::SpliceApp;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Warmup,
    Idle,
    ZoomOut,
    ZoomIn,
    Scroll,
    Drag,
    Scrub,
    Play,
    Done,
}

const STEPS: [(Step, u32); 8] = [
    (Step::Warmup, 30),
    (Step::Idle, 60),
    (Step::ZoomOut, 90),
    (Step::ZoomIn, 90),
    (Step::Scroll, 120),
    (Step::Drag, 120),
    (Step::Scrub, 120),
    (Step::Play, 120),
];

/// The scripted session.
pub struct Driver {
    step: usize,
    frame_in_step: u32,
    last: Option<Instant>,
    samples: Vec<(Step, f64, f64)>,
    cpu: Option<f64>,
    out: Option<PathBuf>,
    clips: usize,
    started: Instant,
    drag_from: Option<egui::Pos2>,
}

impl Driver {
    /// Loads an N-clip sequence into the app and starts the script.
    pub fn new(app: &mut SpliceApp, clips: usize, out: Option<PathBuf>) -> Driver {
        let p = splice_app::document::bench_project(clips, None);
        app.replace_document(splice_app::document::Document::from_valid(p));
        Driver {
            step: 0,
            frame_in_step: 0,
            last: None,
            samples: Vec::new(),
            cpu: None,
            out,
            clips,
            started: Instant::now(),
            drag_from: None,
        }
    }

    fn current(&self) -> Step {
        STEPS.get(self.step).map_or(Step::Done, |s| s.0)
    }

    /// The previous frame's toolkit CPU time (ms).
    pub fn record_cpu(&mut self, ms: f64) {
        self.cpu = Some(ms);
    }

    /// Whether the script has finished.
    pub fn done(&self) -> bool {
        self.current() == Step::Done
    }

    /// This frame's input.
    pub fn inject(&mut self, app: &mut SpliceApp, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        let now = Instant::now();
        if let Some(last) = self.last {
            let step = self.current();
            if step != Step::Warmup && step != Step::Done {
                self.samples.push((step, now.duration_since(last).as_secs_f64() * 1e3, self.cpu.unwrap_or(f64::NAN)));
            }
        }
        self.last = Some(now);
        let r = app.timeline.rect;
        let mid = pos2(r.min.x + r.width() * 0.6, r.min.y + 60.0);
        let k = self.frame_in_step;
        match self.current() {
            Step::Warmup if k == 0 => {
                app.timeline.zoom_to_fit(app.doc.project().timeline_end());
                app.timeline.pps *= 40.0;
            }
            Step::ZoomOut | Step::ZoomIn => {
                let f = if self.current() == Step::ZoomOut { 0.94 } else { 1.0 / 0.94 };
                let x = r.min.x + 160.0 + (r.width() - 200.0) * ((k as f32 * 0.37).sin() * 0.5 + 0.5);
                raw.events.push(Event::PointerMoved(pos2(x, mid.y)));
                raw.events.push(Event::Zoom(f));
            }
            Step::Scroll => {
                raw.events.push(Event::PointerMoved(mid));
                raw.events.push(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(-40.0, 0.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: Modifiers::NONE,
                });
            }
            Step::Drag => {
                if k == 0 {
                    let p = app.doc.project().clone();
                    let (from, _) = app.timeline.span(r.width());
                    let id = p
                        .clips
                        .iter()
                        .find(|c| c.start > from && !c.track.is_audio() && c.track.index() == 1)
                        .map(|c| c.id.clone());
                    if let Some(at) = id.and_then(|id| app.timeline.clip_center(&p, &id)) {
                        self.drag_from = Some(at);
                        raw.events.push(Event::PointerMoved(at));
                        raw.events.push(Event::PointerButton {
                            pos: at,
                            button: PointerButton::Primary,
                            pressed: true,
                            modifiers: Modifiers::NONE,
                        });
                    }
                } else if let Some(at) = self.drag_from {
                    let p = at + egui::vec2(k as f32 * 1.5, 0.0);
                    raw.events.push(Event::PointerMoved(p));
                    if k + 1 == STEPS[self.step].1 {
                        raw.events.push(Event::PointerButton {
                            pos: p,
                            button: PointerButton::Primary,
                            pressed: false,
                            modifiers: Modifiers::NONE,
                        });
                    }
                }
            }
            Step::Scrub => {
                let p = pos2(r.min.x + 170.0 + (k as f32 * 7.0) % (r.width() - 200.0), r.min.y + 12.0);
                raw.events.push(Event::PointerMoved(p));
                if k == 0 {
                    raw.events.push(Event::PointerButton {
                        pos: p,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    });
                }
                if k + 1 == STEPS[self.step].1 {
                    raw.events.push(Event::PointerButton {
                        pos: p,
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: Modifiers::NONE,
                    });
                }
            }
            Step::Play if k == 0 => app.play_program(1.0),
            _ => {}
        }
        self.frame_in_step += 1;
        if let Some((_, n)) = STEPS.get(self.step)
            && self.frame_in_step >= *n
        {
            if self.current() == Step::Play {
                app.stop_program();
            }
            self.step += 1;
            self.frame_in_step = 0;
        }
    }

    /// Writes the results.
    pub fn finish(&mut self, app: &SpliceApp) {
        let mut steps = serde_json::Map::new();
        for (s, _) in STEPS.iter().skip(1) {
            let mut frame: Vec<f64> = self.samples.iter().filter(|x| x.0 == *s).map(|x| x.1).collect();
            let mut cpu: Vec<f64> =
                self.samples.iter().filter(|x| x.0 == *s).map(|x| x.2).filter(|v| v.is_finite()).collect();
            steps.insert(
                format!("{s:?}"),
                serde_json::json!({"frame_ms": pct(&mut frame), "cpu_ms": pct(&mut cpu), "frames": frame.len()}),
            );
        }
        let gpu = app.gpu.as_ref().map(|g| g.gpu.summary.clone());
        let report = serde_json::json!({
            "clips": self.clips,
            "steps": steps,
            "drawn_last_frame": app.timeline.drawn,
            "edits": app.doc.editor.undo_depth(),
            "gpu": gpu,
            "seconds": self.started.elapsed().as_secs_f64(),
            "display": std::env::var("WAYLAND_DISPLAY").map(|d| format!("wayland {d}")).or_else(|_| std::env::var("DISPLAY").map(|d| format!("x11 {d}"))).unwrap_or_default(),
        });
        let text = serde_json::to_string_pretty(&report).unwrap_or_default();
        if let Some(out) = &self.out
            && let Err(e) = std::fs::write(out, &text)
        {
            eprintln!("bench: {e}");
        }
        println!("{text}");
        self.step = STEPS.len();
    }
}

fn pct(v: &mut [f64]) -> serde_json::Value {
    if v.is_empty() {
        return serde_json::Value::Null;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    serde_json::json!({"p50": at(0.5), "p95": at(0.95), "p99": at(0.99), "max": v[v.len() - 1]})
}

/// Saves an egui screenshot as PNG.
pub fn save_png(path: &Path, img: &egui::ColorImage) -> Result<(), String> {
    let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), img.size[0] as u32, img.size[1] as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
    w.write_image_data(&bytes).map_err(|e| e.to_string())
}
