//! Headless UI tests with egui_kittest: real egui frames, synthetic input, AccessKit queries.

use egui::{Event, Key, Modifiers, PointerButton};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use std::time::Instant;
use ui_common::bench::Args;
use ui_common::editor::TRACK_H;
use ui_egui::SpikeApp;

fn app() -> SpikeApp {
    let dir = std::env::temp_dir().join(format!("splice-egui-test-{}", std::process::id()));
    let args = Args {
        clips: Some(2000),
        state_dir: Some(dir.to_string_lossy().into()),
        ..Default::default()
    };
    SpikeApp::new(args, Instant::now(), None)
}

fn harness(app: SpikeApp) -> Harness<'static, SpikeApp> {
    // kittest checks that every widget has an accessible name; egui_dock's splitters have
    // none (see the_inspector_is_reachable_through_accesskit), so the functional tests skip it.
    Harness::builder()
        .with_size([1440.0, 900.0])
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut SpikeApp| app.frame(ui), app)
}

fn key(h: &mut Harness<'_, SpikeApp>, k: Key, text: Option<&str>) {
    h.event(Event::Key {
        key: k,
        physical_key: Some(k),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    if let Some(t) = text {
        h.event(Event::Text(t.into()));
    }
    h.event(Event::Key {
        key: k,
        physical_key: Some(k),
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    h.run();
}

#[test]
fn click_selects_a_linked_clip_pair() {
    let mut h = harness(app());
    h.run();
    let (pos, id, link) = {
        let a = h.state();
        let id = a.ed.tl.by_track[0]
            .iter()
            .copied()
            .find(|&id| a.ed.x_of(a.ed.tl.clips[id as usize].start as f64) > 80.0)
            .unwrap();
        let c = &a.ed.tl.clips[id as usize];
        let x = a.ed.x_of(c.start as f64 + c.len as f64 / 2.0);
        (
            a.timeline_rect.min + egui::vec2(x, a.ed.track_y(0) + TRACK_H / 2.0),
            id,
            c.link.unwrap(),
        )
    };
    h.event(Event::PointerMoved(pos));
    h.event(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    h.event(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    h.run();
    let a = h.state();
    assert!(
        a.ed.is_selected(id) && a.ed.is_selected(link),
        "click selects the clip and its linked audio"
    );
    assert_eq!(a.ed.selected_count, 2);
}

#[test]
fn shortcuts_do_not_fire_while_typing_in_the_note() {
    let mut h = harness(app());
    h.run();
    h.state_mut().focus_note();
    h.run();
    for (k, t) in [
        (Key::J, "j"),
        (Key::K, "k"),
        (Key::L, "l"),
        (Key::Space, " "),
    ] {
        key(&mut h, k, Some(t));
    }
    assert_eq!(h.state().note, "jkl ");
    assert!(
        !h.state().ed.playing && h.state().ed.speed == 0.0,
        "J/K/L/space went to the field, not the transport"
    );
    // Undo inside the field is the field's, not the timeline's.
    h.event(Event::Key {
        key: Key::Z,
        physical_key: Some(Key::Z),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    });
    h.run();
    assert_ne!(h.state().note, "jkl ", "Ctrl+Z undid typing in the field");
    // With focus elsewhere the same key is a shortcut.
    h.ctx.memory_mut(|m| {
        if let Some(f) = m.focused() {
            m.surrender_focus(f)
        }
    });
    h.run();
    key(&mut h, Key::Space, None);
    assert!(h.state().ed.playing, "space plays when no field has focus");
}

#[test]
fn the_inspector_is_reachable_through_accesskit() {
    let mut h = harness(app());
    h.run();
    // AccessKit nodes by label: what a screen reader (and this test) sees.
    let _ = h.get_by_label("Play 59.94");
    let _ = h.get_by_label("Inspector");
    // The label and the slider labelled by it both answer to "Opacity".
    assert_eq!(h.query_all_by_label("Opacity").count(), 2);
    // With the check on, the only unnamed widgets left are egui_dock's three splitters.
    // (The builder runs the first frames itself and panics with the list.)
    let result = std::panic::catch_unwind(|| {
        Harness::builder()
            .with_size([1440.0, 900.0])
            .build_ui_state(|ui, app: &mut SpikeApp| app.frame(ui), app());
    });
    let err = result
        .err()
        .and_then(|e| e.downcast::<String>().ok())
        .map(|s| *s)
        .unwrap_or_default();
    let unnamed: Vec<&str> = err.lines().skip(1).filter(|l| !l.is_empty()).collect();
    assert_eq!(unnamed.len(), 3, "{err}");
    assert!(
        unnamed.iter().all(|l| l.starts_with("Splitter")),
        "unnamed widgets besides the dock splitters: {unnamed:?}"
    );
}

/// Renders the whole shell headlessly with wgpu (lavapipe or WARP in CI) and keeps the PNG.
#[test]
fn renders_headless_to_an_image() {
    let mut h = Harness::builder()
        .with_size([1024.0, 640.0])
        .with_accessibility_check(false)
        .wgpu()
        .build_ui_state(|ui, app: &mut SpikeApp| app.frame(ui), app());
    h.run();
    match h.render() {
        Ok(img) => {
            assert_eq!((img.width(), img.height()), (1024, 640));
            let out = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("egui-headless.png");
            img.save(&out).unwrap();
            eprintln!("wrote {}", out.display());
        }
        Err(e) => eprintln!("no wgpu adapter, skipped: {e}"),
    }
}

#[test]
fn clipboard_and_ime_composition_in_the_note() {
    // egui's bundled fonts have no CJK glyphs: the app shows boxes ("tofu") for them, and
    // kittest panics on missing glyphs unless told to allow them. A real build ships CJK fonts.
    let mut h = Harness::builder()
        .with_size([1440.0, 900.0])
        .with_accessibility_check(false)
        .allow_missing_glyphs()
        .build_ui_state(|ui, app: &mut SpikeApp| app.frame(ui), app());
    h.run();
    h.state_mut().focus_note();
    h.run();
    // Paste arrives as an event; the field inserts it.
    h.event(Event::Paste("pasted ".into()));
    h.run();
    assert_eq!(h.state().note, "pasted ");
    // Composition: preedit text is shown but not committed, then the commit replaces it.
    h.event(Event::Ime(egui::ImeEvent::Preedit {
        text: "にほ".into(),
        active_range_chars: None,
    }));
    h.run();
    h.event(Event::Ime(egui::ImeEvent::Commit("日本".into())));
    h.run();
    assert_eq!(h.state().note, "pasted 日本");
    assert!(!h.state().ed.playing);
    // Select all and copy: egui asks the platform to put the text on the clipboard.
    h.event(Event::Key {
        key: Key::A,
        physical_key: Some(Key::A),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    });
    h.event(Event::Copy);
    h.step();
    let copied: Vec<String> = h
        .output()
        .platform_output
        .commands
        .iter()
        .filter_map(|c| {
            if let egui::OutputCommand::CopyText(t) = c {
                Some(t.clone())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(copied, vec!["pasted 日本".to_string()]);
}

#[test]
fn the_layout_is_saved_and_restored() {
    let dir = std::env::temp_dir().join(format!("splice-egui-layout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let args = Args {
        clips: Some(2000),
        state_dir: Some(dir.to_string_lossy().into()),
        ..Default::default()
    };
    let mut a = SpikeApp::new(args.clone(), Instant::now(), None);
    // Rearrange: move the Bin tab into the Timeline's tab group.
    let bin = a.dock.find_tab_from(|t| *t == ui_egui::Tab::Bin).unwrap();
    let removed = a.dock.remove_tab(bin).unwrap();
    let tl = a
        .dock
        .find_tab_from(|t| *t == ui_egui::Tab::Timeline)
        .unwrap();
    a.dock[tl.surface][tl.node].append_tab(removed);
    let tabs = |a: &SpikeApp| {
        a.dock
            .iter_all_tabs()
            .map(|(path, t)| (path.node.0, *t))
            .collect::<Vec<_>>()
    };
    let before = tabs(&a);
    a.save_state();
    let b = SpikeApp::new(args, Instant::now(), None);
    assert_eq!(tabs(&b), before);
    let default: Vec<_> = ui_egui::default_layout()
        .iter_all_tabs()
        .map(|(p, t)| (p.node.0, *t))
        .collect();
    assert_ne!(
        tabs(&b),
        default,
        "the restored layout is the rearranged one, not the default"
    );
}
