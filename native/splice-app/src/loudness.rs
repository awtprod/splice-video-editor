//! The loudness meter's worker: measuring costs far more than a frame allows when sound has
//! piled up (a dialog held the interface, a slow machine), so the interface hands over what was
//! played and shows the last figures worked out.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use splice_audio::loudness::Meter;
use splice_audio::realtime::Start;

use crate::program::Loudness;

/// How often the figures are worked out while sound comes in (the windows move in 100 ms steps).
const EVERY: Duration = Duration::from_millis(100);
/// Pieces of sound waiting to be measured, at most (one a frame: many seconds' worth). Beyond
/// it, and past the engine's own few seconds, sound is counted as missed.
const WAITING: usize = 1024;

/// Sound as it was played (interleaved), and the frames lost before it.
struct Played {
    /// The measurement it belongs to ([`Worker::reset`] starts another).
    run: u64,
    rate: u32,
    channels: usize,
    samples: Vec<f32>,
    missed: u64,
    /// Where in it the sound does not follow on from what was played before.
    starts: Vec<Start>,
}

#[derive(Default)]
struct Shared {
    /// The figures, and the measurement they are of.
    shown: Mutex<(u64, Option<Loudness>)>,
    /// The measurement wanted now.
    run: AtomicU64,
    /// Pieces whose figures are shown.
    done: AtomicU64,
}

/// Measures the loudness of what was played on a thread of its own.
#[derive(Default)]
pub struct Worker {
    shared: Arc<Shared>,
    /// The worker's thread, from the first sound played.
    queue: Option<SyncSender<Played>>,
    sent: u64,
    /// Frames not handed over (the queue was full), told with the next piece.
    missed: u64,
    /// The next piece does not follow on from the last one handed over.
    apart: bool,
}

impl Worker {
    /// Hands over what was played since the last call; never waits for the measuring.
    pub fn played(&mut self, rate: u32, channels: usize, samples: Vec<f32>, missed: u64, mut starts: Vec<Start>) {
        let queue = self.queue.get_or_insert_with(|| {
            let (queue, played) = sync_channel(WAITING);
            let shared = self.shared.clone();
            if let Err(e) =
                std::thread::Builder::new().name("splice-loudness".into()).spawn(move || measure(&shared, &played))
            {
                log::warn!("the loudness meter did not start: {e}");
            }
            queue
        });
        let run = self.shared.run.load(Ordering::Relaxed);
        let missed = missed + std::mem::take(&mut self.missed);
        if std::mem::take(&mut self.apart) && starts.first().is_none_or(|s| s.frame > 0) {
            starts.insert(0, Start { frame: 0, sequence_start: false });
        }
        match queue.try_send(Played { run, rate, channels, samples, missed, starts }) {
            Ok(()) => self.sent += 1,
            Err(TrySendError::Full(p) | TrySendError::Disconnected(p)) => {
                self.apart = true;
                self.missed = p.missed + (p.samples.len() / channels.max(1)) as u64;
            }
        }
    }

    /// Sound was played that does not count: what counts next does not follow on.
    pub fn passed_over(&mut self) {
        self.apart = true;
    }

    /// Starts again: what was handed over before now does not count.
    pub fn reset(&mut self) {
        self.shared.run.fetch_add(1, Ordering::Release);
        self.missed = 0;
        // (Mid-programme when it is playing: what was heard before is not in the measurement.)
        self.apart = true;
    }

    /// The last figures worked out (`None`: nothing measured since the reset).
    pub fn shown(&self) -> Option<Loudness> {
        let shown = self.shared.shown.lock().ok()?;
        shown.1.filter(|_| shown.0 == self.shared.run.load(Ordering::Relaxed))
    }

    /// Sound was handed over whose figures are not shown yet.
    pub fn busy(&self) -> bool {
        self.shared.done.load(Ordering::Acquire) < self.sent
    }
}

/// The worker: until the [`Worker`] is dropped.
fn measure(shared: &Shared, played: &Receiver<Played>) {
    let mut meter: Option<(u32, usize, Meter)> = None;
    let (mut run, mut missed, mut taken) = (0, 0u64, 0u64);
    let mut read: Option<Instant> = None;
    loop {
        // Figures are due once this long has passed since the last ones.
        let due = read.map_or(Duration::ZERO, |t| EVERY.saturating_sub(t.elapsed()));
        let waiting = taken > shared.done.load(Ordering::Relaxed);
        let piece = if waiting {
            match played.recv_timeout(due) {
                Ok(p) => Some(p),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match played.recv() {
                Ok(p) => Some(p),
                Err(_) => return,
            }
        };
        if let Some(p) = piece {
            taken += 1;
            if p.run != run {
                (run, meter, missed) = (p.run, None, 0);
            }
            // (Sound from before a reset is passed over.)
            if p.run == shared.run.load(Ordering::Acquire) {
                add(&mut meter, &mut missed, p);
            }
        }
        // More is waiting: measure it first, but keep the figures coming.
        if read.is_some_and(|t| t.elapsed() < EVERY) {
            continue;
        }
        let figures = meter.as_ref().map(|(rate, _, meter)| {
            let (momentary, short_term) = meter.now();
            Loudness {
                momentary,
                short_term,
                whole: meter.so_far(),
                seconds: meter.seconds(),
                missed: missed as f64 / f64::from(*rate),
            }
        });
        if let Ok(mut shown) = shared.shown.lock() {
            *shown = (run, figures);
        }
        shared.done.store(taken, Ordering::Release);
        read = Some(Instant::now());
    }
}

fn add(meter: &mut Option<(u32, usize, Meter)>, missed: &mut u64, p: Played) {
    if meter.as_ref().is_none_or(|(rate, channels, _)| (*rate, *channels) != (p.rate, p.channels)) {
        // (One rate per measurement: another device starts it again.)
        *meter = Meter::new(p.channels, p.rate).ok().map(|m| (p.rate, p.channels, m));
        *missed = 0;
    }
    let Some((_, _, meter)) = meter else { return };
    *missed += p.missed;
    let planes: Vec<Vec<f32>> =
        (0..p.channels).map(|c| p.samples.iter().skip(c).step_by(p.channels).copied().collect()).collect();
    let frames = p.samples.len() / p.channels;
    let mut from = 0;
    for start in p.starts.iter().map(Some).chain([None]) {
        let to = start.map_or(frames, |s| s.frame.min(frames));
        let slices: Vec<&[f32]> = planes.iter().map(|c| &c[from..to]).collect();
        if let Err(e) = meter.add(&slices, to - from) {
            log::warn!("{e}");
        }
        if let Some(s) = start {
            meter.resume(s.sequence_start);
        }
        from = to;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn tone(seconds: f64, amplitude: f64) -> Vec<f32> {
        (0..(seconds * f64::from(RATE)) as usize)
            .flat_map(|i| {
                let x = (amplitude * (std::f64::consts::TAU * 997.0 * i as f64 / f64::from(RATE)).sin()) as f32;
                [x, x]
            })
            .collect()
    }

    fn settle(w: &Worker) {
        let t = Instant::now();
        while w.busy() {
            assert!(t.elapsed() < Duration::from_secs(60), "the worker stopped");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_last_piece_is_in_the_figures_and_a_reset_forgets_what_was_waiting() {
        let mut w = Worker::default();
        assert!(w.shown().is_none() && !w.busy());
        for (i, piece) in tone(1.5, 0.5).chunks(1600).enumerate() {
            w.played(RATE, 2, piece.to_vec(), u64::from(i == 3) * 480, vec![]);
        }
        settle(&w);
        let l = w.shown().expect("measured");
        assert!((l.seconds - 1.5).abs() < 1e-9 && (l.missed - 0.01).abs() < 1e-9, "{l:?}");
        assert!((l.whole.true_peak + 6.02).abs() < 0.1 && (l.momentary + 6.0).abs() < 0.3, "{l:?}");
        // Reset with loud sound still waiting: only what comes after counts.
        w.played(RATE, 2, tone(2.0, 1.0), 99, vec![]);
        w.reset();
        assert!(w.shown().is_none(), "nothing measured since the reset");
        settle(&w);
        assert!(w.shown().is_none(), "sound from before the reset came back");
        w.played(RATE, 2, tone(0.5, 0.25), 0, vec![]);
        settle(&w);
        let l = w.shown().expect("measured");
        assert!((l.seconds - 0.5).abs() < 1e-9 && l.missed == 0.0, "{l:?}");
        assert!((l.whole.true_peak + 12.04).abs() < 0.1, "{l:?}");
    }

    #[test]
    fn a_device_at_another_rate_starts_the_measurement_again() {
        let mut w = Worker::default();
        w.played(RATE, 2, tone(1.0, 0.5), 480, vec![]);
        settle(&w);
        // The same 997 Hz at 44.1 kHz.
        let other: Vec<f32> = (0..88_200)
            .map(|i| (0.25 * (std::f64::consts::TAU * 997.0 * f64::from(i / 2) / 44_100.0).sin()) as f32)
            .collect();
        w.played(44_100, 2, other, 0, vec![]);
        settle(&w);
        let l = w.shown().expect("measured");
        assert!((l.seconds - 1.0).abs() < 1e-9 && l.missed == 0.0, "{l:?}");
        assert!((l.whole.true_peak + 12.04).abs() < 0.1 && (l.momentary + 12.0).abs() < 0.3, "{l:?}");
    }

    /// The figures after `pieces` (samples, and where they do not follow on), handed over one by
    /// one; with `each`, it is given the true peak after every one of them.
    fn heard(pieces: &[(&[f32], Vec<Start>)], each: Option<&dyn Fn(f64)>) -> Loudness {
        let mut w = Worker::default();
        for (samples, starts) in pieces {
            w.played(RATE, 2, samples.to_vec(), 0, starts.clone());
            if let Some(each) = each {
                settle(&w);
                each(w.shown().expect("measured").whole.true_peak);
            }
        }
        settle(&w);
        w.shown().unwrap()
    }

    fn offline(samples: &[f32]) -> f64 {
        let mut m = Meter::new(2, RATE).unwrap();
        let side = |c: usize| samples.iter().skip(c).step_by(2).copied().collect::<Vec<f32>>();
        m.add(&[&side(0), &side(1)], samples.len() / 2).unwrap();
        m.measurement().true_peak
    }

    const FROM_THE_START: Start = Start { frame: 0, sequence_start: true };
    const FROM_ELSEWHERE: Start = Start { frame: 0, sequence_start: false };

    #[test]
    fn true_peak_of_a_steady_tone_is_steady_while_playing_and_over_stops() {
        let tone = tone(2.0, 0.4);
        let full = 20.0 * 0.4f64.log10();
        // Pieces that end anywhere in the wave, the first in the middle of it.
        let ends = [3_001, 3_013, 9_000, 9_007, 30_011, 61_003, 95_999];
        let mut from = 1_013;
        let mut pieces = Vec::new();
        for (n, to) in ends.into_iter().enumerate() {
            // Two stops: what follows starts at another point of the wave.
            let stop = [0, 4, 6].contains(&n);
            from += if stop && n > 0 { 11 } else { 0 };
            pieces.push((&tone[from * 2..to * 2], if stop { vec![FROM_ELSEWHERE] } else { vec![] }));
            from = to;
        }
        let l = heard(&pieces, Some(&|tp| assert!((tp - full).abs() < 0.05, "{tp} dBTP for a tone of {full}")));
        assert!((l.whole.true_peak - full).abs() < 0.02, "{l:?}");
        // The jump may lie inside a piece, and a reset in the middle of it starts there.
        let mut joined = tone[2_026..6_002].to_vec();
        joined.extend_from_slice(&tone[6_024..12_000]);
        let jump = Start { frame: 1_988, sequence_start: false };
        heard(&[(&joined, vec![FROM_ELSEWHERE, jump])], Some(&|tp| assert!((tp - full).abs() < 0.05, "{tp}")));
        let mut w = Worker::default();
        w.played(RATE, 2, tone[..6_002].to_vec(), 0, vec![FROM_THE_START]);
        w.reset();
        w.played(RATE, 2, tone[6_002..12_000].to_vec(), 0, vec![]);
        settle(&w);
        let tp = w.shown().unwrap().whole.true_peak;
        assert!((tp - full).abs() < 0.05, "{tp} after a reset");
    }

    #[test]
    fn true_peak_of_a_programme_played_through_is_the_offline_one() {
        // A tone at a quarter of the rate whose peaks lie between its samples, 3 dB over them,
        // for a moment; it starts at full level on the first sample and ends in silence.
        let quarter: Vec<f32> = (0..9_600)
            .map(|i| {
                let level = if i / 2 < 48 { 0.9 } else { 0.1 };
                let x = (std::f64::consts::FRAC_PI_2 * (f64::from(i / 2) + 0.5)).sin();
                (level * x) as f32
            })
            .chain(std::iter::repeat_n(0.0, 480))
            .collect();
        let want = offline(&quarter);
        assert!(want > -1.0, "between the samples: {want}");
        for frames in [1, 7, 48, 511, 5_040] {
            let pieces: Vec<_> = (quarter.chunks(frames * 2).take(if frames == 1 { 300 } else { usize::MAX }))
                .enumerate()
                .map(|(n, p)| (p, if n == 0 { vec![FROM_THE_START] } else { vec![] }))
                .collect();
            let l = heard(&pieces, None);
            assert!((l.whole.true_peak - want).abs() < 1e-6, "{} in pieces of {frames}, not {want}", l.whole.true_peak);
        }
    }

    #[test]
    fn handing_over_sound_never_waits_and_what_does_not_fit_is_counted() {
        let mut w = Worker::default();
        let (pieces, frames) = (WAITING + 300, 480);
        let mut slowest = Duration::ZERO;
        for _ in 0..pieces {
            let samples = vec![0.1; frames * 2];
            let t = Instant::now();
            w.played(RATE, 2, samples, 0, vec![]);
            slowest = slowest.max(t.elapsed());
        }
        settle(&w);
        w.played(RATE, 2, vec![0.1; frames * 2], 0, vec![]);
        settle(&w);
        let l = w.shown().expect("measured");
        let told = (l.seconds + l.missed) * f64::from(RATE);
        println!("{} of {pieces} pieces missed; slowest hand-over {slowest:?}", l.missed * 100.0);
        assert_eq!(told.round() as usize, (pieces + 1) * frames, "every frame is measured or counted as missed");
    }
}
