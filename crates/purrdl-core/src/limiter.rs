use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

type LimiterEntry = (Arc<DefaultDirectRateLimiter>, u32);

/// Dynamically reconfigurable token-bucket limiter (`0` disables throttling).
#[derive(Clone)]
pub struct BandwidthLimiter {
    limit_bps: Arc<AtomicU64>,
    inner: Arc<RwLock<Option<LimiterEntry>>>,
}

impl BandwidthLimiter {
    pub fn new(bytes_per_sec: u64) -> Self {
        let limiter = Self {
            limit_bps: Arc::new(AtomicU64::new(0)),
            inner: Arc::new(RwLock::new(None)),
        };
        limiter.set_limit(bytes_per_sec);
        limiter
    }

    pub fn set_limit(&self, bytes_per_sec: u64) {
        self.limit_bps.store(bytes_per_sec, Ordering::Relaxed);
        let next = if bytes_per_sec == 0 {
            None
        } else {
            let clamped = bytes_per_sec.clamp(1024, u32::MAX as u64) as u32;
            let rate = NonZeroU32::new(clamped).expect("clamped >= 1024");
            let quota = Quota::per_second(rate).allow_burst(rate);
            Some((Arc::new(RateLimiter::direct(quota)), clamped))
        };
        if let Ok(mut guard) = self.inner.write() {
            *guard = next;
        }
    }

    pub fn limit(&self) -> u64 {
        self.limit_bps.load(Ordering::Relaxed)
    }

    pub async fn acquire(&self, bytes: usize) {
        if bytes == 0 || self.limit_bps.load(Ordering::Relaxed) == 0 {
            return;
        }

        let snapshot = self.inner.read().ok().and_then(|g| g.clone());
        let Some((limiter, burst)) = snapshot else {
            return;
        };

        let mut remaining = bytes;
        let max_chunk = (burst as usize).max(1);
        while remaining > 0 {
            let take = remaining.min(max_chunk);
            if let Some(n) = NonZeroU32::new(take as u32) {
                let _ = limiter.until_n_ready(n).await;
            }
            remaining -= take;
        }
    }
}
