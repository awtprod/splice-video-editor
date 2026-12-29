//! The parts of the Export dialog and the preferences that say what an export will be: preset,
//! quality or bit rate with the size to expect, the encoder that will be used, Browse…

use egui::{RichText, Ui};

use crate::app::SpliceApp;
use crate::dialogs::{Dialog, FileBrowser, Purpose};
use crate::export::ExportSettings;
use crate::prefs::Prefs;
use crate::recipe::{BITS, PRESETS, SOUND_RATES, VideoRate, estimated_bytes, uses_rate};
use crate::theme;

/// `1 h 02 min`, `3 min 20 s`, `12 s`.
fn length_text(seconds: f64) -> String {
    let s = seconds.round().max(0.0) as u64;
    match s {
        3600.. => format!("{} h {:02} min", s / 3600, s % 3600 / 60),
        60.. => format!("{} min {:02} s", s / 60, s % 60),
        _ => format!("{s} s"),
    }
}

impl SpliceApp {
    /// File > Export…: the last export's folder and format, else the project's folder and
    /// ProRes 422 HQ.
    pub fn open_export_dialog(&mut self) {
        // An encoder installed since the last look is found, and one gone or changed is noticed.
        crate::encoders::forget_stale();
        let folder = self
            .prefs
            .last_folders
            .get(Purpose::ExportFile.key())
            .filter(|d| d.is_dir())
            .cloned()
            .unwrap_or_else(|| self.delivery_folder());
        let project = self.doc.project();
        let mut s = ExportSettings::new(&project.name, &folder);
        self.prefs.last_export.apply(&mut s, project);
        self.dialog = Some(Dialog::Export(Box::new(s), None));
    }

    /// Browse… beside the file: a file browser that comes back to the dialog.
    pub fn browse_export_file(&mut self, s: &ExportSettings) {
        let name = s.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let folder = s.path.parent().map(std::path::Path::to_path_buf);
        self.browse_from(Purpose::ExportFile, name, folder, Dialog::Export(Box::new(s.clone()), None));
    }

    /// Opens a file browser that hands its choice to `back` and returns there, chosen or not.
    fn browse_from(&mut self, purpose: Purpose, name: String, folder: Option<std::path::PathBuf>, back: Dialog) {
        self.open_file_dialog(purpose.clone());
        if let Some(Dialog::File(b)) = &mut self.dialog {
            if let Some(f) = folder.filter(|f| f.is_absolute()) {
                let mut dirs = vec![f];
                dirs.extend(self.prefs.last_folder.clone());
                **b = FileBrowser::new(purpose, dirs);
                b.find_places(self.prefs.recent_folders.clone());
            }
            b.name = name;
            b.back = Some(Box::new(back));
        }
    }

    /// Whether the captions are part of the picture.
    pub fn export_captions_row(&self, ui: &mut Ui, s: &mut ExportSettings) {
        ui.label("Captions");
        let any = self.doc.project().captions.iter().flatten().next().is_some();
        ui.add_enabled(any, egui::Checkbox::new(&mut s.burn_captions, "Burn captions in"))
            .on_hover_text("Make them part of the picture, as the program monitor shows them")
            .on_disabled_hover_text("This sequence has no captions.");
        ui.end_row();
    }

    /// The Preset row.
    pub fn export_preset_row(&self, ui: &mut Ui, s: &mut ExportSettings) {
        let project = self.doc.project();
        let l = ui.label("Preset");
        let now = PRESETS.iter().find(|p| p.matches(s, project)).map_or("Custom", |p| p.name);
        let shown = egui::ComboBox::from_id_salt("export-named").selected_text(now).width(320.0).show_ui(ui, |ui| {
            for p in &PRESETS {
                if ui.selectable_label(now == p.name, p.name).clicked() {
                    p.apply(s, project);
                    s.asked = None;
                }
            }
        });
        shown.response.labelled_by(l.id);
        ui.end_row();
    }

    /// The encoder, for a format that may have none here.
    pub fn export_encoder_row(&self, ui: &mut Ui, s: &ExportSettings) {
        if !crate::encoders::may_be_missing(&s.preset) {
            return;
        }
        ui.label("Encoder");
        match crate::encoders::state(&s.preset, self.prefs.ffmpeg.as_deref(), ui.ctx()) {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Checking what this computer has…").weak());
                });
            }
            Some(Ok(found)) => {
                let mut what = found.what;
                if let Some(c) = what.get_mut(..1) {
                    c.make_ascii_uppercase();
                }
                ui.label(what);
            }
            Some(Err(why)) => {
                ui.vertical(|ui| {
                    ui.set_max_width(470.0);
                    ui.add(egui::Label::new(RichText::new(why).small().color(theme::WARN)).wrap());
                });
            }
        }
        ui.end_row();
    }

    /// The Quality and Sound bit rate rows (H.264, HEVC and AV1).
    pub fn export_quality_rows(&self, ui: &mut Ui, s: &mut ExportSettings) {
        if !uses_rate(&s.preset) {
            return;
        }
        ui.label("Quality");
        ui.horizontal(|ui| {
            for (q, l) in
                [(VideoRate::High, "High"), (VideoRate::Standard, "Standard"), (VideoRate::Small, "Small file")]
            {
                ui.radio_value(&mut s.quality, q, l);
            }
            let set = matches!(s.quality, VideoRate::Bits(_));
            if ui.radio(set, "Bit rate").clicked() && !set {
                s.quality = VideoRate::Bits(16_000_000);
            }
            let mut mbit = s.quality.bits().unwrap_or(16_000_000) as f64 / 1e6;
            let range = *BITS.start() as f64 / 1e6..=*BITS.end() as f64 / 1e6;
            let drag = egui::DragValue::new(&mut mbit).range(range).speed(0.1).max_decimals(1).suffix(" Mb/s");
            if ui.add_enabled(set, drag).changed() {
                s.quality = VideoRate::Bits((mbit * 1e6).round() as u64);
            }
        });
        ui.end_row();
        ui.label("Size to expect");
        let selection: Vec<_> = self.selection.iter().cloned().collect();
        let seconds = crate::export::seconds(self.doc.project(), &selection, s);
        ui.label(match seconds.and_then(|t| Some((t, estimated_bytes(s, t)?))) {
            Some((t, bytes)) => {
                RichText::new(format!("About {:.0} MB for {}", (bytes as f64 / 1e6).max(1.0), length_text(t)))
            }
            None => match crate::export::span_range(self.doc.project(), s.span, &selection) {
                // (Nothing in the range: said as it is, not as a size that cannot be known.)
                Err(why) => RichText::new(why).color(theme::WARN),
                Ok(_) => RichText::new("Depends on the picture: set a bit rate to know it beforehand.").weak(),
            },
        });
        ui.end_row();
        let l = ui.label("Sound bit rate");
        let shown = egui::ComboBox::from_id_salt("export-sound-rate")
            .selected_text(format!("AAC, {} kb/s", s.sound_rate / 1000))
            .show_ui(ui, |ui| {
                for r in SOUND_RATES {
                    ui.selectable_value(&mut s.sound_rate, r, format!("{} kb/s", r / 1000));
                }
            });
        shown.response.labelled_by(l.id);
        ui.end_row();
    }

    /// The FFmpeg program, in the preferences; whether Browse… opened (this dialog then closes
    /// and comes back).
    pub fn ffmpeg_preference(&mut self, ui: &mut Ui, p: &mut Prefs) -> bool {
        let mut browse = false;
        ui.horizontal(|ui| {
            let l = ui.label("FFmpeg program");
            let mut text = p.ffmpeg.as_ref().map(|f| f.display().to_string()).unwrap_or_default();
            let edit = egui::TextEdit::singleline(&mut text).hint_text("the one on PATH").desired_width(300.0);
            if ui.add(edit).labelled_by(l.id).changed() {
                p.ffmpeg = Some(text.trim()).filter(|t| !t.is_empty()).map(Into::into);
            }
            browse = ui.button("Browse…").clicked();
        });
        ui.label(
            RichText::new("Used for H.264, HEVC and AV1 exports when this computer has no other encoder for them.")
                .small()
                .color(theme::MUTED),
        );
        if browse {
            let folder = p.ffmpeg.as_ref().and_then(|f| f.parent()).map(std::path::Path::to_path_buf);
            self.browse_from(Purpose::FfmpegProgram, String::new(), folder, Dialog::Preferences(Box::new(p.clone())));
        }
        browse
    }
}
