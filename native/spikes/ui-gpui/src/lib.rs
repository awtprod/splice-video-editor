//! The Splice editor shell in GPUI with gpui-component: docked bin, viewer, inspector and
//! timeline; a detached viewer window; a remappable keymap; and the scripted benchmark.

pub mod timeline;

use gpui::{
    App, AppContext as _, Context, Entity, EntityInputHandler, EventEmitter, FocusHandle,
    Focusable, ImageSource, InteractiveElement as _, IntoElement, KeyDownEvent, Keystroke,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement as _,
    PlatformInput, Render, RenderImage, ScrollDelta, ScrollEvent, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, WindowBounds,
    WindowOptions, div, img, point, px, size, uniform_list,
};
use gpui_component::button::Button;
use gpui_component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_component::dock::{
    BasePanelView as PanelView, DockArea, DockAreaState, DockEvent, DockLayout, DockSkin,
    PanelEvent, PanelHandle, PanelId,
};
use gpui_component::input::{Input, InputEvent, InputState, NumberInput, Textarea, TextareaState};
use gpui_component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_component::slider::{Slider, SliderEvent, SliderState};
use gpui_component::{ActiveTheme as _, ElementExt as _, IndexPath, h_flex, v_flex};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use ui_common::bench::{Args, Driver, Redraw, Synth};
use ui_common::editor::{Button as EdButton, Editor};
use ui_common::keymap::{Action, Feed, KeyInput, KeyMods, Keymap};
use ui_common::metrics::Stats;
use ui_common::model::{FPS_DEN, FPS_NUM, Timeline, timecode};
use ui_common::pattern::{Pattern, Readback};
use ui_common::{BLEND_MODES, BinItem, Inspector, bin_items};

/// Everything the panels share.
pub struct Model {
    pub ed: Editor,
    pub keymap: Keymap,
    pub inspector: Inspector,
    pub last_action: Option<Action>,
    pub clips_drawn: usize,
    pub timeline_clicked: bool,
    pub started: Instant,
    /// Window position of the timeline panel, for the benchmark's panel coordinates.
    pub ed_origin: gpui::Point<gpui::Pixels>,
}

impl Model {
    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }
}

/// The viewer's source and its trip through the CPU. GPUI draws images only from its own
/// atlas and offers no way to sample a texture from another device, or from its own,
/// on Windows or Linux, so each new frame is downscaled on the GPU, read back, and
/// uploaded again as a `RenderImage`.
pub struct ViewerState {
    device: ui_common::pattern::wgpu::Device,
    queue: ui_common::pattern::wgpu::Queue,
    pub adapter: String,
    pattern: Pattern,
    readback: Option<Readback>,
    pub image: Option<Arc<RenderImage>>,
    /// Images to drop from each window's atlas (GPUI keeps them until told).
    retired: Vec<Arc<RenderImage>>,
    pub playing: bool,
    play_origin: (f64, u64),
    pub copy_ms: Vec<f64>,
    pub frames: u64,
    pub target: (u32, u32),
    pub full_copy: bool,
}

impl ViewerState {
    fn new(full_copy: bool) -> Option<Self> {
        let (adapter, device, queue) = ui_common::pattern::standalone_device()
            .map_err(|e| eprintln!("viewer: {e}"))
            .ok()?;
        let mut pattern = Pattern::new(&device);
        pattern.render(&device, &queue, 0);
        Some(ViewerState {
            adapter: format!(
                "{} ({:?}, {:?})",
                adapter.get_info().name,
                adapter.get_info().backend,
                adapter.get_info().device_type
            ),
            device,
            queue,
            pattern,
            readback: None,
            image: None,
            retired: Vec::new(),
            playing: false,
            play_origin: (0.0, 0),
            copy_ms: Vec::new(),
            frames: 0,
            target: (960, 540),
            full_copy,
        })
    }

    pub fn set_playing(&mut self, on: bool, now: f64) {
        if on != self.playing {
            self.playing = on;
            self.play_origin = (now, self.pattern.frame);
        }
    }

    /// Render and copy the due frame, if it changed or the panel size changed.
    fn tick(&mut self, now: f64, target: (u32, u32)) -> bool {
        let n = if self.playing {
            let period = FPS_DEN as f64 / FPS_NUM as f64;
            self.play_origin.1 + ((now - self.play_origin.0) / period) as u64
        } else {
            self.pattern.frame
        };
        let resized = self.readback.as_ref().is_none_or(|r| (r.w, r.h) != target);
        if n == self.pattern.frame && !resized && self.image.is_some() {
            return false;
        }
        if resized {
            self.readback = Some(Readback::new(
                &self.device,
                &self.pattern,
                target.0,
                target.1,
                self.full_copy,
            ));
        }
        if n != self.pattern.frame {
            self.pattern.render(&self.device, &self.queue, n);
        }
        let rb = self.readback.as_ref().unwrap();
        let t0 = Instant::now();
        let (bgra, _) = rb.read_bgra(&self.device, &self.queue, &self.pattern);
        let buf = image::RgbaImage::from_raw(rb.w, rb.h, bgra).expect("size");
        let new = Arc::new(RenderImage::new(smallvec::SmallVec::from_elem(
            image::Frame::new(buf),
            1,
        )));
        self.copy_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        if let Some(old) = self.image.replace(new) {
            self.retired.push(old);
        }
        self.frames += 1;
        true
    }
}

// ---- panels ---------------------------------------------------------------------------

/// The four traits every dock panel needs. GPUI has no default for any of them.
macro_rules! panel {
    ($t:ty, $name:literal) => {
        impl gpui_component::dock::BasePanel for $t {
            fn panel_name(&self) -> &'static str {
                $name
            }
        }
        impl gpui_component::dock::Panel for $t {
            fn tab_name(&self, _: &App) -> Option<SharedString> {
                Some($name.into())
            }
            fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                $name
            }
        }
        impl EventEmitter<PanelEvent> for $t {}
        impl Focusable for $t {
            fn focus_handle(&self, _: &App) -> FocusHandle {
                self.focus.clone()
            }
        }
    };
}

pub struct TimelinePanel {
    focus: FocusHandle,
    model: Entity<Model>,
}
panel!(TimelinePanel, "Timeline");

impl Render for TimelinePanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("timeline")
            .size_full()
            .track_focus(&self.focus)
            .child(timeline::timeline(self.model.clone()))
    }
}

pub struct BinPanel {
    focus: FocusHandle,
    search: Entity<InputState>,
    items: Rc<Vec<BinItem>>,
    filtered: Rc<Vec<usize>>,
}
panel!(BinPanel, "Bin");

impl BinPanel {
    fn new(items: Rc<Vec<BinItem>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search 5,000 items"));
        cx.subscribe(&search, |this: &mut Self, s, e: &InputEvent, cx| {
            if let InputEvent::Change = e {
                let q = s.read(cx).value().to_lowercase();
                this.filtered = Rc::new(
                    (0..this.items.len())
                        .filter(|&i| q.is_empty() || this.items[i].name.to_lowercase().contains(&q))
                        .collect(),
                );
                cx.notify();
            }
        })
        .detach();
        let filtered = Rc::new((0..items.len()).collect());
        BinPanel {
            focus: cx.focus_handle(),
            search,
            items,
            filtered,
        }
    }
}

impl Render for BinPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (items, filtered) = (self.items.clone(), self.filtered.clone());
        let muted = cx.theme().muted_foreground;
        v_flex()
            .size_full()
            .p_1()
            .gap_1()
            .child(Input::new(&self.search))
            .child(div().text_xs().child(format!("{} items", filtered.len())))
            .child(
                uniform_list("bin", filtered.len(), move |range, _, _| {
                    range
                        .map(|i| {
                            let it = &items[filtered[i]];
                            h_flex()
                                .h(px(20.0))
                                .gap_2()
                                .text_xs()
                                .child(
                                    div()
                                        .w(px(190.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(it.name.clone()),
                                )
                                .child(div().text_color(muted).child(it.kind))
                                .child(div().text_color(muted).child(it.duration.clone()))
                        })
                        .collect()
                })
                .flex_1(),
            )
    }
}

pub struct ViewerPanel {
    focus: FocusHandle,
    viewer: Option<Entity<ViewerState>>,
    model: Entity<Model>,
    bounds: Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
    detach: Rc<dyn Fn(&mut Window, &mut App)>,
}
panel!(ViewerPanel, "Viewer");

impl Render for ViewerPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = self.model.read(cx).now();
        let scale = window.scale_factor();
        let b = self.bounds.get();
        // Read back at the panel's pixel size: a fit-to-panel 16:9 rectangle.
        let (bw, bh) = (
            f32::from(b.size.width) * scale,
            f32::from(b.size.height).max(16.0) * scale,
        );
        let (tw, th) = if bw / bh > 16.0 / 9.0 {
            (bh * 16.0 / 9.0, bh)
        } else {
            (bw, bw * 9.0 / 16.0)
        };
        let target = ((tw as u32).max(16), (th as u32).max(16));
        let mut info = "No wgpu device: viewer disabled".to_string();
        let mut image = None;
        if let Some(v) = &self.viewer {
            let retired = v.update(cx, |v, _| {
                v.target = target;
                v.tick(now, target);
                std::mem::take(&mut v.retired)
            });
            for old in retired {
                let _ = window.drop_image(old);
            }
            let v = v.read(cx);
            if v.playing {
                window.request_animation_frame();
            }
            let last = Stats::of(&v.copy_ms[v.copy_ms.len().saturating_sub(60)..]);
            info = format!(
                "3840×2160 Rgba16Float · frame {} · readback {}×{} {:.1} ms",
                v.pattern.frame, target.0, target.1, last.p50
            );
            image = v.image.clone();
        }
        let viewer = self.viewer.clone();
        let model = self.model.clone();
        let detach = self.detach.clone();
        let bounds = self.bounds.clone();
        let playing = viewer.as_ref().is_some_and(|v| v.read(cx).playing);
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(
                h_flex()
                    .gap_2()
                    .p_1()
                    .text_xs()
                    .child(
                        Button::new("play")
                            .label(if playing { "Pause" } else { "Play 59.94" })
                            .on_click(move |_, _, cx| {
                                let now = model.read(cx).now();
                                if let Some(v) = &viewer {
                                    v.update(cx, |v, cx| {
                                        v.set_playing(!v.playing, now);
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("detach")
                            .label("Detach")
                            .on_click(move |_, window, cx| detach(window, cx)),
                    )
                    .child(timecode(self.model.read(cx).ed.tl.playhead))
                    .child(info),
            )
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .on_prepaint(move |b, _, _| bounds.set(b))
                    .children(image.map(|i| {
                        img(ImageSource::Render(i))
                            .size_full()
                            .object_fit(ObjectFit::Contain)
                    })),
            )
    }
}

pub struct InspectorPanel {
    focus: FocusHandle,
    model: Entity<Model>,
    rename: Entity<InputState>,
    opacity: Entity<SliderState>,
    scale: Entity<InputState>,
    rotation: Entity<SliderState>,
    color: Entity<ColorPickerState>,
    blend: Entity<SelectState<SearchableVec<&'static str>>>,
}
panel!(InspectorPanel, "Inspector");

impl InspectorPanel {
    fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ins = model.read(cx).inspector.clone();
        let rename = cx.new(|cx| InputState::new(window, cx).placeholder("New name"));
        let opacity = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .default_value(ins.opacity)
        });
        let scale =
            cx.new(|cx| InputState::new(window, cx).default_value(format!("{}", ins.scale)));
        let rotation = cx.new(|_| {
            SliderState::new()
                .min(-180.0)
                .max(180.0)
                .default_value(ins.rotation)
        });
        let [r, g, b] = ins.color;
        let color = cx.new(|cx| {
            ColorPickerState::new(window, cx).default_value(gpui::Hsla::from(gpui::Rgba {
                r,
                g,
                b,
                a: 1.0,
            }))
        });
        let blend = cx.new(|cx| {
            SelectState::new(
                SearchableVec::from(BLEND_MODES.to_vec()),
                Some(IndexPath::new(ins.blend)),
                window,
                cx,
            )
        });
        let m = model.clone();
        cx.subscribe(&rename, move |_, s, e: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = e {
                let name = s.read(cx).value().to_string();
                m.update(cx, |m, cx| {
                    for id in m.ed.selected_ids() {
                        m.ed.tl.clips[id as usize].name = name.clone();
                    }
                    cx.notify();
                });
            }
        })
        .detach();
        let m = model.clone();
        cx.subscribe(&opacity, move |_, _, e: &SliderEvent, cx| {
            if let SliderEvent::Change(v) = e {
                let v = v.start();
                m.update(cx, |m, _| m.inspector.opacity = v);
            }
        })
        .detach();
        let m = model.clone();
        cx.subscribe(&rotation, move |_, _, e: &SliderEvent, cx| {
            if let SliderEvent::Change(v) = e {
                let v = v.start();
                m.update(cx, |m, _| m.inspector.rotation = v);
            }
        })
        .detach();
        let m = model.clone();
        cx.subscribe(&color, move |_, _, e: &ColorPickerEvent, cx| {
            if let ColorPickerEvent::Change(Some(c)) = e {
                let rgb = gpui::Rgba::from(*c);
                m.update(cx, |m, _| m.inspector.color = [rgb.r, rgb.g, rgb.b]);
            }
        })
        .detach();
        let m = model.clone();
        cx.subscribe(
            &blend,
            move |_, _, e: &SelectEvent<SearchableVec<&'static str>>, cx| {
                if let SelectEvent::Confirm(Some(v)) = e {
                    let i = BLEND_MODES.iter().position(|b| b == v).unwrap_or(0);
                    m.update(cx, |m, _| m.inspector.blend = i);
                }
            },
        )
        .detach();
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        InspectorPanel {
            focus: cx.focus_handle(),
            model,
            rename,
            opacity,
            scale,
            rotation,
            color,
            blend,
        }
    }
}

fn row(label: &'static str, field: impl IntoElement) -> impl IntoElement {
    h_flex()
        .gap_2()
        .items_center()
        .child(div().w(px(80.0)).text_xs().child(label))
        .child(div().flex_1().child(field))
}

impl Render for InspectorPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let m = self.model.read(cx);
        let status = format!(
            "{} selected · snapping {} · undo {} · last shortcut {:?} · {} clips drawn",
            m.ed.selected_count,
            if m.ed.snapping { "on" } else { "off" },
            m.ed.undo_depth(),
            m.last_action,
            m.clips_drawn
        );
        v_flex()
            .id("inspector")
            .size_full()
            .p_2()
            .gap_2()
            .overflow_y_scroll()
            .track_focus(&self.focus)
            .child(row("Rename clip", Input::new(&self.rename)))
            .child(row("Opacity", Slider::new(&self.opacity)))
            .child(row("Scale", NumberInput::new(&self.scale)))
            .child(row("Rotation", Slider::new(&self.rotation)))
            .child(row("Colour", ColorPicker::new(&self.color)))
            .child(row("Blend", Select::new(&self.blend)))
            .child(div().text_xs().child(status))
    }
}

pub struct NotesPanel {
    focus: FocusHandle,
    pub note: Entity<TextareaState>,
}
panel!(NotesPanel, "Notes");

impl Render for NotesPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .p_2()
            .gap_1()
            .track_focus(&self.focus)
            .child(
                div()
                    .text_xs()
                    .child("Note (multi-line). Shortcuts are off while a field has focus."),
            )
            .child(Textarea::new(&self.note).h(px(180.0)))
    }
}

pub struct KeymapPanel {
    focus: FocusHandle,
    model: Entity<Model>,
    text: Entity<TextareaState>,
    error: Option<String>,
}
panel!(KeymapPanel, "Keymap");

impl Render for KeymapPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = self.text.clone();
        let model = self.model.clone();
        v_flex()
            .size_full()
            .p_2()
            .gap_1()
            .track_focus(&self.focus)
            .child(
                div()
                    .text_xs()
                    .child("One binding per line: action = keys. Chords: ctrl+k ctrl+v."),
            )
            .child(Textarea::new(&self.text).flex_1())
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("apply").label("Apply").on_click(cx.listener(
                        move |this, _, _, cx| {
                            match Keymap::parse(&text.read(cx).value()) {
                                Ok(k) => {
                                    model.update(cx, |m, _| m.keymap = k);
                                    this.error = None;
                                }
                                Err(e) => this.error = Some(e),
                            }
                            cx.notify();
                        },
                    )))
                    .children(self.error.clone()),
            )
    }
}

pub struct DetachedViewer {
    viewer: Entity<ViewerState>,
    shown: Option<Arc<RenderImage>>,
}

impl Render for DetachedViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let v = self.viewer.read(cx);
        if v.playing {
            window.request_animation_frame();
        }
        let image = v.image.clone();
        // This window has its own atlas: the image is uploaded again here, and the old one
        // must be dropped here too.
        if let (Some(old), Some(new)) = (&self.shown, &image)
            && !Arc::ptr_eq(old, new)
        {
            let _ = window.drop_image(old.clone());
        }
        self.shown = image.clone();
        div().size_full().bg(gpui::black()).children(image.map(|i| {
            img(ImageSource::Render(i))
                .size_full()
                .object_fit(ObjectFit::Contain)
        }))
    }
}

// ---- workspace ------------------------------------------------------------------------

/// Shared handles the dock's panel builders need when a saved layout is loaded.
#[derive(Clone)]
struct Shared {
    model: Entity<Model>,
    viewer: Option<Entity<ViewerState>>,
    bin: Rc<Vec<BinItem>>,
    notes: Entity<NotesPanel>,
    detach: Rc<dyn Fn(&mut Window, &mut App)>,
}
impl gpui::Global for Shared {}

pub struct Workspace {
    focus: FocusHandle,
    pub model: Entity<Model>,
    pub viewer: Option<Entity<ViewerState>>,
    pub dock: Entity<DockArea>,
    pub notes: Entity<NotesPanel>,
    pub driver: Rc<RefCell<Option<Driver>>>,
    pub args: Args,
    state_dir: std::path::PathBuf,
    detached: Rc<RefCell<Option<gpui::WindowHandle<DetachedViewer>>>>,
}

fn build_panel(name: &str, window: &mut Window, cx: &mut App) -> Arc<dyn PanelView> {
    let s = cx.global::<Shared>().clone();
    let handle = match name {
        "Timeline" => PanelHandle::new(cx.new(|cx| TimelinePanel {
            focus: cx.focus_handle(),
            model: s.model.clone(),
        })),
        "Bin" => PanelHandle::new(cx.new(|cx| BinPanel::new(s.bin.clone(), window, cx))),
        "Viewer" => PanelHandle::new(cx.new(|cx| {
            if let Some(v) = &s.viewer {
                cx.observe(v, |_, _, cx| cx.notify()).detach();
            }
            ViewerPanel {
                focus: cx.focus_handle(),
                viewer: s.viewer.clone(),
                model: s.model.clone(),
                bounds: Default::default(),
                detach: s.detach.clone(),
            }
        })),
        "Inspector" => {
            PanelHandle::new(cx.new(|cx| InspectorPanel::new(s.model.clone(), window, cx)))
        }
        "Keymap" => PanelHandle::new(cx.new(|cx| {
            let text = s.model.read(cx).keymap.to_text();
            let text = cx.new(|cx| TextareaState::new(window, cx).default_value(text));
            KeymapPanel {
                focus: cx.focus_handle(),
                model: s.model.clone(),
                text,
                error: None,
            }
        })),
        _ => PanelHandle::new(s.notes.clone()),
    };
    Arc::new(handle)
}

/// Split sizes are pixels, so the default layout is sized from the window (55% / 45%).
fn default_layout(window: &mut Window, cx: &mut App) -> DockLayout {
    let (w, h) = (
        f32::from(window.viewport_size().width),
        f32::from(window.viewport_size().height),
    );
    let p = |n: &str, window: &mut Window, cx: &mut App| build_panel(n, window, cx);
    let (bin, viewer, ins, notes, keys, tl) = (
        p("Bin", window, cx),
        p("Viewer", window, cx),
        p("Inspector", window, cx),
        p("Notes", window, cx),
        p("Keymap", window, cx),
        p("Timeline", window, cx),
    );
    DockLayout::v_split()
        .child(
            DockLayout::h_split()
                .child(DockLayout::tabs().panel_view(bin, cx), Some(px(w * 0.21)))
                .child(DockLayout::tabs().panel_view(viewer, cx), None)
                .child(
                    DockLayout::tabs()
                        .panel_view(ins, cx)
                        .panel_view(notes, cx)
                        .panel_view(keys, cx),
                    Some(px(w * 0.27)),
                ),
            Some(px(h * 0.55)),
        )
        .child(DockLayout::tabs().panel_view(tl, cx), None)
}

impl Workspace {
    pub fn new(args: Args, started: Instant, window: &mut Window, cx: &mut Context<Self>) -> Self {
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
        let restore = driver.is_none();
        let keymap_text = restore
            .then(|| std::fs::read_to_string(state_dir.join("keymap.txt")).ok())
            .flatten()
            .unwrap_or_else(|| ui_common::keymap::DEFAULT_KEYMAP.to_string());
        let mut ed = Editor::new(Timeline::generate(clips, seed));
        ed.px_per_frame = 0.25;
        let model = cx.new(|_| Model {
            ed,
            keymap: Keymap::parse(&keymap_text).unwrap_or_default(),
            inspector: Inspector::default(),
            last_action: None,
            clips_drawn: 0,
            timeline_clicked: false,
            started,
            ed_origin: Default::default(),
        });
        // `--viewer-copy none` runs without a viewer device (the UI tests).
        let viewer = (args.viewer_copy.as_deref() != Some("none"))
            .then(|| ViewerState::new(args.viewer_copy.as_deref() == Some("full")))
            .flatten()
            .map(|v| cx.new(|_| v));
        let note = cx.new(|cx| TextareaState::new(window, cx));
        let notes = cx.new(|cx| NotesPanel {
            focus: cx.focus_handle(),
            note,
        });
        let detached: Rc<RefCell<Option<gpui::WindowHandle<DetachedViewer>>>> = Default::default();
        let detach: Rc<dyn Fn(&mut Window, &mut App)> = {
            let viewer = viewer.clone();
            let detached = detached.clone();
            Rc::new(move |_window, cx| toggle_detached(&viewer, &detached, cx))
        };
        cx.set_global(Shared {
            model: model.clone(),
            viewer: viewer.clone(),
            bin: Rc::new(bin_items(5000, seed)),
            notes: notes.clone(),
            detach,
        });
        for name in ["Timeline", "Bin", "Viewer", "Inspector", "Notes", "Keymap"] {
            gpui_component::dock::register_panel(cx, name, move |_, window, cx| {
                build_panel(name, window, cx)
            });
        }
        let (dock, _skin) = DockSkin::dock_area("splice", Some(1), window, cx);
        let saved: Option<DockAreaState> = restore
            .then(|| std::fs::read_to_string(state_dir.join("gpui-layout.json")).ok())
            .flatten()
            .and_then(|t| serde_json::from_str(&t).ok());
        let loaded = saved.is_some_and(|s| dock.update(cx, |d, cx| d.load(s, window, cx)).is_ok());
        if !loaded {
            let layout = default_layout(window, cx);
            dock.update(cx, |d, cx| d.set_center(layout, window, cx));
        }
        if restore {
            let dir = state_dir.clone();
            cx.subscribe(&dock, move |_, dock, e: &DockEvent, cx| {
                if let DockEvent::LayoutChanged = e
                    && let Ok(t) = serde_json::to_string_pretty(&dock.read(cx).dump(cx))
                {
                    let _ = std::fs::write(dir.join("gpui-layout.json"), t);
                }
            })
            .detach();
        }
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        Workspace {
            focus: cx.focus_handle(),
            model,
            viewer,
            dock,
            notes,
            driver: Rc::new(RefCell::new(driver)),
            args,
            state_dir,
            detached,
        }
    }

    pub fn toggle_detached_viewer(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        toggle_detached(&self.viewer, &self.detached, cx);
    }

    pub fn save_keymap(&self, cx: &App) {
        if self.driver.borrow().is_none() {
            let _ = std::fs::write(
                self.state_dir.join("keymap.txt"),
                self.model.read(cx).keymap.to_text(),
            );
        }
    }

    /// True when keyboard focus is in a text field, so shortcuts must not fire. GPUI has
    /// no "takes text" flag; every gpui-component text input puts the `Input` key
    /// context on the focus path, so that is what is checked.
    fn typing(&self, window: &Window, _cx: &App) -> bool {
        window.context_stack().iter().any(|c| c.contains("Input"))
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.typing(window, cx) {
            return;
        }
        let k = &ev.keystroke;
        let input = KeyInput {
            mods: KeyMods {
                ctrl: k.modifiers.control,
                shift: k.modifiers.shift,
                alt: k.modifiers.alt,
                super_key: k.modifiers.platform,
            },
            logical: k
                .key_char
                .clone()
                .filter(|c| c.chars().count() == 1 && c != " ")
                .or_else(|| Some(k.key.clone())),
            physical: Some(k.key.clone()),
        };
        let now = self.model.read(cx).now();
        let fed = self.model.update(cx, |m, _| m.keymap.feed(&input, now));
        if let Feed::Action(a) = fed {
            self.run_action(a, window, cx);
            cx.stop_propagation();
        }
    }

    fn run_action(&mut self, a: Action, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.model.read(cx).now();
        if a == Action::DetachViewer {
            toggle_detached(&self.viewer, &self.detached, cx);
        }
        if a == Action::ResetLayout {
            let layout = default_layout(window, cx);
            self.dock
                .update(cx, |d, cx| d.set_center(layout, window, cx));
        }
        self.model.update(cx, |m, cx| {
            m.last_action = Some(a);
            let ed = &mut m.ed;
            match a {
                Action::PlayPause => ed.toggle_play(now),
                Action::ShuttleBack => ed.shuttle(-1, now),
                Action::ShuttleStop => ed.shuttle(0, now),
                Action::ShuttleForward => ed.shuttle(1, now),
                Action::StepBack => ed.step(-1),
                Action::StepForward => ed.step(1),
                Action::PrevEdit => ed.jump_edit(false),
                Action::NextEdit => ed.jump_edit(true),
                Action::Undo => {
                    ed.undo();
                }
                Action::Redo => {
                    ed.redo();
                }
                Action::ZoomIn => ed.zoom_around(ed.x_of(ed.tl.playhead as f64), 1.5),
                Action::ZoomOut => ed.zoom_around(ed.x_of(ed.tl.playhead as f64), 1.0 / 1.5),
                Action::ZoomToFit => ed.zoom_to_fit(),
                Action::AddMarker => ed.add_marker(),
                Action::SelectAll => ed.select_all(),
                Action::Deselect => ed.clear_selection(),
                Action::ToggleSnap => ed.snapping = !ed.snapping,
                Action::DetachViewer | Action::ResetLayout => {}
            }
            cx.notify();
        });
    }
}

fn toggle_detached(
    viewer: &Option<Entity<ViewerState>>,
    detached: &Rc<RefCell<Option<gpui::WindowHandle<DetachedViewer>>>>,
    cx: &mut App,
) {
    let Some(viewer) = viewer.clone() else { return };
    if let Some(h) = detached.borrow_mut().take() {
        let _ = h.update(cx, |_, window, _| window.remove_window());
        return;
    }
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::centered(
            None,
            size(px(960.0), px(560.0)),
            cx,
        ))),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some("Splice viewer (detached)".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let h = cx.open_window(opts, move |_, cx| {
        cx.new(|cx| {
            cx.observe(&viewer, |_, _, cx| cx.notify()).detach();
            DetachedViewer {
                viewer,
                shown: None,
            }
        })
    });
    if let Ok(h) = h {
        *detached.borrow_mut() = Some(h);
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = self.model.read(cx).now();
        let moved = self.model.update(cx, |m, _| {
            let moved = m.ed.tick(now);
            if moved {
                m.ed.follow_playhead();
            }
            m.ed.playing
        });
        if moved {
            window.request_animation_frame();
        }
        div()
            .size_full()
            .key_context("Workspace")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.dock.clone())
    }
}

// ---- benchmark --------------------------------------------------------------------------

/// Runs at the start of every benchmark frame (GPUI calls next-frame callbacks before it
/// draws), injects that frame's input through `Window::dispatch_event`, and schedules the next.
pub fn bench_frame(ws: Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let (driver, model, notes, viewer) = {
        let w = ws.read(cx);
        (
            w.driver.clone(),
            w.model.clone(),
            w.notes.clone(),
            w.viewer.clone(),
        )
    };
    let synth = match driver.borrow_mut().as_mut() {
        Some(d) => d.begin_frame(&model.read(cx).ed),
        None => return,
    };
    let origin = model.read(cx).ed_origin;
    let at = |x: f32, y: f32| point(origin.x + px(x), origin.y + px(y));
    let gm = |m: ui_common::editor::Mods| gpui::Modifiers {
        control: m.ctrl,
        shift: m.shift,
        alt: m.alt,
        ..Default::default()
    };
    let now = model.read(cx).now();
    for s in synth {
        match s {
            Synth::Move { x, y } => {
                let pressed = model.read(cx).ed.is_dragging().then_some(MouseButton::Left);
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: at(x, y),
                        pressed_button: pressed,
                        modifiers: Default::default(),
                    }),
                    cx,
                );
            }
            Synth::Down { x, y, button, mods } => {
                let b = if button == EdButton::Middle {
                    MouseButton::Middle
                } else {
                    MouseButton::Left
                };
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: b,
                        position: at(x, y),
                        modifiers: gm(mods),
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
            }
            Synth::Up { x, y } => {
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: at(x, y),
                        modifiers: Default::default(),
                        click_count: 1,
                    }),
                    cx,
                );
            }
            Synth::Wheel { x, y, dx, dy, mods } => {
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: at(x, y),
                        delta: ScrollDelta::Pixels(point(px(-dx), px(-dy))),
                        modifiers: gm(mods),
                        ..Default::default()
                    }),
                    cx,
                );
            }
            Synth::FocusNote => {
                // A field in a hidden tab cannot take keys: bring the Notes tab forward first.
                let dock = ws.read(cx).dock.clone();
                let id = PanelId::from(notes.entity_id());
                dock.update(cx, |d, cx| d.select_panel(id, window, cx));
                let note = notes.read(cx).note.clone();
                note.update(cx, |s, cx| s.focus(window, cx));
            }
            Synth::FocusTimeline => {
                let f = ws.read(cx).focus.clone();
                window.focus(&f, cx);
            }
            Synth::Key(k) => {
                let key = k.logical.clone().unwrap_or_default();
                let key = if key == " " { "space".to_string() } else { key };
                let keystroke = Keystroke {
                    modifiers: Default::default(),
                    key,
                    key_char: k.logical.clone(),
                };
                window.dispatch_event(
                    PlatformInput::KeyDown(KeyDownEvent {
                        keystroke,
                        is_held: false,
                        prefer_character_input: false,
                    }),
                    cx,
                );
            }
            Synth::Text(t) => {
                // What the platform does after an unhandled key: hand the text to the
                // focused element's input handler.
                let note = notes.read(cx).note.clone();
                if note.focus_handle(cx).is_focused(window) {
                    note.update(cx, |s, cx| s.replace_text_in_range(None, &t, window, cx));
                }
            }
            Synth::SetPlaying(on) => {
                model.update(cx, |m, cx| {
                    if on != m.ed.playing {
                        m.ed.toggle_play(now);
                    }
                    cx.notify();
                });
                if let Some(v) = &viewer {
                    v.update(cx, |v, cx| {
                        v.set_playing(on, now);
                        cx.notify();
                    });
                }
            }
            Synth::SetView {
                px_per_frame,
                left,
                top,
            } => model.update(cx, |m, cx| {
                m.ed.px_per_frame = px_per_frame;
                m.ed.left = left;
                m.ed.top = top;
                m.ed.revision += 1;
                cx.notify();
            }),
        }
    }
    let redraw = {
        let mut d = driver.borrow_mut();
        let d = d.as_mut().unwrap();
        d.note_text = notes.read(cx).note.read(cx).value().to_string();
        d.redraw()
    };
    match redraw {
        Redraw::Continuous => {
            window.refresh();
            window.on_next_frame(move |window, cx| bench_frame(ws, window, cx));
        }
        Redraw::WakeAfter(s) | Redraw::Playback(s) => {
            let playback = matches!(redraw, Redraw::Playback(_));
            window
                .spawn(cx, async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs_f64(s))
                        .await;
                    let _ = cx.update(|window, _| {
                        if playback {
                            window.refresh();
                        }
                        window.on_next_frame(move |window, cx| bench_frame(ws, window, cx));
                    });
                })
                .detach();
        }
        Redraw::Done => {
            let w = ws.read(cx);
            let v = w.viewer.as_ref().map(|v| v.read(cx));
            let specs = window.gpu_specs();
            let extra = serde_json::json!({
                "toolkit_version": "gpui-pre 0.3.14 (zed@f126950), gpui-component 0.11.0, wgpu 30",
                "display": ui_common::bench::display_server(),
                "adapter": specs.as_ref().map(|s| s.device_name.clone()),
                "driver": specs.as_ref().map(|s| s.driver_name.clone()),
                "software_rendered": specs.as_ref().map(|s| s.is_software_emulated),
                "window": [f32::from(window.viewport_size().width), f32::from(window.viewport_size().height)],
                "timeline_panel": [model.read(cx).ed.width, model.read(cx).ed.height],
                "pixels_per_point": window.scale_factor(),
                "viewer": v.map(|v| serde_json::json!({
                    "path": if v.full_copy { "copy: full 4K f16 readback + downscaled readback + RenderImage upload" } else { "copy: GPU downscale to panel size, readback, RenderImage upload to GPUI's atlas" },
                    "pattern_adapter": v.adapter,
                    "readback_size": [v.target.0, v.target.1],
                    "copy_ms": Stats::of(&v.copy_ms),
                    "frames_rendered": v.frames,
                })),
                "present_mode": "fifo (GPUI's X11/Wayland renderer always uses Fifo)",
            });
            let report = driver
                .borrow()
                .as_ref()
                .unwrap()
                .report("gpui", extra, None);
            if let Some(out) = &w.args.out {
                std::fs::write(out, serde_json::to_string_pretty(&report).unwrap())
                    .expect("write results");
            }
            println!("{}", serde_json::to_string(&report).unwrap());
            cx.quit();
        }
    }
}

/// Text for the notes panel, for tests.
pub fn note_text(ws: &Entity<Workspace>, cx: &App) -> String {
    ws.read(cx).notes.read(cx).note.read(cx).value().to_string()
}
