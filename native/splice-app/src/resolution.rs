//! Playback resolution: how much of the program picture the monitor draws, chosen apart for
//! playing and for standing still, and the count of pictures that did not make it to the screen.
//!
//! At a half or a quarter the sources are decoded to that size, the sequence is composed at that
//! size, and the monitor scales the result up; everything stays where it is. Exports, stills and
//! thumbnails come from engines of their own and never see it, and a paused monitor is whole
//! while the scopes or the eyedropper read it.

use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use serde::{Deserialize, Serialize};

use crate::app::{SpliceApp, Tab};
use crate::commands::Command;
use crate::theme;

/// How much of the picture's width and height is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Resolution {
    Half,
    Quarter,
    /// Whole, going down a step while pictures are dropped. Paused: whole.
    Automatic,
    // Last: also what a preferences file of a later version says in words of its own.
    #[default]
    #[serde(other)]
    Full,
}

impl Resolution {
    pub const PLAYING: [Resolution; 4] =
        [Resolution::Full, Resolution::Half, Resolution::Quarter, Resolution::Automatic];
    pub const PAUSED: [Resolution; 3] = [Resolution::Full, Resolution::Half, Resolution::Quarter];

    pub fn label(self) -> &'static str {
        match self {
            Resolution::Full => "Full",
            Resolution::Half => "1/2",
            Resolution::Quarter => "1/4",
            Resolution::Automatic => "Automatic",
        }
    }

    /// How many times the picture is halved (Automatic: where it starts).
    pub fn halvings(self) -> u8 {
        match self {
            Resolution::Full | Resolution::Automatic => 0,
            Resolution::Half => 1,
            Resolution::Quarter => 2,
        }
    }
}

/// The size a `seq`-sized sequence is composed at for a monitor of `view` pixels: never more
/// than the monitor shows, and at a reduced resolution never more than that part of the sequence.
pub fn drawn_size(view: (u32, u32), seq: (u32, u32), halvings: u8) -> (u32, u32) {
    if halvings == 0 {
        return view;
    }
    let part = (seq.0.div_ceil(1 << halvings).max(16), seq.1.div_ceil(1 << halvings).max(16));
    if part.0 < view.0 && part.1 < view.1 { part } else { view }
}

/// Pictures shown and dropped in the playback in progress, and what Automatic makes of them.
#[derive(Debug, Default)]
pub struct Count {
    /// The playback counted (a picture of an earlier one is not).
    run: u64,
    last: Option<i64>,
    pub shown: u64,
    pub dropped: u64,
    /// What Automatic has come down to, kept from one playback to the next.
    pub automatic: u8,
    /// Where the second being looked at began: the time, and the counts then.
    second: Option<(Instant, u64, u64)>,
}

/// How long playback takes to get going: Automatic does not judge it by that.
const SETTLING: Duration = Duration::from_millis(500);

impl Count {
    /// A picture drawn for timeline frame `frame` reached the monitor at `now`, in playback
    /// number `run` at `rate`. `repeated`: it shows the one before again, for want of the one due.
    pub fn picture(&mut self, now: Instant, run: u64, rate: f64, frame: i64, repeated: bool) {
        if run != self.run || self.last.is_none() {
            (self.run, self.last) = (run, Some(frame));
            (self.shown, self.dropped) = (1, 0);
            self.second = Some((now + SETTLING, 1, 0));
            return;
        }
        let gone = self.last.replace(frame).map_or(0, |l| frame.abs_diff(l));
        if gone == 0 {
            return;
        }
        // At 2× every second frame is meant to be passed over.
        self.dropped += gone.saturating_sub(rate.abs().round().max(1.0) as u64) + u64::from(repeated);
        self.shown += u64::from(!repeated);
        let Some((from, shown, dropped)) = self.second else { return };
        if now < from {
            self.second = Some((from, self.shown, self.dropped));
        } else if now.duration_since(from) >= Duration::from_secs(1) {
            let (shown, dropped) = (self.shown - shown, self.dropped - dropped);
            let wait = if dropped * 10 > shown + dropped && self.automatic < 2 {
                self.automatic += 1;
                SETTLING
            } else {
                Duration::ZERO
            };
            self.second = Some((now + wait, self.shown, self.dropped));
        }
    }

    /// Another document: Automatic starts from the whole picture again.
    pub fn reset(&mut self) {
        *self = Count::default();
    }
}

impl SpliceApp {
    /// The resolution a paused monitor is drawn at: whole while something reads the picture.
    pub fn paused_resolution(&self) -> Resolution {
        if self.effects.picking || self.visible.contains(&Tab::Scopes) {
            Resolution::Full
        } else {
            self.prefs.paused_resolution
        }
    }

    /// The program monitor's playback settings (its row of controls).
    pub(crate) fn resolution_ui(&mut self, ui: &mut Ui) {
        let now = self.prefs.playback_resolution;
        let playing = self.transport.rate != 0.0;
        let halved = self.program.renderer.halvings();
        let label = match now {
            // What it is drawing at, once that is not the whole picture.
            Resolution::Automatic if playing && halved > 0 => {
                format!("Automatic ({})", ["Full", "1/2", "1/4"][usize::from(halved.min(2))])
            }
            r => r.label().to_owned(),
        };
        let menu = ui.menu_button(RichText::new(label).small(), |ui| {
            ui.label(RichText::new("While playing").small().color(theme::MUTED));
            for r in Resolution::PLAYING {
                if ui.radio(now == r, r.label()).clicked() {
                    self.pending.push(Command::PlaybackResolution(r));
                    ui.close();
                }
            }
            ui.separator();
            ui.label(RichText::new("While paused").small().color(theme::MUTED));
            for r in Resolution::PAUSED {
                if ui.radio(self.prefs.paused_resolution == r, r.label()).clicked() {
                    self.pending.push(Command::PausedResolution(r));
                    ui.close();
                }
            }
            ui.separator();
            let mut show = self.prefs.show_dropped;
            if ui.checkbox(&mut show, "Show dropped frames").changed() {
                self.pending.push(Command::ShowDropped(show));
            }
        });
        menu.response.on_hover_text(
            "Playback resolution: a smaller picture plays more smoothly. Exports, stills and scopes always use the whole picture.",
        );
    }

    /// What the last playback dropped, while it plays.
    pub(crate) fn dropped_ui(&self, ui: &mut Ui) {
        let (shown, dropped) = (self.transport.shown, self.transport.dropped);
        if !self.prefs.show_dropped || self.transport.rate == 0.0 || dropped == 0 {
            return;
        }
        let tip = format!(
            "{dropped} of {} frames did not reach the screen since playback started. The sound and the export are not affected. A lower playback resolution (the menu in this row) helps.",
            shown + dropped
        );
        ui.label(RichText::new(format!("{dropped} dropped")).small().color(theme::WARN)).on_hover_text(tip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reduced_monitor_is_composed_at_its_part_of_the_sequence() {
        assert_eq!(drawn_size((1280, 720), (3840, 2160), 0), (1280, 720));
        assert_eq!(drawn_size((1280, 720), (3840, 2160), 1), (1280, 720), "the pane is smaller already");
        assert_eq!(drawn_size((1280, 720), (3840, 2160), 2), (960, 540));
        assert_eq!(drawn_size((1280, 720), (1920, 1080), 2), (480, 270));
        assert_eq!(drawn_size((1280, 720), (20, 20), 2), (16, 16));
    }

    #[test]
    fn what_did_not_reach_the_screen_is_counted() {
        let t = Instant::now();
        let mut c = Count::default();
        for (f, repeated) in [(10, false), (11, false), (14, false), (14, true), (15, true), (16, false)] {
            c.picture(t, 1, 1.0, f, repeated);
        }
        // 12 and 13 were never drawn, 15 showed 14 again; the second 14 is the first one still.
        assert_eq!((c.shown, c.dropped), (4, 3));
        c.picture(t, 2, -4.0, 100, false);
        c.picture(t, 2, -4.0, 96, false);
        assert_eq!((c.shown, c.dropped), (2, 0), "a new playback, at 4x backwards");
        c.picture(t, 2, -4.0, 90, false);
        assert_eq!((c.shown, c.dropped), (3, 2));
    }

    #[test]
    fn automatic_comes_down_while_frames_drop_and_never_goes_up() {
        let t = Instant::now();
        let mut c = Count::default();
        let mut frame = 0;
        let mut second = |c: &mut Count, from: u64, step: usize| {
            for ms in (from..from + 1000).step_by(40 * step) {
                c.picture(t + Duration::from_millis(ms), 1, 1.0, frame, false);
                frame += step as i64;
            }
        };
        // Slow to start, then smooth: nothing changes.
        c.picture(t, 1, 1.0, -9, false);
        second(&mut c, 100, 1);
        second(&mut c, 1100, 1);
        assert!(c.dropped > 0 && c.automatic == 0, "{c:?}");
        // Every second frame gone: down a step, and again, and there it stays.
        second(&mut c, 2100, 2);
        assert_eq!(c.automatic, 1, "{c:?}");
        second(&mut c, 3100, 2);
        second(&mut c, 4100, 2);
        second(&mut c, 5100, 2);
        assert_eq!(c.automatic, 2, "{c:?}");
        second(&mut c, 6100, 2);
        second(&mut c, 7100, 1);
        second(&mut c, 8100, 1);
        assert_eq!(c.automatic, 2, "{c:?}");
    }

    #[test]
    fn preferences_of_a_later_version_still_read() {
        let r: Vec<Resolution> = serde_json::from_str(r#"["half","automatic","full","an eighth"]"#).unwrap();
        assert_eq!(r, [Resolution::Half, Resolution::Automatic, Resolution::Full, Resolution::Full]);
        assert_eq!(serde_json::to_string(&Resolution::Full).unwrap(), "\"full\"");
    }
}
