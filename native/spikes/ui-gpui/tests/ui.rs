//! Headless UI tests with GPUI's test platform (`#[gpui::test]`): real views, layout and
//! dispatch on a fake window, synthetic mouse and keyboard input, no GPU.

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, point, px};
use gpui_component::dock::PanelId;
use std::time::Instant;
use ui_common::bench::Args;
use ui_common::editor::TRACK_H;
use ui_gpui::Workspace;

fn open(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let dir = std::env::temp_dir().join(format!("splice-gpui-test-{}", std::process::id()));
    open_in(cx, dir)
}

fn open_in(
    cx: &mut TestAppContext,
    dir: std::path::PathBuf,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    cx.update(gpui_component::init);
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

#[gpui::test]
fn clipboard_and_ime_composition_in_the_note(cx: &mut TestAppContext) {
    let (ws, cx) = open(cx);
    let (model, notes, dock) = cx.read(|cx| {
        (
            ws.read(cx).model.clone(),
            ws.read(cx).notes.clone(),
            ws.read(cx).dock.clone(),
        )
    });
    let note = cx.read(|cx| notes.read(cx).note.clone());
    cx.update(|window, cx| {
        let id = PanelId::from(notes.entity_id());
        dock.update(cx, |d, cx| d.select_panel(id, window, cx));
        note.update(cx, |s, cx| s.focus(window, cx));
    });
    cx.run_until_parked();
    // Paste through the keymap of the field.
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("pasted ".into()));
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| ui_gpui::note_text(&ws, cx)), "pasted ");
    // Composition, as the platform drives it: marked (preedit) text, then the commit.
    cx.update(|window, cx| {
        note.update(cx, |s, cx| {
            use gpui::EntityInputHandler as _;
            s.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
            assert!(
                s.marked_text_range(window, cx).is_some(),
                "preedit is marked"
            );
            s.replace_text_in_range(None, "日本", window, cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| ui_gpui::note_text(&ws, cx)), "pasted 日本");
    assert!(!cx.read(|cx| model.read(cx).ed.playing));
    // Select all and copy.
    cx.simulate_keystrokes("ctrl-a ctrl-c");
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("pasted 日本")
    );
}

#[gpui::test]
fn the_layout_is_saved_and_restored(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("splice-gpui-layout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let first = {
        let (ws, cx) = open_in(cx, dir.clone());
        let dock = cx.read(|cx| ws.read(cx).dock.clone());
        // Round trip in place: dump, serialise, load (every panel rebuilt through the
        // registry), dump again.
        let first = cx.read(|cx| serde_json::to_string(&dock.read(cx).dump(cx)).unwrap());
        let state: gpui_component::dock::DockAreaState = serde_json::from_str(&first).unwrap();
        cx.update(|window, cx| dock.update(cx, |d, cx| d.load(state, window, cx).unwrap()));
        cx.run_until_parked();
        let second = cx.read(|cx| serde_json::to_string(&dock.read(cx).dump(cx)).unwrap());
        // Split sizes drift in the last float bit through a load; compare at 0.1 px.
        assert_eq!(rounded(&first), rounded(&second));
        for name in ["Bin", "Viewer", "Inspector", "Notes", "Keymap", "Timeline"] {
            assert!(
                second.contains(&format!("\"{name}\"")),
                "{name} survives the round trip"
            );
        }
        first
    };
    // A saved file is what the next start loads. Save a layout with a different size, reopen.
    let mut state: serde_json::Value = serde_json::from_str(&first).unwrap();
    let edited = first.replacen("\"Bin\"", "\"Keymap\"", 1);
    state = serde_json::from_str(&edited).unwrap_or(state);
    std::fs::write(
        dir.join("gpui-layout.json"),
        serde_json::to_string(&state).unwrap(),
    )
    .unwrap();
    let (ws, cx) = open_in(cx, dir);
    let dock = cx.read(|cx| ws.read(cx).dock.clone());
    let reopened = cx.read(|cx| serde_json::to_string(&dock.read(cx).dump(cx)).unwrap());
    assert_eq!(
        reopened.matches("\"Keymap\"").count(),
        2,
        "the edited saved layout was loaded: {reopened}"
    );
}

fn rounded(json: &str) -> serde_json::Value {
    fn walk(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Number(n) if n.is_f64() => {
                *v = serde_json::json!((n.as_f64().unwrap() * 10.0).round() / 10.0)
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(walk),
            serde_json::Value::Object(o) => o.values_mut().for_each(walk),
            _ => {}
        }
    }
    let mut v: serde_json::Value = serde_json::from_str(json).unwrap();
    walk(&mut v);
    v
}
