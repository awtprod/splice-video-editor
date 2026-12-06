//! The multicam viewer (see `multicam_ui`).

use egui::Ui;

use crate::app::SpliceApp;

impl SpliceApp {
    /// The multicam panel.
    pub fn multicam_ui(&mut self, _ui: &mut Ui) {}

    /// The multicam position and grid size to draw, when the panel is open on a multicam clip.
    pub fn multicam_ask(&mut self, _p: &splice_model::ValidProject) -> Option<(splice_engine::MulticamPosition, (u32, u32))> {
        None
    }
}
