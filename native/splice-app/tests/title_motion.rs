//! Credit rolls and crawls through scripted interface sessions on the software GPU: a title made
//! a roll in the inspector, its long text from a file, its speed and the lengths that make it
//! even, its rest and ease, and a look put on it that leaves it rolling.

mod common;

use common::gui::{gpu_app, harness, press, shoot, step_until, type_text};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use serde_json::{Map, Value, json};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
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
    h.get_by_label(label).scroll_to_me();
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label(label).click();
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
    let said = |h: &Harness<'_, SpliceApp>| {
        let n = h.get_by_label_contains("lines a second").accesskit_node().value().unwrap();
        n.split(' ').next().unwrap().parse::<f64>().unwrap()
    };
    assert!(said(&h) > 100.0);
    // In two minutes it is not even yet; one of the lengths it offers is.
    let two = h.state().doc.project().frame_rate.frames(3000);
    let trim =
        Command::Trim { id: id.clone(), edge: splice_model::edit::Edge::End, at: two, ripple: false, linked: false };
    h.state_mut().run(trim).unwrap();
    h.step();
    h.step();
    let slow = said(&h);
    assert!(slow.fract() != 0.0 && slow < 20.0, "{slow}");
    let offers: Vec<String> =
        h.query_all_by_label_contains("a frame").filter_map(|n| n.accesskit_node().label()).collect();
    let offer = offers.iter().find(|l| l.contains("px a frame")).expect("a slower one").clone();
    assert!(offer.contains(&format!("at {} px", slow.floor())), "{offer} for {slow}");
    let before = depth(&h);
    click(&mut h, &offer);
    assert_eq!((said(&h), depth(&h)), (slow.floor(), before + 1), "one edit");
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
    assert!(h.query_by_label_contains("a frame").is_none());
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
    assert!(h.query_all_by_label_contains("pixels a frame").next().is_some());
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
    assert!(why.contains("already has a clip"), "{why}");
    assert_eq!(frames(&h, &id), was);
    h.state_mut().run(Command::TitleLength(id.clone(), was - 50)).unwrap();
    assert_eq!(frames(&h, &id), was - 50);
    // Its length, wherever it starts.
    let next = ClipId::from("next");
    h.state_mut().run(Command::TitleLength(next.clone(), was + 50)).unwrap();
    assert_eq!(frames(&h, &next), was + 50);
}
