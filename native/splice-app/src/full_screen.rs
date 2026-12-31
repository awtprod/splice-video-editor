//! The program picture alone on a screen, in a window of its own beside the editor.
//!
//! The window shows the monitor's own texture (nothing is drawn twice; the monitor is composed
//! at the screen's size while it is open) and is painted only when a new picture arrives, so a
//! second screen with another refresh rate does not hold the editor up. Keys pressed in it go
//! through the editor's keymap; Escape closes it. If it covers the editor, it says at its lower edge
//! that the picture is not the one asked for yet, as the editor does under the monitor.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui::{
    Align, Color32, Event, Key, Layout, Modifiers, Rect, RichText, Ui, UiBuilder, ViewportBuilder, ViewportId, pos2,
};

use crate::app::SpliceApp;
use crate::commands::Command;

/// A screen of the desktop, in the order the window system lists them.
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub name: String,
    /// Its place on the desktop and its size, in pixels.
    pub position: (i32, i32),
    pub size: (u32, u32),
}

/// The desktop's screens, listed by the event loop (`main.rs`) when asked.
#[derive(Default)]
pub struct Screens {
    list: Mutex<Vec<Screen>>,
    asked: AtomicBool,
}

impl Screens {
    /// Asks for the list again; it is there by the next frame or two.
    pub fn ask(&self) {
        self.asked.store(true, Ordering::Release);
    }

    /// Whether the list was asked for since the last time this was called.
    pub fn take_asked(&self) -> bool {
        self.asked.swap(false, Ordering::AcqRel)
    }

    pub fn set(&self, screens: Vec<Screen>) {
        *self.list.lock().unwrap_or_else(|e| e.into_inner()) = screens;
    }

    pub fn list(&self) -> Vec<Screen> {
        self.list.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// A key press: the key, where it is on the keyboard, and what was held.
pub type Press = (Key, Option<Key>, Modifiers);

/// What the window and the editor tell each other.
#[derive(Default)]
struct Shared {
    texture: Option<egui::TextureId>,
    aspect: f32,
    /// The window's size in pixels, once it is open.
    size: Option<(u32, u32)>,
    keys: Vec<Press>,
    leave: bool,
    /// When the pointer last moved over it (it is hidden when it rests).
    moved: f64,
    /// What is said over the picture.
    words: Option<&'static str>,
}

/// The full-screen picture's state in the editor.
#[derive(Default)]
pub struct FullScreen {
    pub screens: Arc<Screens>,
    /// Open, on the screen with this number (`None`: where the window system puts it).
    open: Option<Option<usize>>,
    shared: Arc<Mutex<Shared>>,
    /// Pictures presented when the window was last painted.
    painted: Option<u64>,
    /// Called before a window is made or goes (its surface is configured then: `surface_guard`).
    pub surface_changes: Option<Arc<dyn Fn()>>,
}

impl FullScreen {
    /// The window's identity (tests).
    pub fn viewport() -> ViewportId {
        ViewportId::from_hash_of("full screen picture")
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// The size the program is composed for while the window is open.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.open?;
        self.lock().size
    }

    /// A key pressed in the window: the editor takes it with its own.
    pub fn press(&self, key: Press) {
        self.lock().keys.push(key);
    }

    /// Keys pressed in the window since the last call.
    pub fn take_keys(&mut self) -> Vec<Press> {
        std::mem::take(&mut self.lock().keys)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&mut self, open: Option<Option<usize>>) {
        if open == self.open {
            return;
        }
        if let Some(f) = &self.surface_changes {
            f();
        }
        self.open = open;
        self.painted = None;
        *self.lock() = Shared::default();
    }
}

impl SpliceApp {
    /// Opens or closes the full-screen picture: on the screen used last if it is there, else on
    /// the editor's own.
    pub fn toggle_full_screen(&mut self) {
        if self.full_screen.is_open() {
            self.full_screen.set(None);
            return;
        }
        let screens = self.full_screen.screens.list();
        let known = self.prefs.full_screen_on.as_ref().and_then(|n| screens.iter().position(|s| &s.name == n));
        self.full_screen.set(Some(known.or_else(|| screen_at(&screens, self.window_centre))));
    }

    /// Opens the full-screen picture on screen `n` of the list, and remembers it.
    pub fn full_screen_on(&mut self, n: usize) {
        if let Some(s) = self.full_screen.screens.list().get(n) {
            self.prefs.full_screen_on = Some(s.name.clone());
            self.save_prefs();
        }
        self.full_screen.set(None);
        self.full_screen.set(Some(Some(n)));
    }

    /// The menu entries: one per screen when there are several.
    pub(crate) fn full_screen_menu(&mut self, ui: &mut Ui) {
        self.menu_item(ui, "Full-screen picture", crate::keymap::Action::FullScreen);
        self.full_screen.screens.ask();
        let screens = self.full_screen.screens.list();
        if screens.len() < 2 {
            return;
        }
        ui.menu_button("Full-screen picture on", |ui| {
            for (i, s) in screens.iter().enumerate() {
                if ui.button(format!("{} ({}×{})", s.name, s.size.0, s.size.1)).clicked() {
                    self.pending.push(Command::FullScreenOn(i));
                    ui.close();
                }
            }
        });
    }

    /// Shows the window while it is open, after the program picture was drawn.
    pub(crate) fn show_full_screen(&mut self, ctx: &egui::Context) {
        if let Some(r) = ctx.input(|i| i.viewport().outer_rect) {
            let c = r.center() * ctx.pixels_per_point();
            self.window_centre = Some((c.x as i32, c.y as i32));
        }
        let Some(screen) = self.full_screen.open else { return };
        let p = self.doc.project();
        let aspect = p.width as f32 / p.height.max(1) as f32;
        {
            let mut s = self.full_screen.lock();
            (s.texture, s.aspect) = (self.program.view.texture_id, aspect);
        }
        if std::mem::take(&mut self.full_screen.lock().leave) {
            self.full_screen.set(None);
            ctx.request_repaint();
            return;
        }
        let mut builder = ViewportBuilder::default()
            .with_title("Splice: program")
            .with_app_id(crate::about::APP_ID)
            .with_decorations(false)
            .with_fullscreen(true);
        if let Some(n) = screen {
            builder = builder.with_monitor(n);
        }
        let id = FullScreen::viewport();
        // That the picture is an old one is said under the monitor. Over the picture it is said
        // only where that cannot be seen: on another screen, which others may be looking at, there
        // is the picture and nothing else.
        let screens = self.full_screen.screens.list();
        let elsewhere = screen.zip(screen_at(&screens, self.window_centre)).is_some_and(|(a, b)| a != b);
        let words = if elsewhere { None } else { self.program.renderer.preparing() };
        if std::mem::replace(&mut self.full_screen.lock().words, words) != words {
            ctx.request_repaint_of(id);
        }
        let shared = self.full_screen.shared.clone();
        ctx.show_viewport_deferred(id, builder, move |ui, _| picture(ui, &shared));
        // Painted for a new picture, not with every frame of the editor.
        let presented = self.program.view.presented;
        if self.full_screen.painted.replace(presented) != Some(presented) {
            ctx.request_repaint_of(id);
        }
    }
}

/// The screen a point of the desktop is on.
fn screen_at(screens: &[Screen], at: Option<(i32, i32)>) -> Option<usize> {
    let (x, y) = at?;
    let within = |from: i32, len: u32, v: i32| v >= from && i64::from(v) < i64::from(from) + i64::from(len);
    screens.iter().position(|s| within(s.position.0, s.size.0, x) && within(s.position.1, s.size.1, y))
}

/// The window's contents: the picture as large as it goes, on black.
fn picture(ui: &mut Ui, shared: &Mutex<Shared>) {
    let ctx = ui.ctx().clone();
    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
    let area = ui.max_rect();
    let ppp = ctx.pixels_per_point();
    let size = fit(area.width(), area.height(), s.aspect);
    let pixels = ((size.0 * ppp).round() as u32, (size.1 * ppp).round() as u32);
    let mut wake = s.size.replace(pixels) != Some(pixels);
    ui.painter().rect_filled(area, 0.0, Color32::BLACK);
    if let Some(t) = s.texture {
        let rect = Rect::from_center_size(area.center(), egui::vec2(size.0, size.1));
        ui.painter().image(t, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
    if let Some(words) = s.words {
        let edge = UiBuilder::new().max_rect(area.shrink(12.0)).layout(Layout::bottom_up(Align::Min));
        let words = RichText::new(words).size(14.0).color(crate::theme::WARN);
        ui.scope_builder(edge, |ui| {
            egui::Frame::new().fill(Color32::from_black_alpha(180)).inner_margin(6.0).show(ui, |ui| ui.label(words))
        });
    }
    // Where windows cannot be opened it is drawn inside the editor's, which has the keys already.
    let own = ctx.viewport_id() != ViewportId::ROOT;
    ctx.input(|i| {
        for e in &i.events {
            match e {
                Event::Key { key: Key::Escape, pressed: true, .. } => s.leave = true,
                Event::Key { key, physical_key, pressed: true, modifiers, .. } if own => {
                    s.keys.push((*key, *physical_key, *modifiers));
                }
                Event::PointerMoved(_) => s.moved = i.time,
                _ => {}
            }
        }
        s.leave |= i.viewport().close_requested();
        wake |= s.leave || !s.keys.is_empty();
    });
    // A pointer at rest is in the way.
    const REST: f64 = 2.0;
    let rested = ctx.input(|i| i.time) - s.moved;
    if rested >= REST {
        ctx.set_cursor_icon(egui::CursorIcon::None);
    } else {
        ctx.request_repaint_after(Duration::from_secs_f64((REST - rested).max(0.01)));
    }
    if wake {
        ctx.request_repaint_of(ViewportId::ROOT);
    }
}

/// The largest `aspect`-shaped picture in `w`×`h`.
fn fit(w: f32, h: f32, aspect: f32) -> (f32, f32) {
    let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { 16.0 / 9.0 };
    if w / h.max(1.0) > aspect { (h * aspect, h) } else { (w, w / aspect) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One frame of the window with these events.
    fn frame(ctx: &egui::Context, shared: &Mutex<Shared>, events: Vec<Event>) {
        let id = FullScreen::viewport();
        let mut raw = egui::RawInput { viewport_id: id, events, ..Default::default() };
        raw.screen_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(2000.0, 1000.0)));
        raw.viewports.insert(id, Default::default());
        ctx.run_ui(raw, |ui| picture(ui, shared)).textures_delta.clear();
    }

    #[test]
    fn keys_go_to_the_editor_and_escape_leaves() {
        let ctx = egui::Context::default();
        let shared = Mutex::new(Shared { aspect: 16.0 / 9.0, ..Default::default() });
        let key =
            |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::SHIFT };
        frame(&ctx, &shared, vec![key(Key::Space), key(Key::I)]);
        {
            let s = shared.lock().unwrap();
            assert_eq!(s.keys, [(Key::Space, None, Modifiers::SHIFT), (Key::I, None, Modifiers::SHIFT)]);
            assert_eq!(s.size, Some((1778, 1000)), "as large as the window takes");
            assert!(!s.leave);
        }
        frame(&ctx, &shared, vec![key(Key::Escape)]);
        let s = shared.lock().unwrap();
        assert!(s.leave && s.keys.len() == 2, "Escape is the window's own");
    }

    #[test]
    fn the_editors_own_screen_is_found_by_its_place() {
        let screen = |name: &str, x: i32, w: u32| Screen { name: name.into(), position: (x, 0), size: (w, 1080) };
        let screens = [screen("a", 0, 1920), screen("b", 1920, 2560), screen("c", -1280, 1280)];
        assert_eq!(screen_at(&screens, Some((1919, 500))), Some(0));
        assert_eq!(screen_at(&screens, Some((1920, 500))), Some(1));
        assert_eq!(screen_at(&screens, Some((-5, 0))), Some(2));
        assert_eq!(screen_at(&screens, Some((0, 1080))), None);
        assert_eq!(screen_at(&screens, None), None, "Wayland does not say where a window is");
    }
}
