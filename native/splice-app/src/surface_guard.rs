//! The window's half of the submit gate ([`splice_render::SubmitGate`]).
//!
//! eframe reconfigures the window's surface while it handles a resize or scale-factor event,
//! while painting a frame whose surface reported itself suboptimal or out of date, and while
//! applying a size command a frame sent. wgpu fails such a configure ("Failed to wait for GPU to
//! come idle before reconfiguring the Surface") if the program monitor's render thread submits
//! work during it. [`Guarded`] runs eframe's event handler: for a `Resized` or
//! `ScaleFactorChanged` event, and for every handler call until two more frames have painted,
//! it raises the gate (which also waits for a submission already under way) before eframe
//! handles the call and clears it after. A frame that sees its size or scale change, or is about
//! to change it, marks the same window ([`SurfaceGuard::changed`]). Otherwise submissions are
//! never held.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use eframe::UserEvent;
use splice_app::full_screen::{Screen, Screens};
use splice_render::SubmitGate;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

/// Frames painted after a change during which surface configures may still happen (the frame
/// that changed, and one more after a "suboptimal" surface).
const FRAMES_AFTER_CHANGE: u64 = 2;

/// Shared by the event handler wrapper and the frames.
pub struct SurfaceGuard {
    gate: Arc<SubmitGate>,
    frames: AtomicU64,
    guard_until: AtomicU64,
    last_view: std::sync::Mutex<Option<(egui::Vec2, f32)>>,
}

impl SurfaceGuard {
    pub fn new(gate: Arc<SubmitGate>) -> Arc<SurfaceGuard> {
        Arc::new(SurfaceGuard {
            gate,
            frames: AtomicU64::new(0),
            guard_until: AtomicU64::new(0),
            last_view: std::sync::Mutex::new(None),
        })
    }

    /// The surface may be reconfigured from now until two more frames have painted. Raises the
    /// gate at once (the rest of this handler call may configure).
    pub fn changed(&self) {
        let until = self.frames.load(Ordering::Acquire) + FRAMES_AFTER_CHANGE;
        self.guard_until.fetch_max(until, Ordering::AcqRel);
        self.gate.raise();
    }

    /// At the start of each frame, before the application draws.
    pub fn begin_frame(&self, ctx: &egui::Context) {
        self.frames.fetch_add(1, Ordering::AcqRel);
        let view = (ctx.content_rect().size(), ctx.pixels_per_point());
        let mut last = self.last_view.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|v| v != view) {
            self.changed();
        }
        *last = Some(view);
        if self.guarding() {
            // Keep frames coming so the window closes.
            ctx.request_repaint();
        }
    }

    fn guarding(&self) -> bool {
        self.frames.load(Ordering::Acquire) < self.guard_until.load(Ordering::Acquire)
    }

    /// Runs one handler call of eframe's, gated when it may reconfigure the surface.
    fn around(&self, resize: bool, call: impl FnOnce()) {
        if resize {
            self.changed();
        }
        let gated = resize || self.guarding() || self.gate.is_raised();
        if gated {
            self.gate.raise();
        }
        call();
        if gated {
            self.gate.clear();
        }
    }
}

/// eframe's application handler, with its surface configures guarded.
pub struct Guarded<A> {
    pub inner: A,
    pub guard: Arc<SurfaceGuard>,
    /// The desktop's screens, for the full-screen picture's menu: only the event loop knows them.
    pub screens: Arc<Screens>,
}

fn list_screens(event_loop: &ActiveEventLoop, screens: &Screens) {
    let list = event_loop.available_monitors().enumerate().map(|(i, m)| Screen {
        name: m.name().unwrap_or_else(|| format!("Screen {}", i + 1)),
        position: m.position().into(),
        size: m.size().into(),
    });
    screens.set(list.collect());
}

impl<A: ApplicationHandler<UserEvent>> ApplicationHandler<UserEvent> for Guarded<A> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        list_screens(event_loop, &self.screens);
        self.inner.resumed(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
        let resize = matches!(event, WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. });
        let inner = &mut self.inner;
        self.guard.around(resize, || inner.window_event(event_loop, window_id, event));
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        let inner = &mut self.inner;
        self.guard.around(false, || inner.new_events(event_loop, cause));
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        let inner = &mut self.inner;
        self.guard.around(false, || inner.user_event(event_loop, event));
    }

    fn device_event(&mut self, event_loop: &ActiveEventLoop, device_id: DeviceId, event: DeviceEvent) {
        self.inner.device_event(event_loop, device_id, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let inner = &mut self.inner;
        self.guard.around(false, || inner.about_to_wait(event_loop));
        if self.screens.take_asked() {
            list_screens(event_loop, &self.screens);
        }
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.inner.suspended(event_loop);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.inner.exiting(event_loop);
    }

    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.inner.memory_warning(event_loop);
    }
}
