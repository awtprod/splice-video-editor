//! The input colour of media items: what a picture was recorded in (a camera's log, HLG, PQ) or
//! a technical LUT, applied before any grade. One [`Reading`] says how an item's picture is
//! read; the source monitor, the bins' thumbnails and the timeline's filmstrips all use it, and
//! it is the rule the engine draws the program by (`splice_model::input_color::input_of`).

use std::path::PathBuf;
use std::sync::Arc;

use egui::{RichText, Ui};
use splice_media::{ColorInfo, ColorOverride, Primaries, Transfer};
use splice_model::edit::project_ops::{MediaInput, set_media_inputs, takes_input};
use splice_model::input_color::{Input, InputColor, SPACES, input_of, space_name};
use splice_model::schema::{Clip, Lut, Media};
use splice_model::{MediaId, Project};
use splice_render::colour::ColourChain;

use crate::app::SpliceApp;
use crate::clip_menu::MenuTarget;
use crate::commands::Command;
use crate::probe::ProbeInfo;
use crate::theme;

/// What to put in the input slot of media items.
#[derive(Clone, Debug, PartialEq)]
pub enum InputChoice {
    /// What each file says for certain, else as it is tagged.
    Automatic,
    /// One of [`SPACES`], by id.
    Space(&'static str),
    /// A `.cube` file, copied into the project.
    Lut(PathBuf),
}

/// How a media item's picture is read before any grade.
#[derive(Clone, Debug, Default)]
pub struct Reading {
    /// The item's `colorMatrix`.
    pub matrix: ColorOverride,
    pub color: Option<InputColor>,
    pub lut: Option<Arc<Lut>>,
}

impl Reading {
    /// The reading of `m` in `p` (a subclip without its own takes its parent's).
    pub fn of(p: &Project, m: &Media) -> Reading {
        let chain = splice_engine::plan::media_chain(p, m);
        let matrix = crate::monitor::color_override(chain.last().and_then(|m| crate::monitor::media_matrix(m)));
        let (color, lut) = match input_of(chain) {
            Some(Input::Color(c)) => (Some(c.clone()), None),
            Some(Input::Lut(l)) => (None, Some(l.clone())),
            None => (None, None),
        };
        Reading { matrix, color, lut }
    }

    /// The reading of the picture clip `c` plays (a multicam clip: its angle's).
    pub fn of_clip(p: &Project, c: &Clip) -> Reading {
        let Some(m) = p.media_of(c) else { return Reading::default() };
        let angle = m.multicam.as_ref().and_then(|mc| {
            let i = c.multicam_angle.map_or(0, |i| i as usize).min(mc.angles.len().checked_sub(1)?);
            p.media_by_id(&mc.angles[i].media_id)
        });
        Reading::of(p, angle.unwrap_or(m))
    }

    /// A decoded frame's colour as the item is read.
    pub fn color(&self, tagged: ColorInfo) -> ColorInfo {
        let c = tagged.with_override(&self.matrix);
        match &self.color {
            Some(i) => c.with_override(&splice_engine::input_reading(i, &c)),
            None => c,
        }
    }

    /// The input LUT as the compositor runs it.
    pub fn chain(&self) -> Option<Arc<ColourChain>> {
        let input = Arc::new(splice_engine::colour::render_lut(self.lut.as_ref()?));
        input.valid().then(|| Arc::new(ColourChain { input: Some(input), clamp: true, ..Default::default() }))
    }

    /// What tells two readings apart (a LUT by its shared copy, which the reading keeps alive).
    fn key(&self) -> (ColorOverride, Option<(&str, bool)>, Option<usize>) {
        let color = self.color.as_ref().map(|c| (c.space.as_str(), c.full_range));
        (self.matrix, color, self.lut.as_ref().map(|l| Arc::as_ptr(l) as usize))
    }
}

impl PartialEq for Reading {
    fn eq(&self, o: &Reading) -> bool {
        self.key() == o.key()
    }
}
impl Eq for Reading {}
impl std::hash::Hash for Reading {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.key().hash(h);
    }
}

/// `color` with its signal shown as it was recorded: read as Rec. 709, no curve or colours turned.
pub fn raw_signal(color: ColorInfo) -> ColorInfo {
    color.with_override(&ColorOverride {
        primaries: Some(Primaries::Bt709),
        transfer: Some(Transfer::Bt709),
        ..Default::default()
    })
}

/// The input colour the file itself names, for a new media item.
pub fn detected(info: &ProbeInfo) -> Option<InputColor> {
    let space = info.recorded_as?;
    Some(InputColor { detected: true, full_range: info.full_range, ..InputColor::new(space) })
}

impl SpliceApp {
    /// Runs [`Command::SetInput`]: one undo step for every item.
    pub(crate) fn set_input(&mut self, ids: &[MediaId], choice: &InputChoice) -> Result<(), String> {
        let p = self.doc.project().clone();
        let items: Vec<&Arc<Media>> = p.media.iter().filter(|m| ids.contains(&m.id) && takes_input(m)).collect();
        if items.is_empty() {
            return Err("Choose picture files: sound has no colour, and RAW clips, sequences and multicam clips \
                        have their own."
                .into());
        }
        let lut = match choice {
            InputChoice::Lut(path) => Some(crate::grade::shared(crate::grade::read_cube(path)?)),
            _ => None,
        };
        let input = |m: &Media| {
            let info = self.probed.get(&m.id);
            match (choice, &lut) {
                (_, Some(l)) => MediaInput::Lut(l.clone()),
                (InputChoice::Space(s), _) => MediaInput::Color(InputColor {
                    full_range: info.is_some_and(|i| i.full_range),
                    ..InputColor::new(s)
                }),
                // An offline file cannot be asked again: what it said before stands.
                _ => match info.map_or_else(|| m.input_color.clone().filter(|c| c.detected), detected) {
                    Some(c) => MediaInput::Color(c),
                    None => MediaInput::Clear,
                },
            }
        };
        let inputs: Vec<(MediaId, MediaInput)> = items.iter().map(|m| (m.id.clone(), input(m))).collect();
        self.edit(|p, c, _| set_media_inputs(p, &inputs, c))?;
        let what = match (choice, &lut) {
            (_, Some(l)) => format!("LUT {}", crate::grade::lut_title(l)),
            (InputChoice::Space(s), _) => space_name(s).unwrap_or(s).to_string(),
            _ => {
                let named = inputs.iter().filter(|(_, i)| matches!(i, MediaInput::Color(_))).count();
                format!("Automatic ({named} of {} files name their camera colour)", inputs.len())
            }
        };
        let n = inputs.len();
        let left = ids.len().saturating_sub(n);
        let left = if left > 0 { format!("; {left} without a colour of their own left alone") } else { String::new() };
        self.notify(format!("Input colour of {n} item{}: {what}{left}.", if n == 1 { "" } else { "s" }));
        Ok(())
    }

    /// An item's input colour in words, and in one or two for a tag (`None`: nothing to say).
    pub(crate) fn input_text(&self, m: &Media) -> (String, Option<String>) {
        let p = self.doc.project();
        let short = |name: &str| name.split(['/', '(']).next().map(str::trim_end).unwrap_or(name).to_string();
        let tagged = self.probed.get(&m.id).and_then(|i| i.tagged_hdr());
        match input_of(splice_engine::plan::media_chain(p, m)) {
            Some(Input::Lut(l)) => (format!("LUT {}", crate::grade::lut_title(l)), Some("LUT".into())),
            Some(Input::Color(c)) if c.detected => {
                (format!("Automatic: {} (named in the file)", c.name()), Some(short(c.name())))
            }
            Some(Input::Color(c)) => (c.name().to_string(), Some(short(c.name()))),
            None => match tagged {
                Some(t) => (format!("Automatic: {t} (the file's tag)"), Some(t.into())),
                None => ("Automatic".into(), None),
            },
        }
    }

    /// What the file says although the item is not read so (a project from before input
    /// colours, or a file relinked since).
    pub(crate) fn input_hint(&self, m: &Media) -> Option<String> {
        let recorded = self.probed.get(&m.id)?.recorded_as?;
        let unset = input_of(splice_engine::plan::media_chain(self.doc.project(), m)).is_none();
        unset
            .then(|| format!("The file says {}: choose Automatic to use it.", space_name(recorded).unwrap_or(recorded)))
    }

    /// The inputs a project of another application does not get, a line per media item used.
    pub(crate) fn inputs_not_carried(&self) -> Vec<String> {
        let p = self.doc.project();
        let used = |m: &Media| p.clips.iter().any(|c| c.media_id.as_ref() == Some(&m.id));
        p.media
            .iter()
            .filter(|m| used(m))
            .filter_map(|m| match input_of(splice_engine::plan::media_chain(p, m))? {
                Input::Color(c) => Some(format!("{}: its input colour ({}); set it there.", m.name, c.name())),
                Input::Lut(l) => {
                    Some(format!("{}: its input LUT ({}); set it there.", m.name, crate::grade::lut_title(l)))
                }
            })
            .collect()
    }

    /// The menu of input colours for media items (nothing when none of them has one).
    pub(crate) fn input_menu(&mut self, ui: &mut Ui, ids: &[MediaId]) {
        let p = self.doc.project().clone();
        let items: Vec<Arc<Media>> =
            p.media.iter().filter(|m| ids.contains(&m.id) && takes_input(m)).cloned().collect();
        if items.is_empty() {
            ui.label(RichText::new("No picture files here.").color(theme::MUTED));
            return;
        }
        let all = |f: &dyn Fn(&Media) -> bool| items.iter().all(|m| f(m));
        let mut chosen = None;
        let auto = all(&|m| m.input_lut.is_none() && m.input_color.as_ref().is_none_or(|c| c.detected));
        if ui
            .radio(auto, "Automatic")
            .on_hover_text(
                "What the file says for certain, else as it is tagged. It is never guessed from the picture.",
            )
            .clicked()
        {
            chosen = Some(InputChoice::Automatic);
        }
        ui.separator();
        for (id, name) in SPACES {
            let on =
                all(&|m| m.input_lut.is_none() && m.input_color.as_ref().is_some_and(|c| c.space == id && !c.detected));
            if ui.radio(on, name).clicked() {
                chosen = Some(InputChoice::Space(id));
            }
        }
        ui.separator();
        let lut = items[0].input_lut.clone().filter(|_| all(&|m| m.input_lut == items[0].input_lut));
        let label = lut.as_ref().map_or("LUT…".to_string(), |l| format!("LUT… ({})", crate::grade::lut_title(l)));
        if ui.radio(lut.is_some(), label).on_hover_text("A technical .cube LUT instead of an input colour").clicked() {
            self.open_file_dialog(crate::dialogs::Purpose::InputLut(ids.to_vec()));
            ui.close();
        }
        if let Some(c) = chosen {
            self.pending.push(Command::SetInput(ids.to_vec(), c));
            ui.close();
        }
    }

    /// "Input colour" in the timeline's right-click menu: of the files the selected clips play.
    pub(crate) fn input_section(&mut self, ui: &mut Ui, target: &MenuTarget) {
        if target.clip.is_none() {
            return;
        }
        let p = self.doc.project().clone();
        let mut ids: Vec<MediaId> = Vec::new();
        for m in self.selection.iter().filter_map(|c| p.media_of(p.clip(c)?)).filter(|m| takes_input(m)) {
            if !ids.contains(&m.id) {
                ids.push(m.id.clone());
            }
        }
        if !ids.is_empty() {
            ui.separator();
            ui.menu_button("Input colour (every clip of the file)", |ui| self.input_menu(ui, &ids));
        }
    }

    /// The input colour of one item with its menu, for a panel's row.
    pub(crate) fn input_row(&mut self, ui: &mut Ui, m: &Media) {
        if !takes_input(m) {
            ui.label(RichText::new("Its own").color(theme::MUTED))
                .on_hover_text("RAW settings, or those of the sources inside it.");
            return;
        }
        let (text, _) = self.input_text(m);
        ui.menu_button(text, |ui| self.input_menu(ui, std::slice::from_ref(&m.id)))
            .response
            .on_hover_text("Of the media file: every clip of it changes. It comes before the grade.");
        if let Some(hint) = self.input_hint(m) {
            ui.add(egui::Label::new(RichText::new(hint).small().color(theme::WARN)).wrap());
        }
    }

    /// The colour panel's first row: what comes before the grade, and the order after it.
    pub(crate) fn colour_order_ui(&mut self, ui: &mut Ui, c: &Clip) {
        let Some(m) = self.doc.project().media_of(c).cloned().filter(|m| m.adjustment != Some(true)) else { return };
        ui.horizontal_wrapped(|ui| {
            ui.label("Input colour");
            self.input_row(ui, &m);
        });
        ui.label(
            RichText::new("Order: input colour or LUT, basic, wheels, curves, look LUT.").small().color(theme::MUTED),
        );
    }

    /// The source monitor's line on its picture's input: what it is, and a switch to the signal
    /// as recorded.
    pub(crate) fn source_input_ui(&mut self, ui: &mut Ui) {
        let p = self.doc.project().clone();
        let Some(m) = self.source.media.as_ref().and_then(|id| p.media_by_id(id)) else { return };
        let (text, tag) = self.input_text(m);
        if tag.is_none() || !takes_input(m) {
            return;
        }
        let mut raw = self.source.raw_signal;
        let tip = format!("Input colour: {text}. Shows the signal as it was recorded instead (this monitor only).");
        if ui.checkbox(&mut raw, "Raw signal").on_hover_text(tip).changed() {
            self.source.raw_signal = raw;
            self.source.redraw = true;
        }
    }
}
