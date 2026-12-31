//! Bounds on the work one request may do, and a way to stop it (the reference's
//! `interchange/budget.py`).
//!
//! An import walks a timeline whose size is not the file's size: a compound clip used ten times,
//! each using another ten times, multiplies the work at every level. [`Budget`] counts the
//! elements visited and the time spent and fails when either runs out or when it was cancelled.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Seconds an import may take.
pub const IMPORT_SECONDS: f64 = 20.0;
/// Timeline items an import may visit.
pub const IMPORT_VISITS: i64 = 250_000;

/// A spent budget: the reference's `BudgetExceeded` (a `ValueError`).
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetExceeded(pub String);

/// Time and visits one request may still spend.
#[derive(Debug, Clone)]
pub struct Budget {
    deadline: Instant,
    /// Seconds allowed in total.
    pub seconds: f64,
    visits_left: i64,
    /// Visits allowed in total.
    pub visits: i64,
    /// What the messages call the work ("The import").
    pub what: String,
    cancelled: Arc<AtomicBool>,
}

impl Default for Budget {
    fn default() -> Budget {
        Budget::new(IMPORT_SECONDS, IMPORT_VISITS, "The import")
    }
}

impl Budget {
    /// A budget of `seconds` and `visits`.
    pub fn new(seconds: f64, visits: i64, what: &str) -> Budget {
        let span = if seconds.is_finite() && seconds > 0.0 {
            Duration::from_secs_f64(seconds.min(1e9))
        } else {
            Duration::ZERO
        };
        Budget {
            deadline: Instant::now() + span,
            seconds,
            visits_left: visits,
            visits,
            what: what.to_string(),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The flag that cancels this budget from another thread.
    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    /// Whether it was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// Seconds left.
    pub fn remaining(&self) -> f64 {
        self.deadline.saturating_duration_since(Instant::now()).as_secs_f64()
    }

    /// Fails when cancelled or out of time.
    pub fn check(&self) -> Result<(), BudgetExceeded> {
        if self.is_cancelled() {
            return Err(BudgetExceeded(format!("{} was cancelled.", self.what)));
        }
        if Instant::now() > self.deadline {
            return Err(BudgetExceeded(format!(
                "{} took longer than {} seconds and was stopped.",
                self.what,
                crate::py::g(self.seconds)
            )));
        }
        Ok(())
    }

    /// Counts `count` visits.
    pub fn tick(&mut self, count: i64) -> Result<(), BudgetExceeded> {
        self.visits_left -= count;
        if self.visits_left < 0 {
            return Err(BudgetExceeded(format!(
                "{} stopped after visiting {} timeline items: compound clips are used so many times that the timeline \
                 expands far beyond the file. Flatten them first.",
                self.what, self.visits
            )));
        }
        if self.visits_left.rem_euclid(256) == 0 {
            self.check()?;
        }
        Ok(())
    }
}
