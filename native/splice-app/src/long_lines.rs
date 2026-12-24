//! A name of millions of characters in a project file: its line is cut where it is drawn, not
//! where it is kept. Every letter of a line is sent to the graphics card, also those far off the
//! window, and one buffer holds a frame's letters; past its size the editor would end.

use egui::epaint::TextShape;
use egui::text::LayoutJob;
use egui::{Context, Shape};

use crate::system_clipboard::FIELD_LIMIT;

/// Letters of a line that are drawn: all that a one-line field takes at once and some typed after
/// that, as it can be scrolled to its end. Some 280 such lines in one picture are what the graphics
/// card's buffer holds.
const DRAWN: usize = FIELD_LIMIT + 2_000;

/// Cuts the lines in egui's output, whichever panel drew them.
struct Hook;

/// Has `ctx` cut its long lines.
pub fn install(ctx: &Context) {
    ctx.add_plugin(Hook);
}

impl egui::Plugin for Hook {
    fn debug_name(&self) -> &'static str {
        "long lines"
    }

    fn output_hook(&mut self, ctx: &Context, output: &mut egui::FullOutput) {
        for s in &mut output.shapes {
            cut(ctx, &mut s.shape);
        }
    }
}

fn cut(ctx: &Context, shape: &mut Shape) {
    match shape {
        Shape::Vec(shapes) => shapes.iter_mut().for_each(|s| cut(ctx, s)),
        Shape::Text(t) if t.galley.rows.iter().any(|r| r.glyphs.len() > DRAWN) => {
            let job = shortened(&t.galley.job);
            let galley = ctx.fonts_mut(|f| f.layout_job(job));
            *t = TextShape { galley, ..t.clone() };
        }
        _ => {}
    }
}

/// `job` with the start of each line alone.
fn shortened(job: &LayoutJob) -> LayoutJob {
    // (Field by field: a copy of all its text would be made in every frame.)
    let mut short = LayoutJob {
        text: String::new(),
        sections: Vec::new(),
        wrap: job.wrap.clone(),
        first_row_min_height: job.first_row_min_height,
        break_on_newline: job.break_on_newline,
        halign: job.halign,
        justify: job.justify,
        round_output_to_gui: job.round_output_to_gui,
        keep_trailing_whitespace: job.keep_trailing_whitespace,
    };
    for section in &job.sections {
        let text = &job.text[section.byte_range.start.0..section.byte_range.end.0];
        let mut first = true;
        for line in text.split_inclusive('\n') {
            let end = line.char_indices().nth(DRAWN).map_or(line.len(), |(at, _)| at);
            let (text, cut) = (&line[..end], end < line.len());
            let leading = if first { section.leading_space } else { 0.0 };
            short.append(text, leading, section.format.clone());
            if cut && line.ends_with('\n') {
                short.append("\n", 0.0, section.format.clone());
            }
            first = false;
        }
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_line_keeps_its_start_and_those_after_it_wherever_the_text_is_in_the_picture() {
        let ctx = Context::default();
        install(&ctx);
        let text = format!("first\n{}\nlast", "ž".repeat(3 * DRAWN));
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let p = ui.painter();
            let galley = p.layout_no_wrap(text.clone(), egui::FontId::default(), egui::Color32::WHITE);
            let shape = |x: f32| Shape::galley(egui::pos2(x, 0.0), galley.clone(), egui::Color32::WHITE);
            p.add(shape(0.0));
            p.add(Shape::Vec(vec![Shape::Vec(vec![shape(9.0)])]));
        });
        output.textures_delta.clear();
        let mut found = Vec::new();
        for s in &output.shapes {
            let mut s = &s.shape;
            while let Shape::Vec(inner) = s {
                let Some(first) = inner.first() else { break };
                s = first;
            }
            if let Shape::Text(t) = s {
                found.push((t.pos.x, t.galley.rows.iter().map(|r| r.glyphs.len()).collect::<Vec<_>>()));
            }
        }
        assert_eq!(found, [(0.0, vec![5, DRAWN, 4]), (9.0, vec![5, DRAWN, 4])]);
    }
}
