//! The Splice editor shell in egui: docked bin, viewer, inspector and timeline; a detached
//! viewer window; a remappable keymap; and the scripted benchmark.

pub mod timeline;

use egui::{Color32, Id, Key, RichText, Ui, ViewportBuilder, ViewportId, WidgetText};
use egui_dock::{DockArea, DockState, NodeIndex, Style, TabViewer};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use ui_common::bench::{Args, Driver, Redraw, Synth};
use ui_common::editor::{Button, Editor};
use ui_common::keymap::{Action, Feed, KeyInput, KeyMods, Keymap};
use ui_common::model::{FPS_DEN, FPS_NUM, Timeline, timecode};
use ui_common::{BLEND_MODES, BinItem, Inspector, bin_items};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tab {
    Bin,
    Viewer,
    Inspector,
    Timeline,
    Notes,
    Keymap,
}

pub fn default_layout() -> DockState<Tab> {
    let mut d = DockState::new(vec![Tab::Viewer]);
    let s = d.main_surface_mut();
    let [top, _timeline] = s.split_below(NodeIndex::root(), 0.55, vec![Tab::Timeline]);
    let [viewer, _inspector] =
        s.split_right(top, 0.72, vec![Tab::Inspector, Tab::Notes, Tab::Keymap]);
    s.split_left(viewer, 0.3, vec![Tab::Bin]);
    d
}

/// The GPU side of the viewer: the 4K float pattern on egui's own device, registered with
/// egui's renderer as a native texture. Every window samples it directly: no copy.
pub struct Viewer {
    pub pattern: ui_common::pattern::Pattern,
    pub texture: egui::TextureId,
    pub device: egui_wgpu::wgpu::Device,
    pub queue: egui_wgpu::wgpu::Queue,
    pub adapter: egui_wgpu::wgpu::AdapterInfo,
    pub playing: bool,
    play_origin: (f64, u64),
}

impl Viewer {
    pub fn new(rs: &egui_wgpu::RenderState) -> Viewer {
        let mut pattern = ui_common::pattern::Pattern::new(&rs.device);
        pattern.render(&rs.device, &rs.queue, 0);
        let texture = rs.renderer.write().register_native_texture(
            &rs.device,
            &pattern.view,
            egui_wgpu::wgpu::FilterMode::Linear,
        );
        Viewer {
            pattern,
            texture,
            device: rs.device.clone(),
            queue: rs.queue.clone(),
            adapter: rs.adapter.get_info(),
            playing: false,
            play_origin: (0.0, 0),
        }
    }

    pub fn set_playing(&mut self, on: bool, now: f64) {
        if on != self.playing {
            self.playing = on;
            self.play_origin = (now, self.pattern.frame);
        }
    }

    /// Render the next pattern frame if one is due. Returns seconds until the next one.
    pub fn tick(&mut self, now: f64) -> Option<f64> {
        if !self.playing {
            return None;
        }
        let period = FPS_DEN as f64 / FPS_NUM as f64;
        let n = self.play_origin.1 + ((now - self.play_origin.0) / period) as u64;
        if n != self.pattern.frame {
            self.pattern.render(&self.device, &self.queue, n);
        }
        let next = self.play_origin.0 + ((n - self.play_origin.1) as f64 + 1.0) * period;
        Some((next - now).max(0.0))
    }
}

pub struct SpikeApp {
    pub ed: Editor,
    pub keymap: Keymap,
    pub keymap_text: String,
    pub keymap_error: Option<String>,
    pub dock: DockState<Tab>,
    pub bin: Vec<BinItem>,
    pub bin_filter: String,
    filtered: Vec<usize>,
    filtered_for: Option<String>,
    pub inspector: Inspector,
    pub rename: String,
    pub note: String,
    pub viewer: Option<Viewer>,
    detached_open: Arc<AtomicBool>,
    pub driver: Option<Driver>,
    pub args: Args,
    pub started: Instant,
    pub last_action: Option<Action>,
    pub timeline_rect: egui::Rect,
    viewer_frames: u64,
    pub state_dir: PathBuf,
    focus_note_next: u8,
    saved_layout: Option<String>,
}

const NOTE_ID: &str = "note-field";

impl SpikeApp {
    pub fn new(
        args: Args,
        started: Instant,
        render_state: Option<&egui_wgpu::RenderState>,
    ) -> SpikeApp {
        let mut driver = args
            .bench
            .as_deref()
            .map(|p| Driver::load(p, started).unwrap_or_else(|e| panic!("{e}")));
        let clips = args
            .clips
            .or(driver.as_ref().map(|d| d.script.clips))
            .unwrap_or(10_000);
        if let Some(d) = driver.as_mut() {
            d.script.clips = clips;
        }
        let seed = driver.as_ref().map_or(42, |d| d.script.seed);
        let state_dir = args.state_dir();
        let _ = std::fs::create_dir_all(&state_dir);
        // Restore the layout and keymap unless benchmarking (a benchmark always uses the default).
        let restore = driver.is_none();
        let dock = restore
            .then(|| std::fs::read_to_string(state_dir.join("egui-layout.ron")).ok())
            .flatten()
            .and_then(|t| ron::from_str(&t).ok())
            .unwrap_or_else(default_layout);
        let keymap_text = restore
            .then(|| std::fs::read_to_string(state_dir.join("keymap.txt")).ok())
            .flatten()
            .unwrap_or_else(|| ui_common::keymap::DEFAULT_KEYMAP.to_string());
        let keymap = Keymap::parse(&keymap_text).unwrap_or_default();
        let mut ed = Editor::new(Timeline::generate(clips, seed));
        ed.px_per_frame = 0.25;
        SpikeApp {
            ed,
            keymap,
            keymap_text,
            keymap_error: None,
            dock,
            bin: bin_items(5000, seed),
            bin_filter: String::new(),
            filtered: Vec::new(),
            filtered_for: None,
            inspector: Inspector::default(),
            rename: String::new(),
            note: String::new(),
            viewer: render_state.map(Viewer::new),
            detached_open: Arc::new(AtomicBool::new(args.detach_viewer)),
            driver,
            args,
            started,
            last_action: None,
            timeline_rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 300.0)),
            viewer_frames: 0,
            state_dir,
            focus_note_next: 0,
            saved_layout: None,
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// Bring the Notes tab forward and give its field keyboard focus on the next frames.
    pub fn focus_note(&mut self) {
        if let Some(found) = self.dock.find_tab_from(|t| *t == Tab::Notes) {
            let _ = self.dock.set_active_tab(found);
        }
        self.focus_note_next = 2;
    }

    pub fn save_state(&mut self) {
        if self.driver.is_some() {
            return;
        }
        if let Ok(t) = ron::to_string(&self.dock)
            && self.saved_layout.as_deref() != Some(t.as_str())
        {
            let _ = std::fs::write(self.state_dir.join("egui-layout.ron"), &t);
            self.saved_layout = Some(t);
        }
        let _ = std::fs::write(self.state_dir.join("keymap.txt"), self.keymap.to_text());
    }

    fn run_action(&mut self, a: Action, ctx: &egui::Context) {
        let now = self.now();
        self.last_action = Some(a);
        match a {
            Action::PlayPause => self.ed.toggle_play(now),
            Action::ShuttleBack => self.ed.shuttle(-1, now),
            Action::ShuttleStop => self.ed.shuttle(0, now),
            Action::ShuttleForward => self.ed.shuttle(1, now),
            Action::StepBack => self.ed.step(-1),
            Action::StepForward => self.ed.step(1),
            Action::PrevEdit => self.ed.jump_edit(false),
            Action::NextEdit => self.ed.jump_edit(true),
            Action::Undo => {
                self.ed.undo();
            }
            Action::Redo => {
                self.ed.redo();
            }
            Action::ZoomIn => self
                .ed
                .zoom_around(self.ed.x_of(self.ed.tl.playhead as f64), 1.5),
            Action::ZoomOut => self
                .ed
                .zoom_around(self.ed.x_of(self.ed.tl.playhead as f64), 1.0 / 1.5),
            Action::ZoomToFit => self.ed.zoom_to_fit(),
            Action::AddMarker => self.ed.add_marker(),
            Action::SelectAll => self.ed.select_all(),
            Action::Deselect => self.ed.clear_selection(),
            Action::ToggleSnap => self.ed.snapping = !self.ed.snapping,
            Action::DetachViewer => {
                let open = self.detached_open.load(Ordering::Relaxed);
                self.detached_open.store(!open, Ordering::Relaxed);
            }
            Action::ResetLayout => self.dock = default_layout(),
        }
        ctx.request_repaint();
    }

    /// Shortcuts: only when no widget (text field, slider) has keyboard focus.
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let keys: Vec<KeyInput> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Key {
                        key,
                        physical_key,
                        pressed: true,
                        modifiers,
                        ..
                    } => Some(KeyInput {
                        mods: KeyMods {
                            ctrl: modifiers.command || modifiers.ctrl,
                            shift: modifiers.shift,
                            alt: modifiers.alt,
                            super_key: modifiers.mac_cmd,
                        },
                        logical: Some(key.name().to_string()),
                        physical: physical_key.map(|k| k.name().to_string()),
                    }),
                    _ => None,
                })
                .collect()
        });
        for k in keys {
            if let Feed::Action(a) = self.keymap.feed(&k, self.now()) {
                self.run_action(a, ctx);
            }
        }
    }

    /// Turn the benchmark's synthetic input into egui raw input for this frame.
    pub fn inject(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let Some(driver) = self.driver.as_mut() else {
            return;
        };
        let synth = driver.begin_frame(&self.ed);
        let o = self.timeline_rect.min;
        let at = |x: f32, y: f32| egui::pos2(o.x + x, o.y + y);
        let m = |m: ui_common::editor::Mods| egui::Modifiers {
            ctrl: m.ctrl,
            command: m.ctrl,
            shift: m.shift,
            alt: m.alt,
            mac_cmd: false,
        };
        let now = self.started.elapsed().as_secs_f64();
        for s in synth {
            match s {
                Synth::Move { x, y } => raw.events.push(egui::Event::PointerMoved(at(x, y))),
                Synth::Down { x, y, button, mods } => {
                    let b = if button == Button::Middle {
                        egui::PointerButton::Middle
                    } else {
                        egui::PointerButton::Primary
                    };
                    raw.events.push(egui::Event::PointerButton {
                        pos: at(x, y),
                        button: b,
                        pressed: true,
                        modifiers: m(mods),
                    });
                }
                Synth::Up { x, y } => {
                    raw.events.push(egui::Event::PointerButton {
                        pos: at(x, y),
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: Default::default(),
                    });
                }
                Synth::Wheel { x, y, dx, dy, mods } => {
                    raw.events.push(egui::Event::PointerMoved(at(x, y)));
                    raw.events.push(egui::Event::ModifiersChanged(m(mods)));
                    raw.events.push(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(-dx, -dy),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: m(mods),
                    });
                    raw.events
                        .push(egui::Event::ModifiersChanged(Default::default()));
                }
                // A field in a hidden tab cannot take focus: bring the Notes tab forward first.
                Synth::FocusNote => self.focus_note(),
                Synth::SetView {
                    px_per_frame,
                    left,
                    top,
                } => {
                    self.ed.px_per_frame = px_per_frame;
                    self.ed.left = left;
                    self.ed.top = top;
                    self.ed.revision += 1;
                }
                Synth::FocusTimeline => ctx.memory_mut(|mem| {
                    if let Some(f) = mem.focused() {
                        mem.surrender_focus(f)
                    }
                }),
                Synth::Key(k) => {
                    let key = k
                        .logical
                        .as_deref()
                        .and_then(|l| Key::from_name(&l.to_uppercase()).or(Key::from_name(l)));
                    let key = if k.logical.as_deref() == Some(" ") {
                        Some(Key::Space)
                    } else {
                        key
                    };
                    if let Some(key) = key {
                        raw.events.push(egui::Event::Key {
                            key,
                            physical_key: Some(key),
                            pressed: true,
                            repeat: false,
                            modifiers: Default::default(),
                        });
                        raw.events.push(egui::Event::Key {
                            key,
                            physical_key: Some(key),
                            pressed: false,
                            repeat: false,
                            modifiers: Default::default(),
                        });
                    }
                }
                Synth::Text(t) => raw.events.push(egui::Event::Text(t)),
                Synth::SetPlaying(on) => {
                    if on != self.ed.playing {
                        self.ed.toggle_play(now);
                    }
                    if let Some(v) = self.viewer.as_mut() {
                        v.set_playing(on, now);
                    }
                }
            }
        }
    }

    fn schedule_bench_redraw(&mut self, ctx: &egui::Context) {
        let Some(driver) = self.driver.as_mut() else {
            return;
        };
        driver.note_text = self.note.clone();
        match driver.redraw() {
            Redraw::Continuous => ctx.request_repaint(),
            Redraw::WakeAfter(s) | Redraw::Playback(s) => {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(s))
            }
            Redraw::Done => {
                let adapter = self.viewer.as_ref().map(|v| &v.adapter);
                let extra = serde_json::json!({
                    "toolkit_version": "egui 0.37.0, egui_dock 0.22.0, wgpu 30",
                    "display": ui_common::bench::display_server(),
                    "adapter": adapter.map(|a| a.name.clone()),
                    "backend": adapter.map(|a| format!("{:?}", a.backend)),
                    "device_type": adapter.map(|a| format!("{:?}", a.device_type)),
                    "software_rendered": adapter.map(|a| a.device_type == egui_wgpu::wgpu::DeviceType::Cpu),
                    "window": [ctx.content_rect().width(), ctx.content_rect().height()],
                    "timeline_panel": [self.ed.width, self.ed.height],
                    "pixels_per_point": ctx.pixels_per_point(),
                    "viewer": {"path": "zero-copy: wgpu texture registered with egui's renderer", "copy_ms": 0.0, "frames_rendered": self.viewer_frames},
                    "present_mode": std::env::var("SPLICE_PRESENT").unwrap_or_else(|_| "novsync".into()),
                });
                let report = driver.report("egui", extra, None);
                if let Some(out) = &self.args.out {
                    std::fs::write(out, serde_json::to_string_pretty(&report).unwrap())
                        .expect("write results");
                }
                println!("{}", serde_json::to_string(&report).unwrap());
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    pub fn frame(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let now = self.now();
        self.handle_shortcuts(&ctx);
        if self.ed.tick(now) {
            self.ed.follow_playhead();
        }
        if self.ed.playing {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                FPS_DEN as f64 / FPS_NUM as f64,
            ));
        }
        if let Some(v) = self.viewer.as_mut() {
            let was = v.pattern.frame;
            if let Some(next) = v.tick(now) {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(next));
            }
            if v.pattern.frame != was {
                self.viewer_frames += 1;
            }
        }

        let mut dock = std::mem::replace(&mut self.dock, DockState::new(vec![]));
        DockArea::new(&mut dock)
            .style(Style::from_egui(ui.style().as_ref()))
            .show_close_buttons(false)
            .show_leaf_close_all_buttons(false)
            .show_leaf_collapse_buttons(false)
            .show_inside(ui, &mut Tabs { app: self });
        self.dock = dock;

        // Dock edits end with a pointer release: save the layout then (and on exit).
        if ctx.input(|i| i.pointer.any_released()) {
            self.save_state();
        }
        self.detached_viewer(&ctx);
        self.schedule_bench_redraw(&ctx);
    }

    fn detached_viewer(&mut self, ctx: &egui::Context) {
        let Some(v) = self.viewer.as_ref() else {
            return;
        };
        if !self.detached_open.load(Ordering::Relaxed) {
            return;
        }
        let tex = v.texture;
        let open = self.detached_open.clone();
        let frame = v.pattern.frame;
        // A deferred viewport is its own OS window on the same wgpu device and renderer, so
        // it samples the same texture as the docked viewer.
        ctx.show_viewport_deferred(
            ViewportId::from_hash_of("detached-viewer"),
            ViewportBuilder::default()
                .with_title("Splice viewer (detached)")
                .with_inner_size([960.0, 560.0]),
            move |ui, _class| {
                egui::CentralPanel::default().show(ui, |ui| {
                    fit_image(ui, tex);
                    ui.label(format!("Same texture, second window. Frame {frame}"));
                });
                if ui.ctx().input(|i| i.viewport().close_requested()) {
                    open.store(false, Ordering::Relaxed);
                }
            },
        );
    }

    fn viewer_ui(&mut self, ui: &mut Ui) {
        let now = self.now();
        ui.horizontal(|ui| {
            let playing = self.viewer.as_ref().is_some_and(|v| v.playing);
            if ui
                .button(if playing { "Pause" } else { "Play 59.94" })
                .clicked()
            {
                if let Some(v) = self.viewer.as_mut() {
                    v.set_playing(!playing, now);
                }
            }
            if ui.button("Detach").clicked() {
                self.detached_open.store(
                    !self.detached_open.load(Ordering::Relaxed),
                    Ordering::Relaxed,
                );
            }
            ui.label(RichText::new(timecode(self.ed.tl.playhead)).monospace());
            if let Some(v) = &self.viewer {
                ui.label(format!(
                    "3840×2160 Rgba16Float · frame {} · zero-copy",
                    v.pattern.frame
                ));
            }
        });
        match &self.viewer {
            Some(v) => fit_image(ui, v.texture),
            None => {
                ui.label("No wgpu device (running headless): viewer disabled.");
            }
        }
    }

    fn bin_ui(&mut self, ui: &mut Ui) {
        ui.add(
            egui::TextEdit::singleline(&mut self.bin_filter)
                .hint_text("Search 5,000 items")
                .desired_width(f32::INFINITY),
        );
        if self.filtered_for.as_deref() != Some(self.bin_filter.as_str()) {
            let q = self.bin_filter.to_lowercase();
            self.filtered = (0..self.bin.len())
                .filter(|&i| q.is_empty() || self.bin[i].name.to_lowercase().contains(&q))
                .collect();
            self.filtered_for = Some(self.bin_filter.clone());
        }
        ui.label(format!("{} items", self.filtered.len()));
        let row_h = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(
            ui,
            row_h,
            self.filtered.len(),
            |ui, range| {
                for i in range {
                    let it = &self.bin[self.filtered[i]];
                    ui.horizontal(|ui| {
                        ui.allocate_ui(egui::vec2(190.0, row_h), |ui| {
                            ui.set_min_width(190.0);
                            ui.add(egui::Label::new(&it.name).truncate());
                        });
                        ui.label(RichText::new(it.kind).weak());
                        ui.label(RichText::new(&it.duration).monospace().weak());
                    });
                }
            },
        );
    }

    fn inspector_ui(&mut self, ui: &mut Ui) {
        let ins = &mut self.inspector;
        egui::Grid::new("inspector")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Rename clip");
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.rename)
                        .hint_text("New name")
                        .id(Id::unique("rename-field")),
                );
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    for id in self.ed.selected_ids() {
                        self.ed.tl.clips[id as usize].name = self.rename.clone();
                    }
                }
                ui.end_row();
                let l = ui.label("Opacity");
                ui.add(egui::Slider::new(&mut ins.opacity, 0.0..=100.0).suffix(" %"))
                    .labelled_by(l.id);
                ui.end_row();
                let l = ui.label("Scale");
                ui.add(
                    egui::DragValue::new(&mut ins.scale)
                        .speed(0.5)
                        .range(0.0..=1000.0)
                        .suffix(" %"),
                )
                .labelled_by(l.id);
                ui.end_row();
                let l = ui.label("Position");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut ins.position[0]).prefix("x "))
                        .labelled_by(l.id);
                    ui.add(egui::DragValue::new(&mut ins.position[1]).prefix("y "))
                        .labelled_by(l.id);
                });
                ui.end_row();
                let l = ui.label("Rotation");
                ui.add(egui::Slider::new(&mut ins.rotation, -180.0..=180.0).suffix("°"))
                    .labelled_by(l.id);
                ui.end_row();
                let l = ui.label("Colour");
                ui.color_edit_button_rgb(&mut ins.color).labelled_by(l.id);
                ui.end_row();
                let l = ui.label("Blend");
                egui::ComboBox::from_id_salt("blend")
                    .selected_text(BLEND_MODES[ins.blend])
                    .show_ui(ui, |ui| {
                        for (i, b) in BLEND_MODES.iter().enumerate() {
                            ui.selectable_value(&mut ins.blend, i, *b);
                        }
                    })
                    .response
                    .labelled_by(l.id);
                ui.end_row();
            });
        ui.separator();
        ui.label(format!(
            "{} selected · snapping {} · undo {} · last shortcut {:?}",
            self.ed.selected_count,
            if self.ed.snapping { "on" } else { "off" },
            self.ed.undo_depth(),
            self.last_action
        ));
    }

    fn notes_ui(&mut self, ui: &mut Ui) {
        ui.label("Note (multi-line). Shortcuts are off while a field has focus.");
        let r = ui.add(
            egui::TextEdit::multiline(&mut self.note)
                .id(Id::unique(NOTE_ID))
                .desired_rows(8)
                .desired_width(f32::INFINITY),
        );
        if self.focus_note_next > 0 {
            r.request_focus();
            self.focus_note_next -= 1;
        }
    }

    fn keymap_ui(&mut self, ui: &mut Ui) {
        ui.label("One binding per line: action = keys. Chords: ctrl+k ctrl+v.");
        egui::ScrollArea::vertical()
            .max_height(ui.available_height() - 30.0)
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.keymap_text)
                        .code_editor()
                        .desired_width(f32::INFINITY),
                );
            });
        ui.horizontal(|ui| {
            if ui.button("Apply").clicked() {
                match Keymap::parse(&self.keymap_text) {
                    Ok(k) => {
                        self.keymap = k;
                        self.keymap_error = None;
                    }
                    Err(e) => self.keymap_error = Some(e),
                }
            }
            if let Some(e) = &self.keymap_error {
                ui.colored_label(Color32::LIGHT_RED, e);
            }
        });
    }
}

fn fit_image(ui: &mut Ui, tex: egui::TextureId) {
    let avail = ui.available_size();
    let aspect = 16.0 / 9.0;
    let size = if avail.x / avail.y.max(1.0) > aspect {
        egui::vec2(avail.y * aspect, avail.y)
    } else {
        egui::vec2(avail.x, avail.x / aspect)
    };
    ui.centered_and_justified(|ui| {
        ui.add(egui::Image::new((tex, size)).fit_to_exact_size(size));
    });
}

struct Tabs<'a> {
    app: &'a mut SpikeApp,
}

impl TabViewer for Tabs<'_> {
    type Tab = Tab;

    fn id(&mut self, tab: &mut Tab) -> Id {
        Id::unique(*tab)
    }

    fn title(&mut self, tab: &mut Tab) -> WidgetText {
        format!("{tab:?}").into()
    }

    fn scroll_bars(&self, tab: &Tab) -> [bool; 2] {
        match tab {
            Tab::Inspector | Tab::Notes => [false, true],
            _ => [false, false],
        }
    }

    fn ui(&mut self, ui: &mut Ui, tab: &mut Tab) {
        match tab {
            Tab::Bin => self.app.bin_ui(ui),
            Tab::Viewer => self.app.viewer_ui(ui),
            Tab::Inspector => self.app.inspector_ui(ui),
            Tab::Notes => self.app.notes_ui(ui),
            Tab::Keymap => self.app.keymap_ui(ui),
            Tab::Timeline => self.app.timeline_rect = timeline::show(ui, &mut self.app.ed),
        }
    }
}
