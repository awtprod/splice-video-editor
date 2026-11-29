use std::time::Instant;
use ui_egui::SpikeApp;

struct App(SpikeApp);

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.0.inject(ctx, raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // eframe's CPU time for the previous frame: ui, tessellation and GPU submission.
        if let (Some(d), Some(cpu)) = (self.0.driver.as_mut(), frame.info().cpu_usage) {
            d.record_work(cpu as f64 * 1000.0);
        }
        self.0.frame(ui);
    }

    fn on_exit(&mut self) {
        self.0.save_state();
    }
}

fn main() -> eframe::Result {
    let started = Instant::now();
    let args = ui_common::bench::Args::parse();
    let (w, h) = args.size.unwrap_or((1440.0, 900.0));
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Splice UI spike (egui)")
            .with_inner_size([w, h]),
        ..Default::default()
    };
    // Benchmarks time frames without vsync so the cost is visible; SPLICE_PRESENT=fifo turns it back on.
    options.wgpu_options.surface.present_mode = match std::env::var("SPLICE_PRESENT").as_deref() {
        Ok("fifo") => egui_wgpu::wgpu::PresentMode::AutoVsync,
        _ => egui_wgpu::wgpu::PresentMode::AutoNoVsync,
    };
    eframe::run_native(
        "Splice UI spike (egui)",
        options,
        Box::new(move |cc| {
            Ok(Box::new(App(SpikeApp::new(
                args,
                started,
                cc.wgpu_render_state.as_ref(),
            ))))
        }),
    )
}
