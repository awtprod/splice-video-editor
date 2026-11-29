//! Headless UI tests with GPUI's test platform (`#[gpui::test]`): real views, layout and
//! dispatch on a fake window, synthetic mouse and keyboard input, no GPU.

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, point, px};
use gpui_component::dock::PanelId;
use std::time::Instant;
use ui_common::bench::Args;
use ui_common::editor::TRACK_H;
use ui_gpui::Workspace;

fn open(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let dir = std::env::temp_dir().join(format!("splice-gpui-test-{}", std::process::id()));
    let args = Args {
        clips: Some(2000),
        state_dir: Some(dir.to_string_lossy().into()),
        viewer_copy: Some("none".into()),
        ..Default::default()
    };
    let ws = std::rc::Rc::new(std::cell::RefCell::new(None));
    let ws2 = ws.clone();
    let (_root, vcx) = cx.add_window_view(move |window, cx| {
        let w = cx.new(|cx| Workspace::new(args, Instant::now(), window, cx));
        *ws2.borrow_mut() = Some(w.clone());
        gpui_component::Root::new(w, window, cx)
    });
    vcx.run_until_parked();
    let ws = ws.borrow().clone().unwrap();
    (ws, vcx)
}

#[gpui::test]
fn click_selects_a_linked_clip_pair(cx: &mut TestAppContext) {
    let (ws, cx) = open(cx);
    let model = cx.read(|cx| ws.read(cx).model.clone());
    let (pos, id, link) = cx.read(|cx| {
        let m = model.read(cx);
        let ed = &m.ed;
        let id = ed.tl.by_track[0]
            .iter()
            .copied()
            .find(|&id| ed.x_of(ed.tl.clips[id as usize].start as f64) > 80.0)
            .unwrap();
        let c = &ed.tl.clips[id as usize];
        let x = ed.x_of(c.start as f64 + c.len as f64 / 2.0);
        (
            point(
                m.ed_origin.x + px(x),
                m.ed_origin.y + px(ed.track_y(0) + TRACK_H / 2.0),
            ),
            id,
            c.link.unwrap(),
        )
    });
    cx.simulate_click(pos, Modifiers::none());
    cx.run_until_parked();
    cx.read(|cx| {
        let ed = &model.read(cx).ed;
        assert!(
            ed.is_selected(id) && ed.is_selected(link),
            "click selects the clip and its linked audio"
        );
        assert_eq!(ed.selected_count, 2);
    });
}

#[gpui::test]
fn shortcuts_do_not_fire_while_typing_in_the_note(cx: &mut TestAppContext) {
    let (ws, cx) = open(cx);
    let (model, notes, dock) = cx.read(|cx| {
        (
            ws.read(cx).model.clone(),
            ws.read(cx).notes.clone(),
            ws.read(cx).dock.clone(),
        )
    });
    cx.update(|window, cx| {
        let id = PanelId::from(notes.entity_id());
        dock.update(cx, |d, cx| d.select_panel(id, window, cx));
        let note = notes.read(cx).note.clone();
        note.update(cx, |s, cx| s.focus(window, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("j k l space");
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| ui_gpui::note_text(&ws, cx)), "jkl ");
    cx.read(|cx| {
        let ed = &model.read(cx).ed;
        assert!(
            !ed.playing && ed.speed == 0.0,
            "J/K/L/space went to the field, not the transport"
        );
    });
    // Undo inside the field is the field's.
    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_ne!(cx.read(|cx| ui_gpui::note_text(&ws, cx)), "jkl ");
    // With focus on the workspace the same key is a shortcut.
    cx.update(|window, cx| {
        let f = gpui::Focusable::focus_handle(ws.read(cx), cx);
        window.focus(&f, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    assert!(
        cx.read(|cx| model.read(cx).ed.playing),
        "space plays when no field has focus"
    );
}
