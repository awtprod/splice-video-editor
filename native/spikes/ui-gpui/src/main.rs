use gpui::{AppContext as _, WindowBounds, WindowOptions, px, size};
use std::time::Instant;
use ui_gpui::{Workspace, bench_frame};

fn main() {
    let started = Instant::now();
    let args = ui_common::bench::Args::parse();
    let (w, h) = args.size.unwrap_or((1440.0, 900.0));
    gpui_platform::application().run(move |cx| {
        gpui_component::init(cx);
        gpui_component::Theme::change(gpui_component::ThemeMode::Dark, None, cx);
        let bench = args.bench.is_some();
        let detach = args.detach_viewer;
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::centered(
                None,
                size(px(w), px(h)),
                cx,
            ))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Splice UI spike (GPUI)".into()),
                ..Default::default()
            }),
            // No throttling of unfocused windows: under a headless X server nothing has focus.
            inactive_frame_interval: None,
            ..Default::default()
        };
        let window = cx
            .open_window(opts, move |window, cx| {
                let ws = cx.new(|cx| Workspace::new(args, started, window, cx));
                if bench {
                    let ws2 = ws.clone();
                    window.on_next_frame(move |window, cx| bench_frame(ws2, window, cx));
                }
                cx.new(|cx| gpui_component::Root::new(ws, window, cx))
            })
            .expect("open window");
        let _ = window.update(cx, |_, window, _| window.activate_window());
        if detach {
            let _ = window.update(cx, |root, window, cx| {
                let ws = root
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                    .expect("workspace root");
                ws.update(cx, |ws, cx| ws.toggle_detached_viewer(window, cx));
            });
        }
        cx.on_app_quit(|_| async {}).detach();
    });
}
