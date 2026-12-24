//! The loudness meter's worker: measuring costs far more than a frame allows when sound has
//! piled up (a dialog held the interface, a slow machine), so the interface hands over what was
//! played and shows the last figures worked out.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use splice_audio::loudness::Meter;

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
}

impl Worker {
    /// Hands over what was played since the last call; never waits for the measuring.
    pub fn played(&mut self, rate: u32, channels: usize, samples: Vec<f32>, missed: u64) {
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
        match queue.try_send(Played { run, rate, channels, samples, missed }) {
            Ok(()) => self.sent += 1,
            Err(TrySendError::Full(p) | TrySendError::Disconnected(p)) => {
                self.missed = p.missed + (p.samples.len() / channels.max(1)) as u64;
            }
        }
    }

    /// Starts again: what was handed over before now does not count.
    pub fn reset(&mut self) {
        self.shared.run.fetch_add(1, Ordering::Release);
        self.missed = 0;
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
                whole: meter.measurement(),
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
    let slices: Vec<&[f32]> = planes.iter().map(Vec::as_slice).collect();
    if let Err(e) = meter.add(&slices, p.samples.len() / p.channels) {
        log::warn!("{e}");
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
            w.played(RATE, 2, piece.to_vec(), u64::from(i == 3) * 480);
        }
        settle(&w);
        let l = w.shown().expect("measured");
        assert!((l.seconds - 1.5).abs() < 1e-9 && (l.missed - 0.01).abs() < 1e-9, "{l:?}");
        assert!((l.whole.true_peak + 6.02).abs() < 0.1 && (l.momentary + 6.0).abs() < 0.3, "{l:?}");
        // Reset with loud sound still waiting: only what comes after counts.
        w.played(RATE, 2, tone(2.0, 1.0), 99);
        w.reset();
        assert!(w.shown().is_none(), "nothing measured since the reset");
        settle(&w);
        assert!(w.shown().is_none(), "sound from before the reset came back");
        w.played(RATE, 2, tone(0.5, 0.25), 0);
        settle(&w);
        let l = w.shown().expect("measured");
        assert!((l.seconds - 0.5).abs() < 1e-9 && l.missed == 0.0, "{l:?}");
        assert!((l.whole.true_peak + 12.04).abs() < 0.1, "{l:?}");
    }

    #[test]
    fn handing_over_sound_never_waits_and_what_does_not_fit_is_counted() {
        let mut w = Worker::default();
        let (pieces, frames) = (WAITING + 300, 480);
        let mut slowest = Duration::ZERO;
        for _ in 0..pieces {
            let samples = vec![0.1; frames * 2];
            let t = Instant::now();
            w.played(RATE, 2, samples, 0);
            slowest = slowest.max(t.elapsed());
        }
        settle(&w);
        w.played(RATE, 2, vec![0.1; frames * 2], 0);
        settle(&w);
        let l = w.shown().expect("measured");
        let told = (l.seconds + l.missed) * f64::from(RATE);
        println!("{} of {pieces} pieces missed; slowest hand-over {slowest:?}", l.missed * 100.0);
        assert_eq!(told.round() as usize, (pieces + 1) * frames, "every frame is measured or counted as missed");
    }
}
