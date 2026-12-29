//! What media a clip needs. Everything that asks goes by this: a nest and a copy take it along, a
//! paste names it anew, an item in use is not deleted from the bins, an export wants its files.

use std::collections::HashSet;

use serde_json::Value;

use crate::ids::MediaId;
use crate::schema::{Clip, Project};

/// The items clip `c` names itself: the one it plays, and the picture its wipe goes by.
pub fn named_by(c: &Clip) -> impl Iterator<Item = &MediaId> {
    c.media_id.iter().chain(picture_of(c))
}

/// The picture its wipe goes by.
pub fn picture_of(c: &Clip) -> Option<&MediaId> {
    c.transition_style.as_ref()?.picture.as_ref()
}

/// The items `clips` of `p` need: those they name, and of these the files of subclips and the
/// angles of multicam clips. (A nested sequence holds the items of its own clips.)
pub fn needed<'a>(p: &Project, clips: impl IntoIterator<Item = &'a Clip>) -> HashSet<MediaId> {
    let mut all: HashSet<MediaId> = HashSet::new();
    let mut stack: Vec<MediaId> = clips.into_iter().flat_map(named_by).cloned().collect();
    while let Some(id) = stack.pop() {
        if !all.insert(id.clone()) {
            continue;
        }
        if let Some(m) = p.media.iter().find(|m| m.id == id) {
            stack.extend(m.parent_media_id.clone());
            stack.extend(m.multicam.iter().flat_map(|mc| &mc.angles).map(|a| a.media_id.clone()));
        }
    }
    all
}

/// The items the sequence of `p` needs, with those its nested sequences do.
pub fn needed_in_all(p: &Project) -> HashSet<MediaId> {
    let mut all = needed(p, p.clips.iter().map(|c| &**c));
    let nests: Vec<_> =
        p.media.iter().filter(|m| all.contains(&m.id)).filter_map(|m| m.nested_project.as_deref()).collect();
    nests.into_iter().for_each(|n| all.extend(needed_in_all(n)));
    all
}

/// Names the items of `c` as `to` has them: the new id, and the sequence it holds. `false`: the
/// item it plays is not known there. A picture that is not is no longer named, as its id may be
/// another item's.
pub(super) fn rename(c: &mut Clip, to: impl Fn(&MediaId) -> Option<(MediaId, Option<Value>)>) -> bool {
    if let Some(s) = c.transition_style.as_mut().filter(|s| s.picture.is_some()) {
        s.picture = s.picture.as_ref().and_then(&to).map(|(id, _)| id);
    }
    let Some(id) = &c.media_id else { return true };
    let Some((id, sequence)) = to(id) else { return false };
    c.media_id = Some(id);
    if c.nested_sequence.is_some() {
        c.nested_sequence = sequence;
    }
    true
}
