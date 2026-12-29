//! Where the panels are to begin with: with the assistant in a column of its own at the right, or
//! as an editor without one is laid out.

use egui::Ui;
use egui_dock::{DockState, NodeIndex};

use crate::app::{SpliceApp, Tab, default_layout};

/// The layout of the first start: the assistant at the right from top to bottom; the inspector and
/// its neighbours behind the source monitor, so that both monitors and the timeline keep their size.
pub fn with_assistant() -> DockState<Tab> {
    let mut d = DockState::new(vec![
        Tab::Source,
        Tab::Inspector,
        Tab::Text,
        Tab::Effects,
        Tab::Colour,
        Tab::Multicam,
        Tab::Markers,
        Tab::Captions,
        Tab::Mixer,
        Tab::SoundFx,
    ]);
    let s = d.main_surface_mut();
    let [work, _] = s.split_right(NodeIndex::root(), 0.77, vec![Tab::Assistant]);
    let [top, bottom] = s.split_below(work, 0.52, vec![Tab::Timeline]);
    s.split_right(top, 0.46, vec![Tab::Program]);
    s.split_left(bottom, 0.26, vec![Tab::Bins, Tab::Scopes, Tab::Queue]);
    d
}

/// The one the user last chose.
pub fn layout(classic: bool) -> DockState<Tab> {
    if classic { default_layout() } else { with_assistant() }
}

impl SpliceApp {
    /// Lays the panels out anew.
    pub fn lay_out(&mut self, classic: bool) {
        self.arrange(layout(classic), classic);
    }

    fn arrange(&mut self, dock: DockState<Tab>, classic: bool) {
        self.layout_before = Some((std::mem::replace(&mut self.dock, dock), self.prefs.classic));
        self.save_layout();
        if self.prefs.classic != classic {
            self.prefs.classic = classic;
            self.save_prefs();
        }
    }

    /// What was asked for while the panels were being drawn.
    pub(crate) fn after_panels(&mut self) {
        self.agent.view.alone = self.assistant_alone();
        if std::mem::take(&mut self.agent.view.hide) {
            self.hide_assistant();
        }
        if let Some(at) = self.to_front.take().and_then(|tab| self.dock.find_tab(&tab)) {
            let _ = self.dock.set_active_tab(at);
        }
    }

    /// Takes the assistant's column away: the other panels stay as they are, and it is a tab
    /// behind the inspector.
    pub fn hide_assistant(&mut self) {
        if let Some(at) = self.dock.find_tab(&Tab::Assistant) {
            self.dock.remove_tab(at);
        }
        match self.dock.find_tab(&Tab::Inspector).map(|at| at.node_path()) {
            Some(at) => {
                if let Ok(leaf) = self.dock.leaf_mut(at) {
                    leaf.tabs.push(Tab::Assistant);
                }
                self.save_layout();
                self.prefs.classic = true;
                self.save_prefs();
            }
            None => self.lay_out(true),
        }
        self.notify("The assistant is out of the way. Window > Show Assistant brings it back.");
    }

    /// Whether the assistant has a place of its own, and is not one of several tabs.
    pub fn assistant_alone(&self) -> bool {
        let leaf = self.dock.find_tab(&Tab::Assistant).and_then(|at| self.dock.leaf(at.node_path()).ok());
        leaf.is_some_and(|l| l.tabs.len() == 1)
    }

    pub(crate) fn workspace_menu(&mut self, ui: &mut Ui) {
        for (label, classic) in [("Workspace: with assistant", false), ("Workspace: classic", true)] {
            if ui.button(label).on_hover_text("Lays the panels out anew.").clicked() {
                self.lay_out(classic);
                ui.close();
            }
        }
        let back = ui.add_enabled(self.layout_before.is_some(), egui::Button::new("Workspace: as it was before"));
        if back.on_hover_text("The panels as they were until they were last laid out anew.").clicked() {
            if let Some((dock, classic)) = self.layout_before.take() {
                self.arrange(dock, classic);
            }
            ui.close();
        }
    }
}
