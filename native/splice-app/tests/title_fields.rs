//! A title filled in field by field, and lines with their own size and weight, through scripted
//! interface sessions on the software GPU; how the captions look in the picture, set in the
//! Captions panel; and an export with them burned in, chosen in the dialog and remembered.

mod common;

use common::gui::{gpu_app, harness, press, step_until, type_text};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use serde_json::{Map, Value, json};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::Command;
use splice_app::dialogs::Dialog;
use splice_app::program::Drawn;
use splice_model::edit::titles::TitlePatch;
use splice_model::schema::ClipKind;
use splice_model::{ClipId, FrameRate, Time};

/// A 1280×720 project at 25 frames a second with one title of four seconds, selected.
fn titled(name: &str, tab: Tab) -> Option<(Harness<'static, SpliceApp>, ClipId)> {
    titled_in(name, tab, 1600.0)
}

/// The same in a window of another width.
fn titled_in(name: &str, tab: Tab, width: f32) -> Option<(Harness<'static, SpliceApp>, ClipId)> {
    let (mut app, rs) = gpu_app(&common::scratch(name))?;
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Fields".into(), width: 1280, height: 720, rate }).unwrap();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    let id = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Title).unwrap().id.clone();
    app.show_tab(tab);
    let mut h = harness(app, Some(rs), [width, 1300.0]);
    settle(&mut h);
    Some((h, id))
}

fn style(h: &Harness<'_, SpliceApp>, id: &ClipId) -> Map<String, Value> {
    let clip = h.state().doc.project().clip(id).cloned().unwrap();
    clip.title_style.as_ref().and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn text(h: &Harness<'_, SpliceApp>, id: &ClipId) -> String {
    h.state().doc.project().clip(id).unwrap().title.clone().unwrap()
}

fn caption_style(h: &Harness<'_, SpliceApp>) -> Option<Value> {
    h.state().doc.project().extra.get("captionStyle").cloned()
}

fn depth(h: &Harness<'_, SpliceApp>) -> usize {
    h.state().doc.editor.undo_depth()
}

/// Steps until the paused monitor shows the playhead's frame of the project as it is now.
fn settle(h: &mut Harness<'_, SpliceApp>) {
    h.step();
    step_until(h, "the program monitor", |a| {
        a.program.last != Drawn::Waiting && a.program.renderer.shown() == Some((a.doc.editor.time, false))
    });
    h.step();
    h.step();
}

/// Brings the control labelled `label` into view and clicks it.
fn click(h: &mut Harness<'_, SpliceApp>, label: &str) {
    h.get_by_label(label).scroll_to_me();
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label(label).click();
    for _ in 0..3 {
        h.step();
    }
}

/// Types `value` over what the field labelled `label` holds.
fn fill(h: &mut Harness<'_, SpliceApp>, label: &str, value: &str) {
    click(h, label);
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, value);
}

fn leave(h: &mut Harness<'_, SpliceApp>) {
    press(h, Modifiers::NONE, Key::Tab);
    h.step();
    h.step();
}

#[test]
fn a_template_is_filled_in_field_by_field() {
    let Some((mut h, id)) = titled("title-fields", Tab::Inspector) else { return };
    assert!(h.query_by_label("Name").is_none() && h.query_by_label("Text").is_some());
    let before = depth(&h);
    click(&mut h, "Looks");
    click(&mut h, "Name and role");
    assert_eq!(depth(&h), before + 1, "one edit");
    assert_eq!(text(&h, &id), "Your title", "the text stays");
    assert!(h.query_by_label("Text").is_none(), "its fields are there instead");
    fill(&mut h, "Name", "Ada Lovelace");
    assert_eq!(depth(&h), before + 1, "nothing while typing");
    leave(&mut h);
    assert_eq!((text(&h, &id).as_str(), depth(&h)), ("Ada Lovelace", before + 2), "one edit");
    fill(&mut h, "Role", "Mathematician");
    // The last field has the lines after it too.
    press(&mut h, Modifiers::NONE, Key::Enter);
    type_text(&mut h, "London");
    leave(&mut h);
    assert_eq!((text(&h, &id).as_str(), depth(&h)), ("Ada Lovelace\nMathematician\nLondon", before + 3));
    fill(&mut h, "Name", "Ada");
    leave(&mut h);
    assert_eq!(text(&h, &id), "Ada\nMathematician\nLondon", "the others stay");
    // Another look has the whole text in one field again; the look saved from this one keeps
    // its fields.
    let clip = h.state().doc.project().clip(&id).cloned().unwrap();
    h.state_mut().save_title_look(&clip, "Ours").unwrap();
    click(&mut h, "Looks");
    click(&mut h, "Plain");
    assert!(style(&h, &id).is_empty() && h.query_by_label("Text").is_some() && h.query_by_label("Role").is_none());
    click(&mut h, "Looks");
    click(&mut h, "Ours");
    assert!(h.query_by_label("Role").is_some());
    let roll = TitlePatch::one("motion", "roll");
    h.state_mut().run(Command::SetTitle(id.clone(), Box::new(roll))).unwrap();
    h.step();
    h.step();
    assert!(h.query_by_label("Role").is_none() && h.query_by_label("Text").is_some(), "a roll has its whole text");
}

#[test]
fn a_field_leaves_room_for_the_others() {
    let Some((mut h, id)) = titled("title-field-room", Tab::Inspector) else { return };
    click(&mut h, "Looks");
    click(&mut h, "Name and role");
    let long = TitlePatch { text: Some(format!("A\n{}", "r".repeat(480))), ..Default::default() };
    h.state_mut().run(Command::SetTitle(id.clone(), Box::new(long))).unwrap();
    h.step();
    fill(&mut h, "Name", &"n".repeat(60));
    leave(&mut h);
    let now = text(&h, &id);
    assert_eq!(now, format!("{}\n{}", "n".repeat(19), "r".repeat(480)), "500 characters in all");
}

#[test]
fn lines_with_names_are_added_and_removed() {
    let Some((mut h, id)) = titled("title-more-lines", Tab::Inspector) else { return };
    let is_there = |h: &Harness<'_, SpliceApp>, label: &str| h.query_all_by_label(label).next().is_some();
    click(&mut h, "Line styles");
    assert!(!is_there(&h, "Add line"), "lines without names are those of the text");
    click(&mut h, "Looks");
    click(&mut h, "Name and role");
    let words = TitlePatch { text: Some("Ada\nMathematician\nLondon".into()), ..Default::default() };
    h.state_mut().run(Command::SetTitle(id.clone(), Box::new(words))).unwrap();
    h.step();
    h.step();
    let before = depth(&h);
    click(&mut h, "Add line");
    let (name, last) = (json!({"name": "Name"}), json!({"size": 65.0, "weight": 400.0}));
    let role = json!({"name": "Role", "size": 65.0, "weight": 400.0});
    let lines = |h: &Harness<'_, SpliceApp>| style(h, &id)["lines"].clone();
    assert_eq!((lines(&h), depth(&h)), (json!([name, role, last]), before + 1), "one edit, and it looks as the last");
    assert_eq!(text(&h, &id), "Ada\nMathematician\nLondon");
    // The new field has the third line now; what is typed in it as the button is used is kept.
    fill(&mut h, "Name", "Ada Lovelace");
    click(&mut h, "Remove line 2");
    assert_eq!((lines(&h), text(&h, &id).as_str()), (json!([name, last]), "Ada Lovelace\nLondon"));
    assert_eq!(depth(&h), before + 3, "the typed name, and the line gone with its text");
    assert!(!is_there(&h, "Role") && is_there(&h, "Name"));
    click(&mut h, "Remove line 2");
    assert_eq!((lines(&h), text(&h, &id).as_str()), (json!([name]), "Ada Lovelace"));
    assert!(!is_there(&h, "Remove line 1"), "one stays");
    // What is still being typed in the line that goes, goes with it.
    click(&mut h, "Add line");
    fill(&mut h, "Name of line 2", "Town");
    leave(&mut h);
    fill(&mut h, "Town", "Paris");
    assert_eq!(text(&h, &id), "Ada Lovelace", "not taken yet");
    click(&mut h, "Remove line 2");
    assert_eq!((lines(&h), text(&h, &id).as_str()), (json!([name]), "Ada Lovelace"));
}

#[test]
fn every_line_of_a_title_can_have_its_size_weight_and_name() {
    let Some((mut h, id)) = titled("title-lines", Tab::Inspector) else { return };
    let long = std::time::Duration::from_secs(600);
    splice_engine::fonts::fonts().wait(long).expect("the computer's fonts are read");
    let patch = TitlePatch { text: Some("One\nTwo".into()), ..Default::default() };
    h.state_mut().run(Command::SetTitle(id.clone(), Box::new(patch))).unwrap();
    h.step();
    let before = depth(&h);
    click(&mut h, "Line styles");
    assert_eq!((&style(&h, &id)["lines"], depth(&h)), (&json!([{}, {}]), before + 1));
    let two = |h: &Harness<'_, SpliceApp>| h.get_all_by_label("Line 2").count();
    assert!(two(&h) >= 2, "a size and a weight for each");
    let size = h.get_all_by_label("Line 2").find(|n| n.accesskit_node().role() == egui::accesskit::Role::SpinButton);
    size.expect("its size").click();
    for _ in 0..3 {
        h.step();
    }
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, "50");
    press(&mut h, Modifiers::NONE, Key::Enter);
    h.step();
    h.step();
    assert_eq!((&style(&h, &id)["lines"], depth(&h)), (&json!([{}, {"size": 50.0}]), before + 2));
    let weight = h.get_all_by_label("Line 2").find(|n| n.accesskit_node().role() == egui::accesskit::Role::ComboBox);
    weight.expect("its weight").click();
    for _ in 0..3 {
        h.step();
    }
    click(&mut h, "Bold");
    assert_eq!(style(&h, &id)["lines"], json!([{}, {"size": 50.0, "weight": 700.0}]));
    fill(&mut h, "Name of line 2", " Subtitle ");
    leave(&mut h);
    assert_eq!(style(&h, &id)["lines"], json!([{}, {"size": 50.0, "weight": 700.0, "name": "Subtitle"}]));
    assert_eq!(depth(&h), before + 4);
    assert!(h.query_by_label("Subtitle").is_some(), "it is a field now");
    click(&mut h, "Line styles");
    assert!(!style(&h, &id).contains_key("lines"), "off, nothing of them is left: {:?}", style(&h, &id));
}

#[test]
fn the_captions_look_is_set_in_their_panel_and_seen_in_the_monitor() {
    let Some((mut h, id)) = titled("caption-look", Tab::Captions) else { return };
    let cue = |h: &Harness<'_, SpliceApp>| {
        let layer = ClipId::from(splice_engine::captions::LAYER);
        h.state().program.renderer.placement(&layer).map(|p| p.ink)
    };
    assert!(cue(&h).is_none());
    h.state_mut().run(Command::AddCaption).unwrap();
    settle(&mut h);
    let plain = cue(&h).expect("it shows");
    assert!((plain[3] - 684.0).abs() <= 1.0, "5 % up: {plain:?}");
    assert_eq!(caption_style(&h), None, "nothing in a project that has no look for them");
    click(&mut h, "Look of the captions");
    let before = depth(&h);
    fill(&mut h, "From the edge", "10");
    leave(&mut h);
    settle(&mut h);
    assert_eq!(depth(&h), before + 1, "one edit");
    assert_eq!(caption_style(&h).unwrap()["captionMargin"], json!(10.0));
    assert_eq!(caption_style(&h).unwrap()["fontSize"], json!(5), "a whole style");
    let up = cue(&h).unwrap();
    assert!((up[3] - 648.0).abs() <= 1.0, "10 % up: {up:?}");
    click(&mut h, "Place");
    click(&mut h, "Top");
    settle(&mut h);
    let top = cue(&h).unwrap();
    assert!((top[1] - 72.0).abs() <= 1.0, "{top:?}");
    // A title's look, without its place and lines; the captions' own place stays.
    click(&mut h, "Looks");
    click(&mut h, "Lower third");
    let s = caption_style(&h).unwrap();
    assert_eq!((&s["fontSize"], &s["boxColor"], &s["captionPlace"]), (&json!(5.5), &json!("#101418"), &json!("top")));
    assert!(s.get("x").is_none() && s.get("y").is_none(), "{s}");
    assert!(style(&h, &id).is_empty(), "the title is as it was");
    click(&mut h, "Reset look");
    settle(&mut h);
    assert_eq!((caption_style(&h), cue(&h)), (None, Some(plain)), "as at first");
    // The look Plain is what captions look like by themselves; where they stand stays.
    click(&mut h, "Looks");
    click(&mut h, "Lower third");
    click(&mut h, "Looks");
    click(&mut h, "Plain");
    settle(&mut h);
    assert_eq!((caption_style(&h), cue(&h)), (None, Some(plain)));
    // Lines are as long as there is room for until somebody sets a limit.
    assert!(h.query_by_label("Characters").is_none());
    let before = depth(&h);
    click(&mut h, "Limit lines");
    assert_eq!((&caption_style(&h).unwrap()["captionChars"], depth(&h)), (&json!(42), before + 1));
    fill(&mut h, "Characters", "30");
    leave(&mut h);
    click(&mut h, "Looks");
    click(&mut h, "Plain");
    assert_eq!(caption_style(&h).unwrap()["captionChars"], json!(30.0), "it is the captions' own");
    click(&mut h, "Limit lines");
    assert_eq!(caption_style(&h), None);
}

#[test]
fn the_menus_of_a_narrow_panel_are_no_wider_than_it() {
    let Some((mut h, _)) = titled_in("caption-narrow", Tab::Captions, 1420.0) else { return };
    click(&mut h, "Look of the captions");
    for menu in ["Typeface", "Style"] {
        let right = h.get_all_by_label(menu).map(|n| n.rect().right()).fold(0.0, f32::max);
        assert!(right <= 1420.0, "{menu} ends at {right}");
    }
}

#[test]
fn the_scopes_measure_the_picture_without_the_captions() {
    let Some((mut h, id)) = titled("caption-scopes", Tab::Scopes) else { return };
    // A black picture with a white caption over it.
    let dark = TitlePatch { text: Some(".".into()), ..TitlePatch::one("color", "#000000") };
    h.state_mut().run(Command::SetTitle(id, Box::new(dark))).unwrap();
    settle(&mut h);
    let before = h.state().scopes.updates;
    h.state_mut().run(Command::AddCaption).unwrap();
    settle(&mut h);
    step_until(&mut h, "new scopes", |a| a.scopes.updates > before);
    let layer = ClipId::from(splice_engine::captions::LAYER);
    assert!(h.state().program.renderer.placement(&layer).is_some(), "it is on the monitor");
    let d = h.state().scopes.data.clone().expect("measured");
    let bright: u32 = d.histogram[3][d.levels as usize / 2..].iter().sum();
    assert_eq!((bright, d.samples > 0), (0, true));
}

#[test]
fn captions_are_burned_into_an_export_when_the_dialog_says_so() {
    let Some((mut h, _)) = titled("burn-captions", Tab::Captions) else { return };
    let dir = common::scratch("burn-captions-out");
    h.state_mut().open_export_dialog();
    h.step();
    h.step();
    let settings = |h: &Harness<'_, SpliceApp>| match &h.state().dialog {
        Some(Dialog::Export(s, _)) => (**s).clone(),
        _ => panic!("the export dialog"),
    };
    assert!(!settings(&h).burn_captions, "off by default");
    click(&mut h, "Burn captions in");
    assert!(!settings(&h).burn_captions, "there are none to burn");
    h.state_mut().dialog = None;
    h.state_mut().run(Command::AddCaption).unwrap();
    h.state_mut().open_export_dialog();
    h.step();
    h.step();
    click(&mut h, "Burn captions in");
    let mut s = settings(&h);
    assert!(s.burn_captions);
    s.path = dir.join("burned.mov");
    s.mixdown = splice_app::export::Mixdown::None;
    let folder = |dir: &std::path::Path| {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    h.state_mut().dialog = None;
    h.state_mut().run(Command::Export(Box::new(s.clone()))).unwrap();
    step_until(&mut h, "the export", |a| a.export.is_none());
    assert_eq!(folder(&dir), ["burned.mov"], "they are in the picture: no file beside it that nobody asked for");
    // Asked for, there is one; and without burning, the picture is clean.
    s.path = dir.join("clean.mov");
    s.burn_captions = false;
    h.state_mut().run(Command::Export(Box::new(s.clone()))).unwrap();
    step_until(&mut h, "the export", |a| a.export.is_none());
    s.path = dir.join("both.mov");
    s.burn_captions = true;
    s.caption_files = vec![splice_model::edit::captions::CaptionFile::Srt];
    h.state_mut().run(Command::Export(Box::new(s.clone()))).unwrap();
    step_until(&mut h, "the export", |a| a.export.is_none());
    assert_eq!(folder(&dir), ["both.mov", "both.srt", "burned.mov", "clean.mov", "clean.srt"]);
    let first = |name: &str| {
        let mut d = splice_media::VideoDecoder::open(dir.join(name), &Default::default()).expect("opens");
        let f = d.next_frame().expect("decodes").expect("a frame");
        // The middle of the picture's lower part, where the captions stand.
        let depth = f.layout.components[0].depth;
        let at = |x: u32, y: u32| f64::from(f.sample(0, x, y)) / f64::from((1u32 << depth) - 1);
        (640..690).flat_map(|y| (560..720).map(move |x| (x, y))).map(|(x, y)| at(x, y)).fold(0.0, f64::max)
    };
    assert!(first("burned.mov") > 0.8 && first("both.mov") > 0.8, "{}", first("burned.mov"));
    assert!(first("clean.mov") < 0.2, "{}", first("clean.mov"));
    // The next export starts from this choice, also after a restart.
    h.state_mut().dialog = None;
    h.state_mut().open_export_dialog();
    assert!(settings(&h).burn_captions);
    assert!(h.state().prefs.last_export.burn_captions);
    let said = splice_app::title_fonts::missing(h.state().doc.project(), true).expect("known");
    assert!(said.is_empty());
}

#[test]
fn the_captions_typeface_is_named_before_an_export_burns_them() {
    let Some((mut h, _)) = titled("caption-font", Tab::Captions) else { return };
    h.state_mut().run(Command::AddCaption).unwrap();
    let patch = TitlePatch { font: Some("Fancy Script".into()), ..Default::default() };
    h.state_mut().run(Command::CaptionStyle(Some(Box::new(patch)))).unwrap();
    let of = |a: &SpliceApp, burn: bool| splice_app::title_fonts::missing(a.doc.project(), burn);
    assert!(of(h.state(), false).is_some_and(|m| m.is_empty()), "not when they are not in the picture");
    step_until(&mut h, "the fonts", |a| of(a, true).is_some());
    assert_eq!(of(h.state(), true).unwrap().into_iter().collect::<Vec<_>>(), ["Fancy Script"]);
    settle(&mut h);
    let notes: Vec<String> = h.state().program.renderer.notices().iter().map(ToString::to_string).collect();
    assert_eq!(notes, ["captions: font \"Fancy Script\" is not available; DM Sans is used"]);
}
