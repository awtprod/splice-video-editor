//! Clips whose Near and Far mean something else than when they were set: the depths they read were put on
//! another scale since. Each says so in its own row, until one of the two is touched or the user says that
//! they are right. (As long as the project is open. A map is the file's, not the project's: another project
//! that uses it is not told.)

use splice_engine::maps::{Shows, Span};
use splice_model::maps::{DEPTH, MapRef};
use splice_model::schema::{Clip, Mask};
use splice_model::track::Target;
use splice_model::{ClipId, Project, Time, ValidProject};

/// What is said when distances that were there have changed.
pub(crate) const FITTED: &str = "The distances of the later part were fitted to the earlier one.";
/// And in the row of a clip that is of it.
pub(super) const HERE: &str =
    "The distances here were put on another scale after Near and Far were set: look at both of them.";
/// What the button says that puts it away.
pub(super) const RIGHT: &str = "They are right";
/// So many clips are named.
const NAMED: usize = 3;

/// Depths that were put on another scale.
pub(super) struct Fitted {
    pub map: String,
    /// The times of the file's frames.
    pub times: Span,
    /// The whole project just then.
    pub project: ValidProject,
    /// Those that are right as they are.
    pub right: Vec<(ClipId, Target)>,
}

/// A mask's Near and Far as they were set: by themselves, and at their keyframes.
type Ends = [(Option<f64>, Vec<f64>); 2];

fn ends(clip: &Clip, target: Target, mask: &Mask) -> Ends {
    [("near", mask.near), ("far", mask.far)].map(|(field, own)| {
        let keys = super::super::depth::prop(target, field).and_then(|p| clip.keyframes.as_ref()?.get(p.name));
        (own, keys.into_iter().flatten().map(|k| k.value).collect())
    })
}

/// The depth masks of a clip.
fn masks(clip: &Clip) -> impl Iterator<Item = (Target, &Mask)> {
    let own = clip.effects.iter().filter_map(|e| e.masks.as_ref()).flatten().enumerate();
    let windows = splice_model::secondary::list(clip).iter();
    let windows = windows.filter_map(|s| Some((Target::Window(s.id), s.window.as_ref()?)));
    own.map(|(n, m)| (Target::Mask(n), m)).chain(windows).filter(|(_, m)| m.shape == DEPTH)
}

/// Every clip of a project, those in its nested sequences too.
fn clips<'a>(p: &'a Project, f: &mut dyn FnMut(&'a Project, &'a Clip)) {
    p.clips.iter().for_each(|c| f(p, c));
    p.media.iter().filter_map(|m| m.nested_project.as_deref()).for_each(|p| clips(p, f));
}

impl Fitted {
    /// Whether a clip of `p` shows some of it by the Near and Far it had before.
    pub fn is_for(&self, p: &Project, clip: &Clip, target: Target) -> bool {
        let Some(mask) = target.of(clip).filter(|m| self.reads(m)) else { return false };
        let now = ends(clip, target, mask);
        if now == Ends::default() || self.right.contains(&(clip.id.clone(), target)) {
            return false;
        }
        let (mut there, mut its, mut own, mut any) = (false, None, false, false);
        clips(&self.project, &mut |_, c| {
            let mine = c.id == clip.id;
            there |= mine;
            for (t, m) in masks(c).filter(|(_, m)| self.reads(m)) {
                let same = ends(c, t, m) == now;
                any |= same;
                own |= mine && same;
                if mine && t == target {
                    its = Some(same);
                }
            }
        });
        // (One that was split or copied since is another clip, and has what one of them had. One that was there
        // and had no such mask got it since.)
        its.unwrap_or(if there { own } else { any }) && self.is_shown(p, clip)
    }

    fn reads(&self, m: &Mask) -> bool {
        m.map.as_ref().is_some_and(|MapRef { id, .. }| *id == self.map)
    }

    fn is_shown(&self, p: &Project, clip: &Clip) -> bool {
        let Span { from, to } = self.times;
        // (Seconds are near enough: half a frame more or less.)
        let secs = |t: Time| t.as_secs_f64();
        Shows::of(p, &clip.id).is_ok_and(|(s, _)| s.range()[0] < secs(to) && s.range()[1] >= secs(from))
    }
}

/// The clips of all of these, each once, by name and place, as the end of a sentence; `None` if there are none.
pub(super) fn named(fitted: &[Fitted], p: &Project) -> Option<String> {
    let mut all: Vec<String> = Vec::new();
    clips(p, &mut |p, c| {
        if fitted.iter().any(|f| masks(c).any(|(t, _)| f.is_for(p, c, t))) {
            all.push(splice_engine::maps::named(p, c));
        }
    });
    let more = all.len().saturating_sub(NAMED);
    all.truncate(NAMED);
    let list = all.join(", ");
    match (all.is_empty(), more) {
        (true, _) => None,
        (_, 0) => Some(list),
        (_, n) => Some(format!("{list} and {n} more")),
    }
}
