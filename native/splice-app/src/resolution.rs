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
    /// Whole, going down a step while pictures are dropped and up again once there is room
    /// ([`Count`]). Paused: whole.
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
    /// How many times Automatic has halved the picture, kept from one playback to the next.
    pub automatic: u8,
    /// Where the second being looked at began: the time, and the counts then.
    second: Option<(Instant, u64, u64)>,
    /// The pictures of this second that left time to spare, and the seconds in a row in which
    /// nearly all did and none was dropped.
    room: u64,
    smooth: u32,
    /// The last time Automatic went up, when it may again, and how long after coming down that is.
    tried: Option<Try>,
    not_before: Option<Instant>,
    hold: Duration,
}

/// Automatic goes up, to see whether the machine keeps up with a larger picture.
#[derive(Clone, Copy, Debug)]
struct Try {
    at: Instant,
    /// How many times the picture was halved before.
    from: u8,
    /// A whole second of it was looked at. / It had to come down again.
    judged: bool,
    failed: bool,
}

/// How long playback takes to get going: Automatic does not judge it by that.
const SETTLING: Duration = Duration::from_millis(500);
/// Automatic goes up a step after this many smooth seconds with time to spare.
const SMOOTH: u32 = 3;
/// But not this soon after it came down; twice as long for each try that failed: it had to come
/// down again within as long of going up, by however many steps. At most [`HOLD_MAX`].
const HOLD: Duration = Duration::from_secs(10);
const HOLD_MAX: Duration = Duration::from_secs(300);
/// Of a playback too short to be judged: so many pictures, and none dropped, say something.
const FEW: u64 = 5;
/// The most of a picture's time on screen that drawing it may take and leave room.
pub const ROOM: f64 = 0.33;

impl Count {
    /// Playback number `run` starts (or goes on) at `now`: a new one tries the whole picture
    /// again, unless Automatic came down too recently.
    pub fn play(&mut self, now: Instant, run: u64) {
        if run == self.run {
            return;
        }
        self.ended(now);
        if self.automatic > 0 && self.may_go_up(now) {
            self.go_up(now, 0);
        }
        (self.run, self.last) = (run, None);
        // (Not only from its first picture: until then the last playback's would be shown as this one's.)
        (self.shown, self.dropped) = (0, 0);
    }

    /// What the playback before `now` says when it ended before it was judged: often nothing, but
    /// that is no success. One that dropped pictures all along shows what a longer one would, and a
    /// try that says nothing leaves things as they were before it.
    fn ended(&mut self, now: Instant) {
        let (shown, dropped) = self.second.take().map_or((0, 0), |(_, s, d)| (self.shown - s, self.dropped - d));
        let bad = dropped > 2 && dropped * 10 > shown + dropped;
        match self.tried.filter(|t| !t.judged) {
            Some(t) if bad || dropped > 0 || shown < FEW => {
                if bad {
                    self.wait_longer(now);
                }
                self.automatic = self.automatic.max(t.from);
                (self.tried, self.not_before) = (None, Some(t.at + self.hold.max(HOLD)));
            }
            // As far as it went it went well: the next one shows more.
            Some(_) => {}
            None if bad => self.come_down(now),
            None => {}
        }
    }

    fn go_up(&mut self, now: Instant, to: u8) {
        self.tried = Some(Try { at: now, from: self.automatic, judged: false, failed: false });
        self.automatic = to;
    }

    fn come_down(&mut self, now: Instant) {
        self.wait_longer(now);
        self.automatic = (self.automatic + 1).min(2);
        self.not_before = Some(now + self.hold);
    }

    /// How long to wait after coming down now: twice as long if a try failed, once for each.
    fn wait_longer(&mut self, now: Instant) {
        match &mut self.tried {
            Some(t) if now.duration_since(t.at) < self.hold.max(HOLD) => {
                if !std::mem::replace(&mut t.failed, true) {
                    self.hold = (self.hold.max(HOLD) * 2).min(HOLD_MAX);
                }
            }
            _ => self.hold = HOLD,
        }
    }

    fn may_go_up(&self, now: Instant) -> bool {
        self.not_before.is_none_or(|t| now >= t)
    }

    /// A picture drawn for timeline frame `frame` reached the monitor at `now`, in playback
    /// number `run` at `rate`. `repeated`: it shows the one before again, for want of the one
    /// due. `room`: it was made with time to spare ([`ROOM`]).
    pub fn picture(&mut self, now: Instant, run: u64, rate: f64, frame: i64, repeated: bool, room: bool) {
        if run != self.run || self.last.is_none() {
            (self.run, self.last) = (run, Some(frame));
            (self.shown, self.dropped) = (1, 0);
            (self.room, self.smooth) = (0, 0);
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
        self.room += u64::from(room);
        let Some((from, shown, dropped)) = self.second else { return };
        if now < from {
            self.second = Some((from, self.shown, self.dropped));
            self.room = 0;
        } else if now.duration_since(from) >= Duration::from_secs(1) {
            let (shown, dropped) = (self.shown - shown, self.dropped - dropped);
            let changed = self.judge(now, shown, dropped);
            self.second = Some((now + if changed { SETTLING } else { Duration::ZERO }, self.shown, self.dropped));
            self.room = 0;
        }
    }

    /// The picture due for timeline frame `frame` was not drawn, for want of the graphics
    /// processor's programs. It counts as dropped as it passes, but a smaller one would have waited
    /// as long: Automatic begins its second anew.
    pub fn unmade(&mut self, now: Instant, run: u64, frame: i64) {
        if run != self.run || self.last.is_none() {
            (self.run, self.shown, self.dropped) = (run, 0, 1);
            (self.room, self.smooth) = (0, 0);
        } else {
            self.dropped += self.last.map_or(0, |l| frame.abs_diff(l));
        }
        self.last = Some(frame);
        self.second = Some((now + SETTLING, self.shown, self.dropped));
    }

    /// What Automatic makes of a second in which `shown` pictures reached the screen and
    /// `dropped` did not. Whether it changed the resolution.
    fn judge(&mut self, now: Instant, shown: u64, dropped: u64) -> bool {
        self.smooth = if dropped == 0 && self.room * 5 >= shown * 4 { self.smooth + 1 } else { 0 };
        if let Some(t) = &mut self.tried {
            t.judged = true;
        }
        if dropped * 10 > shown + dropped && self.automatic < 2 {
            self.come_down(now);
            return true;
        }
        if self.smooth >= SMOOTH && self.automatic > 0 && self.may_go_up(now) {
            self.go_up(now, self.automatic - 1);
            self.smooth = 0;
            return true;
        }
        false
    }

    /// Automatic is chosen anew: it starts from the whole picture.
    pub fn choose(&mut self) {
        (self.automatic, self.tried, self.not_before) = (0, None, None);
    }

    /// Another document: Automatic starts from the whole picture again.
    pub fn reset(&mut self) {
        *self = Count::default();
    }
}

impl SpliceApp {
    /// Whether something reads the picture: the scopes, or one of the eyedroppers.
    pub(crate) fn picture_read(&self) -> bool {
        self.effects.picking
            || self.secondary_picking().is_some()
            || self.raw_picking().is_some()
            || self.visible.contains(&Tab::Scopes)
    }

    /// The resolution a paused monitor is drawn at: whole while something reads the picture.
    pub fn paused_resolution(&self) -> Resolution {
        if self.picture_read() { Resolution::Full } else { self.prefs.paused_resolution }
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
            "Playback resolution: a smaller picture plays more smoothly. Automatic makes it smaller while frames are dropped, and larger again when there is time to spare. Exports and stills always use the whole picture, and so do the scopes while paused.",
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
            c.picture(t, 1, 1.0, f, repeated, true);
        }
        // 12 and 13 were never drawn, 15 showed 14 again; the second 14 is the first one still.
        assert_eq!((c.shown, c.dropped), (4, 3));
        c.picture(t, 2, -4.0, 100, false, true);
        c.picture(t, 2, -4.0, 96, false, true);
        assert_eq!((c.shown, c.dropped), (2, 0), "a new playback, at 4x backwards");
        c.picture(t, 2, -4.0, 90, false, true);
        assert_eq!((c.shown, c.dropped), (3, 2));
        c.play(t, 3);
        assert_eq!((c.shown, c.dropped), (0, 0), "from nothing, before its first picture is there too");
        c.picture(t, 3, 1.0, 5, false, true);
        assert_eq!((c.shown, c.dropped), (1, 0));
    }

    /// Plays from second `from` to second `to` at 25 frames a second on a machine that keeps up
    /// once the picture is halved `needs(second)` times, with room only if `room`; says at which
    /// seconds the resolution changed, and to what.
    fn plays(
        c: &mut Count,
        t: Instant,
        run: u64,
        (from, to): (u64, u64),
        needs: impl Fn(u64) -> u8,
        room: bool,
    ) -> Vec<(u64, u8)> {
        let mut changes = Vec::new();
        c.play(t + Duration::from_secs(from), run);
        for f in from * 25..to * 25 {
            let slow = c.automatic < needs(f / 25);
            // Too slow: every second picture is missing.
            if slow && f % 2 == 1 {
                continue;
            }
            let was = c.automatic;
            c.picture(t + Duration::from_millis(f * 40), run, 1.0, f as i64, false, room && !slow);
            if c.automatic != was {
                changes.push((f / 25, c.automatic));
            }
        }
        changes
    }

    #[test]
    fn automatic_comes_down_while_frames_drop_and_up_again_with_room() {
        let t = Instant::now();
        // Smooth, then a heavy part, then a light one again.
        let mut c = Count::default();
        let heavy = |s: u64| if (5..15).contains(&s) { 2 } else { 0 };
        let changes = plays(&mut c, t, 1, (0, 60), heavy, true);
        let down: Vec<u8> = changes.iter().map(|x| x.1).collect();
        assert_eq!(down, [1, 2, 1, 0], "{changes:?}");
        assert!(changes[1].0 < 9 && (15..=22).contains(&changes[2].0) && changes[3].0 <= 27, "{changes:?}");
        // Without room it stays: the machine only just manages.
        let mut c = Count::default();
        assert_eq!(plays(&mut c, t, 1, (0, 60), heavy, false).len(), 2);
        assert_eq!(c.automatic, 2);
        // The next playback tries the whole picture again, but not one started right away.
        c.play(t + Duration::from_secs(60), 2);
        assert_eq!(c.automatic, 0);
        let mut c = Count::default();
        plays(&mut c, t, 1, (0, 4), |_| 1, true);
        assert_eq!(c.automatic, 1);
        c.play(t + Duration::from_secs(5), 2);
        assert_eq!(c.automatic, 1, "it came down just now");
        // Chosen anew, it starts from the whole picture in any case.
        c.choose();
        assert_eq!(c.automatic, 0);
    }

    /// Half a second without a picture each second, for want of the graphics processor's programs:
    /// counted, but no reason for a smaller picture.
    #[test]
    fn automatic_does_not_mind_what_is_being_prepared() {
        for (prepared, automatic) in [(true, 0), (false, 2)] {
            let t = Instant::now();
            let mut c = Count::default();
            c.play(t, 1);
            for f in (0..250).filter(|f| f % 25 < 13) {
                let now = t + Duration::from_millis(f * 40);
                if prepared && f % 25 == 0 {
                    (f.saturating_sub(12)..f).for_each(|f| c.unmade(now, 1, f as i64));
                }
                c.picture(now, 1, 1.0, f as i64, false, true);
            }
            assert_eq!(c.automatic, automatic);
            assert!(c.dropped > 100, "{}", c.dropped);
        }
    }

    /// On a machine that never manages the whole picture, though a half leaves it room, each try
    /// waits twice as long as the one before; other playbacks in between change nothing.
    #[test]
    fn automatic_does_not_flap() {
        let t = Instant::now();
        let mut c = Count::default();
        let changes = plays(&mut c, t, 1, (0, 1200), |_| 1, true);
        let ups: Vec<u64> = changes.iter().filter(|x| x.1 == 0).map(|x| x.0).collect();
        assert!((3..=8).contains(&ups.len()), "in twenty minutes: {ups:?}");
        assert!(ups.windows(3).all(|w| w[2] - w[1] > w[1] - w[0] || w[2] - w[1] >= 300), "{ups:?}");
        assert!(ups[0] >= 10, "{ups:?}");
        let mut c = Count::default();
        let ups = |run: u64, c: &mut Count| {
            plays(c, t, run, (run * 6, run * 6 + 5), |_| 1, true).iter().filter(|x| x.1 == 1).count()
        };
        let downs: usize = (0..200).map(|run| ups(run + 1, &mut c)).sum();
        assert!((3..=8).contains(&downs), "{downs} times in 200 playbacks of five seconds");
    }

    /// The first `(length, every)` seconds, again and again for `total` seconds: how many pictures
    /// of those that a machine that needs `needs` halvings is asked for it drops, and where each
    /// playback started. Without `room` it goes up with a new playback only.
    fn dropped(needs: u8, room: bool, (length, every): (f64, f64), total: f64) -> (f64, Vec<u8>) {
        let t = Instant::now();
        let mut c = Count::default();
        let (mut lost, mut all, mut starts) = (0, 0, Vec::new());
        for run in 0..(total / every) as u64 {
            let start = run as f64 * every;
            c.play(t + Duration::from_secs_f64(start), run + 1);
            starts.push(c.automatic);
            for f in 0..(length * 25.0) as i64 {
                all += 1;
                if c.automatic < needs && f % 2 == 1 {
                    lost += 1;
                    continue;
                }
                let at = t + Duration::from_secs_f64(start + f as f64 / 25.0);
                c.picture(at, run + 1, 1.0, f, false, room && c.automatic >= needs);
            }
        }
        (lost as f64 / all as f64, starts)
    }

    /// The same for one that manages a quarter only, which it takes two steps to come down to: a
    /// try is one try, in many short playbacks and in a long one.
    #[test]
    fn a_try_that_fails_by_two_steps_doubles_the_wait_once() {
        for (needs, room) in [(1, true), (1, false), (2, true), (2, false)] {
            for length in [5.0, 7.0, 15.0, 1200.0] {
                let (lost, starts) = dropped(needs, room, (length, length), 1200.0);
                let tries = starts.iter().filter(|&&a| a < needs).count();
                assert!(lost < 0.02, "needs {needs}, room {room}, {length} s each: {lost} dropped");
                assert!(tries <= 10, "needs {needs}, room {room}, {length} s each: {tries} started too large");
                assert!(room || length > 1000.0 || tries >= 4, "needs {needs}, {length} s each: {tries} tries");
            }
        }
        // And only once: 10, 20, 40, ... seconds.
        let t = Instant::now();
        let mut c = Count::default();
        let changes = plays(&mut c, t, 1, (0, 200), |_| 2, true);
        let ups: Vec<u64> = changes.windows(2).filter(|w| w[1].1 < w[0].1).map(|w| w[1].0).collect();
        let waits: Vec<u64> = ups.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(waits.len() >= 2, "{ups:?}");
        assert!(waits.iter().zip([20, 40, 80]).all(|(w, want)| (want..want + 6).contains(w)), "{ups:?}");
    }

    /// Playbacks too short to be judged: one that says nothing is no success, so what is known
    /// stays; one that dropped half its pictures says enough.
    #[test]
    fn short_playbacks_do_not_start_at_the_whole_picture_each_time() {
        for length in [0.4, 0.8, 1.2, 1.4] {
            let t = Instant::now();
            let mut c = Count::default();
            plays(&mut c, t, 1, (0, 6), |_| 2, false);
            assert_eq!(c.automatic, 2);
            let mut large = 0;
            for run in 0..300u64 {
                let start = 6.0 + run as f64 * 2.0;
                c.play(t + Duration::from_secs_f64(start), run + 2);
                large += u64::from(c.automatic < 2);
                let every = if c.automatic < 2 { 2 } else { 1 };
                for f in (0..(length * 25.0) as i64).step_by(every) {
                    let at = t + Duration::from_secs_f64(start + f as f64 / 25.0);
                    c.picture(at, run + 2, 1.0, f, false, true);
                }
            }
            // Ten minutes: at most once every ten seconds, and less and less often once it shows.
            let most = if length < 0.7 { 60 } else { 8 };
            assert!((1..=most).contains(&large), "{length} s each: {large} of 300 started too large");
        }
        // Nothing but short ones, from the start.
        let (_, starts) = dropped(2, true, (1.2, 3.0), 60.0);
        assert!(starts.iter().filter(|&&a| a < 2).count() <= 5, "{starts:?}");
        // And where the machine keeps up they leave the whole picture alone.
        let (_, starts) = dropped(0, true, (1.2, 3.0), 60.0);
        assert!(starts.iter().all(|&a| a == 0), "{starts:?}");
        // Also after a heavy part: once they went well it stays up.
        let t = Instant::now();
        let mut c = Count::default();
        plays(&mut c, t, 1, (0, 6), |_| 2, true);
        for run in 0..20 {
            plays(&mut c, t, run + 2, (20 + run, 21 + run), |_| 0, true);
            assert_eq!(c.automatic, 0, "playback {run}");
        }
    }

    #[test]
    fn preferences_of_a_later_version_still_read() {
        let r: Vec<Resolution> = serde_json::from_str(r#"["half","automatic","full","an eighth"]"#).unwrap();
        assert_eq!(r, [Resolution::Half, Resolution::Automatic, Resolution::Full, Resolution::Full]);
        assert_eq!(serde_json::to_string(&Resolution::Full).unwrap(), "\"full\"");
    }
}
