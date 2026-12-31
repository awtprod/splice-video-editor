//! What the panel offers to begin with, by the state of the project, and what the user points at:
//! "Ask the assistant…" on a clip, a media item or a gap puts it beside the message.

use egui::Ui;
use serde_json::{Value, json};
use splice_model::schema::{ClipKind, TrackRef};
use splice_model::{ClipId, MediaId, Time};

use super::change::short;
use super::tools::{clip_name, secs};
use crate::app::SpliceApp;
use crate::clip_menu::MenuTarget;

/// The most things pointed at with one message, and clips in one of them.
const POINTED: usize = 6;
const CLIPS: usize = 50;

/// Something the user pointed at.
#[derive(Clone, Debug, PartialEq)]
pub struct Pointed {
    /// As the panel names it.
    pub label: String,
    /// As the model is told of it.
    pub what: Value,
}

impl SpliceApp {
    /// What to ask for next.
    pub(super) fn ideas(&self) -> Vec<&'static str> {
        let p = self.doc.project();
        if p.media.is_empty() && p.clips.is_empty() {
            return vec![
                "What can you do for me?",
                "Bring in the videos from a folder and lay them out by the time they were shot.",
                "Set up a vertical sequence for Shorts.",
            ];
        }
        if p.clips.is_empty() {
            return vec![
                "Look at my footage and tell me what is in it.",
                "Lay all clips on the timeline in the order they were shot.",
                "Make a rough cut of the best moments.",
            ];
        }
        let picked: Vec<_> = self.selection.iter().filter_map(|c| p.clip(c)).collect();
        if !picked.is_empty() {
            let sound = picked.iter().any(|c| c.kind == ClipKind::Audio || c.embedded_audio == Some(true));
            let mut v = Vec::new();
            if picked.iter().any(|c| c.kind == ClipKind::Video) {
                v.extend(["Balance the colour of what I selected.", "Follow the face in it with a blur."]);
            }
            if picked.iter().any(|c| c.kind == ClipKind::Title) {
                v.push("Give this title a better place and look.");
            }
            if sound {
                v.extend(["Cut the long pauses out of it.", "Clean up the voice in it."]);
            }
            v.push("What is in it?");
            return v;
        }
        // (Sound that came with a picture, or a clip that has its own: not only music.)
        let talks = |c: &&std::sync::Arc<splice_model::schema::Clip>| {
            c.kind == ClipKind::Audio && c.link_group.is_some() || c.embedded_audio == Some(true)
        };
        let speech = splice_speech::whisper::runs_here().is_ok() && p.clips.iter().any(|c| talks(&c));
        let finished = p.clips.iter().any(|c| c.kind == ClipKind::Title)
            || p.clips.iter().filter(|c| c.color.is_some()).count() * 2 > p.clips.len();
        if finished {
            let captions = speech && p.captions.iter().flatten().next().is_none();
            return vec![
                "Check the cut for gaps, flash frames and loud spots.",
                if captions { "Make captions from what is said." } else { "Tell me what is on my timeline." },
                "Bring the mix to -14 LUFS with clear speech.",
                "Export it for YouTube.",
                "Hand it over to Resolve as FCPXML.",
            ];
        }
        let mut v = vec![
            "Tell me what is on my timeline.",
            "Cut the long pauses out.",
            "Match the colour of all clips to the first one.",
            "Put a title over the beginning.",
        ];
        if speech {
            v.insert(1, "Take out the ums.");
        }
        v
    }

    /// Puts what was pointed at beside the message, ready to be written.
    fn ask_about(&mut self, what: Option<Pointed>) {
        let about = &mut self.agent.view.about;
        if let Some(w) = what.filter(|w| !about.contains(w)) {
            about.truncate(POINTED - 1);
            about.push(w);
        }
        self.show_assistant();
    }

    /// The item of the timeline's menu, on a clip and on none.
    pub(crate) fn ask_section(&mut self, ui: &mut Ui, target: &MenuTarget) {
        if ui.button("Ask the assistant…").clicked() {
            let what = self.pointed(target);
            self.ask_about(what);
            ui.close();
        }
        ui.separator();
    }

    /// The same of the bins' menu.
    pub(crate) fn ask_about_media(&mut self, ui: &mut Ui, ids: &[MediaId]) {
        if ui.button("Ask the assistant…").clicked() {
            let p = self.doc.project();
            let names: Vec<String> = ids.iter().filter_map(|i| Some(short(&p.media_by_id(i)?.name))).collect();
            let label = if let [one] = &names[..] { one.clone() } else { format!("{} media items", names.len()) };
            let what = json!({ "media": ids.iter().take(CLIPS).map(|i| i.as_str()).collect::<Vec<_>>() });
            self.ask_about((!names.is_empty()).then_some(Pointed { label, what }));
            ui.close();
        }
    }

    fn pointed(&self, target: &MenuTarget) -> Option<Pointed> {
        let p = self.doc.project();
        if let Some(id) = &target.clip {
            let all: Vec<&ClipId> =
                if self.selection.contains(id) { self.selection.iter().collect() } else { vec![id] };
            let c = p.clip(id)?;
            // (A clip and its own sound are one thing to the user.)
            let one = all.iter().all(|o| {
                p.clip(o).is_some_and(|o| o.id == c.id || o.link_group.is_some() && o.link_group == c.link_group)
            });
            let label = if one {
                format!("“{}” at {}", short(&clip_name(p, c)), p.timecode().label(c.start))
            } else {
                format!("{} clips", all.len())
            };
            let named = all.iter().map(|c| c.as_str()).filter(|c| c.chars().count() <= 80);
            let mut what = json!({ "clips": named.take(CLIPS).collect::<Vec<_>>() });
            if all.len() > CLIPS {
                what["inAll"] = json!(all.len());
            }
            return Some(Pointed { label, what });
        }
        let lane = target.lane?;
        let (from, to) = self.gap_at(lane, target.at);
        let label = match to {
            Some(_) => format!("Gap on {lane} at {}", p.timecode().label(from)),
            None => format!("{lane} at {}", p.timecode().label(target.at)),
        };
        let what = match to {
            Some(to) => json!({ "gap": { "track": lane.to_string(), "from": secs(from), "to": secs(to) } }),
            None => json!({ "place": { "track": lane.to_string(), "at": secs(target.at) } }),
        };
        Some(Pointed { label, what })
    }

    /// The empty stretch of a track around `at`; without an end behind its last clip.
    fn gap_at(&self, lane: TrackRef, at: Time) -> (Time, Option<Time>) {
        let on = || self.doc.project().clips.iter().filter(move |c| c.track == lane);
        let from = on().map(|c| c.end()).filter(|e| *e <= at).max().unwrap_or(Time::ZERO);
        (from, on().map(|c| c.start).filter(|s| *s > at).min())
    }
}
