//! A name of millions of characters in a project file: of its line only what is in view is drawn,
//! and the name is kept. egui sends every letter of a line to the graphics card, also those far
//! off the window, and one buffer holds a picture's letters; past its size the editor would end.
//!
//! Letters are left out where they are drawn, whichever panel drew them, so that a text field
//! shows any part of a long text it is scrolled to.

use std::ops::Range;
use std::sync::Arc;

use egui::epaint::text::{Galley, Row};
use egui::{Context, FontId, Rect, Shape, emath::TSTransform};

/// A line of up to this many letters is drawn as it is.
const SHORT: usize = 1_000;
/// Letters of a longer line that are drawn at the most. (More are in view only if they have no width.)
const LINE: usize = 5_000;
/// Letters of a whole picture. One is four vertices of 20 bytes, and the buffer for them, at the
/// most 256 MiB, is made up to twice as large as needed: it holds 1.6 million letters and the rest
/// of the picture. A window full of small text has some 100,000.
const PICTURE: usize = 500_000;

/// Leaves letters out of egui's output.
struct Hook;

/// Has `ctx` leave out the letters of long lines that are not in view.
pub fn install(ctx: &Context) {
    ctx.add_plugin(Hook);
}

impl egui::Plugin for Hook {
    fn debug_name(&self) -> &'static str {
        "long lines"
    }

    fn output_hook(&mut self, ctx: &Context, output: &mut egui::FullOutput) {
        let mut cut = Cut { ctx, blank: None, left: PICTURE };
        for s in &mut output.shapes {
            let transform = s.transform_after_tessellation;
            let view = if transform == TSTransform::IDENTITY { s.clip_rect } else { transform.inverse() * s.clip_rect };
            cut.shape(&mut s.shape, view);
        }
    }
}

struct Cut<'a> {
    ctx: &'a Context,
    /// A line without letters, to put some in.
    blank: Option<Row>,
    /// How many letters the picture may still have.
    left: usize,
}

impl Cut<'_> {
    fn shape(&mut self, shape: &mut Shape, view: Rect) {
        let t = match shape {
            Shape::Vec(shapes) => return shapes.iter_mut().for_each(|s| self.shape(s, view)),
            Shape::Text(t) => t,
            _ => return,
        };
        for i in 0..t.galley.rows.len() {
            let row = &t.galley.rows[i];
            let letters = row.glyphs.len();
            // (Turned text has its place in view worked out by nobody: its start is drawn.)
            let turned = t.angle != 0.0;
            let at = t.pos + row.pos.to_vec2();
            let bounds = row.visuals.mesh_bounds.translate(at.to_vec2()).expand(1.0);
            // egui does not draw this line at all.
            if letters == 0 || !turned && !view.intersects(bounds) {
                continue;
            }
            let shown = if letters <= SHORT {
                0..letters
            } else if turned {
                0..letters.min(LINE)
            } else {
                // A letter's picture may stick out of its place by some of its height.
                let (from, to) = (view.left() - at.x - row.size.y, view.right() - at.x + row.size.y);
                let first = row.glyphs.partition_point(|g| g.max_x() < from);
                first..row.glyphs.partition_point(|g| g.pos.x <= to).clamp(first, first + LINE)
            };
            let shown = shown.start..shown.end.min(shown.start + self.left);
            self.left -= shown.len();
            if shown.len() < letters {
                let mut part = self.blank();
                fill(&mut part, row, shown);
                let galley: &mut Galley = Arc::make_mut(&mut t.galley);
                galley.num_vertices -= galley.rows[i].visuals.mesh.vertices.len() - part.visuals.mesh.vertices.len();
                galley.num_indices -= galley.rows[i].visuals.mesh.indices.len() - part.visuals.mesh.indices.len();
                galley.rows[i].row = Arc::new(part);
            }
        }
    }

    fn blank(&mut self) -> Row {
        let ctx = self.ctx;
        let make = || {
            let galley = ctx.fonts_mut(|f| f.layout_no_wrap(String::new(), FontId::default(), egui::Color32::WHITE));
            Row::clone(&galley.rows[0].row)
        };
        self.blank.get_or_insert_with(make).clone()
    }
}

/// Puts letters `shown` of `row` into `part`, at their places, with the line's backgrounds, selection
/// and underlines. (Not a copy of the whole line that is then shortened: that would be made anew in
/// every picture.)
fn fill(part: &mut Row, row: &Row, shown: Range<usize>) {
    let (mesh, letters) = (&row.visuals.mesh, row.visuals.glyph_vertex_range.clone());
    let vertex = |glyph: usize| row.glyphs.get(glyph).map_or(letters.end, |g| g.first_vertex as usize);
    let kept = vertex(shown.start)..vertex(shown.end);
    // What is before the letters (a selection comes after `glyph_index_start`, too), they
    // themselves, two triangles for four vertices, and what is after them.
    let start = row.visuals.glyph_index_start;
    let before = start
        + mesh.indices[start..]
            .iter()
            .position(|i| letters.contains(&(*i as usize)))
            .unwrap_or(mesh.indices.len() - start);
    let index = |v: usize| before + (v - letters.start) / 4 * 6;
    let moved = |i: &u32| match *i as usize {
        i if i < letters.start => i as u32,
        i if i < letters.end => (i - (kept.start - letters.start)) as u32,
        i => (i - (letters.len() - kept.len())) as u32,
    };
    let new = &mut part.visuals.mesh;
    new.texture_id = mesh.texture_id;
    new.indices = mesh.indices[..before].iter().map(moved).collect();
    new.indices.extend(mesh.indices[index(kept.start)..index(kept.end)].iter().map(moved));
    new.indices.extend(mesh.indices[index(letters.end).min(mesh.indices.len())..].iter().map(moved));
    new.vertices = mesh.vertices[..letters.start].to_vec();
    new.vertices.extend_from_slice(&mesh.vertices[kept.clone()]);
    new.vertices.extend_from_slice(&mesh.vertices[letters.end..]);
    part.visuals.mesh_bounds = row.visuals.mesh_bounds;
    part.visuals.glyph_index_start = start;
    part.visuals.glyph_vertex_range = letters.start..letters.start + kept.len();
    part.size = row.size;
    part.glyphs = row.glyphs[shown].to_vec();
    for g in &mut part.glyphs {
        g.first_vertex -= (kept.start - letters.start) as u32;
    }
}

#[cfg(test)]
mod tests {
    use egui::epaint::Vertex;
    use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
    use egui::text_selection::visuals::paint_text_selection;
    use egui::{Color32, Stroke, pos2, vec2};

    use super::*;

    /// Lays out `text` with a background and an underline, part of it selected.
    fn galley(ctx: &Context, text: &str, selected: Range<usize>) -> Arc<Galley> {
        let format = TextFormat {
            background: Color32::DARK_BLUE,
            underline: Stroke::new(1.0, Color32::RED),
            color: Color32::WHITE,
            ..Default::default()
        };
        let mut job = LayoutJob::default();
        job.append(text, 0.0, format);
        let mut galley = ctx.fonts_mut(|f| f.layout_job(job));
        let cursors = CCursorRange::two(CCursor::new(selected.start), CCursor::new(selected.end));
        paint_text_selection(&mut galley, &Default::default(), &cursors, None);
        galley
    }

    /// The pictures with and without the hook of `shapes`, each with what it is clipped to.
    fn pictures(shapes: impl Fn(&Context) -> Vec<(Rect, Shape)>) -> [Vec<Shape>; 2] {
        [false, true].map(|with| {
            let ctx = Context::default();
            if with {
                install(&ctx);
            }
            let mut output = ctx.run_ui(Default::default(), |ui| {
                for (clip, shape) in shapes(ui.ctx()) {
                    ui.painter().with_clip_rect(clip).add(shape);
                }
            });
            output.textures_delta.clear();
            output.shapes.into_iter().map(|s| s.shape).collect()
        })
    }

    fn texts(shape: &Shape) -> Vec<&egui::epaint::TextShape> {
        match shape {
            Shape::Vec(v) => v.iter().flat_map(texts).collect(),
            Shape::Text(t) => vec![t],
            _ => Vec::new(),
        }
    }

    fn triangles(row: &Row) -> Vec<[Vertex; 3]> {
        let m = &row.visuals.mesh;
        m.indices.chunks(3).map(|i| [0, 1, 2].map(|n| m.vertices[i[n] as usize])).collect()
    }

    /// What is in view of a long line is drawn as before, with its background, selection and
    /// underline; little else is. The lines around it stay.
    #[test]
    fn a_long_line_is_drawn_as_it_was_where_it_is_in_view() {
        let long: String = (0..30_000).map(|i| ['m', 'i', ' ', 'ž', '.'][i * 7 % 5]).collect();
        let text = format!("first\n{long}\nlast");
        for scrolled in [-20.0f32, 0.0, 5_000.0, 100_000.0, 1e7] {
            for selected in [0..0, 0..8, 700..29_000, 6..30_006] {
                let clip = Rect::from_min_size(pos2(50.0, 10.0), vec2(400.0, 100.0));
                let make = |ctx: &Context| {
                    let galley = galley(ctx, &text, selected.clone());
                    // (Not past its end.)
                    let x = clip.left() - scrolled.min(galley.size().x - 300.0);
                    let shape = Shape::galley(pos2(x, 20.0), galley, Color32::WHITE);
                    vec![(clip, Shape::Vec(vec![Shape::Vec(vec![shape])]))]
                };
                let [all, cut] = pictures(make);
                let (all, cut) = (texts(&all[0])[0], texts(&cut[0])[0]);
                assert_eq!(all.galley.rows[1].glyphs.len(), 30_000);
                let count = |g: &Galley| g.rows.iter().map(|r| r.visuals.mesh.vertices.len()).sum::<usize>();
                // (egui does not add a selection to its number.)
                assert_eq!(count(&all.galley) - all.galley.num_vertices, count(&cut.galley) - cut.galley.num_vertices);
                for (n, (a, c)) in all.galley.rows.iter().zip(&cut.galley.rows).enumerate() {
                    let at = (all.pos + a.pos.to_vec2()).to_vec2();
                    let in_view = |t: &[Vertex; 3]| Rect::from_points(&t.map(|v| v.pos + at)).intersects(clip);
                    let (whole, part) = (triangles(a), triangles(c));
                    let shown = |t: &[[Vertex; 3]]| t.iter().filter(|t| in_view(t)).copied().collect::<Vec<_>>();
                    let what = format!("line {n}, scrolled to {scrolled}, {selected:?} selected");
                    assert!(!shown(&whole).is_empty() || n != 1, "{what}");
                    assert!(shown(&whole) == shown(&part), "{what}");
                    assert!(n == 1 || whole == part, "{what}");
                    assert!(n != 1 || c.glyphs.len() < 400, "{what}: {}", c.glyphs.len());
                    // Each letter still knows its picture.
                    let first = c.glyphs[0].first_vertex as usize;
                    assert_eq!(first, c.visuals.glyph_vertex_range.start, "{what}");
                    for (g, next) in c.glyphs.iter().zip(c.glyphs.iter().skip(1)) {
                        let own = next.first_vertex - g.first_vertex;
                        assert_eq!(own, if g.uv_rect.is_nothing() { 0 } else { 4 }, "{what}");
                    }
                }
            }
        }
    }

    /// Letters that all fall in view are too many for one line, and for the picture.
    #[test]
    fn a_line_and_a_picture_have_a_most_of_letters() {
        let everywhere = Rect::EVERYTHING;
        let letters = |s: &Shape| texts(s).iter().map(|t| t.galley.rows[0].glyphs.len()).sum::<usize>();
        let make = |ctx: &Context| {
            // Many times smaller than any text of the editor's.
            let tiny = |n| {
                let font = FontId::proportional(1.0);
                ctx.fonts_mut(|f| f.layout_no_wrap("i".repeat(n), font, Color32::WHITE))
            };
            let (long, short) = (tiny(30_000), tiny(SHORT));
            let line = |g: &Arc<Galley>| (everywhere, Shape::galley(pos2(0.0, 0.0), g.clone(), Color32::WHITE));
            let mut shapes = vec![line(&long); 60];
            shapes.extend(vec![line(&short); 250]);
            // Below what is in view: not drawn, and not counted.
            shapes.insert(0, (Rect::from_min_size(pos2(0.0, 900.0), vec2(9.0, 9.0)), line(&long).1));
            let mut turned = egui::epaint::TextShape::new(pos2(0.0, 0.0), long, Color32::WHITE);
            turned.angle = 1.0;
            shapes.insert(1, (everywhere, turned.into()));
            shapes
        };
        let [_, cut] = pictures(make);
        let drawn: Vec<usize> = cut[1..].iter().map(letters).collect();
        assert_eq!(drawn[..61], [LINE; 61]);
        assert_eq!(drawn.iter().sum::<usize>(), PICTURE);
        assert_eq!(drawn[61..].iter().filter(|n| **n == SHORT).count(), (PICTURE - 61 * LINE) / SHORT);
        assert_eq!(drawn.last(), Some(&0));
    }
}
