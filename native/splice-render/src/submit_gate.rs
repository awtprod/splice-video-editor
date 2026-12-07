//! Holds background threads' queue submissions while the window's surface may be reconfigured.
//!
//! wgpu reconfigures a surface by waiting for the device to go idle and fails the configure
//! ("Failed to wait for GPU to come idle before reconfiguring the Surface") when another thread
//! submits during that wait. The window's thread [raises](SubmitGate::raise) the gate before
//! anything that may reconfigure (a resize, a scale change, showing the window) and
//! [clears](SubmitGate::clear) it once the frames that follow have been painted;
//! [`crate::Gpu::submit`] on any other thread waits while it is raised. The window's own thread
//! never waits: its configures and submissions are already in order.

use std::sync::{Condvar, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

/// A raised gate lets submissions through after this long even if nobody clears it (a window
/// that stopped drawing, minimised, must not stall an export).
const MAX_HOLD: Duration = Duration::from_millis(1500);
/// How long [`SubmitGate::raise`] waits for a submission already under way.
const MAX_DRAIN: Duration = Duration::from_secs(2);

pub struct SubmitGate {
    owner: ThreadId,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    raised_at: Option<Instant>,
    raises: u64,
    in_flight: u32,
}

impl SubmitGate {
    /// A gate owned by the calling thread (the window's).
    pub fn new() -> SubmitGate {
        SubmitGate { owner: std::thread::current().id(), state: Mutex::default(), changed: Condvar::new() }
    }

    /// Stops new background submissions and waits (briefly) for those under way to finish.
    /// Raising again while raised restarts the hold.
    pub fn raise(&self) {
        let Ok(mut s) = self.state.lock() else { return };
        s.raised_at = Some(Instant::now());
        s.raises += 1;
        let deadline = Instant::now() + MAX_DRAIN;
        while s.in_flight > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                log::warn!("submit gate: a background submission is still running after {MAX_DRAIN:?}");
                break;
            }
            s = match self.changed.wait_timeout(s, left) {
                Ok((s, _)) => s,
                Err(_) => return,
            };
        }
    }

    /// Lets background submissions through again.
    pub fn clear(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.raised_at = None;
        }
        self.changed.notify_all();
    }

    pub fn is_raised(&self) -> bool {
        self.state.lock().map(|s| s.raised_at.is_some_and(|t| t.elapsed() < MAX_HOLD)).unwrap_or(false)
    }

    /// How many times the gate has been raised (the window counts frames from the last one).
    pub fn raises(&self) -> u64 {
        self.state.lock().map(|s| s.raises).unwrap_or(0)
    }

    /// Waits while raised, then counts a submission under way until the guard drops. `None` on
    /// the owning thread, which never waits.
    pub(crate) fn enter(&self) -> Option<Entered<'_>> {
        if std::thread::current().id() == self.owner {
            return None;
        }
        let mut s = self.state.lock().ok()?;
        while let Some(t) = s.raised_at {
            let left = MAX_HOLD.saturating_sub(t.elapsed());
            if left.is_zero() {
                break;
            }
            s = self.changed.wait_timeout(s, left).ok()?.0;
        }
        s.in_flight += 1;
        Some(Entered(self))
    }
}

impl Default for SubmitGate {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) struct Entered<'a>(&'a SubmitGate);

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        if let Ok(mut s) = self.0.state.lock() {
            s.in_flight -= 1;
        }
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_raised_gate_holds_other_threads_until_cleared_and_never_the_owner() {
        let gate = Arc::new(SubmitGate::new());
        assert!(gate.enter().is_none(), "the owner never waits");
        gate.raise();
        let passed = Arc::new(AtomicBool::new(false));
        let (g, p) = (gate.clone(), passed.clone());
        let t = std::thread::spawn(move || {
            let _e = g.enter().expect("another thread is counted");
            p.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!passed.load(Ordering::SeqCst), "held while raised");
        gate.clear();
        t.join().unwrap();
        assert!(passed.load(Ordering::SeqCst));
    }

    #[test]
    fn raise_waits_for_a_submission_under_way() {
        let gate = Arc::new(SubmitGate::new());
        let g = gate.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || {
            let _e = g.enter().unwrap();
            tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(150));
        });
        rx.recv().unwrap();
        let start = Instant::now();
        gate.raise();
        assert!(start.elapsed() >= Duration::from_millis(100), "raise returned before the submission ended");
        t.join().unwrap();
        assert_eq!(gate.raises(), 1);
    }

    #[test]
    fn a_forgotten_gate_lets_submissions_through_after_the_hold() {
        let gate = Arc::new(SubmitGate::new());
        gate.raise();
        let g = gate.clone();
        let start = Instant::now();
        std::thread::spawn(move || drop(g.enter())).join().unwrap();
        assert!(start.elapsed() >= MAX_HOLD - Duration::from_millis(50));
        assert!(!gate.is_raised());
    }
}
