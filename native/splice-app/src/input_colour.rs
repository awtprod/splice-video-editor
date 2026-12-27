//! The input colour of media items: what a picture was recorded in (a camera's log, HLG, PQ) or
//! a technical LUT, applied before any grade. One [`Reading`] says how an item's picture is
//! read; the source monitor, the bins' thumbnails and the timeline's filmstrips all use it, and
//! it is the rule the engine draws the program by (`splice_model::input_color::input_of`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{RichText, Ui};
use splice_media::{ColorInfo, ColorOverride, Matrix, Primaries, Transfer};
use splice_model::edit::project_ops::{MediaInput, set_media_inputs, takes_input};
use splice_model::input_color::{Input, InputColor, SPACES, asks, input_of, space_name};
use splice_model::schema::{Clip, Lut, Media};
use splice_model::{MediaId, Project};
use splice_render::colour::ColourChain;

use crate::app::SpliceApp;
use crate::clip_menu::MenuTarget;
use crate::commands::Command;
use crate::document::lexical;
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
    /// What the item says of a file that does not say it itself (its `colorMatrix`).
    pub untagged: ColorOverride,
    /// What it says over the file's own tag (`colorMatrixOverride`), where the program does.
    pub forced: ColorOverride,
    pub color: Option<InputColor>,
    pub lut: Option<Arc<Lut>>,
}

/// The item the picture clip `c` plays (a multicam clip: its angle's).
fn played<'a>(p: &'a Project, c: &Clip) -> Option<&'a Media> {
    let m = p.media_of(c)?;
    let angle = m.multicam.as_ref().and_then(|mc| {
        let i = c.multicam_angle.map_or(0, |i| i as usize).min(mc.angles.len().checked_sub(1)?);
        p.media_by_id(&mc.angles[i].media_id)
    });
    Some(angle.unwrap_or(m))
}

/// The item whose file the picture clip `c` plays (a subclip's: its parent).
pub(crate) fn file_of<'a>(p: &'a Project, c: &Clip) -> Option<&'a Media> {
    let m = played(p, c)?;
    Some(splice_engine::plan::media_chain(p, m).last().copied().unwrap_or(m))
}

impl Reading {
    /// The reading of `m` in `p` (a subclip without its own takes its parent's).
    pub fn of(p: &Project, m: &Media) -> Reading {
        let chain = splice_engine::plan::media_chain(p, m);
        let file = chain.last().copied().unwrap_or(m);
        let (untagged, forced) =
            (splice_engine::color_interpretation(file), splice_engine::forced_interpretation(file));
        let own_matrix = file.color_matrix.is_some();
        let (color, lut) = match input_of(chain) {
            Some(Input::Color(c)) => (Some(c.clone()), None),
            Some(Input::Lut(l)) => (None, Some(l.clone())),
            None => (None, None),
        };
        // (As the program reads a clip without a grade.)
        let forced = if own_matrix || lut.is_some() { forced } else { ColorOverride::default() };
        Reading { untagged, forced, color, lut }
    }

    /// The reading of the picture clip `c` plays (a multicam clip: its angle's).
    pub fn of_clip(p: &Project, c: &Clip) -> Reading {
        played(p, c).map_or_else(Reading::default, |m| Reading::of(p, m))
    }

    /// A decoded frame's colour as the item is read.
    pub fn color(&self, tagged: ColorInfo) -> ColorInfo {
        let c = splice_engine::read_as(tagged, &self.untagged, &self.forced);
        match &self.color {
            Some(i) => c.with_override(&splice_engine::input_reading(i, &tagged, &c)),
            None => c,
        }
    }

    /// The input LUT as the compositor runs it.
    pub fn chain(&self) -> Option<Arc<ColourChain>> {
        let input = Arc::new(splice_engine::colour::render_lut(self.lut.as_ref()?));
        input.valid().then(|| Arc::new(ColourChain { input: Some(input), clamp: true, ..Default::default() }))
    }

    /// What tells two readings apart (a LUT by its shared copy, which the reading keeps alive).
    fn key(&self) -> ([ColorOverride; 2], Option<(&str, bool)>, Option<usize>) {
        let color = self.color.as_ref().map(|c| (c.space.as_str(), c.full_range));
        ([self.untagged, self.forced], color, self.lut.as_ref().map(|l| Arc::as_ptr(l) as usize))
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

/// What `n` copies of a LUT take in a project file, in megabytes: about, and worked out only
/// where it is much.
fn lut_megabytes(l: &Lut, n: usize) -> usize {
    if l.data.len() * n < 500_000 {
        return 0;
    }
    // (A sample is a line of its own, set in six spaces further than here.)
    let one = serde_json::to_vec_pretty(l).map_or(0, |v| v.len() + 6 * l.data.len());
    one * n / 1_000_000
}

/// The input colour the file itself names, for a new media item.
pub fn detected(info: &ProbeInfo) -> Option<InputColor> {
    let space = info.recorded_as?;
    Some(InputColor { detected: true, full_range: info.full_range, ..InputColor::new(space) })
}

/// Whether a name in a project is the file `path` (relative ones are under `base`), however the
/// two are written: a project saved into another folder names the same file through `..`.
fn is_file(name: &str, path: &Path, base: Option<&Path>) -> bool {
    let name = Path::new(name.strip_prefix("file://").unwrap_or(name));
    lexical(path) == lexical(&base.map_or(name.to_path_buf(), |b| b.join(name)))
}

/// Whether `path` is one of the files `m` names (its original, or what stands in for it).
pub(crate) fn names(m: &Media, path: &Path, base: Option<&Path>) -> bool {
    [m.original_src.as_deref(), m.path.as_deref(), Some(&*m.src)]
        .into_iter()
        .flatten()
        .any(|n| !n.is_empty() && is_file(n, path, base))
}

/// Whether the file `path`, which `m` names, says what `m` was recorded in: a proxy the project
/// came with, standing in for its original, does not.
fn speaks(m: &Media, path: &Path, base: Option<&Path>) -> bool {
    let named = m.original_src.as_deref().is_some_and(|o| !o.is_empty() && o != m.src);
    !named || !is_file(&m.src, path, base) || m.path.as_deref().is_some_and(|n| is_file(n, path, base))
}

/// The tag at the right end of `room` (what a name leaves of its column): shortened to fit, and
/// left out where not even its start would.
pub(crate) fn paint_tag(ui: &Ui, tag: String, room: egui::Rect) {
    if room.width() < 24.0 {
        return;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(tag, egui::FontId::proportional(11.0), theme::MUTED);
    job.wrap = egui::text::TextWrapping::truncate_at_width(room.width());
    let g = ui.painter().layout_job(job);
    let at = egui::pos2(room.max.x - g.size().x, room.center().y - g.size().y / 2.0);
    ui.painter().galley(at, g, theme::MUTED);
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
        let mut ask: Vec<(MediaId, PathBuf)> = Vec::new();
        let mut input = |m: &Media| {
            let info = self.known(m);
            match (choice, &lut) {
                (_, Some(l)) => MediaInput::Lut(l.clone()),
                (InputChoice::Space(s), _) => MediaInput::Color(InputColor {
                    full_range: info.is_some_and(|i| i.full_range),
                    ..InputColor::new(s)
                }),
                _ => match (self.original(m), &m.input_color) {
                    (Some(info), _) => detected(info).map_or(MediaInput::Clear, MediaInput::Color),
                    // A file that is not there, or not read yet: what it said before stands.
                    (None, Some(c)) if c.detected => MediaInput::Color(c.clone()),
                    _ => match self.resolve_media(m).filter(|f| !f.proxy) {
                        Some(f) => {
                            ask.push((m.id.clone(), f.path));
                            MediaInput::Ask
                        }
                        None => MediaInput::Clear,
                    },
                },
            }
        };
        let inputs: Vec<(MediaId, MediaInput)> = items.iter().map(|m| (m.id.clone(), input(m))).collect();
        self.edit(|p, c, _| set_media_inputs(p, &inputs, c))?;
        let unread = ask.len();
        for (id, path) in ask {
            self.prober.probe(path, Some(id));
        }
        let what = match (choice, &lut) {
            (_, Some(l)) => format!("LUT {}", crate::grade::lut_title(l)),
            (InputChoice::Space(s), _) => space_name(s).unwrap_or(s).to_string(),
            _ => {
                let named = inputs.iter().filter(|(_, i)| matches!(i, MediaInput::Color(_))).count();
                let unread = if unread > 0 { format!("; {unread} still being read") } else { String::new() };
                format!("Automatic ({named} of {} files name their camera colour{unread})", inputs.len())
            }
        };
        let n = inputs.len();
        let left = ids.len().saturating_sub(n);
        let left = if left > 0 { format!("; {left} without a colour of their own left alone") } else { String::new() };
        let size = lut.as_ref().map(|l| lut_megabytes(l, n)).filter(|mb| *mb >= 20);
        let size = size
            .map_or(String::new(), |mb| format!(" Each item holds a copy in the project file: about {mb} MB of it."));
        let p = self.doc.project();
        let shift = inputs.iter().filter(|(id, _)| p.media_by_id(id).is_some_and(|m| self.shifts(m))).count();
        let shift = if shift > 0 {
            format!(" The colours of {shift} shift a little: the file names no colour matrix.")
        } else {
            String::new()
        };
        self.notify(format!("Input colour of {n} item{}: {what}{left}.{shift}{size}", if n == 1 { "" } else { "s" }));
        Ok(())
    }

    /// An item's input colour in words, and in one or two for a tag (`None`: nothing to say).
    pub(crate) fn input_text(&self, m: &Media) -> (String, Option<String>) {
        let p = self.doc.project();
        let short = |name: &str| name.split(['/', '(']).next().map(str::trim_end).unwrap_or(name).to_string();
        let tagged = self.known(m).and_then(|i| i.tagged_hdr());
        match input_of(splice_engine::plan::media_chain(p, m)) {
            Some(Input::Lut(l)) => (format!("LUT {}", crate::grade::lut_title(l)), Some("LUT".into())),
            Some(Input::Color(c)) if c.detected => {
                (format!("Automatic: {} (named in the file)", c.name()), Some(short(c.name())))
            }
            Some(Input::Color(c)) => (c.name().to_string(), Some(short(c.name()))),
            None if asks(m) => ("Automatic: the file has not been read yet".into(), None),
            None => match tagged {
                Some(t) => (format!("Automatic: {t} (the file's tag)"), Some(t.into())),
                None => ("Automatic".into(), None),
            },
        }
    }

    /// What is known of the file an item plays; `None` until it has been read (what is known is
    /// of the file before a relink then, or of the item's copy in another sequence).
    pub(crate) fn known(&self, m: &Media) -> Option<&ProbeInfo> {
        self.probed.get(&m.id).filter(|i| names(m, &i.path, self.doc.base_dir()))
    }

    /// Whether `m` still plays the file `path`, which was read for it.
    pub(crate) fn plays(&self, m: &Media, path: &Path) -> bool {
        names(m, path, self.doc.base_dir()) || self.resolve_media(m).is_some_and(|f| f.path == path)
    }

    /// [`SpliceApp::known`]; `None` too while a proxy the project came with stands in for the
    /// original, which a proxy has nothing to say of.
    fn original(&self, m: &Media) -> Option<&ProbeInfo> {
        self.known(m).filter(|i| speaks(m, &i.path, self.doc.base_dir()))
    }

    /// Whether the item's chosen input colour reads a file that names no matrix with another one than
    /// Rec. 601, which Automatic reads it with (standard definition, mostly).
    fn shifts(&self, m: &Media) -> bool {
        let Some(tagged) = self.known(m).and_then(|i| i.thumb.as_ref()).map(|t| t.color) else { return false };
        let reading = Reading::of(self.doc.project(), m);
        if reading.color.as_ref().is_none_or(|c| c.detected) {
            return false;
        }
        let named = self.original(m).and_then(detected);
        let automatic = Reading { color: named, lut: None, ..reading.clone() }.color(tagged).matrix;
        automatic == Matrix::Bt601 && reading.color(tagged).matrix != automatic
    }

    /// What to know of an item's input colour: what the file says although the item is not read
    /// so (a project from before input colours, or a file replaced by another since), or that
    /// its colours shift.
    pub(crate) fn input_hint(&self, m: &Media) -> Option<String> {
        self.file_hint(m).or_else(|| {
            self.shifts(m).then(|| {
                "The file names no colour matrix, and this input colour brings its own: the colours shift a little. \
                 Automatic leaves them as they were."
                    .into()
            })
        })
    }

    fn file_hint(&self, m: &Media) -> Option<String> {
        let recorded = self.original(m)?.recorded_as;
        match (input_of(splice_engine::plan::media_chain(self.doc.project(), m)), recorded) {
            (None, Some(r)) => {
                Some(format!("The file says {}: choose Automatic to use it.", space_name(r).unwrap_or(r)))
            }
            (Some(Input::Color(c)), r) if c.detected && r != Some(&*c.space) => {
                let says =
                    r.map_or("no longer names a colour".into(), |r| format!("says {} now", space_name(r).unwrap_or(r)));
                Some(format!("The file {says}: choose Automatic to follow it."))
            }
            _ => None,
        }
    }

    /// Tells the items that had asked what the file `path`, now read, names, in the open
    /// sequence, those around it and their undo states.
    pub(crate) fn file_read(&mut self, path: &Path, info: &ProbeInfo) {
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let plays = |m: &Media| names(m, path, base.as_deref()) && speaks(m, path, base.as_deref());
        let color = detected(info);
        let mut changed = self.doc.editor.file_colour(&plays, color.as_ref());
        for nest in &mut self.doc.nests {
            changed |= nest.parent.file_colour(&plays, color.as_ref());
        }
        if changed {
            self.program_rerender();
        }
    }

    /// Reads the files that items inside the nests `new` picks out are still to ask: of a project
    /// just opened, of a paste (the files of the project's own items are read anyway).
    pub(crate) fn ask_in_nests(&mut self, new: &dyn Fn(&Media) -> bool) {
        fn add(p: &Project, out: &mut Vec<Arc<Media>>) {
            out.extend(p.media.iter().filter(|m| asks(m)).cloned());
            for n in p.media.iter().filter_map(|m| m.nested_project.as_deref()) {
                add(n, out);
            }
        }
        let mut items = Vec::new();
        for n in self.doc.project().media.iter().filter(|m| new(m)).filter_map(|m| m.nested_project.as_deref()) {
            add(n, &mut items);
        }
        for m in items {
            if let Some(f) = self.resolve_media(&m) {
                self.prober.probe(f.path, Some(m.id.clone()));
            }
        }
    }

    /// Reads the files again of items that play another one than in `before` (a relink undone
    /// or redone, another sequence opened): what is known of an item is of the file it plays.
    pub(crate) fn probe_moved(&mut self, before: &Project) {
        let p = self.doc.project().clone();
        for m in p.media.iter().filter(|m| before.media_by_id(&m.id).is_some_and(|b| b.src != m.src)) {
            if self.known(m).is_none()
                && let Some(f) = self.resolve_media(m)
            {
                self.prober.probe(f.path, Some(m.id.clone()));
            }
        }
    }

    /// The inputs a project of another application does not get, a line per media item used.
    pub fn inputs_not_carried(&self) -> Vec<String> {
        /// Of the items the clips of `p` play, and of those inside its multicam clips and nests.
        fn add(p: &Project, out: &mut Vec<String>) {
            let used: std::collections::HashSet<&MediaId> =
                p.clips.iter().filter_map(|c| c.media_id.as_ref()).collect();
            let angles: Vec<&MediaId> = (p.media.iter().filter(|m| used.contains(&m.id)))
                .flat_map(|m| m.multicam.iter().flat_map(|mc| mc.angles.iter().map(|a| &a.media_id)))
                .collect();
            for m in p.media.iter().filter(|m| used.contains(&m.id) || angles.contains(&&m.id)) {
                if let Some(n) = m.nested_project.as_deref() {
                    add(n, out);
                }
                let line = match input_of(splice_engine::plan::media_chain(p, m)) {
                    Some(Input::Color(c)) => format!("{}: its input colour ({}); set it there.", m.name, c.name()),
                    Some(Input::Lut(l)) => {
                        format!("{}: its input LUT ({}); set it there.", m.name, crate::grade::lut_title(l))
                    }
                    None => continue,
                };
                if !out.contains(&line) {
                    out.push(line);
                }
            }
        }
        let mut out = Vec::new();
        // A project is saved whole, whatever nest is open.
        let whole = self.doc.root_project().unwrap_or_else(|_| self.doc.project().clone());
        add(&whole, &mut out);
        out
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
            .on_hover_text(
                "Of the media file: every clip of it changes, here and in the sequences nested in this one. It comes before the grade.",
            );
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
            RichText::new(
                "Order: input colour or LUT, basic, wheels, curves, secondaries from the top down, look LUT.",
            )
            .small()
            .color(theme::MUTED),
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
