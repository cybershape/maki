//! The time a call has to finish by. Waiting on the user, like a permission
//! prompt, doesn't count as running, so [`Deadline::paused_while`] moves the
//! deadline later by however long the wait took.
//!
//! All clones share one instant. The output hook chain holds a copy of the
//! context made before the prompt, and it still needs to see the new time.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::time::timeout;

use crate::sleep::SleepDetector;

pub(crate) const DEADLINE_EXCEEDED: &str = "timeout exceeded";

#[derive(Debug)]
struct DeadlineInner {
    at: Instant,
    detector: SleepDetector,
}

#[derive(Clone, Debug, Default)]
pub struct Deadline(Option<Arc<Mutex<DeadlineInner>>>);

impl Deadline {
    pub fn after(budget: Duration) -> Self {
        Self(Some(Arc::new(Mutex::new(DeadlineInner {
            at: Instant::now() + budget,
            detector: SleepDetector::new(),
        }))))
    }

    fn inner(&self) -> Option<MutexGuard<'_, DeadlineInner>> {
        let mut guard = self
            .0
            .as_deref()?
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(slept) = guard.detector.check() {
            guard.at += slept;
        }
        Some(guard)
    }

    pub fn compensate_sleep(&self, duration: Duration) {
        if let Some(inner) = self.0.as_deref() {
            let mut inner = inner.lock().unwrap_or_else(PoisonError::into_inner);
            inner.at += duration;
        }
    }

    pub fn at(&self) -> Option<Instant> {
        self.inner().map(|inner| inner.at)
    }

    /// Only wrap waits on the user. Real work should still spend the budget.
    /// A wait dropped halfway moves nothing, and that's fine because its call
    /// is gone too.
    pub async fn paused_while<F: Future>(&self, wait: F) -> F::Output {
        let paused_at = Instant::now();
        let output = wait.await;
        if let Some(mut inner) = self.inner() {
            inner.at += paused_at.elapsed();
        }
        output
    }

    fn remaining(&self) -> Option<Duration> {
        self.at()
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    pub fn check(&self) -> Result<(), String> {
        match self.remaining() {
            Some(left) if left.is_zero() => Err(DEADLINE_EXCEEDED.into()),
            _ => Ok(()),
        }
    }

    pub fn cap_timeout(&self, timeout_secs: u64) -> Result<u64, String> {
        match self.remaining() {
            None => Ok(timeout_secs),
            Some(left) if left.is_zero() => Err(DEADLINE_EXCEEDED.into()),
            Some(left) => Ok(timeout_secs.min(left.as_secs().max(1))),
        }
    }

    pub async fn race<F: Future>(&self, fut: F) -> Result<F::Output, String> {
        let Some(left) = self.remaining() else {
            return Ok(fut.await);
        };
        if left.is_zero() {
            return Err(DEADLINE_EXCEEDED.into());
        }
        timeout(left, fut)
            .await
            .map_err(|_| DEADLINE_EXCEEDED.into())
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const BUDGET: Duration = Duration::from_secs(60);
    const WAIT: Duration = Duration::from_millis(20);

    #[test_case(Deadline::default(), 120, 120 ; "none_passes_through")]
    #[test_case(Deadline::after(BUDGET), 10, 10 ; "requested_under_remaining")]
    fn cap_timeout_ok(deadline: Deadline, requested: u64, expected: u64) {
        assert_eq!(deadline.cap_timeout(requested).unwrap(), expected);
    }

    #[test]
    fn cap_timeout_clamps_to_remaining() {
        let clamped = Deadline::after(BUDGET).cap_timeout(7200).unwrap();
        assert!(clamped <= BUDGET.as_secs(), "got {clamped}");
    }

    #[test]
    fn expired_deadline_is_rejected() {
        let expired = Deadline::after(Duration::ZERO);
        assert_eq!(expired.cap_timeout(120).unwrap_err(), DEADLINE_EXCEEDED);
        assert_eq!(expired.check().unwrap_err(), DEADLINE_EXCEEDED);
    }

    #[tokio::test]
    async fn a_wait_pushes_every_clone_back_by_its_length() {
        let deadline = Deadline::after(BUDGET);
        let before = deadline.at().unwrap();
        let clone = deadline.clone();

        deadline.paused_while(tokio::time::sleep(WAIT)).await;

        assert!(clone.at().unwrap() - before >= WAIT);
    }

    #[test]
    fn compensate_sleep_extends_deadline() {
        let deadline = Deadline::after(BUDGET);
        let before = deadline.at().unwrap();
        deadline.compensate_sleep(Duration::from_secs(30));
        assert!(deadline.at().unwrap() >= before + Duration::from_secs(30));
    }
}
