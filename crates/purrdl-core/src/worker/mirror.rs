use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct MirrorPool {
    inner: Mutex<Vec<MirrorEntry>>,
}

struct MirrorEntry {
    url: String,
    ewma_bps: f64,
    active_workers: usize,
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    total_bytes: u64,
}

impl MirrorPool {
    pub fn new(urls: Vec<String>) -> Self {
        let entries = urls
            .into_iter()
            .map(|url| MirrorEntry {
                url,
                ewma_bps: 0.0,
                active_workers: 0,
                consecutive_failures: 0,
                cooldown_until: None,
                total_bytes: 0,
            })
            .collect();
        Self {
            inner: Mutex::new(entries),
        }
    }

    pub fn update_url(&self, idx: usize, resolved_url: String) {
        let mut list = self.inner.lock().expect("mirror pool poisoned");
        if let Some(entry) = list.get_mut(idx) {
            entry.url = resolved_url;
        }
    }

    pub fn acquire(&self, avoid_idx: Option<usize>) -> (usize, String) {
        let mut list = self.inner.lock().expect("mirror pool poisoned");
        let now = Instant::now();

        let pick = |allow_avoid: bool,
                    allow_cooldown: bool,
                    entries: &[MirrorEntry]|
         -> Option<usize> {
            let mut best_idx: Option<usize> = None;
            let mut best_score = f64::NEG_INFINITY;

            for (idx, m) in entries.iter().enumerate() {
                if !allow_avoid && avoid_idx == Some(idx) {
                    continue;
                }
                let in_cooldown = m.cooldown_until.is_some_and(|until| until > now);
                if !allow_cooldown && in_cooldown {
                    continue;
                }

                // Send at most 1 scout worker to an untouched mirror; once a scout is already
                // in flight with no throughput reported yet, prefer proven faster mirrors.
                let score =
                    if m.ewma_bps == 0.0 && m.active_workers == 0 && m.consecutive_failures == 0 {
                        1e15
                    } else if m.ewma_bps == 0.0 {
                        16_384.0 / (m.active_workers as f64 + 1.0)
                    } else {
                        let effective_bps = m.ewma_bps.max(1024.0);
                        let penalty = 1.0 / (1.0 + m.consecutive_failures as f64 * 2.0);
                        (effective_bps * penalty) / (m.active_workers as f64 + 1.0)
                    };

                if score > best_score {
                    best_score = score;
                    best_idx = Some(idx);
                }
            }
            best_idx
        };

        let chosen = pick(false, false, &list)
            .or_else(|| pick(true, false, &list))
            .or_else(|| pick(false, true, &list))
            .or_else(|| pick(true, true, &list))
            .unwrap_or(0);

        let entry = &mut list[chosen];
        entry.active_workers += 1;
        (chosen, entry.url.clone())
    }

    pub fn release(&self, idx: usize) {
        let mut list = self.inner.lock().expect("mirror pool poisoned");
        if let Some(entry) = list.get_mut(idx) {
            entry.active_workers = entry.active_workers.saturating_sub(1);
        }
    }

    pub fn report_throughput(&self, idx: usize, bytes: u64, elapsed: Duration) {
        if bytes == 0 {
            return;
        }
        let secs = elapsed.as_secs_f64().max(0.005);
        let sample_bps = bytes as f64 / secs;
        let mut list = self.inner.lock().expect("mirror pool poisoned");
        if let Some(entry) = list.get_mut(idx) {
            entry.consecutive_failures = 0;
            entry.cooldown_until = None;
            entry.total_bytes = entry.total_bytes.saturating_add(bytes);
            if entry.ewma_bps == 0.0 {
                entry.ewma_bps = sample_bps;
            } else {
                entry.ewma_bps = entry.ewma_bps * 0.6 + sample_bps * 0.4;
            }
        }
    }

    pub fn report_failure(&self, idx: usize) {
        let mut list = self.inner.lock().expect("mirror pool poisoned");
        if let Some(entry) = list.get_mut(idx) {
            entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
            let backoff_secs = (2u64 << entry.consecutive_failures.min(4)).min(30);
            entry.cooldown_until = Some(Instant::now() + Duration::from_secs(backoff_secs));
            entry.ewma_bps *= 0.25;
        }
    }

    pub fn average_peer_bps(&self) -> f64 {
        let list = self.inner.lock().expect("mirror pool poisoned");
        let mut sum = 0.0;
        let mut count = 0usize;
        for m in list.iter() {
            if m.ewma_bps > 0.0 {
                sum += m.ewma_bps;
                count += 1;
            }
        }
        if count == 0 { 0.0 } else { sum / count as f64 }
    }

    pub fn mirror_count(&self) -> usize {
        self.inner.lock().expect("mirror pool poisoned").len()
    }
}
