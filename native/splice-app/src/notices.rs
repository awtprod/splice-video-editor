//! What the engine says of a clip (`splice_engine::Notice`), as the user reads it: under the monitors,
//! over a picture that is not there, and in an export's report.

use egui::{Color32, CornerRadius, Rect, Ui, pos2, vec2};
use splice_engine::{Notice, NoticeKind};
use splice_model::Project;

use crate::theme;

/// The notice with the clip's name (its own, else its file's), never the number the project knows
/// it by. Words that begin with the file's name are not given it twice.
pub fn said(p: &Project, n: &Notice) -> String {
    let text = n.kind.text();
    let Some(clip) = n.clip.as_ref().and_then(|c| p.clip(c)) else { return text };
    let media = clip.media_id.as_ref().and_then(|m| p.media_by_id(m)).map(|m| m.name.as_str());
    let own = clip.extra.get("name").and_then(|v| v.as_str());
    match own.or(media).map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) if !text.starts_with(name) && !media.is_some_and(|m| !m.is_empty() && text.starts_with(m)) => {
            format!("{name}: {text}")
        }
        _ => text,
    }
}

/// Why a clip in the frame has no picture, if one has none.
pub fn no_picture(notices: &[Notice]) -> Option<&str> {
    notices.iter().find_map(|n| match &n.kind {
        NoticeKind::NoPicture(why) => Some(why.as_str()),
        _ => None,
    })
}

/// Writes `why` over the lower part of a monitor's picture `rect`, in as many lines as it takes.
pub fn over_picture(ui: &Ui, rect: Rect, why: &str) {
    let edge = 8.0;
    let wrap = (rect.width() - 4.0 * edge).clamp(40.0, 640.0);
    let font = egui::FontId::proportional(13.0);
    let text = ui.painter().layout(why.to_owned(), font, theme::WARN, wrap);
    let size = (text.size() + vec2(2.0 * edge, edge)).min(rect.size());
    let low = rect.center().y.max(rect.max.y - edge - size.y);
    // (Taller than half the picture: as high as it needs.)
    let top = low.min(rect.max.y - size.y).max(rect.min.y);
    let place = Rect::from_min_size(pos2(rect.center().x - size.x / 2.0, top), size);
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    painter.rect_filled(place, CornerRadius::same(4), Color32::from_black_alpha(200));
    painter.galley(place.min + vec2(edge, edge / 2.0), text, theme::WARN);
    ui.interact(place, ui.scope_id().with("no picture"), egui::Sense::hover())
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, why));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_has_the_clips_name_once_and_no_number() {
        let v = serde_json::json!({"name": "p", "width": 64, "height": 36, "fps": 24,
        "media": [{"id": "m", "name": "A001.braw", "src": "/x/A001.braw", "type": "video", "duration": 2}],
        "clips": [
            {"id": "id-5", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
            {"id": "id-6", "mediaId": "m", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 0, "name": "Wide"},
        ]});
        let p = splice_model::migrate::open_any(&v.to_string()).unwrap().project;
        let n = |clip: &str, kind| said(&p, &Notice { clip: Some(clip.into()), kind });
        let dropped = || NoticeKind::Dropped { file: "A001.braw".into(), first: 3, last: 4, shown: 2 };
        let words = "A001.braw: the camera dropped frames 3 to 4; frame 2 is shown in their place";
        assert_eq!(n("id-5", dropped()), words);
        assert_eq!(n("id-6", dropped()), words);
        let odd = || NoticeKind::Warning("something".into());
        assert_eq!((n("id-5", odd()), n("id-6", odd())), ("A001.braw: something".into(), "Wide: something".into()));
        assert_eq!(n("gone", odd()), "something");
        assert_eq!(no_picture(&[Notice { clip: None, kind: odd() }]), None);
    }
}
