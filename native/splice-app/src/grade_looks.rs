//! Saved looks for grades, and a grade written as a `.cube`.
//!
//! A look is what Copy grade copies (the colour with its keyframes) under a name, without the
//! tracks of its windows: they follow one file's picture. Looks are in the preferences, so every
//! project has them. The look LUT of one may be megabytes, and the preferences are written often: it
//! is a `.cube` of its own in the folder `looks` beside them, named by what is in it.
//!
//! A `.cube` holds one colour for each colour. So it takes the primary grade, the curves and the look
//! LUT as they are at the playhead, reading the Rec. 709 picture; what it cannot hold is said
//! when it is written, and in the file.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use egui::Ui;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use splice_engine::colour::{ChainCache, SourceLight};
use splice_model::schema::{Clip, ClipColor, ClipKind, Keyframe, Lut};
use splice_model::{ClipId, secondary, track};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::grade::{self, GradeCopy};
use crate::guard::Dest;
use crate::input_colour::{Reading, file_of};
use crate::prefs::Prefs;
use crate::system_clipboard::{Limited, field_limit};

/// Saved looks at the most, and a name's letters.
pub const MAX_LOOKS: usize = 100;
pub const MAX_NAME: usize = 60;
/// Points of an exported cube along each side.
pub const POINTS: usize = 33;

/// A grade the user has saved.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GradeLook {
    pub name: String,
    pub color: ClipColor,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<(String, Vec<Keyframe>)>,
    /// The file of its look LUT in the folder `looks`, without `.cube`, and what the LUT is called.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lut: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lut_name: Option<String>,
}

/// The saved looks of a preferences file: the ones that can be read (one bad entry must not cost
/// the user the rest of the preferences). Their values are checked when one is applied, as any
/// edit is.
pub fn read<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<GradeLook>, D::Error> {
    let Value::Array(list) = Value::deserialize(d)? else { return Ok(Vec::new()) };
    let mut out: Vec<GradeLook> = Vec::new();
    for mut look in list.into_iter().filter_map(|v| serde_json::from_value::<GradeLook>(v).ok()) {
        look.name = tidy(&look.name);
        // (It becomes a file name.)
        look.lut = look.lut.filter(|l| (1..=40).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_hexdigit()));
        if out.len() < MAX_LOOKS && !look.name.is_empty() && !out.iter().any(|l| l.name == look.name) {
            out.push(look);
        }
    }
    Ok(out)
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

/// Where the look `name` is.
fn place(looks: &[GradeLook], name: &str) -> Result<usize, String> {
    looks.iter().position(|l| l.name == name).ok_or_else(|| format!("There is no look called {name}."))
}

/// A name for a file by what is in it (FNV-1a).
fn named(text: &str) -> String {
    let hash = |seed: u64| text.bytes().fold(seed, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
    format!("{:016x}{:08x}", hash(0xcbf2_9ce4_8422_2325), text.len())
}

/// A clip's grade as a cube, and what is not in it.
#[derive(Debug)]
pub struct Cube {
    pub lut: Lut,
    /// What is left out or different, a sentence each; what matters most first.
    pub notes: Vec<String>,
}

/// The primary grade, curves and look of `clip` at its own time `local`; `input`: what it plays has
/// an input colour or LUT; `hdr`: that is an HDR picture by its own tag.
pub fn cube_of(clip: &Clip, input: bool, hdr: bool, local: f64) -> Result<Cube, String> {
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
    // Half way between the points, where a cube is farthest from the grade.
    let flat: Vec<f32> = data.iter().map(|v| *v as f32).collect();
    let mut far = 0f32;
    for i in 0..(POINTS - 1).pow(3) {
        let n = POINTS - 1;
        let v = [i % n, i / n % n, i / n / n].map(|i| (i as f32 + 0.5) / n as f32);
        let (a, b) = (chain.evaluate(v, mix), splice_render::colour::trilinear(&flat, POINTS as u32, v));
        far = (0..3).map(|c| (a[c] - b[c]).abs()).fold(far, f32::max);
    }
    if far > 0.03 {
        notes.push(format!("some colours differ by up to {:.0} %, for the grade turns sharply there", far * 100.0));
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

    /// Saves a clip's grade as `name` (over the look of that name).
    pub(crate) fn save_look(&mut self, id: &ClipId, name: &str) -> Result<(), String> {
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
        let (mut lut, mut lut_name) = (None, None);
        if let Some(l) = color.lut.take() {
            let text = cube_text(&grade::lut_title(&l), &l, &[]);
            let file = named(&text);
            let path = self.looks_folder().join(format!("{file}.cube"));
            if !path.is_file() {
                crate::prefs::write_atomic(&path, text.as_bytes())
                    .map_err(|e| format!("The look's LUT could not be saved: {e}"))?;
            }
            (lut, lut_name) = (Some(file), Some(grade::lut_title(&l)));
        }
        let look = GradeLook { name: name.clone(), color, keys, lut: lut.clone(), lut_name };
        let kept = self.change_looks(|looks| match place(looks, &name) {
            Ok(i) => Ok(std::mem::replace(&mut looks[i], look).lut),
            Err(_) if looks.len() >= MAX_LOOKS => Err(format!("There are {MAX_LOOKS} saved looks: remove one first.")),
            Err(_) => {
                looks.push(look);
                Ok(None)
            }
        });
        if kept.is_err() {
            self.forget_lut(lut);
        }
        kept?;
        self.notify(format!("Saved the look {name}."));
        Ok(())
    }

    /// Changes the looks as they are on the disk, where another window may have changed them, and
    /// writes them; when that fails they are as before. Only then the LUT file goes that `change`
    /// says a look had: the preferences on the disk must not name one that is gone.
    fn change_looks(
        &mut self,
        change: impl FnOnce(&mut Vec<GradeLook>) -> Result<Option<String>, String>,
    ) -> Result<(), String> {
        let before = self.prefs.grade_looks.clone();
        self.take_kept_looks();
        let done = change(&mut self.prefs.grade_looks).and_then(|lut| {
            let written = self.prefs.save(&self.config_dir);
            written.map(|()| lut).map_err(|e| format!("The looks could not be saved for the next start: {e}"))
        });
        match done {
            Ok(lut) => {
                self.forget_lut(lut);
                Ok(())
            }
            Err(e) => {
                self.prefs.grade_looks = before;
                Err(e)
            }
        }
    }

    /// The looks as they are in the preferences on the disk: every change of them is written at once.
    pub(crate) fn take_kept_looks(&mut self) {
        if let Some(kept) = Prefs::kept(&self.config_dir) {
            self.prefs.grade_looks = kept.grade_looks;
        }
    }

    /// Removes a look's LUT file when no look has it any more.
    fn forget_lut(&self, lut: Option<String>) {
        let Some(lut) = lut.filter(|l| !self.prefs.grade_looks.iter().any(|k| k.lut.as_ref() == Some(l))) else {
            return;
        };
        let _ = std::fs::remove_file(self.looks_folder().join(format!("{lut}.cube")));
    }

    /// Puts a look on clips, in place of their grades (one undo step).
    pub(crate) fn apply_look(&mut self, ids: Vec<ClipId>, name: &str) -> Result<(), String> {
        let look = self.prefs.grade_looks[place(&self.prefs.grade_looks, name)?].clone();
        let mut color = look.color;
        if let Some(file) = &look.lut {
            let text = std::fs::read_to_string(self.looks_folder().join(format!("{file}.cube")))
                .map_err(|_| format!("The LUT of the look {name} is gone. Remove the look and save it again."))?;
            color.lut = Some(grade::shared(grade::parse_cube(&text, look.lut_name.as_deref().unwrap_or_default())?));
        }
        // (What comes out of hiding with the old grade is said last, and stays.)
        if !self.put_grade(ids, &GradeCopy { color: Some(color), keys: look.keys }, None)? {
            self.notify(format!("Put the look {name} on."));
        }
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
        self.edit(|p, c, _| {
            let mut next = p.to_project();
            for id in &ids {
                if let Some(i) = next.clips.position(id) {
                    let same = footage.is_some() && track::footage(p, &next.clips[i]) == footage;
                    grade::paste_grade(&mut next.clips.make_mut(i), if same { g } else { &still });
                }
            }
            splice_model::edit::commit(p, next, c)
        })?;
        // (Another correction may have the number of the one in hand.)
        self.secondaries.let_go();
        Ok(self.note_uncovered(&p0))
    }

    pub(crate) fn rename_look(&mut self, from: &str, to: &str) -> Result<(), String> {
        let to = tidy(to);
        if to.is_empty() {
            return Err("Name the look first.".into());
        }
        self.change_looks(|looks| {
            if to != from && place(looks, &to).is_ok() {
                return Err(format!("There is a look called {to} already."));
            }
            let i = place(looks, from)?;
            looks[i].name = to;
            Ok(None)
        })
    }

    pub(crate) fn delete_look(&mut self, name: &str) -> Result<(), String> {
        self.change_looks(|looks| Ok(looks.remove(place(looks, name)?).lut))?;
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
        let cube = cube_of(&clip, input, hdr, self.clip_local(&clip).as_secs_f64())?;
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
        let menu = ui.menu_button("Looks", |ui| {
            if self.prefs.grade_looks.is_empty() {
                ui.label("None saved yet.");
            }
            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                for l in &self.prefs.grade_looks {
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
        let label = match &naming.of {
            Some(_) => "Rename",
            None if place(&self.prefs.grade_looks, &tidy(&naming.text)).is_ok() => "Replace",
            None => "Save",
        };
        if ui.button(label).clicked() || enter {
            let done = match &naming.of {
                Some(of) => self.run(Command::RenameLook { from: of.clone(), to: naming.text.clone() }),
                None => self.run(Command::SaveLook { clip: clip.id.clone(), name: naming.text.clone() }),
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
    use serde_json::json;

    #[test]
    fn damaged_looks_are_left_out_and_the_other_preferences_stay() {
        let text = json!({"autosaveSeconds": 7, "gradeLooks": [
            {"name": "Good", "color": {"exposure": 1, "vibrance": 20}, "lut": "../../secret"},
            {"name": "Good", "color": {}}, {"name": " \n "}, 7, {"name": "Bad", "color": 5}, null
        ]});
        let p: crate::prefs::Prefs = serde_json::from_value(text).unwrap();
        assert_eq!((p.autosave_seconds, p.grade_looks.len()), (7, 1));
        let look = &p.grade_looks[0];
        assert!(look.color.vibrance == Some(20.0) && look.lut.is_none(), "no file but one of its own");
        let many: Vec<Value> = (0..300).map(|i| json!({"name": format!("n{i}")})).collect();
        let p: crate::prefs::Prefs = serde_json::from_value(json!({"gradeLooks": many})).unwrap();
        assert_eq!(p.grade_looks.len(), MAX_LOOKS);
        let p: crate::prefs::Prefs = serde_json::from_value(json!({"gradeLooks": "x"})).unwrap();
        assert!(p.grade_looks.is_empty());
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
