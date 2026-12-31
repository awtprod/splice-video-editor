//! Saved looks for grades, and a grade written as a `.cube`.
//!
//! A look is what Copy grade copies (the colour with its keyframes) under a name, without the
//! tracks of its windows: they follow one file's picture. Every project has them: each is a file of
//! its own in the folder `looks` beside the preferences, named by its name. The first line is the
//! grade, the second its look LUT, which may be megabytes. So a look is written, replaced and
//! removed whole, and windows with the same settings do not write over each other's.
//!
//! A `.cube` holds one colour for each colour. So it takes the primary grade, the curves and the look
//! LUT as they are at the playhead, reading the Rec. 709 picture; what it cannot hold is said
//! when it is written, and in the file.

use std::fmt::Write as _;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};

use egui::Ui;
use serde::{Deserialize, Serialize};
use splice_engine::colour::{ChainCache, SourceLight};
use splice_model::schema::{Clip, ClipColor, ClipKind, Keyframe, Lut};
use splice_model::{ClipId, secondary, track};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::grade::{self, GradeCopy};
use crate::guard::Dest;
use crate::input_colour::{Reading, file_of};
use crate::system_clipboard::{Limited, field_limit};

/// Saved looks at the most, and a name's letters.
pub const MAX_LOOKS: usize = 100;
pub const MAX_NAME: usize = 60;
/// The largest file of one: the largest LUT there can be, twice.
const MAX_FILE: usize = 48 << 20;
/// Points of an exported cube along each side.
pub const POINTS: usize = 33;
/// Greys at which it is compared with the grade.
const GREYS: usize = 8192;

/// A grade the user has saved.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GradeLook {
    pub name: String,
    pub color: ClipColor,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<(String, Vec<Keyframe>)>,
    /// Its look LUT ([`load`]; not in a list).
    #[serde(skip)]
    pub lut: Option<Lut>,
}

/// The file of the look `name` (by a hash of it: a name may have letters a file's cannot).
fn file_of_look(folder: &Path, name: &str) -> PathBuf {
    // (FNV-1a.)
    let hash =
        name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
    folder.join(format!("{hash:016x}.look"))
}

/// The saved looks in `folder` by their names, without their LUTs. A file that is not one is left out.
pub fn list(folder: &Path) -> Vec<GradeLook> {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path());
    let mut looks: Vec<GradeLook> =
        files.filter(|f| f.extension().is_some_and(|e| e == "look")).filter_map(|f| list_one(folder, &f)).collect();
    looks.sort_by_cached_key(|l| (l.name.to_lowercase(), l.name.clone()));
    looks
}

fn list_one(folder: &Path, f: &Path) -> Option<GradeLook> {
    let mut line = String::new();
    std::io::BufReader::new(std::fs::File::open(f).ok()?).take(4 << 20).read_line(&mut line).ok()?;
    let look: GradeLook = serde_json::from_str(&line).ok()?;
    (!look.name.is_empty() && tidy(&look.name) == look.name && f == file_of_look(folder, &look.name)).then_some(look)
}

/// One saved look with its LUT. Its values are checked when it is applied, as any edit is.
pub fn load(folder: &Path, name: &str) -> Result<GradeLook, String> {
    let bad = |e: String| format!("The look {name} cannot be read: {e}. Remove it and save it again.");
    let file = match std::fs::File::open(file_of_look(folder, name)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(format!("There is no look called {name}.")),
        f => f.map_err(|e| bad(e.to_string()))?,
    };
    let mut text = String::new();
    file.take(MAX_FILE as u64 + 1).read_to_string(&mut text).map_err(|e| bad(e.to_string()))?;
    if text.len() > MAX_FILE {
        return Err(bad("it is too large".into()));
    }
    let (grade, lut) = text.split_once('\n').ok_or_else(|| bad("it is cut short".into()))?;
    let look: GradeLook = serde_json::from_str(grade).map_err(|e| bad(e.to_string()))?;
    let lut: Option<Lut> = serde_json::from_str(lut).map_err(|e| bad(e.to_string()))?;
    if look.name != name || name.is_empty() {
        return Err(bad("it is another one".into()));
    }
    if let Some((key, _)) = look.keys.iter().find(|(key, _)| !grade::is_grade_key(key)) {
        return Err(bad(format!("it has keyframes of {key}, which is not a grade's")));
    }
    Ok(GradeLook { lut, ..look })
}

/// Writes a look; `replace`: over the one of that name.
fn store(folder: &Path, look: &GradeLook, replace: bool) -> Result<(), String> {
    let name = &look.name;
    let json = |r: serde_json::Result<String>| r.map_err(|e| format!("The look could not be saved: {e}"));
    let text = json(serde_json::to_string(look))? + "\n" + &json(serde_json::to_string(&look.lut))? + "\n";
    if text.len() > MAX_FILE {
        return Err("The look could not be saved: it is too large.".into());
    }
    let at = file_of_look(folder, name);
    if !replace && at.exists() {
        if list_one(folder, &at).is_some() {
            return Err(taken(name));
        }
        // It is in no list, so the name is free to the person: what is there steps aside.
        let aside = at.with_extension("look-damaged");
        std::fs::rename(&at, aside).map_err(|e| format!("The look could not be saved: {e}"))?;
    }
    std::fs::create_dir_all(folder).map_err(|e| format!("The look could not be saved: {e}"))?;
    let dest = if replace { Dest::Replaces(at) } else { Dest::New(at) };
    // (A new one takes no place that was filled meanwhile.)
    crate::guard::publish(&dest, text.as_bytes()).map(|_| ()).map_err(|e| format!("The look could not be saved: {e}"))
}

fn taken(name: &str) -> String {
    format!("There is a look called {name} already.")
}

fn tidy(name: &str) -> String {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    name.trim_end().to_string()
}

/// A LUT as the text of a `.cube` that [`grade::parse_cube`] reads back, to the digits the picture
/// is drawn with (and never too large for it). `notes` are written as comments.
pub fn cube_text(title: &str, lut: &Lut, notes: &[String]) -> String {
    let clean = |s: &str| s.chars().filter(|c| !c.is_control() && *c != '"').collect::<String>();
    let mut out = String::new();
    for note in notes {
        let _ = writeln!(out, "# {}", clean(note));
    }
    let _ = writeln!(out, "TITLE \"{}\"", clean(title));
    let (kind, size, data) = match &lut.curve {
        Some(c) => ("1D", c.size, &c.data),
        None => ("3D", lut.size, &lut.data),
    };
    let _ = writeln!(out, "LUT_{kind}_SIZE {size}");
    let mut row = |name: &str, v: &[f64]| {
        out.push_str(name);
        for (c, end) in [' ', ' ', '\n'].into_iter().enumerate() {
            let v = v[c] as f32;
            // (Next to nothing would be a long row of zeros.)
            let _ = if v == 0.0 || v.abs() >= 1e-4 { write!(out, "{v}{end}") } else { write!(out, "{v:e}{end}") };
        }
    };
    row("DOMAIN_MIN ", &lut.domain_min.unwrap_or([0.0; 3]));
    row("DOMAIN_MAX ", &lut.domain_max.unwrap_or([1.0; 3]));
    data.as_chunks::<3>().0.iter().for_each(|v| row("", v));
    out
}

/// A clip's grade as a cube, and what is not in it.
#[derive(Debug)]
pub struct Cube {
    pub lut: Lut,
    /// What is left out or different, a sentence each; what matters most first.
    pub notes: Vec<String>,
}

/// The primary grade, curves and look of `clip` at its own time `local`; `input`: what it plays has
/// an input colour or LUT; `hdr`: that is an HDR picture by its own tag; `light`: it is graded in
/// light, before it becomes a Rec. 709 picture.
pub fn cube_of(clip: &Clip, (input, hdr, light): (bool, bool, bool), local: f64) -> Result<Cube, String> {
    let color = clip.color.clone().unwrap_or_default();
    if color.grade.as_ref().is_some_and(|g| g.bypass == Some(true)) {
        return Err("The clip's grade is bypassed. Switch Bypass off first.".into());
    }
    let mut own = clip.clone();
    own.color.iter_mut().for_each(|c| c.secondaries = None);
    let own = std::sync::Arc::new(own);
    let corrections: Vec<_> = secondary::list(clip).iter().filter(|s| s.enabled != Some(false)).collect();
    let Some(plan) = splice_engine::colour::plan(&own, &[], local) else {
        return Err(if corrections.is_empty() {
            "This clip has no grade to export.".into()
        } else {
            "This clip has only secondary corrections, and a cube cannot hold those.".into()
        });
    };
    let mix = plan.b.as_ref().map_or(0.0, |b| b.1 as f32);
    let chain = ChainCache::default().chain(&own, &plan, SourceLight::Sdr)?;
    let value = |i: usize| i as f32 / (POINTS - 1) as f32;
    let mut data = Vec::with_capacity(3 * POINTS.pow(3));
    for b in 0..POINTS {
        for g in 0..POINTS {
            for r in 0..POINTS {
                data.extend(chain.evaluate([value(r), value(g), value(b)], mix).map(f64::from));
            }
        }
    }
    if data.iter().any(|v| !v.is_finite()) {
        return Err("This grade has a curve that cannot be written as a cube.".into());
    }
    let mut notes = Vec::new();
    if !corrections.is_empty() {
        let names: Vec<String> = corrections.iter().map(|s| crate::secondaries::name_of(s)).collect();
        if splice_engine::secondary::hides(clip) {
            notes.push("WARNING: what the clip hides (a face, a number plate) is not hidden by a cube".to_string());
        }
        notes.push(format!("the secondary corrections ({}) are not in it", names.join(", ")));
    }
    if splice_engine::colour::key_times(clip).len() > 1 {
        notes.push("the grade's keyframes are not in it: it holds the grade at the playhead".into());
    }
    if input {
        notes.push(
            "it goes on the Rec. 709 picture, after the file's input colour or LUT, which is not in it; highlights over \
             white come out differently"
                .into(),
        );
    } else if hdr {
        notes.push(
            "it goes on the Rec. 709 picture, not on the file's own HDR picture; highlights over white come out \
             differently"
                .into(),
        );
    }
    if light {
        notes.push(
            "a log or HDR picture is graded in its light and a cube works on the finished picture: brightness, contrast, \
             tone and colour come out differently, in the middle tones too"
                .into(),
        );
    }
    // Half way between the points, and closely along the greys, where a LUT or a curve may have more
    // points than the cube.
    let flat: Vec<f32> = data.iter().map(|v| *v as f32).collect();
    let mut far = 0f32;
    let n = POINTS - 1;
    let between = (0..n.pow(3)).map(|i| [i % n, i / n % n, i / n / n].map(|i| (i as f32 + 0.5) / n as f32));
    for v in between.chain((0..=GREYS).map(|i| [i as f32 / GREYS as f32; 3])) {
        let (a, b) = (chain.evaluate(v, mix), splice_render::colour::trilinear(&flat, POINTS as u32, v));
        far = (0..3).map(|c| (a[c] - b[c]).abs()).fold(far, f32::max);
    }
    if far > 0.03 {
        notes.push(format!("some colours differ by {:.0} % or more, for the grade turns sharply there", far * 100.0));
    }
    let lut =
        Lut { size: POINTS as u32, data, domain_min: None, domain_max: None, curve: None, extra: Default::default() };
    Ok(Cube { lut, notes })
}

/// What is typed: a new look's name, or another one for the look `of`.
#[derive(Clone, Debug, PartialEq)]
pub struct Naming {
    of: Option<String>,
    text: String,
    /// The field has been given the keyboard.
    given: bool,
}

impl SpliceApp {
    fn looks_folder(&self) -> PathBuf {
        self.config_dir.join("looks")
    }

    /// The saved looks as they are on the disk, where another window may have changed them.
    pub(crate) fn read_looks(&mut self) {
        self.colour.looks = Some(list(&self.looks_folder()));
    }

    /// The saved looks, without their LUTs.
    pub fn looks(&mut self) -> &[GradeLook] {
        let folder = self.looks_folder();
        self.colour.looks.get_or_insert_with(|| list(&folder))
    }

    fn has_look(&mut self, name: &str) -> bool {
        self.looks().iter().any(|l| l.name == name)
    }

    /// Saves a clip's grade as `name`; `replace`: over the look of that name.
    pub(crate) fn save_look(&mut self, id: &ClipId, name: &str, replace: bool) -> Result<(), String> {
        let name = tidy(name);
        if name.is_empty() {
            return Err("Name the look first.".into());
        }
        let clip = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        let GradeCopy { color, keys } = grade::copy_grade(&clip);
        let mut color = grade::tidy(color).unwrap_or_default();
        track::drop_windows(&mut color);
        color.grade.iter_mut().for_each(|g| g.bypass = None);
        color.grade = color.grade.filter(|g| *g != Default::default());
        let kept = Clip { color: Some(color.clone()), ..(*clip).clone() };
        if !splice_engine::colour::has_colour_work(&kept, false) && secondary::list(&kept).is_empty() {
            return Err("This clip has no grade to save.".into());
        }
        self.read_looks();
        if !self.has_look(&name) && self.looks().len() >= MAX_LOOKS {
            return Err(format!("There are {MAX_LOOKS} saved looks: remove one first."));
        }
        let lut = color.lut.take().map(|l| (*l).clone());
        store(&self.looks_folder(), &GradeLook { name: name.clone(), color, keys, lut }, replace)?;
        self.read_looks();
        self.notify(format!("Saved the look {name}."));
        Ok(())
    }

    /// Puts a look on clips, in place of their grades (one undo step).
    pub(crate) fn apply_look(&mut self, ids: Vec<ClipId>, name: &str) -> Result<(), String> {
        let look = load(&self.looks_folder(), name)?;
        let mut color = look.color;
        color.lut = look.lut.map(grade::shared);
        let before = self.doc.project().clone();
        // (What comes out of hiding with the old grade is said last, and stays.)
        if !self.put_grade(ids, &GradeCopy { color: Some(color), keys: look.keys }, None)? {
            self.notify(format!("Put the look {name} on."));
        }
        self.note_unclicked(&before);
        Ok(())
    }

    /// Puts a grade on clips; `footage`: the file its tracks are of ([`track::footage`]). `true`: the
    /// user was told of something that was hidden and may be visible now.
    pub(crate) fn put_grade(
        &mut self,
        ids: Vec<ClipId>,
        g: &GradeCopy,
        footage: Option<String>,
    ) -> Result<bool, String> {
        // (A track is of one file's picture.)
        let mut still = g.clone();
        still.color.iter_mut().for_each(track::drop_windows);
        let p0 = self.doc.project().clone();
        let ids: Vec<ClipId> =
            ids.into_iter().filter(|i| p0.clip(i).is_some_and(|c| c.kind != ClipKind::Audio)).collect();
        if ids.is_empty() {
            return Err("Select picture clips to paste the grade on.".into());
        }
        let mut left = 0;
        self.edit(|p, c, _| {
            let mut next = p.to_project();
            for id in &ids {
                if let Some(i) = next.clips.position(id) {
                    let same = footage.is_some() && track::footage(p, &next.clips[i]) == footage;
                    let of_picture = splice_model::maps::has_picture(p, &next.clips[i]);
                    let mut clip = next.clips.make_mut(i);
                    grade::paste_grade(&mut clip, if same { g } else { &still });
                    if !of_picture {
                        left += splice_model::maps::take_off(&mut clip);
                    }
                }
            }
            splice_model::edit::commit(p, next, c)
        })?;
        // (Another correction may have the number of the one in hand.)
        self.secondaries.let_go();
        if left > 0 {
            self.notify(crate::clipboard::left_out(left).trim_start().to_string());
        }
        Ok(self.note_uncovered(&p0) || left > 0)
    }

    pub(crate) fn rename_look(&mut self, from: &str, to: &str) -> Result<(), String> {
        let to = tidy(to);
        if to.is_empty() {
            return Err("Name the look first.".into());
        }
        let folder = self.looks_folder();
        let look = load(&folder, from)?;
        if to != from {
            store(&folder, &GradeLook { name: to, ..look }, false)?;
            self.remove_look(from)?;
        }
        self.read_looks();
        Ok(())
    }

    fn remove_look(&mut self, name: &str) -> Result<(), String> {
        match std::fs::remove_file(file_of_look(&self.looks_folder(), name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("The look {name} could not be removed: {e}"))
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn delete_look(&mut self, name: &str) -> Result<(), String> {
        self.remove_look(name)?;
        self.read_looks();
        self.notify(format!("Removed the look {name}."));
        Ok(())
    }

    /// Writes a clip's grade at the playhead as a `.cube`; `replace`: the file whose replacement was
    /// confirmed.
    pub(crate) fn export_cube(&mut self, id: &ClipId, path: &Path, replace: Option<&Path>) -> Result<(), String> {
        let p = self.doc.project().clone();
        let clip = p.clip(id).cloned().ok_or("That clip is gone.")?;
        let read = Reading::of_clip(&p, &clip);
        let input = read.color.is_some() || read.lut.is_some();
        let hdr = file_of(&p, &clip).and_then(|m| self.known(m)?.tagged_hdr()).is_some();
        let light = read.color.is_some() || hdr;
        let cube = cube_of(&clip, (input, hdr, light), self.clip_local(&clip).as_secs_f64())?;
        let dest = match self.guard().check(path, None)? {
            Dest::Replaces(p) if !replace.is_some_and(|r| crate::guard::same_file(r, &p)) => {
                return Err(format!("{} already exists: confirm to replace it.", p.display()));
            }
            dest => dest,
        };
        let (Dest::New(at) | Dest::Replaces(at)) = &dest;
        let title = at.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let text = cube_text(&title, &cube.lut, &cube.notes);
        let at = crate::guard::publish(&dest, text.as_bytes())?;
        let mut said = format!("Wrote the grade to {}.", at.display());
        for note in &cube.notes {
            let mut letters = note.chars();
            let first = letters.next().into_iter().flat_map(char::to_uppercase);
            said.extend([' '].into_iter().chain(first).chain(letters).chain(['.']));
        }
        self.notify(said);
        Ok(())
    }

    /// The row of looks on the colour page.
    pub(crate) fn grade_looks_ui(&mut self, ui: &mut Ui, clip: &Clip) {
        ui.horizontal_wrapped(|ui| {
            self.grade_looks_menu(ui);
            match self.colour.naming.take() {
                None => {
                    if ui
                        .button("Save look…")
                        .on_hover_text("Keep this clip's grade under a name, for other clips and projects")
                        .clicked()
                    {
                        self.read_looks();
                        self.colour.naming = Some(Naming { of: None, text: String::new(), given: false });
                    }
                }
                Some(naming) => self.name_field(ui, clip, naming),
            }
            if ui
                .button("Export .cube…")
                .on_hover_text("Write the grade as it is at the playhead as a LUT for other programs and cameras")
                .clicked()
            {
                self.open_file_dialog(crate::dialogs::Purpose::ExportCube(clip.id.clone()));
            }
        });
    }

    fn grade_looks_menu(&mut self, ui: &mut Ui) {
        let mut ask = None;
        let looks = self.looks().to_vec();
        let menu = ui.menu_button("Looks", |ui| {
            if looks.is_empty() {
                ui.label("None saved yet.");
            }
            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                for l in &looks {
                    ui.horizontal(|ui| {
                        if ui.button(&l.name).clicked() {
                            let on = self.selection.iter().cloned().collect();
                            ask = Some(Command::ApplyLook(on, l.name.clone()));
                            ui.close();
                        }
                        let label = |r: &egui::Response, what: &str| {
                            let what = format!("{what} the look {}", l.name);
                            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &what));
                        };
                        let r = ui.small_button("Rename");
                        label(&r, "Rename");
                        if r.clicked() {
                            let (of, text) = (Some(l.name.clone()), l.name.clone());
                            self.colour.naming = Some(Naming { of, text, given: false });
                            ui.close();
                        }
                        let r = ui.small_button("×").on_hover_text("Remove");
                        label(&r, "Remove");
                        if r.clicked() {
                            ask = Some(Command::DeleteLook(l.name.clone()));
                        }
                    });
                }
            });
        });
        if menu.response.clicked() {
            self.read_looks();
        }
        menu.response.on_hover_text("Put a saved grade on the selected clips, in place of theirs");
        self.pending.extend(ask);
    }

    fn name_field(&mut self, ui: &mut Ui, clip: &Clip, mut naming: Naming) {
        let mut typed = Limited(&mut naming.text, MAX_NAME);
        let field = egui::TextEdit::singleline(&mut typed).hint_text("Name of the look");
        // Escape is the field's, not the shortcut that deselects the clip.
        let keys = egui::EventFilter { escape: true, ..field.get_event_filter() };
        let r = ui.add(field.event_filter(keys).desired_width(110.0));
        field_limit(ui.ctx(), r.id, MAX_NAME);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Name of the look"));
        if !naming.given {
            r.request_focus();
        }
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let replace = self.has_look(&tidy(&naming.text));
        let label = match &naming.of {
            Some(_) => "Rename",
            None if replace => "Replace",
            None => "Save",
        };
        if ui.button(label).clicked() || enter {
            let done = match &naming.of {
                Some(of) => self.run(Command::RenameLook { from: of.clone(), to: naming.text.clone() }),
                None => self.run(Command::SaveLook { clip: clip.id.clone(), name: naming.text.clone(), replace }),
            };
            if let Err(e) = done {
                self.notify_error(e);
                self.colour.naming = Some(Naming { given: false, ..naming });
            }
        } else if !ui.button("Cancel").clicked() && !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.colour.naming = Some(Naming { given: true, ..naming });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_looks_are_left_out_and_none_takes_the_place_of_another() {
        let dir = std::env::temp_dir().join(format!("splice-looks-{}", std::process::id()));
        let look = |name: &str, exposure: f64| GradeLook {
            name: name.into(),
            color: ClipColor { exposure: Some(exposure), ..Default::default() },
            ..Default::default()
        };
        assert!(list(&dir).is_empty());
        store(&dir, &look("Night / 夜", 1.0), false).unwrap();
        // Another window, which does not know of it, does not write over it.
        assert!(store(&dir, &look("Night / 夜", 2.0), false).unwrap_err().contains("already"));
        assert_eq!(load(&dir, "Night / 夜").unwrap(), look("Night / 夜", 1.0));
        store(&dir, &look("Night / 夜", 2.0), true).unwrap();
        assert_eq!(load(&dir, "Night / 夜").unwrap(), look("Night / 夜", 2.0));
        store(&dir, &look("Bad", 1.0), false).unwrap();
        let bad = file_of_look(&dir, "Bad");
        for text in ["", "{", "{}\nnull\n", "7\nnull\n"] {
            std::fs::write(&bad, text).unwrap();
            assert_eq!(list(&dir).iter().map(|l| &*l.name).collect::<Vec<_>>(), ["Night / 夜"], "{text}");
            assert!(load(&dir, "Bad").unwrap_err().contains("cannot be read"), "{text}");
        }
        // The file of one under another's name is neither.
        std::fs::copy(file_of_look(&dir, "Night / 夜"), &bad).unwrap();
        assert!(list(&dir).len() == 1 && load(&dir, "Bad").is_err());
        // Its name is free to the person, and what was there is kept beside it.
        let there = std::fs::read(&bad).unwrap();
        store(&dir, &look("Bad", 3.0), false).unwrap();
        assert_eq!(load(&dir, "Bad").unwrap(), look("Bad", 3.0));
        assert_eq!(std::fs::read(bad.with_extension("look-damaged")).unwrap(), there);
        assert_eq!(list(&dir).len(), 2);
        // One with no name, and one that would move the clip.
        std::fs::write(file_of_look(&dir, ""), "{}\nnull\n").unwrap();
        assert!(list(&dir).len() == 2 && load(&dir, "").is_err());
        let moves = GradeLook { keys: vec![("opacity".into(), Vec::new())], ..look("Moves", 1.0) };
        store(&dir, &moves, false).unwrap();
        assert!(load(&dir, "Moves").unwrap_err().contains("keyframes of opacity"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cube_is_read_back_as_it_was_written() {
        let of = |text: &str| grade::parse_cube(text, "t").unwrap();
        let data = "0.1 0.2 0.3\n-0.5 1.25 0.333333\n".repeat(4);
        let three = of(&format!("LUT_3D_SIZE 2\nDOMAIN_MIN -0.1 0 0\nDOMAIN_MAX 1.2 1 2\n{data}"));
        let one = of("LUT_1D_SIZE 3\n0 0 0\n0.7 0.5 0.3\n1 1 0.9\n");
        for lut in [three, one] {
            let text = cube_text("a \"b\"\nLUT_3D_SIZE 7", &lut, &["first\nLUT_3D_SIZE 9".into()]);
            let back = of(&text);
            let near = |a: &[f64], b: &[f64]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6);
            assert!(near(&back.data, &lut.data) && back.size == lut.size, "{text}");
            assert!(near(&back.domain_max.unwrap(), &lut.domain_max.unwrap()));
            assert_eq!(back.curve.map(|c| c.size), lut.curve.map(|c| c.size));
        }
    }
}
