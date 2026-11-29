use super::{MIN_SPLIT_SIZE, MIN_STEAL_REMAINING};
use crate::model::Segment;
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkItem {
    Owned {
        seg_id: u32,
        start: u64,
        end: u64,
    },
    TailHedge {
        seg_id: u32,
        start: u64,
        end: u64,
        victim_mirror: Option<usize>,
    },
}

/// Work-stealing + tail-hedging segment pool with dual cursors:
/// `seg.current` reserves bytes atomically before disk write; `flushed` tracks durable progress.
pub struct SegmentPool {
    inner: Mutex<SegmentPoolInner>,
    done_notify: tokio::sync::Notify,
}

struct TrackedSegment {
    seg: Segment,
    flushed: u64,
    last_progress: Instant,
    hedged: bool,
    owner_mirror: Option<usize>,
}

struct SegmentPoolInner {
    segments: Vec<TrackedSegment>,
    assigned: HashSet<u32>,
    next_id: u32,
    min_steal_remaining: u64,
}

impl SegmentPool {
    pub fn new_fresh(total_length: u64, max_splits: usize) -> Self {
        let splits = if total_length == 0 {
            1
        } else {
            let max_by_size = (total_length / MIN_SPLIT_SIZE).max(1) as usize;
            max_splits.clamp(1, 32).min(max_by_size)
        };

        let now = Instant::now();
        let mut segments = Vec::with_capacity(splits);
        if total_length > 0 {
            let chunk = total_length / splits as u64;
            for i in 0..splits {
                let start = i as u64 * chunk;
                let end = if i + 1 == splits {
                    total_length - 1
                } else {
                    (i as u64 + 1) * chunk - 1
                };
                segments.push(TrackedSegment {
                    seg: Segment::new(i as u32, start, end),
                    flushed: start,
                    last_progress: now,
                    hedged: false,
                    owner_mirror: None,
                });
            }
        }

        Self {
            inner: Mutex::new(SegmentPoolInner {
                next_id: segments.len() as u32,
                segments,
                assigned: HashSet::new(),
                min_steal_remaining: MIN_STEAL_REMAINING,
            }),
            done_notify: tokio::sync::Notify::new(),
        }
    }

    pub fn from_existing(existing: Vec<Segment>) -> Self {
        let now = Instant::now();
        let next_id = existing.iter().map(|s| s.id + 1).max().unwrap_or(0);
        let segments = existing
            .into_iter()
            .map(|seg| {
                let flushed = seg.current;
                TrackedSegment {
                    seg,
                    flushed,
                    last_progress: now,
                    hedged: false,
                    owner_mirror: None,
                }
            })
            .collect();
        Self {
            inner: Mutex::new(SegmentPoolInner {
                segments,
                assigned: HashSet::new(),
                next_id,
                min_steal_remaining: MIN_STEAL_REMAINING,
            }),
            done_notify: tokio::sync::Notify::new(),
        }
    }

    /// Claims an unassigned unfinished segment, steals the back half of the slowest
    /// active segment, or returns a `TailHedge` race for a stalled final slice (`< MIN_STEAL_REMAINING`).
    pub fn claim_work(&self, tail_hedge_delay: Duration) -> Option<WorkItem> {
        let mut inner = self.inner.lock().expect("segment pool poisoned");
        let now = Instant::now();

        // 1. Prefer any unassigned segment with remaining bytes.
        let found = inner
            .segments
            .iter()
            .find(|ts| !ts.seg.is_done() && !inner.assigned.contains(&ts.seg.id))
            .map(|ts| (ts.seg.id, ts.seg.current, ts.seg.end));
        if let Some((seg_id, start, end)) = found {
            inner.assigned.insert(seg_id);
            if let Some(ts) = inner.segments.iter_mut().find(|s| s.seg.id == seg_id) {
                ts.last_progress = now;
            }
            return Some(WorkItem::Owned { seg_id, start, end });
        }

        // 2. Work-stealing: find the assigned segment with the largest remaining range.
        let mut best_idx: Option<usize> = None;
        let mut best_rem: u64 = 0;
        for (idx, ts) in inner.segments.iter().enumerate() {
            let rem = ts.seg.remaining();
            if rem >= inner.min_steal_remaining && rem > best_rem {
                best_rem = rem;
                best_idx = Some(idx);
            }
        }

        if let Some(idx) = best_idx {
            let old_end = inner.segments[idx].seg.end;
            let current = inner.segments[idx].seg.current;
            let mid = current + best_rem / 2;
            if mid > current && mid <= old_end {
                inner.segments[idx].seg.end = mid - 1;
                let new_id = inner.next_id;
                inner.next_id += 1;
                let new_seg = Segment::new(new_id, mid, old_end);
                inner.segments.push(TrackedSegment {
                    seg: new_seg,
                    flushed: mid,
                    last_progress: now,
                    hedged: false,
                    owner_mirror: None,
                });
                inner.assigned.insert(new_id);
                tracing::debug!(
                    victim = inner.segments[idx].seg.id,
                    thief = new_id,
                    mid,
                    old_end,
                    "work-stealing bisected slow segment"
                );
                return Some(WorkItem::Owned {
                    seg_id: new_id,
                    start: mid,
                    end: old_end,
                });
            }
        }

        // 3. Tail hedging: if a small remaining segment (`< MIN_STEAL_REMAINING`) has made no
        // progress for `tail_hedge_delay` and isn't already hedged, launch a racing hedge!
        let mut hedge_idx: Option<usize> = None;
        let mut oldest_stall = Duration::ZERO;
        for (idx, ts) in inner.segments.iter().enumerate() {
            let rem_flushed = (ts.seg.end + 1).saturating_sub(ts.flushed);
            if rem_flushed > 0
                && rem_flushed <= inner.min_steal_remaining
                && !ts.hedged
                && now.saturating_duration_since(ts.last_progress) >= tail_hedge_delay
            {
                let stalled_for = now.saturating_duration_since(ts.last_progress);
                if stalled_for >= oldest_stall {
                    oldest_stall = stalled_for;
                    hedge_idx = Some(idx);
                }
            }
        }

        if let Some(idx) = hedge_idx {
            let ts = &mut inner.segments[idx];
            ts.hedged = true;
            let seg_id = ts.seg.id;
            let start = ts.flushed;
            let end = ts.seg.end;
            let victim_mirror = ts.owner_mirror;
            tracing::debug!(
                seg_id,
                start,
                end,
                "launching tail hedged request on stalled segment"
            );
            return Some(WorkItem::TailHedge {
                seg_id,
                start,
                end,
                victim_mirror,
            });
        }

        None
    }

    pub fn has_pending_work(&self) -> bool {
        let inner = self.inner.lock().expect("segment pool poisoned");
        inner.segments.iter().any(|ts| ts.flushed <= ts.seg.end)
    }

    pub fn stealable_slots(&self) -> usize {
        let inner = self.inner.lock().expect("segment pool poisoned");
        let mut slots = 0usize;
        for ts in &inner.segments {
            if !ts.seg.is_done() && !inner.assigned.contains(&ts.seg.id) {
                slots += 1;
            } else {
                let rem = ts.seg.remaining();
                if rem >= inner.min_steal_remaining {
                    slots += (rem / inner.min_steal_remaining) as usize;
                }
            }
        }
        slots
    }

    /// Returns true if an unhedged tail segment is currently stalled beyond `tail_hedge_delay`.
    pub fn has_stalled_tail(&self, tail_hedge_delay: Duration) -> bool {
        let inner = self.inner.lock().expect("segment pool poisoned");
        let now = Instant::now();
        inner.segments.iter().any(|ts| {
            let rem_flushed = (ts.seg.end + 1).saturating_sub(ts.flushed);
            rem_flushed > 0
                && rem_flushed <= inner.min_steal_remaining
                && !ts.hedged
                && now.saturating_duration_since(ts.last_progress) >= tail_hedge_delay
        })
    }

    pub fn set_owner_mirror(&self, seg_id: u32, mirror_idx: usize) {
        let mut inner = self.inner.lock().expect("segment pool poisoned");
        if let Some(ts) = inner.segments.iter_mut().find(|s| s.seg.id == seg_id) {
            ts.owner_mirror = Some(mirror_idx);
        }
    }

    pub fn claim_write_window(&self, seg_id: u32, len: usize) -> (u64, usize, bool) {
        let mut inner = self.inner.lock().expect("segment pool poisoned");
        let Some(ts) = inner.segments.iter_mut().find(|s| s.seg.id == seg_id) else {
            return (0, 0, true);
        };
        if ts.flushed > ts.seg.end {
            return (ts.flushed, 0, true);
        }
        let offset = ts.seg.current;
        let rem = ts.seg.remaining();
        let allowed = (len as u64).min(rem) as usize;
        ts.seg.current = ts.seg.current.saturating_add(allowed as u64);
        if allowed > 0 {
            ts.last_progress = Instant::now();
        }
        let done = ts.seg.is_done();
        (offset, allowed, done)
    }

    pub fn mark_flushed(&self, seg_id: u32, new_flushed: u64) {
        let mut inner = self.inner.lock().expect("segment pool poisoned");
        if let Some(ts) = inner.segments.iter_mut().find(|s| s.seg.id == seg_id)
            && new_flushed > ts.flushed
        {
            ts.flushed = new_flushed.min(ts.seg.end + 1);
            ts.last_progress = Instant::now();
        }
    }

    pub fn complete_hedged_segment(&self, seg_id: u32, end_inclusive: u64) -> u64 {
        let newly_completed = {
            let mut inner = self.inner.lock().expect("segment pool poisoned");
            let Some(ts) = inner.segments.iter_mut().find(|s| s.seg.id == seg_id) else {
                return 0;
            };
            let target = (end_inclusive + 1).min(ts.seg.end + 1);
            let newly_completed = target.saturating_sub(ts.seg.current);
            if target > ts.flushed {
                ts.flushed = target;
            }
            if target > ts.seg.current {
                ts.seg.current = target;
            }
            ts.last_progress = Instant::now();
            newly_completed
        };
        self.done_notify.notify_waiters();
        newly_completed
    }

    pub async fn wait_segment_done(&self, seg_id: u32) {
        loop {
            let notified = self.done_notify.notified();
            if self.is_segment_done(seg_id) {
                return;
            }
            notified.await;
        }
    }

    pub fn release_hedge(&self, seg_id: u32) {
        let mut inner = self.inner.lock().expect("segment pool poisoned");
        if let Some(ts) = inner.segments.iter_mut().find(|s| s.seg.id == seg_id) {
            ts.hedged = false;
        }
    }

    pub fn is_segment_done(&self, seg_id: u32) -> bool {
        let inner = self.inner.lock().expect("segment pool poisoned");
        inner
            .segments
            .iter()
            .find(|s| s.seg.id == seg_id)
            .map(|ts| ts.flushed > ts.seg.end)
            .unwrap_or(true)
    }

    pub fn release(&self, seg_id: u32) {
        let mut inner = self.inner.lock().expect("segment pool poisoned");
        if let Some(ts) = inner.segments.iter_mut().find(|s| s.seg.id == seg_id) {
            ts.seg.current = ts.flushed;
            ts.owner_mirror = None;
        }
        inner.assigned.remove(&seg_id);
    }

    pub fn is_all_done(&self) -> bool {
        let inner = self.inner.lock().expect("segment pool poisoned");
        !inner.segments.is_empty() && inner.segments.iter().all(|ts| ts.flushed > ts.seg.end)
    }

    pub fn completed_bytes(&self) -> u64 {
        let inner = self.inner.lock().expect("segment pool poisoned");
        inner.segments.iter().map(|ts| ts.seg.completed()).sum()
    }

    pub fn snapshot_live(&self) -> Vec<Segment> {
        let inner = self.inner.lock().expect("segment pool poisoned");
        let mut list: Vec<Segment> = inner.segments.iter().map(|ts| ts.seg.clone()).collect();
        list.sort_by_key(|s| s.start);
        list
    }

    pub fn snapshot_durable(&self) -> Vec<Segment> {
        let inner = self.inner.lock().expect("segment pool poisoned");
        let mut list: Vec<Segment> = inner
            .segments
            .iter()
            .map(|ts| Segment {
                id: ts.seg.id,
                start: ts.seg.start,
                current: ts.flushed,
                end: ts.seg.end,
            })
            .collect();
        list.sort_by_key(|s| s.start);
        list
    }
}
