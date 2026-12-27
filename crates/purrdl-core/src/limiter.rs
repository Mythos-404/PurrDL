use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::watch;

type LimiterEntry = (Arc<DefaultDirectRateLimiter>, u32);

/// Dynamically reconfigurable token-bucket limiter (`0` disables throttling).
#[derive(Clone)]
pub struct BandwidthLimiter {
    limit_bps: Arc<AtomicU64>,
    inner: watch::Sender<Option<LimiterEntry>>,
}

impl BandwidthLimiter {
    pub fn new(bytes_per_sec: u64) -> Self {
        let limiter = Self {
            limit_bps: Arc::new(AtomicU64::new(0)),
            inner: watch::Sender::new(None),
        };
        limiter.set_limit(bytes_per_sec);
        limiter
    }

    pub fn set_limit(&self, bytes_per_sec: u64) {
        if self.limit() == bytes_per_sec {
            return;
        }
        let next = if bytes_per_sec == 0 {
            None
        } else {
            let clamped = bytes_per_sec.clamp(1024, u32::MAX as u64) as u32;
            let rate = NonZeroU32::new(clamped).expect("clamped >= 1024");
            let quota = Quota::per_second(rate).allow_burst(rate);
            Some((Arc::new(RateLimiter::direct(quota)), clamped))
        };
        self.inner.send_replace(next);
        self.limit_bps.store(bytes_per_sec, Ordering::Relaxed);
    }

    pub fn limit(&self) -> u64 {
        self.limit_bps.load(Ordering::Relaxed)
    }

    pub async fn acquire(&self, bytes: usize) {
        if bytes == 0 || self.limit() == 0 {
            return;
        }
        // A single response chunk can span many seconds at a low limit. Never wait
        // for the old bucket to drain after a live edit or schedule transition.
        let mut changes = self.inner.subscribe();
        let mut remaining = bytes;
        while remaining > 0 {
            let Some((limiter, burst)) = changes.borrow_and_update().clone() else {
                return;
            };
            let take = remaining.min(burst as usize);
            let n = NonZeroU32::new(take as u32).expect("non-empty chunk");
            tokio::select! {
                _ = changes.changed() => continue,
                _ = limiter.until_n_ready(n) => remaining -= take,
            }
        }
    }
}

#[tokio::test]
async fn lifting_a_limit_wakes_an_in_flight_chunk() {
    let limiter = BandwidthLimiter::new(1024);
    let acquire = limiter.acquire(1024 * 1024);
    tokio::pin!(acquire);
    let timeout = std::time::Duration::from_millis(100);
    assert!(tokio::time::timeout(timeout, &mut acquire).await.is_err());
    limiter.set_limit(0);
    tokio::time::timeout(timeout, acquire).await.unwrap();
}
