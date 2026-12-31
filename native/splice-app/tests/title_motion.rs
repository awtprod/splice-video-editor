//! Credit rolls and crawls through scripted interface sessions on the software GPU: a title made
//! a roll in the inspector, its long text from a file, its speed and the lengths that make it
//! even, its rest and ease, and a look put on it that leaves it rolling.

mod common;

use common::gui::{control, gpu_app, harness, press, shoot, step_until, type_text};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use serde_json::{Map, Value, json};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::keymap::Action;
use splice_app::program::Drawn;
use splice_model::edit::titles::TitlePatch;
use splice_model::schema::{Clip, ClipKind};
use splice_model::{ClipId, FrameRate, Time};

/// A 1280×720 project at 25 frames a second with one title of four seconds, selected.
fn titled(name: &str) -> Option<(Harness<'static, SpliceApp>, ClipId)> {
    let (mut app, rs) = gpu_app(&common::scratch(name))?;
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: "Credits".into(), width: 1280, height: 720, rate }).unwrap();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    let id = app.doc.project().clips.iter().find(|c| c.kind == ClipKind::Title).unwrap().id.clone();
    app.show_tab(Tab::Inspector);
    let mut h = harness(app, Some(rs), [1600.0, 1300.0]);
    settle(&mut h);
    Some((h, id))
}

fn clip(h: &Harness<'_, SpliceApp>, id: &ClipId) -> Clip {
    (*h.state().doc.project().clip(id).cloned().unwrap()).clone()
}

fn style(h: &Harness<'_, SpliceApp>, id: &ClipId) -> Map<String, Value> {
    clip(h, id).title_style.and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn frames(h: &Harness<'_, SpliceApp>, id: &ClipId) -> i64 {
    h.state().doc.project().frame_rate.frame_round(clip(h, id).duration)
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
    control(h, label).scroll_to_me();
    for _ in 0..4 {
        h.step();
    }
    control(h, label).click();
    for _ in 0..3 {
        h.step();
    }
}

fn set_number(h: &mut Harness<'_, SpliceApp>, label: &str, text: &str) {
    click(h, label);
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
    press(h, Modifiers::NONE, Key::Enter);
    h.step();
}

fn set(h: &mut Harness<'_, SpliceApp>, id: &ClipId, patch: TitlePatch) -> Result<(), String> {
    let done = h.state_mut().run(Command::SetTitle(id.clone(), Box::new(patch)));
    h.step();
    h.step();
    done
}

/// The speed the inspector says, pixels a frame.
fn speed(h: &Harness<'_, SpliceApp>) -> f64 {
    let field =
        h.get_all_by_label("Text speed").find(|n| n.accesskit_node().role() == egui::accesskit::Role::SpinButton);
    field.expect("the speed").accesskit_node().numeric_value().unwrap()
}

fn text(t: &str) -> TitlePatch {
    TitlePatch { text: Some(t.into()), ..Default::default() }
}

#[test]
fn a_title_becomes_a_roll_of_credits_from_a_file_that_goes_evenly() {
    let Some((mut h, id)) = titled("roll-inspector") else { return };
    let mut credits: Vec<String> = (0..300).map(|i| format!("Assistant number {i}\tSomebody Else {i}")).collect();
    credits.insert(0, "# Crew".into());
    let credits = credits.join("\n");
    // A title that stands still has no room for them.
    let why = set(&mut h, &id, text(&credits)).unwrap_err();
    assert!(why.contains("500"), "{why}");
    h.state_mut().inspector.title.text = None;
    h.step();
    assert!(h.query_by_label("Load text…").is_none());
    let before = depth(&h);
    click(&mut h, "Motion");
    click(&mut h, "Roll up");
    assert_eq!((&style(&h, &id)["motion"], depth(&h)), (&json!("roll"), before + 1), "one edit");
    let path = common::scratch("roll-file").join("credits.txt");
    std::fs::write(&path, format!("{}\r\n", credits.replace('\n', "\r\n"))).unwrap();
    assert!(h.query_by_label("Load text…").is_some());
    h.state_mut().run(Command::TitleText(id.clone(), path)).unwrap();
    h.step();
    assert_eq!((clip(&h, &id).title.as_deref(), depth(&h)), (Some(credits.as_str()), before + 2), "one edit");
    // Its first line names it, not all three hundred.
    assert!(h.query_by_label("Crew").is_some());
    // Far too fast in four seconds, and the speed is said.
    h.step();
    assert!(speed(&h) > 100.0 && h.query_by_label_contains("lines a second").is_some());
    // In two minutes it is not even yet; one of the lengths it offers is.
    let two = h.state().doc.project().frame_rate.frames(3000);
    let trim =
        Command::Trim { id: id.clone(), edge: splice_model::edit::Edge::End, at: two, ripple: false, linked: false };
    h.state_mut().run(trim).unwrap();
    h.step();
    h.step();
    let slow = speed(&h);
    assert!(slow.fract() != 0.0 && slow < 20.0, "{slow}");
    let offers: Vec<String> =
        h.query_all_by_label_contains("a frame").filter_map(|n| n.accesskit_node().label()).collect();
    let offer = offers.iter().find(|l| l.contains("px a frame")).expect("a slower one").clone();
    assert!(offer.contains(&format!("at {} px", slow.floor())), "{offer} for {slow}");
    let before = depth(&h);
    click(&mut h, &offer);
    assert_eq!((speed(&h), depth(&h)), (slow.floor(), before + 1), "one edit");
    assert!(frames(&h, &id) > 3000, "{offer}");
    // In the middle of it there are two columns on the monitor.
    h.state_mut().run(Command::Seek(Time::from_secs(60))).unwrap();
    settle(&mut h);
    shoot(&mut h, "title-roll");
    let corners = h.state().title_corners(&id).expect("on the monitor");
    let rect = h.state().program_rect.unwrap();
    assert!((corners[2].y - corners[0].y - rect.height()).abs() < 1.0, "as high as the frame");
    // Standing still again is refused as long as the text is.
    let why = set(&mut h, &id, TitlePatch::one("motion", "none")).unwrap_err();
    assert!(why.contains("500"), "{why}");
    assert_eq!(style(&h, &id)["motion"], "roll");
    set(&mut h, &id, text("The end")).unwrap();
    set(&mut h, &id, TitlePatch::one("motion", "none")).unwrap();
    assert!(h.query_by_label("Text speed").is_none());
}

#[test]
fn a_roll_rests_on_the_frame_and_keeps_rolling_under_another_look() {
    let Some((mut h, id)) = titled("roll-rest") else { return };
    set(&mut h, &id, TitlePatch::one("motion", "roll")).unwrap();
    assert!(h.query_by_label("Hold at the end").is_none() && h.query_by_label("Ease").is_none(), "off the frame");
    click(&mut h, "Ends on the frame");
    set_number(&mut h, "Hold at the end", "1.5");
    set_number(&mut h, "Ease", "0.4");
    set_number(&mut h, "Column gap", "6");
    set_number(&mut h, "Heading size", "150");
    let s = style(&h, &id);
    let of = |k: &str| s[k].as_f64().unwrap();
    assert_eq!((s["motionEnd"].as_bool(), of("motionHold"), of("motionEase")), (Some(true), 1.5, 0.4));
    assert_eq!((of("motionGap"), of("motionHeadSize")), (6.0, 150.0));
    // A saved look does not say how it moves, and putting one on leaves that alone.
    let c = clip(&h, &id);
    h.state_mut().save_title_look(&c, "Credits").unwrap();
    assert!(h.state().prefs.title_looks[0].style.keys().all(|k| !k.starts_with("motion")));
    click(&mut h, "Looks");
    click(&mut h, "Centre title");
    let now = style(&h, &id);
    assert_eq!((&now["motion"], &now["motionHold"], &now["fontSize"]), (&json!("roll"), &json!(1.5), &json!(12)));
    click(&mut h, "Motion");
    click(&mut h, "Crawl left");
    assert!(h.query_by_label("Column gap").is_none(), "a crawl has none");
    assert!(speed(&h) > 0.0);
}

#[test]
fn a_length_that_runs_into_the_next_clip_is_refused() {
    let Some((mut h, id)) = titled("roll-blocked") else { return };
    set(&mut h, &id, TitlePatch::one("motion", "roll")).unwrap();
    // The same title right after it, on its track.
    let mut p = h.state().doc.project().to_project();
    let mut next = clip(&h, &id);
    next.start = next.end();
    next.id = ClipId::from("next");
    p.clips.push(std::sync::Arc::new(next));
    h.state_mut().edit(|now, ctx, _| splice_model::edit::commit(now, p, ctx)).unwrap();
    h.state_mut().run(Command::Select(vec![id.clone()], SelectMode::Replace)).unwrap();
    let was = frames(&h, &id);
    let why = h.state_mut().run(Command::TitleLength(id.clone(), was + 50)).unwrap_err();
    assert!(why.contains("no room: the title would be 00:06:00 long") && why.contains("after 00:04:00"), "{why}");
    assert_eq!(frames(&h, &id), was);
    h.state_mut().run(Command::TitleLength(id.clone(), was - 50)).unwrap();
    assert_eq!(frames(&h, &id), was - 50);
    // Its length, wherever it starts.
    let next = ClipId::from("next");
    h.state_mut().run(Command::TitleLength(next.clone(), was + 50)).unwrap();
    assert_eq!(frames(&h, &next), was + 50);
}

#[test]
fn a_roll_is_typed_with_tabs_and_ctrl_tab_or_escape_leaves_it() {
    let Some((mut h, id)) = titled("roll-tabs") else { return };
    set(&mut h, &id, TitlePatch::one("motion", "roll")).unwrap();
    click(&mut h, "Text");
    let field = h.ctx.memory(|m| m.focused()).expect("the text has the keyboard");
    press(&mut h, Modifiers::COMMAND, Key::A);
    type_text(&mut h, "Director");
    press(&mut h, Modifiers::NONE, Key::Tab);
    // (A letter that is also a shortcut: the razor.)
    type_text(&mut h, "c.b");
    assert_eq!(h.ctx.memory(|m| m.focused()), Some(field), "it stays");
    let (clips, tool) = (h.state().doc.project().clips.len(), h.state().tool);
    press(&mut h, Modifiers::CTRL, Key::Tab);
    h.step();
    h.step();
    assert_eq!(clip(&h, &id).title.as_deref(), Some("Director\tc.b"));
    let next = h.ctx.memory(|m| m.focused());
    assert!(next.is_some() && next != Some(field), "the next control has the keyboard");
    assert_eq!((h.state().doc.project().clips.len(), h.state().tool), (clips, tool));
    click(&mut h, "Text");
    press(&mut h, Modifiers::NONE, Key::Tab);
    h.step();
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.step();
    assert_eq!(h.ctx.memory(|m| m.focused()), None);
    assert_eq!(clip(&h, &id).title.as_deref().map(|t| t.matches('\t').count()), Some(2));
    // In a title that stands still, Tab goes on as in any field.
    set(&mut h, &id, TitlePatch::one("motion", "none")).unwrap();
    click(&mut h, "Text");
    press(&mut h, Modifiers::NONE, Key::Tab);
    h.step();
    assert_ne!(h.ctx.memory(|m| m.focused()), Some(field));
    assert_eq!(clip(&h, &id).title.as_deref().map(|t| t.matches('\t').count()), Some(2));
}

#[test]
fn a_spreadsheet_s_cells_are_unquoted_from_a_file_and_the_clipboard() {
    let Some((mut h, id)) = titled("roll-cells") else { return };
    set(&mut h, &id, TitlePatch::one("motion", "roll")).unwrap();
    let path = common::scratch("roll-cells-file").join("credits.txt");
    std::fs::write(&path, b"Musik\t\"J\xfcrgens, Udo\"\r\n").unwrap();
    h.state_mut().run(Command::TitleText(id.clone(), path.clone())).unwrap();
    assert_eq!(clip(&h, &id).title.as_deref(), Some("Musik\tJürgens, Udo"));
    assert!(h.state().status.as_ref().is_some_and(|s| s.text.contains("1252") && !s.error), "said");
    std::fs::write(&path, b"\0\x01\x02").unwrap();
    let why = h.state_mut().run(Command::TitleText(id.clone(), path)).unwrap_err();
    assert!(why.contains("save it as"), "{why}");
    h.step();
    click(&mut h, "Text");
    press(&mut h, Modifiers::COMMAND, Key::A);
    h.event(egui::Event::Paste("Hair\t\"Ann \"\"Red\"\" Lee\"\r\nEnd\tX".into()));
    h.step();
    press(&mut h, Modifiers::CTRL, Key::Tab);
    h.step();
    assert_eq!(clip(&h, &id).title.as_deref(), Some("Hair\tAnn \"Red\" Lee\nEnd\tX"));
}

#[test]
fn a_speed_asked_for_sets_the_length_and_moves_no_other_clip() {
    let Some((mut h, id)) = titled("roll-speed") else { return };
    set(&mut h, &id, TitlePatch::one("motion", "roll")).unwrap();
    let credits: Vec<String> = (0..40).map(|i| format!("Somebody Else {i}")).collect();
    set(&mut h, &id, text(&credits.join("\n"))).unwrap();
    let ask = |h: &mut Harness<'_, SpliceApp>, v: &str| {
        let of = |h: &Harness<'_, SpliceApp>| {
            let mut all = h.get_all_by_label("Text speed").map(|n| (n.accesskit_node().role(), n.rect().center()));
            all.find(|n| n.0 == egui::accesskit::Role::SpinButton).unwrap().1
        };
        h.get_all_by_label("Text speed").last().unwrap().scroll_to_me();
        for _ in 0..4 {
            h.step();
        }
        let at = of(h);
        h.hover_at(at);
        h.step();
        for pressed in [true, false] {
            let button = egui::PointerButton::Primary;
            h.event(egui::Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE });
            h.step();
        }
        h.step();
        if v == "up, up" {
            (0..2).for_each(|_| press(h, Modifiers::NONE, Key::ArrowUp));
        } else {
            press(h, Modifiers::COMMAND, Key::A);
            type_text(h, v);
        }
        press(h, Modifiers::NONE, Key::Enter);
        h.step();
        h.step();
    };
    let before = depth(&h);
    ask(&mut h, "3");
    assert_eq!((speed(&h), depth(&h)), (3.0, before + 1), "one edit");
    let long = frames(&h, &id);
    ask(&mut h, "6");
    assert_eq!((speed(&h), depth(&h)), (6.0, before + 2));
    assert!((long as f64 / frames(&h, &id) as f64 - 2.0).abs() < 0.02, "half as long");
    // Another title right after it: no room for 2, and nothing is changed.
    let mut p = h.state().doc.project().to_project();
    let mut next = clip(&h, &id);
    (next.start, next.id) = (next.end(), ClipId::from("next"));
    p.clips.push(std::sync::Arc::new(next));
    h.state_mut().edit(|now, ctx, _| splice_model::edit::commit(now, p, ctx)).unwrap();
    h.state_mut().run(Command::Select(vec![id.clone()], SelectMode::Replace)).unwrap();
    h.step();
    let (was, start) = (frames(&h, &id), clip(&h, &ClipId::from("next")).start);
    let before = depth(&h);
    ask(&mut h, "2");
    assert_eq!((frames(&h, &id), depth(&h)), (was, before));
    assert!(h.state().status.as_ref().is_some_and(|s| s.error && s.text.contains("There is no room")));
    assert_eq!(speed(&h), 6.0, "the field says what is so");
    ask(&mut h, "9");
    assert_eq!((speed(&h), clip(&h, &ClipId::from("next")).start), (9.0, start), "shorter, and the next one stays");
    ask(&mut h, "up, up");
    assert_eq!(speed(&h), 11.0, "the arrow keys go by whole numbers");
}

#[test]
fn text_that_was_refused_is_gone_after_an_undo() {
    let Some((mut h, id)) = titled("roll-refused") else { return };
    set(&mut h, &id, text("One")).unwrap();
    let long = "a".repeat(501);
    set(&mut h, &id, text(&long)).unwrap_err();
    assert_eq!(h.state().inspector.title.text.as_deref(), Some(long.as_str()), "it can be made shorter");
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    h.step();
    assert_eq!((h.state().inspector.title.text.as_deref(), clip(&h, &id).title.as_deref()), (None, Some("Your title")));
    set(&mut h, &id, text(&long)).unwrap_err();
    h.state_mut().run(Command::Action(Action::Redo)).unwrap();
    assert_eq!((&h.state().inspector.title.text, clip(&h, &id).title.as_deref()), (&None, Some("One")));
}
