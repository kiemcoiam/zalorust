//! Anti-ban traffic pacer to keep REST/message request cadence human-like.
//!
//! Adds randomized jitter to prevent robotic fixed-interval signatures and
//! offers a slower `wait_batch()` cadence for bulk metadata/history queries.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rand::Rng;
use tokio::sync::Mutex;

/// Human-like minimum-interval pacer with random jitter shared across a `Session`.
#[derive(Clone, Debug)]
pub struct TrafficPacer {
    min_gap: Duration,
    max_jitter: Duration,
    batch_gap: Duration,
    batch_jitter: Duration,
    last_call: Arc<Mutex<Option<Instant>>>,
}

impl Default for TrafficPacer {
    fn default() -> Self {
        Self::with_jitter(
            Duration::from_millis(250),
            Duration::from_millis(120),
            Duration::from_millis(600),
            Duration::from_millis(300),
        )
    }
}

impl TrafficPacer {
    pub fn new(min_gap: Duration) -> Self {
        Self::with_jitter(
            min_gap,
            Duration::ZERO,
            min_gap.saturating_mul(2),
            Duration::ZERO,
        )
    }

    pub fn with_jitter(
        min_gap: Duration,
        max_jitter: Duration,
        batch_gap: Duration,
        batch_jitter: Duration,
    ) -> Self {
        Self {
            min_gap,
            max_jitter,
            batch_gap,
            batch_jitter,
            last_call: Arc::new(Mutex::new(None)),
        }
    }

    /// Wait until at least `min_gap + random(0..=max_jitter)` has elapsed.
    pub async fn wait(&self) {
        self.wait_inner(self.min_gap, self.max_jitter).await;
    }

    /// Wait a slower, anti-ban cadence for bulk metadata/history batches
    /// (`batch_gap + random(0..=batch_jitter)`).
    pub async fn wait_batch(&self) {
        self.wait_inner(self.batch_gap, self.batch_jitter).await;
    }

    async fn wait_inner(&self, base_gap: Duration, jitter_cap: Duration) {
        let jitter = random_jitter(jitter_cap);
        let required_gap = base_gap.saturating_add(jitter);
        let sleep_for = {
            let mut guard = self.last_call.lock().await;
            let now = Instant::now();
            let delay = guard
                .and_then(|prev| required_gap.checked_sub(now.saturating_duration_since(prev)))
                .unwrap_or(Duration::ZERO);
            *guard = Some(now + delay);
            delay
        };
        if !sleep_for.is_zero() {
            tokio::time::sleep(sleep_for).await;
        }
    }
}

fn random_jitter(cap: Duration) -> Duration {
    let cap_ms = cap.as_millis() as u64;
    if cap_ms == 0 {
        return Duration::ZERO;
    }
    let ms = rand::thread_rng().gen_range(0..=cap_ms);
    Duration::from_millis(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pacer_enforces_minimum_gap_with_jitter() {
        let pacer = TrafficPacer::with_jitter(
            Duration::from_millis(20),
            Duration::from_millis(10),
            Duration::from_millis(40),
            Duration::from_millis(10),
        );
        let start = Instant::now();
        pacer.wait().await;
        pacer.wait().await;
        assert!(start.elapsed() >= Duration::from_millis(18));
    }

    #[tokio::test]
    async fn pacer_batch_gap_is_slower() {
        let pacer = TrafficPacer::with_jitter(
            Duration::from_millis(10),
            Duration::ZERO,
            Duration::from_millis(35),
            Duration::ZERO,
        );
        let start = Instant::now();
        pacer.wait().await;
        pacer.wait_batch().await;
        assert!(start.elapsed() >= Duration::from_millis(30));
    }
}
