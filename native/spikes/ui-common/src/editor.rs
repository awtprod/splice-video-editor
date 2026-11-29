//! The timeline's behaviour, shared by both spikes: viewport maths, hit testing, click and
//! rubber-band selection, drag-move and trim with snapping, undo. A spike forwards pointer
//! events in panel-local logical pixels and draws what `Editor` says; it holds no editing
//! logic of its own, so the code-size comparison measures the toolkits, not this.

use crate::model::{Clip, FPS_DEN, FPS_NUM, TRACKS, Timeline, TrackKind, VIDEO_TRACKS};

pub const HEADER_W: f32 = 64.0;
pub const RULER_H: f32 = 26.0;
pub const TRACK_H: f32 = 30.0;
pub const SCROLLBAR_H: f32 = 12.0;
pub const TRIM_HANDLE_W: f32 = 6.0;
pub const SNAP_PX: f32 = 8.0;
pub const MIN_PX_PER_FRAME: f64 = 0.002;
pub const MAX_PX_PER_FRAME: f64 = 40.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Primary,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Body,
    TrimStart,
    TrimEnd,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Nothing,
    Ruler,
    Header(usize),
    Clip(u32, Zone),
    Empty(usize),
    ScrollThumb,
    ScrollTrack,
}

/// Which part of the panel the pointer is over, so the spike can set a cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorHint {
    Default,
    Move,
    ResizeHorizontal,
    Crosshair,
}

#[derive(Clone, Debug)]
enum Gesture {
    Idle,
    Scrub,
    Pan {
        last: (f32, f32),
    },
    Thumb {
        grab_dx: f32,
    },
    Move {
        anchor: f64,
        orig: Vec<Clip>,
        primary: u32,
    },
    Trim {
        orig: Vec<Clip>,
        primary: u32,
        start_edge: bool,
        anchor: f64,
    },
    Rubber {
        from: (f64, f32),
        to: (f64, f32),
        additive: bool,
        base: Vec<u32>,
    },
}

pub struct Editor {
    pub tl: Timeline,
    /// Frame at the left edge of the clip area.
    pub left: f64,
    pub px_per_frame: f64,
    /// Vertical scroll in pixels.
    pub top: f32,
    /// Panel size in logical pixels.
    pub width: f32,
    pub height: f32,
    pub selected: Vec<bool>,
    pub selected_count: usize,
    pub snapping: bool,
    /// The frame a drag snapped to, for drawing the snap line.
    pub snapped_at: Option<i64>,
    pub playing: bool,
    /// Shuttle speed in multiples of real time (J/K/L).
    pub speed: f64,
    play_origin: Option<(f64, f64)>,
    gesture: Gesture,
    snap_points: Vec<i64>,
    undo: Vec<Vec<Clip>>,
    redo: Vec<Vec<Clip>>,
    /// Bumped on every change that needs a redraw; spikes compare it to skip work.
    pub revision: u64,
}

impl Editor {
    pub fn new(tl: Timeline) -> Self {
        let n = tl.clips.len();
        Editor {
            tl,
            left: 0.0,
            px_per_frame: 0.5,
            top: 0.0,
            width: 800.0,
            height: 400.0,
            selected: vec![false; n],
            selected_count: 0,
            snapping: true,
            snapped_at: None,
            playing: false,
            speed: 0.0,
            play_origin: None,
            gesture: Gesture::Idle,
            snap_points: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            revision: 0,
        }
    }

    // ---- viewport -------------------------------------------------------------------

    pub fn set_size(&mut self, w: f32, h: f32) {
        if (w, h) != (self.width, self.height) {
            self.width = w;
            self.height = h;
            self.clamp_scroll();
            self.revision += 1;
        }
    }

    pub fn clip_area_w(&self) -> f32 {
        (self.width - HEADER_W).max(1.0)
    }

    pub fn tracks_h(&self) -> f32 {
        (self.height - RULER_H - SCROLLBAR_H).max(1.0)
    }

    pub fn x_of(&self, frame: f64) -> f32 {
        HEADER_W + ((frame - self.left) * self.px_per_frame) as f32
    }

    pub fn frame_at(&self, x: f32) -> f64 {
        self.left + (x - HEADER_W) as f64 / self.px_per_frame
    }

    pub fn track_y(&self, track: usize) -> f32 {
        RULER_H + track as f32 * TRACK_H - self.top
    }

    pub fn track_at(&self, y: f32) -> Option<usize> {
        if y < RULER_H || y > self.height - SCROLLBAR_H {
            return None;
        }
        let t = ((y - RULER_H + self.top) / TRACK_H).floor();
        (t >= 0.0 && (t as usize) < TRACKS).then_some(t as usize)
    }

    pub fn visible_frames(&self) -> (i64, i64) {
        let a = self.left.floor() as i64;
        let b = (self.left + self.clip_area_w() as f64 / self.px_per_frame).ceil() as i64 + 1;
        (a, b)
    }

    pub fn visible_tracks(&self) -> std::ops::Range<usize> {
        let first = (self.top / TRACK_H).floor().max(0.0) as usize;
        let last = ((self.top + self.tracks_h()) / TRACK_H).ceil() as usize;
        first.min(TRACKS)..last.min(TRACKS)
    }

    /// Visible clip ids per visible track, the only clips a spike draws.
    pub fn for_each_visible(&self, mut f: impl FnMut(usize, &Clip)) {
        let (a, b) = self.visible_frames();
        for tr in self.visible_tracks() {
            for id in self.tl.visible_on_track(tr, a, b) {
                f(tr, &self.tl.clips[id as usize]);
            }
        }
    }

    pub fn zoom_around(&mut self, x: f32, factor: f64) {
        let f = self.frame_at(x);
        self.px_per_frame = (self.px_per_frame * factor).clamp(MIN_PX_PER_FRAME, MAX_PX_PER_FRAME);
        self.left = f - (x - HEADER_W) as f64 / self.px_per_frame;
        self.clamp_scroll();
        self.revision += 1;
    }

    pub fn zoom_to_fit(&mut self) {
        let d = self.tl.duration().max(1) as f64;
        self.px_per_frame =
            (self.clip_area_w() as f64 / d).clamp(MIN_PX_PER_FRAME, MAX_PX_PER_FRAME);
        self.left = 0.0;
        self.revision += 1;
    }

    pub fn scroll_by(&mut self, dx_px: f32, dy_px: f32) {
        self.left += dx_px as f64 / self.px_per_frame;
        self.top += dy_px;
        self.clamp_scroll();
        self.revision += 1;
    }

    fn clamp_scroll(&mut self) {
        let max_left = (self.tl.duration() as f64
            - self.clip_area_w() as f64 / self.px_per_frame * 0.5)
            .max(0.0);
        self.left = self.left.clamp(0.0, max_left);
        let max_top = (TRACKS as f32 * TRACK_H - self.tracks_h()).max(0.0);
        self.top = self.top.clamp(0.0, max_top);
    }

    /// Horizontal scrollbar thumb as (x, width) in panel pixels.
    pub fn thumb(&self) -> (f32, f32) {
        let total = (self.tl.duration() as f64).max(1.0);
        let shown = self.clip_area_w() as f64 / self.px_per_frame;
        let w = ((shown / total).min(1.0) * self.clip_area_w() as f64).max(24.0) as f32;
        let x = HEADER_W + ((self.left / total) * self.clip_area_w() as f64) as f32;
        (x.min(self.width - w), w)
    }

    // ---- hit testing ----------------------------------------------------------------

    pub fn hit(&self, x: f32, y: f32) -> Hit {
        if y >= self.height - SCROLLBAR_H {
            let (tx, tw) = self.thumb();
            return if x >= tx && x <= tx + tw {
                Hit::ScrollThumb
            } else {
                Hit::ScrollTrack
            };
        }
        if y < RULER_H {
            return if x >= HEADER_W {
                Hit::Ruler
            } else {
                Hit::Nothing
            };
        }
        let Some(tr) = self.track_at(y) else {
            return Hit::Nothing;
        };
        if x < HEADER_W {
            return Hit::Header(tr);
        }
        let f = self.frame_at(x).floor() as i64;
        // Allow grabbing a trim handle a few pixels outside the clip.
        let slop = (TRIM_HANDLE_W as f64 / self.px_per_frame).ceil() as i64;
        let mut best: Option<(u32, Zone)> = None;
        for id in self.tl.visible_on_track(tr, f - slop, f + slop + 1) {
            let c = &self.tl.clips[id as usize];
            let x0 = self.x_of(c.start as f64);
            let x1 = self.x_of(c.end() as f64);
            let handles = x1 - x0 > TRIM_HANDLE_W * 3.0;
            if handles && (x - x0).abs() <= TRIM_HANDLE_W {
                best = Some((id, Zone::TrimStart));
            } else if handles && (x - x1).abs() <= TRIM_HANDLE_W {
                best = Some((id, Zone::TrimEnd));
            } else if x >= x0 && x < x1 && best.is_none() {
                best = Some((id, Zone::Body));
            }
        }
        match best {
            Some((id, z)) => Hit::Clip(id, z),
            None => Hit::Empty(tr),
        }
    }

    pub fn cursor_hint(&self, x: f32, y: f32) -> CursorHint {
        match (&self.gesture, self.hit(x, y)) {
            (Gesture::Trim { .. }, _) | (_, Hit::Clip(_, Zone::TrimStart | Zone::TrimEnd)) => {
                CursorHint::ResizeHorizontal
            }
            (Gesture::Move { .. }, _) | (_, Hit::Clip(_, Zone::Body)) => CursorHint::Move,
            (Gesture::Rubber { .. }, _) | (_, Hit::Empty(_)) => CursorHint::Crosshair,
            _ => CursorHint::Default,
        }
    }

    // ---- selection --------------------------------------------------------------------

    pub fn is_selected(&self, id: u32) -> bool {
        self.selected[id as usize]
    }

    fn set_selected(&mut self, id: u32, on: bool) {
        let s = &mut self.selected[id as usize];
        if *s != on {
            *s = on;
            if on {
                self.selected_count += 1
            } else {
                self.selected_count -= 1
            }
        }
    }

    /// Select a clip and its linked partner (linked selection).
    fn select_linked(&mut self, id: u32, on: bool) {
        self.set_selected(id, on);
        if let Some(l) = self.tl.clips[id as usize].link {
            self.set_selected(l, on);
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected.iter_mut().for_each(|s| *s = false);
        self.selected_count = 0;
        self.revision += 1;
    }

    pub fn select_all(&mut self) {
        self.selected.iter_mut().for_each(|s| *s = true);
        self.selected_count = self.selected.len();
        self.revision += 1;
    }

    pub fn selected_ids(&self) -> Vec<u32> {
        (0..self.selected.len() as u32)
            .filter(|&i| self.selected[i as usize])
            .collect()
    }

    // ---- pointer ----------------------------------------------------------------------

    pub fn pointer_down(&mut self, x: f32, y: f32, button: Button, mods: Mods) {
        self.revision += 1;
        if button == Button::Middle {
            self.gesture = Gesture::Pan { last: (x, y) };
            return;
        }
        match self.hit(x, y) {
            Hit::Ruler => {
                self.gesture = Gesture::Scrub;
                self.scrub_to(x);
            }
            Hit::ScrollThumb => {
                let (tx, _) = self.thumb();
                self.gesture = Gesture::Thumb { grab_dx: x - tx };
            }
            Hit::ScrollTrack => {
                let (tx, tw) = self.thumb();
                let page = self.clip_area_w() * if x < tx { -0.9 } else { 0.9 };
                let _ = tw;
                self.scroll_by(page, 0.0);
            }
            Hit::Clip(id, zone) => {
                if mods.ctrl {
                    let on = !self.is_selected(id);
                    self.select_linked(id, on);
                    return;
                }
                if !self.is_selected(id) {
                    if !mods.shift {
                        self.clear_selection();
                    }
                    self.select_linked(id, true);
                }
                self.collect_snap_points();
                let anchor = self.frame_at(x);
                match zone {
                    Zone::Body => {
                        let orig = self
                            .selected_ids()
                            .into_iter()
                            .map(|i| self.tl.clips[i as usize].clone())
                            .collect();
                        self.gesture = Gesture::Move {
                            anchor,
                            orig,
                            primary: id,
                        };
                    }
                    Zone::TrimStart | Zone::TrimEnd => {
                        let c = &self.tl.clips[id as usize];
                        let mut orig = vec![c.clone()];
                        if let Some(l) = c.link {
                            orig.push(self.tl.clips[l as usize].clone());
                        }
                        self.gesture = Gesture::Trim {
                            orig,
                            primary: id,
                            start_edge: zone == Zone::TrimStart,
                            anchor,
                        };
                    }
                }
            }
            Hit::Empty(_) | Hit::Header(_) | Hit::Nothing => {
                let base = if mods.shift {
                    self.selected_ids()
                } else {
                    Vec::new()
                };
                if !mods.shift {
                    self.clear_selection();
                }
                let p = (self.frame_at(x), y + self.top);
                self.gesture = Gesture::Rubber {
                    from: p,
                    to: p,
                    additive: mods.shift,
                    base,
                };
            }
        }
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) {
        match std::mem::replace(&mut self.gesture, Gesture::Idle) {
            Gesture::Idle => {}
            Gesture::Scrub => {
                self.scrub_to(x);
                self.gesture = Gesture::Scrub;
            }
            Gesture::Pan { last } => {
                self.scroll_by(last.0 - x, last.1 - y);
                self.gesture = Gesture::Pan { last: (x, y) };
            }
            Gesture::Thumb { grab_dx } => {
                let total = self.tl.duration().max(1) as f64;
                self.left = ((x - grab_dx - HEADER_W) as f64 / self.clip_area_w() as f64) * total;
                self.clamp_scroll();
                self.revision += 1;
                self.gesture = Gesture::Thumb { grab_dx };
            }
            Gesture::Move {
                anchor,
                orig,
                primary,
                ..
            } => {
                let rows = match self.track_at(y) {
                    Some(t) => {
                        t as i32
                            - orig
                                .iter()
                                .find(|c| c.id == primary)
                                .map_or(0, |c| c.track as i32)
                    }
                    None => 0,
                };
                self.apply_move(anchor, x, &orig, primary, rows);
                self.gesture = Gesture::Move {
                    anchor,
                    orig,
                    primary,
                };
            }
            Gesture::Trim {
                orig,
                primary,
                start_edge,
                anchor,
            } => {
                self.apply_trim(anchor, x, &orig, primary, start_edge);
                self.gesture = Gesture::Trim {
                    orig,
                    primary,
                    start_edge,
                    anchor,
                };
            }
            Gesture::Rubber {
                from,
                additive,
                base,
                ..
            } => {
                let to = (self.frame_at(x), y + self.top);
                self.apply_rubber(from, to, &base);
                self.gesture = Gesture::Rubber {
                    from,
                    to,
                    additive,
                    base,
                };
            }
        }
    }

    pub fn pointer_up(&mut self, x: f32, y: f32) {
        self.pointer_move(x, y);
        match std::mem::replace(&mut self.gesture, Gesture::Idle) {
            Gesture::Move { orig, .. } | Gesture::Trim { orig, .. } => {
                let changed = orig.iter().any(|c| self.tl.clips[c.id as usize] != *c);
                if changed {
                    self.undo.push(orig);
                    self.redo.clear();
                }
                self.tl.reindex();
            }
            _ => {}
        }
        self.snapped_at = None;
        self.revision += 1;
    }

    pub fn is_dragging(&self) -> bool {
        !matches!(self.gesture, Gesture::Idle)
    }

    /// Rubber band in panel pixels: (x0, y0, x1, y1).
    pub fn rubber_rect(&self) -> Option<(f32, f32, f32, f32)> {
        if let Gesture::Rubber { from, to, .. } = &self.gesture {
            let (ax, bx) = (self.x_of(from.0), self.x_of(to.0));
            let (ay, by) = (from.1 - self.top, to.1 - self.top);
            Some((ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)))
        } else {
            None
        }
    }

    /// Mouse wheel: plain scrolls time, Shift scrolls tracks, Ctrl zooms around the cursor.
    /// `dy` is in pixels, positive = content moves up (wheel down).
    pub fn wheel(&mut self, x: f32, dx: f32, dy: f32, mods: Mods) {
        if mods.ctrl {
            self.zoom_around(x, (-(dy as f64) * 0.0025).exp());
        } else if mods.shift {
            self.scroll_by(dx, dy);
        } else {
            self.scroll_by(dx + dy, 0.0);
        }
    }

    fn scrub_to(&mut self, x: f32) {
        self.tl.playhead = self.frame_at(x).round().max(0.0) as i64;
        self.play_origin = None;
        self.revision += 1;
    }

    // ---- editing ----------------------------------------------------------------------

    fn collect_snap_points(&mut self) {
        let (a, b) = self.visible_frames();
        let pad = b - a;
        let mut pts = vec![self.tl.playhead];
        pts.extend(
            self.tl
                .markers
                .iter()
                .map(|m| m.frame)
                .filter(|&f| f >= a - pad && f <= b + pad),
        );
        for tr in 0..TRACKS {
            for id in self.tl.visible_on_track(tr, a - pad, b + pad) {
                if !self.selected[id as usize] {
                    let c = &self.tl.clips[id as usize];
                    pts.push(c.start);
                    pts.push(c.end());
                }
            }
        }
        pts.sort_unstable();
        pts.dedup();
        self.snap_points = pts;
    }

    /// The nearest snap point to `f` within the snap distance.
    fn snap(&self, f: i64) -> Option<i64> {
        if !self.snapping {
            return None;
        }
        let tol = (SNAP_PX as f64 / self.px_per_frame).ceil() as i64;
        let i = self.snap_points.partition_point(|&p| p < f);
        [i.wrapping_sub(1), i]
            .into_iter()
            .filter_map(|j| self.snap_points.get(j).copied())
            .filter(|p| (p - f).abs() <= tol)
            .min_by_key(|p| (p - f).abs())
    }

    fn apply_move(&mut self, anchor: f64, x: f32, orig: &[Clip], primary: u32, rows: i32) {
        let mut delta = (self.frame_at(x) - anchor).round() as i64;
        let p = orig
            .iter()
            .find(|c| c.id == primary)
            .expect("primary is selected");
        // Never move a clip before frame 0.
        let min_start = orig.iter().map(|c| c.start).min().unwrap_or(0);
        delta = delta.max(-min_start);
        self.snapped_at = None;
        let s = p.start + delta;
        let e = p.end() + delta;
        let by_start = self.snap(s).map(|t| (t - s, t));
        let by_end = self.snap(e).map(|t| (t - e, t));
        if let Some((adj, at)) = [by_start, by_end]
            .into_iter()
            .flatten()
            .min_by_key(|(adj, _)| adj.abs())
        {
            delta += adj;
            self.snapped_at = Some(at);
        }
        let mut touched = [false; TRACKS];
        for c in orig {
            let range = match self.tl.tracks[c.track as usize].kind {
                TrackKind::Video => 0..VIDEO_TRACKS as i32,
                TrackKind::Audio => VIDEO_TRACKS as i32..TRACKS as i32,
            };
            let t = (c.track as i32 + rows).clamp(range.start, range.end - 1) as u16;
            let live = &mut self.tl.clips[c.id as usize];
            touched[live.track as usize] = true;
            live.start = c.start + delta;
            live.track = t;
            touched[t as usize] = true;
        }
        // Keep each touched track's index sorted while dragging (track changes move ids).
        if rows != 0
            || orig
                .iter()
                .any(|c| self.tl.clips[c.id as usize].track != c.track)
        {
            self.tl.reindex();
        } else {
            for (t, on) in touched.iter().enumerate() {
                if *on {
                    self.tl.resort_track(t);
                }
            }
        }
        self.revision += 1;
    }

    fn apply_trim(&mut self, anchor: f64, x: f32, orig: &[Clip], primary: u32, start_edge: bool) {
        let p = orig
            .iter()
            .find(|c| c.id == primary)
            .expect("primary")
            .clone();
        let mut d = (self.frame_at(x) - anchor).round() as i64;
        self.snapped_at = None;
        let edge = if start_edge { p.start + d } else { p.end() + d };
        if let Some(t) = self.snap(edge) {
            d += t - edge;
            self.snapped_at = Some(t);
        }
        for c in orig {
            let live = &mut self.tl.clips[c.id as usize];
            if start_edge {
                // The in point can move back to the source's first frame, forward to one frame before the out.
                let dd = d.clamp(-c.src_in, c.len - 1).max(-c.start);
                live.start = c.start + dd;
                live.src_in = c.src_in + dd;
                live.len = c.len - dd;
            } else {
                live.len = (c.len + d).clamp(1, c.src_len - c.src_in);
            }
        }
        for c in orig {
            self.tl.resort_track(c.track as usize);
        }
        self.tl.max_len = self.tl.max_len.max(
            orig.iter()
                .map(|c| self.tl.clips[c.id as usize].len)
                .max()
                .unwrap_or(0),
        );
        self.revision += 1;
    }

    fn apply_rubber(&mut self, from: (f64, f32), to: (f64, f32), base: &[u32]) {
        self.selected.iter_mut().for_each(|s| *s = false);
        self.selected_count = 0;
        for &id in base {
            self.set_selected(id, true);
        }
        let (f0, f1) = (from.0.min(to.0), from.0.max(to.0));
        let (y0, y1) = (from.1.min(to.1), from.1.max(to.1));
        let t0 = (((y0 - RULER_H) / TRACK_H).floor().max(0.0)) as usize;
        let t1 = (((y1 - RULER_H) / TRACK_H).floor().max(0.0) as usize).min(TRACKS - 1);
        if y1 < RULER_H {
            return;
        }
        for tr in t0..=t1 {
            let ids: Vec<u32> = self
                .tl
                .visible_on_track(tr, f0.floor() as i64, f1.ceil() as i64 + 1)
                .collect();
            for id in ids {
                self.set_selected(id, true);
            }
        }
        self.revision += 1;
    }

    pub fn undo(&mut self) -> bool {
        self.swap_history(true)
    }

    pub fn redo(&mut self) -> bool {
        self.swap_history(false)
    }

    fn swap_history(&mut self, undo: bool) -> bool {
        let Some(entry) = (if undo {
            self.undo.pop()
        } else {
            self.redo.pop()
        }) else {
            return false;
        };
        let current: Vec<Clip> = entry
            .iter()
            .map(|c| self.tl.clips[c.id as usize].clone())
            .collect();
        for c in entry {
            let id = c.id as usize;
            self.tl.clips[id] = c;
        }
        if undo {
            self.redo.push(current)
        } else {
            self.undo.push(current)
        }
        self.tl.reindex();
        self.revision += 1;
        true
    }

    pub fn undo_depth(&self) -> usize {
        self.undo.len()
    }

    // ---- transport --------------------------------------------------------------------

    pub fn set_speed(&mut self, speed: f64, now_s: f64) {
        self.speed = speed;
        self.playing = speed != 0.0;
        self.play_origin = self.playing.then_some((now_s, self.tl.playhead as f64));
        self.revision += 1;
    }

    pub fn toggle_play(&mut self, now_s: f64) {
        let s = if self.playing { 0.0 } else { 1.0 };
        self.set_speed(s, now_s);
    }

    /// J/K/L shuttle: repeated L or J doubles the speed in that direction.
    pub fn shuttle(&mut self, dir: i32, now_s: f64) {
        let s = match dir {
            0 => 0.0,
            d if (d as f64) * self.speed > 0.0 => (self.speed * 2.0).clamp(-8.0, 8.0),
            d => d as f64,
        };
        self.set_speed(s, now_s);
    }

    /// Advance the playhead. Returns true if it moved.
    pub fn tick(&mut self, now_s: f64) -> bool {
        let Some((t0, f0)) = self.play_origin else {
            return false;
        };
        let f = (f0 + (now_s - t0) * self.speed * FPS_NUM as f64 / FPS_DEN as f64).max(0.0) as i64;
        if f != self.tl.playhead {
            self.tl.playhead = f;
            self.revision += 1;
            true
        } else {
            false
        }
    }

    pub fn step(&mut self, frames: i64) {
        self.tl.playhead = (self.tl.playhead + frames).max(0);
        self.play_origin = None;
        self.playing = false;
        self.speed = 0.0;
        self.revision += 1;
    }

    /// Jump to the previous or next edit point on any track.
    pub fn jump_edit(&mut self, forward: bool) {
        let ph = self.tl.playhead;
        let mut best: Option<i64> = None;
        for tr in 0..TRACKS {
            let list = &self.tl.by_track[tr];
            let i = list.partition_point(|&id| self.tl.clips[id as usize].start <= ph);
            let cands = if forward {
                [
                    list.get(i).map(|&id| self.tl.clips[id as usize].start),
                    i.checked_sub(1)
                        .and_then(|j| list.get(j))
                        .map(|&id| self.tl.clips[id as usize].end())
                        .filter(|&e| e > ph),
                ]
            } else {
                [
                    i.checked_sub(1)
                        .and_then(|j| list.get(j))
                        .map(|&id| self.tl.clips[id as usize].start)
                        .filter(|&s| s < ph),
                    i.checked_sub(2)
                        .and_then(|j| list.get(j))
                        .map(|&id| self.tl.clips[id as usize].end()),
                ]
            };
            for c in cands.into_iter().flatten() {
                best = Some(match best {
                    None => c,
                    Some(b) if forward => b.min(c),
                    Some(b) => b.max(c),
                });
            }
        }
        if let Some(b) = best {
            self.tl.playhead = b;
            self.revision += 1;
        }
    }

    /// Scroll so the playhead stays on screen while playing.
    pub fn follow_playhead(&mut self) {
        let x = self.x_of(self.tl.playhead as f64);
        if x > self.width - 40.0 || x < HEADER_W {
            self.left = self.tl.playhead as f64 - 40.0 / self.px_per_frame;
            self.clamp_scroll();
            self.revision += 1;
        }
    }

    pub fn add_marker(&mut self) {
        let f = self.tl.playhead;
        let n = self.tl.markers.len() + 1;
        let i = self.tl.markers.partition_point(|m| m.frame < f);
        self.tl.markers.insert(
            i,
            crate::model::Marker {
                frame: f,
                name: format!("Marker {n}"),
                label: 2,
            },
        );
        self.revision += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Editor {
        let mut e = Editor::new(Timeline::generate(2000, 1));
        e.set_size(1200.0, 600.0);
        e.px_per_frame = 1.0;
        e
    }

    #[test]
    fn zoom_keeps_the_frame_under_the_cursor() {
        let mut e = editor();
        e.left = 1000.0;
        let before = e.frame_at(500.0);
        e.zoom_around(500.0, 3.0);
        assert!((e.frame_at(500.0) - before).abs() < 1e-6);
    }

    #[test]
    fn click_selects_linked_pair_and_drag_moves_with_undo() {
        let mut e = editor();
        let id = e.tl.by_track[0][0];
        let c = e.tl.clips[id as usize].clone();
        let x = e.x_of(c.start as f64 + c.len as f64 / 2.0);
        let y = e.track_y(0) + TRACK_H / 2.0;
        e.snapping = false;
        e.pointer_down(x, y, Button::Primary, Mods::default());
        assert!(e.is_selected(id) && e.is_selected(c.link.unwrap()));
        e.pointer_up(x + 37.0, y);
        assert_eq!(e.tl.clips[id as usize].start, c.start + 37);
        assert_eq!(e.tl.clips[c.link.unwrap() as usize].start, c.start + 37);
        assert!(e.undo());
        assert_eq!(e.tl.clips[id as usize].start, c.start);
    }

    #[test]
    fn move_snaps_to_the_playhead() {
        let mut e = editor();
        let id = e.tl.by_track[0][0];
        let c = e.tl.clips[id as usize].clone();
        e.tl.playhead = c.start + 100;
        let x = e.x_of(c.start as f64 + 10.0);
        let y = e.track_y(0) + 5.0;
        e.pointer_down(x, y, Button::Primary, Mods::default());
        e.pointer_move(x + 97.0, y); // 3 px short of the playhead: snaps
        assert_eq!(e.tl.clips[id as usize].start, c.start + 100);
        assert_eq!(e.snapped_at, Some(c.start + 100));
    }

    #[test]
    fn trim_stops_at_the_source_start() {
        let mut e = editor();
        let id = e.tl.by_track[0][0];
        let c = e.tl.clips[id as usize].clone();
        e.snapping = false;
        let x = e.x_of(c.start as f64);
        let y = e.track_y(0) + 5.0;
        e.pointer_down(x, y, Button::Primary, Mods::default());
        e.pointer_up(x - 100_000.0, y);
        let t = &e.tl.clips[id as usize];
        assert_eq!(t.src_in, 0.max(c.src_in - c.start.min(c.src_in)));
        assert_eq!(t.end(), c.end());
    }

    #[test]
    fn rubber_band_selects_what_it_covers() {
        let mut e = editor();
        // From the track headers, so the band never starts on a clip.
        e.pointer_down(10.0, RULER_H + 1.0, Button::Primary, Mods::default());
        e.pointer_up(HEADER_W + 400.0, RULER_H + TRACK_H * 3.5);
        let mut expected = 0;
        for tr in 0..4 {
            expected +=
                e.tl.visible_on_track(
                    tr,
                    e.frame_at(10.0).floor() as i64,
                    e.frame_at(HEADER_W + 400.0).ceil() as i64 + 1,
                )
                .count();
        }
        assert!(expected > 0);
        assert_eq!(e.selected_count, expected);
    }
}
