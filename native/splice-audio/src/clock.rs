//! The time the realtime engine and its device run on: the system's, or (feature `test-hooks`,
//! off by default) one that is stepped.
//!
//! A stepped clock stands still while any of its threads works and goes on to the next moment one
//! of them waits for once all of them wait, one thread at a time. What a test then sees is what
//! the engine did and not how fast the machine was: a block the feeder hands over too late is as
//! late as on any machine, and a machine that is busy makes nothing late.

use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Clock {
    start: Instant,
    #[cfg(feature = "test-hooks")]
    steps: Option<std::sync::Arc<steps::Steps>>,
}

impl Clock {
    /// The system's time, from now on.
    pub fn system() -> Clock {
        Clock {
            start: Instant::now(),
            #[cfg(feature = "test-hooks")]
            steps: None,
        }
    }

    /// The time since the clock was made.
    pub fn now(&self) -> Duration {
        #[cfg(feature = "test-hooks")]
        if let Some(s) = &self.steps {
            return s.now();
        }
        self.start.elapsed()
    }

    pub fn sleep(&self, d: Duration) {
        #[cfg(feature = "test-hooks")]
        if let Some(s) = &self.steps {
            return s.sleep(d);
        }
        std::thread::sleep(d);
    }

    /// The next message, waited for at most `wait` (without end if `None`). Who sends one calls
    /// [`Clock::sent`].
    pub fn recv<T>(&self, rx: &Receiver<T>, wait: Option<Duration>) -> Result<T, RecvTimeoutError> {
        #[cfg(feature = "test-hooks")]
        if let Some(s) = &self.steps {
            let until = wait.map(|w| s.now() + w);
            loop {
                // Counted before the look, so a message sent after it does not go unseen.
                let sent = s.messages();
                match rx.try_recv() {
                    Ok(m) => return Ok(m),
                    Err(TryRecvError::Disconnected) => return Err(RecvTimeoutError::Disconnected),
                    Err(TryRecvError::Empty) if until.is_some_and(|u| u <= s.now()) => {
                        return Err(RecvTimeoutError::Timeout);
                    }
                    Err(TryRecvError::Empty) => s.wait(until, Some(sent)),
                }
            }
        }
        match wait {
            Some(Duration::ZERO) => rx.try_recv().map_err(|e| match e {
                TryRecvError::Empty => RecvTimeoutError::Timeout,
                TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
            }),
            Some(w) => rx.recv_timeout(w),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        }
    }

    /// A message was sent to a thread that may wait in [`Clock::recv`].
    pub fn sent(&self) {
        #[cfg(feature = "test-hooks")]
        if let Some(s) = &self.steps {
            s.sent();
        }
    }

    /// Counts a thread about to be started among those the clock waits for; the thread keeps what
    /// this returns until it ends.
    pub fn thread(&self) -> Working {
        #[cfg(feature = "test-hooks")]
        if let Some(s) = &self.steps {
            s.enter();
        }
        Working(self.clone())
    }

    /// This thread waits for something other than the clock (another thread's end) until the
    /// returned value is dropped. The clock goes on without it from here: a device is told to stop
    /// first, or it plays on for as long as this thread takes to say so.
    pub fn away(&self) -> Away<'_> {
        #[cfg(feature = "test-hooks")]
        if let Some(s) = &self.steps {
            s.leave();
        }
        Away(self)
    }
}

/// A thread the clock waits for (see [`Clock::thread`]).
pub struct Working(#[cfg_attr(not(feature = "test-hooks"), allow(dead_code))] Clock);

impl Working {
    /// Waits for the thread's turn: on a stepped clock it starts once every other thread waits,
    /// not beside them.
    pub fn begin(self) -> Working {
        self.0.sleep(Duration::ZERO);
        self
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        #[cfg(feature = "test-hooks")]
        if let Some(s) = &self.0.steps {
            // What it sent on has closed with it.
            s.sent();
            s.leave();
        }
    }
}

pub struct Away<'a>(#[cfg_attr(not(feature = "test-hooks"), allow(dead_code))] &'a Clock);

impl Drop for Away<'_> {
    fn drop(&mut self) {
        #[cfg(feature = "test-hooks")]
        if let Some(s) = &self.0.steps {
            s.enter();
        }
    }
}

#[cfg(feature = "test-hooks")]
mod steps {
    use super::*;
    use std::sync::{Arc, Condvar, Mutex};

    /// More threads than any test runs on one clock.
    const THREADS: usize = 16;
    /// A thread that works this long without a wait is stuck: no clock step takes that much.
    const STUCK: Duration = Duration::from_secs(300);

    #[derive(Clone, Copy, Default)]
    struct Waiter {
        waits: bool,
        /// `None`: only for a message.
        until: Option<Duration>,
        /// Goes on when a message is sent.
        for_message: bool,
        turn: u64,
    }

    #[derive(Default)]
    struct State {
        now: Duration,
        working: usize,
        waiters: [Waiter; THREADS],
        messages: u64,
        turns: u64,
    }

    #[derive(Default)]
    pub struct Steps {
        state: Mutex<State>,
        changed: Condvar,
    }

    impl Clock {
        /// A stepped clock at zero, waiting for the calling thread (see the module's notes).
        pub fn stepped() -> Clock {
            let steps = Steps::default();
            steps.enter();
            Clock { start: Instant::now(), steps: Some(Arc::new(steps)) }
        }
    }

    impl State {
        /// With every thread waiting, the one waiting for the earliest moment goes on, at that
        /// moment (of several, the one that has waited longest).
        fn step(&mut self) {
            if self.working > 0 {
                return;
            }
            let next =
                self.waiters.iter_mut().filter(|w| w.waits && w.until.is_some()).min_by_key(|w| (w.until, w.turn));
            if let Some(w) = next {
                self.now = self.now.max(w.until.unwrap_or_default());
                w.waits = false;
                self.working += 1;
            }
        }
    }

    // Nothing here allocates: a device's callback thread waits here too.
    impl Steps {
        fn lock(&self) -> std::sync::MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(|e| e.into_inner())
        }

        pub fn now(&self) -> Duration {
            self.lock().now
        }

        pub fn messages(&self) -> u64 {
            self.lock().messages
        }

        pub fn enter(&self) {
            self.lock().working += 1;
        }

        pub fn leave(&self) {
            let mut s = self.lock();
            s.working -= 1;
            s.step();
            self.changed.notify_all();
        }

        pub fn sent(&self) {
            let mut s = self.lock();
            s.messages += 1;
            let mut woken = 0;
            for w in s.waiters.iter_mut().filter(|w| w.waits && w.for_message) {
                w.waits = false;
                woken += 1;
            }
            s.working += woken;
            self.changed.notify_all();
        }

        pub fn sleep(&self, d: Duration) {
            let until = self.now() + d;
            self.wait(Some(until), None);
        }

        /// Until the moment `until`, or (with the count of messages already looked for) until
        /// another one is sent.
        pub fn wait(&self, until: Option<Duration>, seen: Option<u64>) {
            let mut s = self.lock();
            if seen.is_some_and(|n| n != s.messages) {
                return;
            }
            let at = s.waiters.iter().position(|w| w.turn == 0).expect("a free place on the clock");
            s.turns += 1;
            let turn = s.turns;
            s.waiters[at] = Waiter { waits: true, until, for_message: seen.is_some(), turn };
            s.working -= 1;
            s.step();
            self.changed.notify_all();
            while s.waiters[at].waits {
                let before = s.turns;
                let (next, waited) = self.changed.wait_timeout(s, STUCK).unwrap_or_else(|e| e.into_inner());
                s = next;
                if waited.timed_out() && s.turns == before && s.working > 0 && s.waiters[at].waits {
                    // Nothing can be waited for any more, not even the end of the stuck thread.
                    eprintln!("a thread has worked for {STUCK:?} without letting the clock go on: it is stuck");
                    std::process::abort();
                }
            }
            s.waiters[at] = Waiter::default();
        }
    }
}
