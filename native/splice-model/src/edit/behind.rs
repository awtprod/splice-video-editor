//! A title behind a person or thing: the clip stays as it is, a copy of it with a mask that keeps only
//! that thing lies above, and the title goes between the two. One edit.
//!
//! The copy shows the same frames in the same colours, so nobody sees that there are two. The copy
//! is linked with the clip and moves with it, and has no sound of its own. The title is not: who does not
//! want it any more deletes it, and that must not take the shot along. ([`untitled`]: what is left then.)
//!
//! Where that would not be so, it is refused with the reason ([`unlike`]): a clip that is not opaque
//! would show the thing twice, and a mask beside the thing's would lay its part over the title too.
//! (Masks add up: "the thing, but only within the other mask" cannot be said with them.)

use std::sync::Arc;

use serde_json::json;

use super::Ids;
use super::commit;
use super::ops::{Ctx, ensure_linked_editable, ensure_unblocked};
use super::project_ops::MAX_TRACK_COUNT;
use crate::error::{Code, Result, fail};
use crate::ids::ClipId;
use crate::schema::{Clip, ClipKind, Mask, TrackRef, Transition};
use crate::time::Time;
use crate::valid::ValidProject;

/// What [`title_behind`] made.
#[derive(Clone, Debug, PartialEq)]
pub struct Behind {
    /// The title.
    pub title: ClipId,
    /// The copy.
    pub copy: ClipId,
    /// Which of the copy's masks keeps the thing.
    pub mask: usize,
    /// The clip was cut by the mask the copy has now, and shows its whole picture again.
    pub whole: bool,
}

/// Why a clip and a copy of it that keeps what `is` takes do not look like the one clip with something
/// between (`None`: they do).
fn unlike(p: &ValidProject, c: &Clip, is: &impl Fn(&Mask) -> bool) -> Option<&'static str> {
    let fx = c.effects.as_ref();
    let masks = || fx.iter().flat_map(|e| e.masks.iter().flatten());
    let on = |m: &&Mask| m.enabled != Some(false);
    let taken = masks().find(|m| is(m)).into_iter().chain(masks().filter(|m| is(m)).filter(on));
    let clear =
        |k: &str| c.keyframes.as_ref().and_then(|l| l.get(k)).is_some_and(|l| l.iter().any(|k| k.value < 100.0));
    let part = |name: &str, value: Option<f64>| {
        value.is_some_and(|n| n > 0.0) || crate::finish::is_keyed(c.keyframes.as_ref(), name)
    };
    let finish = c.finish.clone().unwrap_or_default();
    let blends = |c: &Clip| c.transition_kind() != Transition::None;
    let at = |t: Time| p.frame_rate.frame_round(t);
    let next = |n: &Arc<Clip>| n.kind != ClipKind::Audio && n.track == c.track && at(n.start) == at(c.end());
    if fx.is_some_and(|e| e.bypass == Some(true)) {
        Some("This clip's effects are switched off, so a mask on it cuts nothing out. Switch them on first.")
    } else if taken.into_iter().any(|m| m.invert == Some(true)) {
        Some(
            "The magic mask of this clip leaves the thing out. Switch Invert off first: text goes behind what the mask keeps.",
        )
    } else if masks().filter(on).any(|m| !is(m)) {
        Some(
            "This clip has another mask, whose part of the picture would lie over the text as well. Remove it or switch it off first.",
        )
    } else if c.opacity.is_some_and(|o| o < 100.0) || clear("opacity") {
        Some("This clip is not opaque: with a copy above it the thing would show twice. Set its opacity to 100 first.")
    } else if fx.and_then(|e| e.blend.as_deref()).is_some_and(|b| b != "normal") {
        Some("This clip has a blend mode: with a copy above it the thing would show twice. Set it to normal first.")
    } else if part("shadow", finish.shadow.and_then(|s| s.opacity)) || part("glow", finish.glow.and_then(|g| g.amount))
    {
        Some(
            "This clip has a drop shadow or a glow, which its copy would cast on the text and on the clip. Remove it first.",
        )
    } else if blends(c) || p.clips.iter().any(|n| next(n) && blends(n)) {
        Some(
            "A transition begins or ends this clip, and its copy would show the thing through it. Remove the transition first.",
        )
    } else {
        None
    }
}

/// Puts the title `text` behind what a mask of `clip` takes: the first of its masks that `is` one. That
/// mask goes to the copy; `new` is put there if the clip has none.
pub fn title_behind(
    p: &ValidProject,
    clip: &ClipId,
    text: &str,
    is: impl Fn(&Mask) -> bool,
    new: Mask,
    ctx: Ctx,
    ids: &mut Ids,
) -> Result<Option<(ValidProject, Behind)>> {
    let Some(own) = p.clip(clip).filter(|c| c.kind == ClipKind::Video) else {
        return fail(Code::Refused, "Select the clip with the person or thing first.");
    };
    ensure_unblocked(&ctx)?;
    ensure_linked_editable(p, own, true)?;
    if let Some(why) = unlike(p, own, &is) {
        return fail(Code::Refused, why);
    }
    let free = |above: u16| {
        (u32::from(above) + 1..=MAX_TRACK_COUNT).filter_map(|n| TrackRef::video(i64::from(n))).find(|t| {
            let shut = p.track_locked(&ClipKind::Video, *t) || p.track_hidden(&ClipKind::Video, *t);
            let on = |c: &Arc<Clip>| c.kind != ClipKind::Audio && c.track == *t;
            !shut && !p.clips.iter().any(|c| on(c) && c.start < own.end() && c.end() > own.start)
        })
    };
    let tracks = free(own.track.index()).and_then(|t| Some((t, free(t.index())?)));
    let Some((between, above)) = tracks else {
        return fail(Code::Refused, "There are no two free video tracks above this clip.");
    };

    let mut copy = (**own).clone();
    copy.id = ids.fresh();
    copy.track = above;
    copy.embedded_audio = Some(false);
    let group = own.link_group.clone().unwrap_or_else(|| ids.fresh());
    copy.link_group = Some(group.clone());
    let masks = copy.effects.get_or_insert_with(Default::default).masks.get_or_insert_with(Vec::new);
    let had = masks.iter().any(&is);
    let mask = masks.iter().position(&is).unwrap_or_else(|| {
        masks.push(new);
        masks.len() - 1
    });
    let whole = masks[mask].enabled != Some(false) && had;
    masks[mask].enabled = None;

    let title: Clip = serde_json::from_value(json!({
        "id": ids.fresh::<ClipId>(), "mediaId": null, "type": "title", "track": between, "start": own.start,
        "duration": own.duration, "in": Time::ZERO, "title": text,
        // (Large and in the middle: what is before it is to cover a part of it.)
        "titleStyle": {"fontWeight": 700, "fontSize": 16, "y": 50},
        "color": {"brightness": 100, "contrast": 100, "saturation": 100},
        "volume": 100, "transition": "none"
    }))
    .map_err(|e| crate::error::ModelError::new(Code::Refused, e.to_string()))?;

    let made = Behind { title: title.id.clone(), copy: copy.id.clone(), mask, whole };
    let mut next = p.to_project();
    let at = next.clip_index(clip).expect("looked up");
    {
        let mut under = next.clips.make_mut(at);
        under.link_group = Some(group);
        while let Some(n) = under.effects.as_ref().and_then(|e| e.masks.as_ref()).and_then(|m| m.iter().position(&is)) {
            take_mask(&mut under, n);
        }
    }
    next.clips.push(Arc::new(title));
    next.clips.push(Arc::new(copy));
    // (One more in the group is not an edit of a part of it.)
    Ok(commit(p, next, ctx.without_links())?.map(|p| (p, made)))
}

/// The copies above a clip whose title between the two is gone since `before`: such a copy does nothing any
/// more. `is`: a mask that keeps the thing.
pub fn untitled(before: &ValidProject, now: &ValidProject, is: impl Fn(&Mask) -> bool) -> Vec<ClipId> {
    let meets = |a: &Clip, b: &Clip| a.start < b.end() && a.end() > b.start;
    let title = |p: &ValidProject, under: &Clip, copy: &Clip| {
        let between = under.track.index() + 1..copy.track.index();
        p.clips.iter().any(|t| t.kind == ClipKind::Title && between.contains(&t.track.index()) && meets(t, copy))
    };
    let masked = |c: &Clip| c.effects.iter().filter_map(|e| e.masks.as_ref()).flatten().any(&is);
    let had = |under: &Clip, copy: &Clip| {
        before.clip(&under.id).zip(before.clip(&copy.id)).is_some_and(|(u, c)| title(before, u, c))
    };
    let pictures = || now.clips.iter().filter(|c| c.kind == ClipKind::Video);
    let left = pictures().filter(|copy| masked(copy)).filter(|copy| {
        let its = |u: &&Arc<Clip>| {
            u.track.index() < copy.track.index() && u.link_group == copy.link_group && u.media_id == copy.media_id
        };
        let under = pictures().filter(its).find(|u| meets(u, copy));
        copy.link_group.is_some() && under.is_some_and(|u| had(u, copy) && !title(now, u, copy))
    });
    left.map(|c| c.id.clone()).collect()
}

/// Takes mask `n` off a clip, with its keyframes: those of the masks after it get their new numbers.
pub fn take_mask(c: &mut Clip, n: usize) -> Option<Mask> {
    let masks = c.effects.as_mut()?.masks.as_mut().filter(|m| n < m.len())?;
    let taken = masks.remove(n);
    if masks.is_empty() {
        c.effects.as_mut()?.masks = None;
    }
    if let Some(keys) = c.keyframes.take() {
        let renamed = keys.into_iter().filter_map(|(name, k)| {
            let of = name.strip_prefix("mask.").and_then(|r| r.split_once('.'));
            match of.and_then(|(i, field)| Some((i.parse::<usize>().ok()?, field))) {
                Some((i, _)) if i == n => None,
                Some((i, field)) if i > n => Some((format!("mask.{}.{field}", i - 1), k)),
                _ => Some((name, k)),
            }
        });
        c.keyframes = Some(renamed.collect()).filter(|k: &crate::schema::Keyframes| !k.is_empty());
    }
    Some(taken)
}
