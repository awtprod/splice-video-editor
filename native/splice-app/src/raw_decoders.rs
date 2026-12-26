//! File > RAW decoders…: what reads each camera RAW format on this computer, which version, and what
//! to install where nothing does; and a path of the user's own for each.
//!
//! Looking for them starts programs (Blackmagic's library is loaded once to ask its version) and
//! reads disks, so it runs on a thread, never on the interface's.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

use egui::{Id, RichText, Ui};
use splice_raw::vendor::{self, Resolved};

use crate::app::SpliceApp;
use crate::dialogs::{Dialog, Purpose};
use crate::theme;

/// The open window.
pub struct RawDecoders {
    pub found: Vec<Resolved>,
    /// The answer of the thread that looks, and why the last path was refused.
    looking: Option<Receiver<(Vec<Resolved>, Option<String>)>>,
    pub error: Option<String>,
    ctx: egui::Context,
}

impl RawDecoders {
    pub fn open(ctx: &egui::Context) -> RawDecoders {
        let mut w = RawDecoders { found: Vec::new(), looking: None, error: None, ctx: ctx.clone() };
        w.look(None);
        w
    }

    /// Looks again, once `save` (a decoder and its path; empty: forget it) is saved.
    pub fn look(&mut self, save: Option<(String, String)>) {
        let (to, from) = channel();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new().name("splice-raw-decoders".into()).spawn(move || {
            let error = save.and_then(|(id, path)| vendor::save_decoder_path(&id, &path).err()).map(|e| e.to_string());
            let all = vendor::BACKENDS.iter().filter(|b| b.configurable).map(|b| vendor::resolve(b.id)).collect();
            let _ = to.send((all, error));
            ctx.request_repaint();
        });
        match spawned {
            Ok(_) => self.looking = Some(from),
            Err(e) => self.error = Some(format!("Cannot look for decoders: {e}")),
        }
    }

    /// Whether everything has been looked for.
    pub fn ready(&self) -> bool {
        self.looking.is_none()
    }

    fn poll(&mut self) {
        if let Some((all, error)) = self.looking.as_ref().and_then(|l| l.try_recv().ok()) {
            (self.found, self.error, self.looking) = (all, error, None);
        }
    }
}

/// What reads a format, in a line.
pub fn line(r: &Resolved) -> String {
    let name = |p: &Option<PathBuf>| {
        p.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    };
    match (r.available, r.bridge().is_some()) {
        // (What is there and cannot be used has its reason under it.)
        (false, _) if r.sdk_path.is_some() => "Found, but it cannot be used".into(),
        (false, _) => "Not found".into(),
        (true, true) => {
            let version = r.version.as_deref().filter(|v| !v.is_empty()).unwrap_or("(version unknown)");
            format!("Ready: Blackmagic's library {version}")
        }
        (true, false) => format!("Ready: {}", name(&r.path)),
    }
}

/// What the window's buttons ask for.
enum Ask {
    Choose(String),
    Forget(String),
}

fn row(ui: &mut Ui, r: &Resolved, busy: bool, ask: &mut Option<Ask>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(&r.label).strong());
        ui.label(RichText::new(line(r)).color(if r.available { theme::TEXT } else { theme::MUTED }));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let b = ui.add_enabled(!busy, egui::Button::new("Choose…"));
            // Several rows have the same button: each says whose it is.
            b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !busy, format!("Choose for {}", r.label)));
            if b.clicked() {
                *ask = Some(Ask::Choose(r.id.clone()));
            }
            if r.configured_path.is_some() {
                let b = ui
                    .add_enabled(!busy, egui::Button::new("Find by itself"))
                    .on_hover_text("Forget the chosen path and look in the usual places");
                if b.clicked() {
                    *ask = Some(Ask::Forget(r.id.clone()));
                }
            }
        });
    });
    // Where it is: the library for Blackmagic RAW, the program for the others.
    let place = if r.bridge().is_some() { r.sdk_path.as_ref() } else { r.path.as_ref().or(r.sdk_path.as_ref()) };
    if let Some(p) = place {
        let p = p.display().to_string();
        ui.add(egui::Label::new(RichText::new(&p).small().color(theme::MUTED)).truncate()).on_hover_text(&p);
    }
    if let Some(p) = r.configured_path.as_ref().filter(|_| r.chosen_gone) {
        let instead = if r.available { " What was found by itself is used." } else { "" };
        let words = format!("The one you chose is not there any more: {p}.{instead}");
        ui.label(RichText::new(words).small().color(theme::WARN));
    }
    if let Some(g) = &r.guidance {
        ui.label(RichText::new(g).small());
    }
    ui.add_space(6.0);
}

impl SpliceApp {
    pub fn open_raw_decoders(&mut self, ctx: &egui::Context) {
        self.dialog = Some(Dialog::RawDecoders(Box::new(RawDecoders::open(ctx))));
    }

    pub(crate) fn raw_decoders_dialog(
        &mut self,
        ctx: &egui::Context,
        mut w: Box<RawDecoders>,
        keep: &mut bool,
    ) -> Dialog {
        w.poll();
        let mut ask = None;
        egui::Modal::new(Id::unique("raw-decoders")).show(ctx, |ui| {
            let size = ui.ctx().content_rect().size();
            ui.set_width((size.x * 0.7).clamp(420.0, 760.0));
            ui.heading("RAW decoders");
            ui.label(
                "CinemaDNG and Apple ProRes RAW are read by Splice itself. The formats below need the camera maker's own free software.",
            );
            ui.add_space(6.0);
            if let Some(e) = &w.error {
                ui.label(RichText::new(e).color(theme::WARN));
                ui.add_space(4.0);
            }
            // Its height at once, not a little more each frame: the buttons would move away under the
            // pointer once what was looked for is there.
            let high = (size.y * 0.6).max(160.0);
            egui::ScrollArea::vertical().min_scrolled_height(high).max_height(high).show(ui, |ui| {
                for r in &w.found {
                    row(ui, r, !w.ready(), &mut ask);
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Close").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    *keep = false;
                }
                if ui.add_enabled(w.ready(), egui::Button::new("Look again")).clicked() {
                    w.look(None);
                }
                if !w.ready() {
                    ui.spinner();
                    ui.label("Looking…");
                }
            });
        });
        match ask {
            Some(Ask::Forget(id)) => w.look(Some((id, String::new()))),
            Some(Ask::Choose(id)) => {
                *keep = false;
                self.open_file_dialog(Purpose::RawDecoder(id));
                if let Some(Dialog::File(b)) = &mut self.dialog {
                    b.back = Some(Box::new(Dialog::RawDecoders(w)));
                }
                return Dialog::About;
            }
            None => {}
        }
        Dialog::RawDecoders(w)
    }
}
