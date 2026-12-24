//! What a glyph costs to draw, counted before it is drawn.
//!
//! A font file is a program of a kind: a glyph is made of other glyphs, a colour glyph of
//! layers that are used again and again, a CFF outline of subroutines that call each other. A
//! small file can ask for more of it than any computer ever finishes, and the parser that
//! walks it cannot be stopped half way. So each is counted first, by the same rules and with a
//! limit on the counting itself, and one over the limit is not drawn.
//!
//! Costs are in units of about a nanosecond on an ordinary computer. They are counted, not
//! timed, so that a title looks the same on every machine.

use std::cell::Cell;
use std::collections::HashMap;

use skrifa::raw::ps::cff::CffFontRef;
use skrifa::raw::ps::cff::blend::BlendState;
use skrifa::raw::ps::cff::dict::{self, Entry};
use skrifa::raw::ps::cff::index::Index;
use skrifa::raw::ps::cs::{self, CharstringContext, CharstringKind, CommandSink};
use skrifa::raw::ps::error::Error;
use skrifa::raw::tables::colr::{Colr, Paint};
use skrifa::raw::tables::glyf::Glyph;
use skrifa::raw::types::{F2Dot14, Fixed};
use skrifa::raw::{FontRead as _, FontRef, TableProvider as _};
use skrifa::{GlyphId, MetadataProvider as _};

/// What everything a title draws of its fonts may cost, shared equally by its glyphs, and what
/// one of them may at most.
pub(crate) const TITLE: u64 = 3 << 30;
pub(crate) const GLYPH: u64 = 1 << 29;

/// One glyph's share in a title of `n` different ones.
pub(crate) fn share(n: usize) -> u64 {
    (TITLE / n.max(1) as u64).min(GLYPH)
}

/// A point of an outline (read, moved and drawn), and a byte of a CFF one's program.
const POINT: u64 = 32;
const BYTE: u64 = 64;
/// A step of a colour glyph's graph.
const STEP: u64 = 64;
/// How deep the parser follows a glyph's parts, and a colour glyph's.
const PARTS_DEEP: usize = 32;
const PAINTS_DEEP: usize = 64;

/// What reading and drawing a glyph's outline costs (`None`: more than `most`, or its parts go
/// round in a circle).
pub(crate) fn outline(font: &FontRef<'_>, coords: &[F2Dot14], id: GlyphId, most: u64) -> Option<u64> {
    if font.glyf().is_ok() && font.loca(None).is_ok() {
        // (Looking is cheaper than drawing, but not free either.)
        let mut parts = Parts { font, seen: HashMap::new(), looks: most / BYTE, varies: !coords.is_empty() };
        return parts.cost(id, 0).filter(|c| *c <= most);
    }
    let Ok(cff) = font.cff2().map(|t| t.offset_data()).or_else(|_| font.cff().map(|t| t.offset_data())) else {
        return Some(0);
    };
    // (An outline the parser cannot read costs nothing: it does not draw it either.)
    let bytes = charstring(cff.as_bytes(), coords, id, most / BYTE).unwrap_or(Some(0));
    bytes.map(|b| b * BYTE)
}

/// TrueType outlines: a glyph's points, and those of the glyphs it is made of each time.
struct Parts<'a, 'f> {
    font: &'a FontRef<'f>,
    /// `None` while its parts are being looked at.
    seen: HashMap<GlyphId, Option<u64>>,
    looks: u64,
    varies: bool,
}

impl Parts<'_, '_> {
    fn cost(&mut self, id: GlyphId, deep: usize) -> Option<u64> {
        if let Some(known) = self.seen.get(&id) {
            return *known;
        }
        self.looks = self.looks.checked_sub(1)?;
        if deep > PARTS_DEEP {
            return None;
        }
        self.seen.insert(id, None);
        let (loca, glyf) = (self.font.loca(None).ok()?, self.font.glyf().ok()?);
        let own = match loca.get_glyf(id, &glyf) {
            Ok(Some(Glyph::Simple(g))) => g.num_points() as u64,
            Ok(Some(Glyph::Composite(g))) => {
                let mut n = 0u64;
                for (part, _) in g.component_glyphs_and_flags() {
                    self.looks = self.looks.checked_sub(1)?;
                    n = n.saturating_add(1).saturating_add(self.cost(part.into(), deep + 1)? / POINT);
                }
                n
            }
            _ => 0,
        };
        // A variable font moves each point once for every region its glyph has a change for.
        let regions = if self.varies {
            let data = self.font.gvar().ok().and_then(|v| v.data_for_gid(id).ok().flatten());
            data.and_then(|d| d.read_at::<u16>(0).ok()).map_or(0, |n| u64::from(n & 0x0fff))
        } else {
            0
        };
        let cost = own.saturating_add(4).saturating_mul(POINT + regions * 4);
        self.seen.insert(id, Some(cost));
        Some(cost)
    }
}

/// A CFF glyph's program, run without drawing: the bytes gone through (`None`: more than
/// `most`).
fn charstring(data: &[u8], coords: &[F2Dot14], id: GlyphId, most: u64) -> Result<Option<u64>, Error> {
    let font = CffFontRef::new(data, 0, None)?;
    let cff2 = font.version() == 2;
    let top = if cff2 {
        skrifa::raw::tables::cff2::Cff2::read(data.into())?.top_dict_data()
    } else {
        skrifa::raw::tables::cff::Cff::read(data.into())?.top_dicts().get(0)?
    };
    // The private dictionary, of the font or of the glyph's own part of it.
    let find = |d: &[u8], want: &dyn Fn(&Entry) -> bool| dict::entries(d, None).filter_map(Result::ok).find(want);
    let mut private = find(top, &|e| matches!(e, Entry::PrivateDictRange(_)));
    if let Some(Entry::FdArrayOffset(at)) = find(top, &|e| matches!(e, Entry::FdArrayOffset(_))) {
        let dicts = Index::new(data.get(at..).unwrap_or_default(), cff2)?;
        let own = dicts.get(usize::from(font.subfont_index(id).unwrap_or(0)))?;
        private = find(own, &|e| matches!(e, Entry::PrivateDictRange(_)));
    }
    let blend = |store: u16| font.var_store().cloned().map(|s| BlendState::new(s, coords, store)).transpose();
    let (mut subrs, mut store) = (Index::Empty, 0);
    if let Some(Entry::PrivateDictRange(range)) = private {
        for e in dict::entries(data.get(range.clone()).unwrap_or_default(), blend(0)?).filter_map(Result::ok) {
            match e {
                Entry::SubrsOffset(at) => {
                    let from = range.start.saturating_add(at);
                    subrs = Index::new(data.get(from..).unwrap_or_default(), cff2)?;
                }
                Entry::VariationStoreIndex(i) => store = i,
                _ => {}
            }
        }
    }
    let program = font.charstrings().get(id.to_u32() as usize)?;
    let inner = (data, font.charstrings(), font.global_subrs(), &subrs);
    let counted = Counted { inner, left: Cell::new(most), over: Cell::new(false) };
    counted.take(program.len());
    let ran = if counted.over.get() { Ok(None) } else { cs::evaluate(&counted, blend(store)?, program, &mut Nowhere) };
    match ran {
        _ if counted.over.get() => Ok(None),
        // (A program with a mistake in it is drawn as far as that.)
        _ => Ok(Some(most - counted.left.get())),
    }
}

/// The subroutines a program calls, until it has gone through too much.
struct Counted<'a> {
    inner: (&'a [u8], &'a Index<'a>, &'a Index<'a>, &'a Index<'a>),
    left: Cell<u64>,
    over: Cell<bool>,
}

impl Counted<'_> {
    fn take(&self, bytes: usize) {
        match self.left.get().checked_sub(bytes as u64 + 1) {
            Some(left) => self.left.set(left),
            None => self.over.set(true),
        }
    }

    fn counted<'b>(&self, program: Result<&'b [u8], Error>) -> Result<&'b [u8], Error> {
        let program = program?;
        self.take(program.len());
        if self.over.get() { Err(Error::CharstringNestingDepthLimitExceeded) } else { Ok(program) }
    }
}

impl CharstringContext for Counted<'_> {
    fn kind(&self) -> CharstringKind {
        self.inner.kind()
    }

    fn seac_components(&self, base: i32, accent: i32) -> Result<[&[u8]; 2], Error> {
        let [a, b] = self.inner.seac_components(base, accent)?;
        Ok([self.counted(Ok(a))?, self.counted(Ok(b))?])
    }

    fn global_subr(&self, index: i32) -> Result<&[u8], Error> {
        self.counted(self.inner.global_subr(index))
    }

    fn subr(&self, index: i32) -> Result<&[u8], Error> {
        self.counted(self.inner.subr(index))
    }
}

struct Nowhere;

impl CommandSink for Nowhere {
    fn move_to(&mut self, _: Fixed, _: Fixed) {}
    fn line_to(&mut self, _: Fixed, _: Fixed) {}
    fn curve_to(&mut self, _: Fixed, _: Fixed, _: Fixed, _: Fixed, _: Fixed, _: Fixed) {}
    fn close(&mut self) {}
}

/// What walking a colour glyph's shapes costs, before any is drawn (`None`: more than `most`,
/// or they go round in a circle).
pub(crate) fn colour(font: &FontRef<'_>, id: GlyphId, most: u64) -> Option<u64> {
    let colr = font.colr().ok()?;
    let flat = colr.v0_base_glyph(id).ok().flatten().map(|r| r.len() as u64 * STEP);
    if let Some(cost) = flat {
        return (cost <= most).then_some(cost);
    }
    // What a value that varies costs: each region of the font's, along each axis.
    let regions = colr.item_variation_store().and_then(Result::ok).map_or(0, |s| {
        let n = s.item_variation_data().iter().flatten().filter_map(Result::ok).map(|d| d.region_index_count()).max();
        u64::from(n.unwrap_or(0))
    });
    let varies = 1 + regions * font.axes().len() as u64;
    let mut graph = Graph { colr: &colr, seen: HashMap::new(), looks: most / BYTE, varies };
    let (paint, at) = colr.v1_base_glyph(id).ok()??;
    graph.cost(&paint, at, 0).filter(|c| *c <= most)
}

/// A colour glyph's graph: each paint's cost once, however many times it is used.
struct Graph<'a, 'f> {
    colr: &'a Colr<'f>,
    /// By where the paint is; `None` while what is under it is being looked at.
    seen: HashMap<usize, Option<u64>>,
    looks: u64,
    varies: u64,
}

impl<'f> Graph<'_, 'f> {
    fn cost(&mut self, paint: &Paint<'f>, at: usize, deep: usize) -> Option<u64> {
        if let Some(known) = self.seen.get(&at) {
            return *known;
        }
        self.looks = self.looks.checked_sub(1)?;
        if deep > PAINTS_DEEP {
            return None;
        }
        self.seen.insert(at, None);
        let cost = self.fresh(paint, deep)?.saturating_add(STEP);
        self.seen.insert(at, Some(cost));
        Some(cost)
    }

    fn fresh(&mut self, paint: &Paint<'f>, deep: usize) -> Option<u64> {
        // (A paint that cannot be read ends the walk there.)
        macro_rules! under {
            ($p:expr) => {
                match $p.paint() {
                    Ok(p) => {
                        let at = place($p.offset_data().as_bytes(), $p.paint_offset().to_u32());
                        self.cost(&p, at, deep + 1)?
                    }
                    Err(_) => 0,
                }
            };
        }
        let varying = STEP * self.varies;
        Some(match paint {
            Paint::ColrLayers(l) => {
                let first = l.first_layer_index() as usize;
                let mut sum = 0u64;
                for i in first..first.saturating_add(usize::from(l.num_layers())) {
                    self.looks = self.looks.checked_sub(1)?;
                    let Ok((p, at)) = self.colr.v1_layer(i) else { break };
                    sum = sum.saturating_add(self.cost(&p, at, deep + 1)?);
                }
                sum
            }
            Paint::Solid(_) => 0,
            Paint::VarSolid(_) => varying,
            Paint::LinearGradient(g) => stops(g.color_line().map(|l| l.num_stops()), 1),
            Paint::RadialGradient(g) => stops(g.color_line().map(|l| l.num_stops()), 1),
            Paint::SweepGradient(g) => stops(g.color_line().map(|l| l.num_stops()), 1),
            Paint::VarLinearGradient(g) => stops(g.color_line().map(|l| l.num_stops()), self.varies) + varying,
            Paint::VarRadialGradient(g) => stops(g.color_line().map(|l| l.num_stops()), self.varies) + varying,
            Paint::VarSweepGradient(g) => stops(g.color_line().map(|l| l.num_stops()), self.varies) + varying,
            // (Walked twice: once to see whether it is a plain fill.)
            Paint::Glyph(p) => under!(p).saturating_mul(2),
            Paint::ColrGlyph(g) => match self.colr.v1_base_glyph(g.glyph_id().into()) {
                Ok(Some((p, at))) => self.cost(&p, at, deep + 1)?,
                _ => 0,
            },
            Paint::Transform(p) => under!(p),
            Paint::Translate(p) => under!(p),
            Paint::Scale(p) => under!(p),
            Paint::ScaleAroundCenter(p) => under!(p),
            Paint::ScaleUniform(p) => under!(p),
            Paint::ScaleUniformAroundCenter(p) => under!(p),
            Paint::Rotate(p) => under!(p),
            Paint::RotateAroundCenter(p) => under!(p),
            Paint::Skew(p) => under!(p),
            Paint::SkewAroundCenter(p) => under!(p),
            Paint::VarTransform(p) => under!(p).saturating_add(varying),
            Paint::VarTranslate(p) => under!(p).saturating_add(varying),
            Paint::VarScale(p) => under!(p).saturating_add(varying),
            Paint::VarScaleAroundCenter(p) => under!(p).saturating_add(varying),
            Paint::VarScaleUniform(p) => under!(p).saturating_add(varying),
            Paint::VarScaleUniformAroundCenter(p) => under!(p).saturating_add(varying),
            Paint::VarRotate(p) => under!(p).saturating_add(varying),
            Paint::VarRotateAroundCenter(p) => under!(p).saturating_add(varying),
            Paint::VarSkew(p) => under!(p).saturating_add(varying),
            Paint::VarSkewAroundCenter(p) => under!(p).saturating_add(varying),
            Paint::Composite(c) => {
                let mut sum = 0u64;
                let data = c.offset_data().as_bytes();
                for (p, offset) in [
                    (c.backdrop_paint(), c.backdrop_paint_offset().to_u32()),
                    (c.source_paint(), c.source_paint_offset().to_u32()),
                ] {
                    let Ok(p) = p else { break };
                    sum = sum.saturating_add(self.cost(&p, place(data, offset), deep + 1)?);
                }
                sum
            }
        })
    }
}

/// A paint by where it is in the file.
fn place(from: &[u8], offset: u32) -> usize {
    from.as_ptr() as usize + offset as usize
}

/// A gradient's colours, each read and put in order.
fn stops<E>(n: Result<u16, E>, each: u64) -> u64 {
    n.map_or(0, |n| u64::from(n) * STEP * each)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::{FaceStyle, font_with, loaded_with, testing};
    use crate::glyphs::{self, Ask, Missing};

    fn index(items: &[Vec<u8>]) -> Vec<u8> {
        let mut out = (items.len() as u16).to_be_bytes().to_vec();
        if items.is_empty() {
            return out;
        }
        out.push(4);
        let mut at = 1u32;
        out.extend(at.to_be_bytes());
        for i in items {
            at += i.len() as u32;
            out.extend(at.to_be_bytes());
        }
        out.extend(items.concat());
        out
    }

    /// A CFF font of one glyph: subroutine `n` calls the next one `calls` times, `deep` of them.
    fn nested(calls: usize, deep: usize) -> Vec<u8> {
        // (Subroutine numbers are written less 107, a number `v` as `v + 139`, a call as 29.)
        let call = |n: usize| [(n as i32 - 107 + 139) as u8, 29];
        let mut subrs: Vec<Vec<u8>> = (1..deep).map(|n| [call(n).repeat(calls), vec![11]].concat()).collect();
        subrs.push(vec![11]);
        let glyph = [&call(0)[..], &[14]].concat();
        let mut out = vec![1, 0, 4, 4];
        out.extend(index(&[b"A".to_vec()]));
        // The top dictionary: where the glyphs are (a five-byte number, then 17).
        let rest = [index(&[]), index(&subrs)].concat();
        let at = (out.len() + 2 + 1 + 8 + 6 + rest.len()) as u32;
        out.extend(index(&[[&[29][..], &at.to_be_bytes(), &[17]].concat()]));
        out.extend(rest);
        assert_eq!(out.len(), at as usize);
        out.extend(index(&[glyph]));
        out
    }

    #[test]
    fn subroutines_that_call_each_other_are_counted_not_run_to_their_end() {
        let cost = |calls, deep, most| charstring(&nested(calls, deep), &[], GlyphId::new(0), most).unwrap();
        // 1 + 3 + 9 + 27 calls, and the glyph's own bytes.
        assert_eq!(cost(3, 4, 1 << 20), Some(4 + 8 + 3 * 8 + 9 * 8 + 27 * 2));
        assert_eq!(cost(3, 4, 100), None);
        // 40 to the ninth.
        assert_eq!(cost(40, 9, 1 << 20), None);
    }

    /// TrueType glyphs in chains of `deep`, each made of the next one twice.
    fn doubled(deep: usize) -> Vec<u8> {
        let from = font_with("sans-regular.ttf", &[]);
        let font = FontRef::new(&from).unwrap();
        let n = usize::from(font.maxp().unwrap().num_glyphs());
        let mut head = font.head().unwrap().offset_data().as_bytes().to_vec();
        head[51] = 1; // Four-byte places.
        let (mut glyf, mut loca) = (Vec::new(), vec![0u32]);
        for i in 0..n {
            if i % deep == deep - 1 || i + 1 == n {
                // A triangle.
                glyf.extend([0, 1, 0, 0, 0, 0, 3, 232, 3, 232, 0, 2, 0, 0, 1, 1, 1]);
                glyf.extend([0, 0, 3, 232, 0, 0, 0, 0, 0, 0, 3, 232]);
                glyf.push(0);
            } else {
                glyf.extend([255, 255, 0, 0, 0, 0, 3, 232, 3, 232]);
                for more in [0x20, 0] {
                    glyf.extend([0, 2 | more, 0, i as u8 + 1, 0, 0]);
                }
            }
            loca.push(glyf.len() as u32);
        }
        let loca = loca.iter().flat_map(|v| v.to_be_bytes()).collect();
        font_with("sans-regular.ttf", &[(b"glyf", glyf), (b"loca", loca), (b"head", head)])
    }

    #[test]
    fn a_glyph_made_of_glyphs_made_of_glyphs_is_counted_not_drawn_to_its_end() {
        let few = doubled(3);
        let few = FontRef::new(&few).unwrap();
        let own = |points: u64| (points + 4) * POINT;
        let leaf = own(3);
        let middle = own(2 * (1 + leaf / POINT));
        assert_eq!(outline(&few, &[], GlyphId::new(2), GLYPH), Some(leaf));
        assert_eq!(outline(&few, &[], GlyphId::new(0), GLYPH), Some(own(2 * (1 + middle / POINT))));
        assert_eq!(outline(&few, &[], GlyphId::new(0), leaf), None);
        // Two to the thirtieth.
        let many = doubled(31);
        assert_eq!(outline(&FontRef::new(&many).unwrap(), &[], GlyphId::new(0), GLYPH), None);
    }

    /// A colour font whose glyphs are `levels` of the same picture on itself, a square under them.
    pub(crate) fn piled(levels: usize) -> std::sync::Arc<crate::fonts::LoadedFont> {
        let paints: Vec<u8> = std::iter::repeat_n([32, 0, 0, 8, 3, 0, 0, 8], levels).flatten().collect();
        // The first colour, in the shape of glyph 2.
        let leaf = [10, 0, 0, 6, 0, 2, 2, 0, 0, 0x40, 0];
        let probe = testing();
        let id = {
            let f = probe.load(probe.pick("Splice Test Emoji", FaceStyle::REGULAR).face, FaceStyle::REGULAR).unwrap();
            f.font().charmap().map('\u{1f600}').unwrap().to_u32() as u16
        };
        let mut colr = [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 34].to_vec();
        colr.resize(34, 0);
        colr.extend([0, 0, 0, 1]);
        colr.extend(id.to_be_bytes());
        colr.extend(10u32.to_be_bytes());
        colr.extend(paints);
        colr.extend(leaf);
        loaded_with("emoji-colr.ttf", &[(b"COLR", colr)])
    }

    #[test]
    fn a_colour_glyph_that_paints_itself_again_and_again_is_refused_before_it_is_walked() {
        for (levels, drawn) in [(3, true), (40, false)] {
            let font = piled(levels);
            let id = font.font().charmap().map('\u{1f600}').unwrap();
            assert_eq!(colour(&font.font(), id, GLYPH).is_some(), drawn, "{levels} levels");
            let ask = Ask { px: 40.0, side: 64, text: [1.0; 3], most: GLYPH };
            let got = glyphs::picture(&font, id, ask);
            assert_eq!(got.err(), (!drawn).then_some(Missing::TooMuch), "{levels} levels");
        }
        // One that is walked but asks for too much drawing is stopped there.
        let font = piled(3);
        let id = font.font().charmap().map('\u{1f600}').unwrap();
        let walk = colour(&font.font(), id, GLYPH).unwrap();
        let ask = Ask { px: 40.0, side: 64, text: [1.0; 3], most: walk + 1000 };
        assert_eq!(glyphs::picture(&font, id, ask).err(), Some(Missing::TooMuch));
    }

    #[test]
    fn a_title_s_glyphs_share_what_it_may_cost() {
        assert_eq!(share(1), GLYPH);
        for n in [10, 500, 80_000] {
            assert!(share(n) * n as u64 <= TITLE);
        }
        // Every font here, the bundled ones first, is far within it.
        let l = testing();
        for family in l.families() {
            let f = l.load(l.pick(&family.name, FaceStyle::REGULAR).face, FaceStyle::REGULAR).unwrap();
            let font = f.font();
            for (_, id) in font.charmap().mappings() {
                let cost = outline(&font, f.instance.coords(), id, share(500));
                assert!(cost.is_some(), "{} {id}", family.name);
            }
        }
    }
}
