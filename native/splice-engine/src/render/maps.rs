//! What a layer's masks take of what was worked out of its file's pictures ([`crate::maps`]), put
//! into them for the frame that is drawn.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use splice_model::Project;
use splice_model::track::Target;
use splice_models::Content as File;
use splice_render::MaskShape;
use splice_render::maps::Coverage;

use super::{Engine, Picture};
use crate::maps::{MISSING, NO_PICTURE, OTHER_FILE};
use crate::plan::{Content, LayerPlan, Strictness};
use crate::{EngineError, FrameReport, Notice, NoticeKind, Result};

/// Coverages kept: a paused frame's, and those that a slider was just at.
const KEPT: usize = 24;

type Key = (String, u64, [u32; 5], u64);

/// What of them an engine keeps.
#[derive(Default)]
pub(super) struct Kept {
    /// By map, frame, what is taken and the picture's aspect; the one used last at the end.
    made: Vec<(Key, Arc<Coverage>)>,
    /// Files' contents, by the stamp they had.
    files: std::collections::HashMap<PathBuf, (splice_raw::sequence::Stamp, File)>,
}

impl Engine {
    /// Puts what they take into a layer's masks (`fx`'s) and its corrections' windows that are made
    /// from the picture. Where it is not there they select nothing, with a notice; an export refuses.
    pub(super) fn mapped(
        &mut self,
        seq: &Project,
        l: &mut LayerPlan,
        p: &Picture,
        mut fx: Option<&mut splice_render::LayerFx>,
        report: &mut FrameReport,
    ) -> Result<()> {
        if l.maps.is_empty() {
            return Ok(());
        }
        let selected = self.selection_shown(&l.clip);
        let media = match &l.content {
            Content::Video { media, .. } | Content::Still { media, .. } => seq.media_by_id(media),
            _ => None,
        };
        let file = media.and_then(|m| self.original_of(m)).and_then(|path| self.content_of(&path));
        let (w, h) = p.frame.full;
        let par = p.frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
        let aspect = f64::from(w) * par / f64::from(h.max(1));
        let mut told: Vec<&str> = Vec::new();
        for plan in std::mem::take(&mut l.maps) {
            let mask = match plan.target {
                Target::Mask(_) => plan.nth.and_then(|n| fx.as_mut()?.masks.get_mut(n)),
                Target::Window(id) => {
                    let of = l.secondaries.iter_mut().find(|s| s.id == id);
                    // (What hides a part of the picture is drawn though the grade is bypassed.)
                    let of = of.filter(|s| crate::secondary::is_drawn(s, selected) || s.on && s.drawn.hides());
                    of.and_then(|s| s.drawn.window.as_mut())
                }
            };
            let Some(mask) = mask else { continue };
            let coverage = match (media, p.number) {
                (Some(_), Some(n)) => self.coverage(&plan, n, aspect, file.as_ref()),
                _ => Err(NO_PICTURE),
            };
            match coverage {
                Ok(c) => mask.shape = MaskShape::Map(Some(c)),
                Err(why) => {
                    if self.drawing == Strictness::Export {
                        return Err(EngineError::Plan(format!("{}: {why}.", crate::maps::named_in(seq, &l.clip))));
                    }
                    // (Nothing turned round would be everything.)
                    if let Target::Window(id) = plan.target {
                        l.secondaries.iter_mut().filter(|s| s.id == id).for_each(|s| s.drawn.invert = false);
                    }
                    if !told.contains(&why) {
                        told.push(why);
                        let notice = Notice { clip: Some(l.clip.clone()), kind: NoticeKind::Warning(why.into()) };
                        self.note(std::slice::from_ref(&notice));
                        report.notices.push(notice);
                    }
                }
            }
        }
        Ok(())
    }

    fn coverage(
        &mut self,
        plan: &crate::maps::MapPlan,
        n: u64,
        aspect: f64,
        file: Option<&File>,
    ) -> std::result::Result<Arc<Coverage>, &'static str> {
        let (maps, id) = (self.maps.clone().ok_or(MISSING)?, plan.id.as_ref().ok_or(MISSING)?);
        let about = maps.about(id).filter(|a| a.kind == plan.kind).ok_or(MISSING)?;
        if file.is_some_and(|f| !about.is_of(f)) {
            return Err(OTHER_FILE);
        }
        let key = (id.clone(), n, plan.take.key(), aspect.to_bits());
        if let Some(at) = self.mapped.made.iter().position(|(k, _)| *k == key) {
            let entry = self.mapped.made.remove(at);
            let c = entry.1.clone();
            self.mapped.made.push(entry);
            return Ok(c);
        }
        let map = maps.frame(id, n).ok_or(MISSING)?;
        let c = Arc::new(crate::maps::coverage(&map, &plan.take, aspect));
        if self.mapped.made.len() >= KEPT {
            self.mapped.made.remove(0);
        }
        self.mapped.made.push((key, c.clone()));
        Ok(c)
    }

    /// What a file is, read again when it changes.
    fn content_of(&mut self, path: &Path) -> Option<File> {
        let stamp = self.stamp_of(path)?;
        if let Some((_, file)) = self.mapped.files.get(path).filter(|f| f.0 == stamp) {
            return Some(file.clone());
        }
        let file = File::of(path).ok()?;
        self.mapped.files.insert(path.to_path_buf(), (stamp, file.clone()));
        Some(file)
    }

    /// An error for an export of timeline frames `first` to `stop` that needs what was not worked out.
    pub(crate) fn check_maps(&self, seq: &Project, first: i64, stop: i64) -> Result<()> {
        crate::maps::check(seq, self.maps.as_deref(), &|m| self.original_of(m), (first, stop))
            .map_err(EngineError::Plan)
    }
}
