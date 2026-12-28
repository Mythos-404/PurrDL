use super::{ActiveRuntime, EngineInner, EngineState, TaskEntry};
use crate::bt::{BtRunContext, run_bt_task};
use crate::config::{AppConfig, PostCompleteAction};
use crate::error::{CoreError, CoreResult};
use crate::events::EngineEvent;
use crate::limiter::BandwidthLimiter;
use crate::model::{
    EngineSnapshot, EngineTick, GlobalStats, TaskId, TaskKind, TaskRecord, TaskSnapshot,
    TaskStatus, now_ms,
};
use crate::worker::{
    CancelReason, DownloadOutcome, DownloadRunContext, MirrorPool, run_download_task,
};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

#[cfg(windows)]
pub(super) fn current_local_minutes_since_midnight() -> u16 {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(time: *mut SystemTime);
    }
    let mut local = SystemTime::default();
    // SAFETY: SystemTime has the Win32 SYSTEMTIME layout and is writable.
    unsafe { GetLocalTime(&mut local) };
    local.hour * 60 + local.minute
}

#[cfg(unix)]
pub(super) fn current_local_minutes_since_midnight() -> u16 {
    let seconds = (now_ms() / 1000) as libc::time_t;
    let mut local = std::mem::MaybeUninit::uninit();
    // SAFETY: localtime_r fills the caller-owned tm on success.
    let local = unsafe {
        if libc::localtime_r(&seconds, local.as_mut_ptr()).is_null() {
            return 0;
        }
        local.assume_init()
    };
    (local.tm_hour * 60 + local.tm_min) as u16
}

impl EngineInner {
    pub(super) fn apply_limits(&self, config: &AppConfig) {
        let effective = config.effective_download_limit_at(current_local_minutes_since_midnight());
        if self.global_limiter.limit() != effective {
            self.global_limiter.set_limit(effective);
        }
        self.bt_manager.sync_limits(config, effective);
    }

    pub(super) fn build_snapshot(&self) -> EngineSnapshot {
        let state = self.state.read().expect("state poisoned");
        self.snapshot_locked(&state)
    }

    fn snapshot_locked(&self, state: &EngineState) -> EngineSnapshot {
        let mut tasks: Vec<_> = state.tasks.values().map(snapshot_entry).collect();
        tasks.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        EngineSnapshot {
            tasks,
            stats: compute_global_stats(state),
            config: state.config.clone(),
            learned_hosts: self.storage.host_profiles_count(),
            effective_download_limit: self.global_limiter.limit(),
            post_complete_action: state.post_complete_action,
        }
    }

    pub(super) fn emit_snapshot_locked(&self, state: &mut EngineState) {
        if !state.subscribers.is_empty() {
            let snapshot = self.snapshot_locked(state);
            state.emit(EngineEvent::Snapshot(snapshot));
        }
    }

    pub(super) fn broadcast_snapshot(&self) {
        // Capture and enqueue together: an older full snapshot must not arrive after
        // a newer tick or terminal transition on another worker thread.
        let mut state = self.state.write().expect("state poisoned");
        self.emit_snapshot_locked(&mut state);
    }

    fn update_metadata(&self, id: &TaskId, update: impl FnOnce(&mut TaskRecord)) {
        let mut state = self.state.write().expect("state poisoned");
        let Some(entry) = state.tasks.get_mut(id) else {
            return;
        };
        update(&mut entry.record);
        entry.record.updated_at_ms = now_ms();
        let _ = self.storage.save_task(&entry.record);
        self.emit_snapshot_locked(&mut state);
    }

    // Hold the read guard through commit so a late checkpoint cannot resurrect a removed
    // task or overwrite a newer pause, options patch, or terminal state.
    fn checkpoint(&self) {
        let state = self.state.read().expect("state poisoned");
        let records: Vec<_> = state
            .tasks
            .values()
            .filter_map(|entry| {
                let rt = entry.runtime.as_ref()?;
                let mut record = entry.record.clone();
                rt.capture_progress(&mut record);
                record.updated_at_ms = now_ms();
                Some(record)
            })
            .collect();
        let _ = self.storage.save_tasks_batch(&records);
    }
}

impl EngineState {
    pub(super) fn emit(&mut self, event: EngineEvent) {
        self.subscribers.retain(|tx| !tx.is_closed());
        if let Some((last, rest)) = self.subscribers.split_last() {
            for tx in rest {
                if !tx.is_full() {
                    let _ = tx.try_send(event.clone());
                }
            }
            let _ = last.try_send(event);
        }
    }
}

impl ActiveRuntime {
    fn new(record: &TaskRecord, config: &AppConfig) -> (Arc<Self>, watch::Receiver<CancelReason>) {
        let (cancel_tx, cancel_rx) = watch::channel(CancelReason::None);
        let mirrors =
            (record.kind == TaskKind::Http).then(|| Arc::new(MirrorPool::new(record.urls.clone())));
        let limit = record
            .options
            .max_download_limit
            .unwrap_or(config.max_task_download_limit);
        let runtime = Self {
            cancel_tx,
            pool_slot: Arc::new(Mutex::new(None)),
            mirrors_slot: Arc::new(Mutex::new(mirrors)),
            heuristic_slot: Arc::new(Mutex::new(None)),
            bt_slot: Arc::new(Mutex::new(None)),
            verifying_atomic: Arc::new(AtomicBool::new(false)),
            completed_atomic: Arc::new(AtomicU64::new(record.completed_length)),
            connections_atomic: Arc::new(AtomicUsize::new(0)),
            speed_bps: Arc::new(AtomicU64::new(0)),
            upload_speed_bps: Arc::new(AtomicU64::new(0)),
            last_sample_bytes: AtomicU64::new(record.completed_length),
            task_limiter: BandwidthLimiter::new(limit),
        };
        (Arc::new(runtime), cancel_rx)
    }

    pub(super) fn capture_progress(&self, record: &mut TaskRecord) {
        if let Some(pool) = self.pool_slot.lock().expect("pool slot poisoned").as_ref() {
            record.segments = pool.snapshot_durable();
            record.completed_length = record.segments.iter().map(|s| s.completed()).sum();
        } else {
            record.completed_length = self.completed_atomic.load(Ordering::Relaxed);
        }
        if let Some(bt) = self.bt_slot.lock().expect("bt slot poisoned").as_ref() {
            record.files.clone_from(&bt.files);
        }
    }
}

pub(super) fn snapshot_entry(entry: &TaskEntry) -> TaskSnapshot {
    let Some(rt) = &entry.runtime else {
        return TaskSnapshot::from_record(&entry.record, 0, 0, None, None);
    };
    let mut snapshot = TaskSnapshot::from_progress(
        &entry.record,
        rt.completed_atomic.load(Ordering::Relaxed),
        rt.speed_bps.load(Ordering::Relaxed),
        rt.connections_atomic.load(Ordering::Relaxed),
        rt.heuristic_slot
            .lock()
            .expect("heuristic slot poisoned")
            .clone(),
        rt.bt_slot.lock().expect("bt slot poisoned").clone(),
        rt.mirrors_slot
            .lock()
            .expect("mirrors slot poisoned")
            .as_ref()
            .map(|pool| pool.snapshot()),
    );
    if let Some(pool) = rt.pool_slot.lock().expect("pool slot poisoned").as_ref() {
        snapshot.segments = pool.snapshot_live();
    }
    snapshot.verifying = rt.verifying_atomic.load(Ordering::Acquire);
    snapshot
}

pub(super) fn compute_global_stats(state: &EngineState) -> GlobalStats {
    let mut stats = GlobalStats::default();
    for entry in state.tasks.values() {
        match entry.record.status {
            TaskStatus::Active => {
                stats.num_active += 1;
                if let Some(rt) = &entry.runtime {
                    stats.download_speed = stats
                        .download_speed
                        .saturating_add(rt.speed_bps.load(Ordering::Relaxed));
                    stats.upload_speed = stats
                        .upload_speed
                        .saturating_add(rt.upload_speed_bps.load(Ordering::Relaxed));
                }
            }
            TaskStatus::Waiting | TaskStatus::Paused => stats.num_waiting += 1,
            _ => stats.num_stopped += 1,
        }
    }
    stats.num_stopped_total = state.stopped_total.max(stats.num_stopped);
    stats
}

pub(super) async fn scheduler_loop(
    inner: Arc<EngineInner>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut running = tokio::task::JoinSet::new();
    while !*shutdown_rx.borrow_and_update() {
        let (shutting_down, to_launch) = {
            let mut state = inner.state.write().expect("state poisoned");
            if *shutdown_rx.borrow_and_update() {
                (true, Vec::new())
            } else {
                let active = state
                    .tasks
                    .values()
                    .filter(|e| e.record.status == TaskStatus::Active)
                    .count();
                let slots = state.config.max_concurrent_downloads.saturating_sub(active);
                let now = now_ms();
                let mut waiting: Vec<_> = state
                    .tasks
                    .values()
                    .filter(|e| e.record.status == TaskStatus::Waiting && e.delayed_until_ms <= now)
                    .map(|e| (e.record.queue_key(), e.record.id.clone()))
                    .collect();
                waiting.sort_by_key(|(key, _)| *key);
                let mut launch = Vec::new();
                if slots > 0 && !waiting.is_empty() {
                    inner.apply_limits(&state.config);
                }
                for (_, id) in waiting.into_iter().take(slots) {
                    let config = state.config.clone();
                    let entry = state.tasks.get_mut(&id).expect("queued task");
                    entry.delayed_until_ms = 0;
                    entry.record.status = TaskStatus::Active;
                    entry.record.error_message = None;
                    entry.record.checksum_verified = None;
                    entry.record.updated_at_ms = now;
                    let (rt, cancel_rx) = ActiveRuntime::new(&entry.record, &config);
                    entry.runtime = Some(Arc::clone(&rt));
                    let _ = inner.storage.save_task(&entry.record);
                    launch.push((entry.record.clone(), config, rt, cancel_rx));
                }
                for (record, _, _, _) in &launch {
                    state.emit(EngineEvent::TaskStarted(record.id.clone()));
                }
                if !launch.is_empty() {
                    inner.emit_snapshot_locked(&mut state);
                }
                (false, launch)
            }
        };
        if shutting_down {
            break;
        }
        if !to_launch.is_empty() {
            inner.active_notify.notify_one();
            for (record, config, rt, cancel_rx) in to_launch {
                running.spawn(run_task(Arc::clone(&inner), record, config, rt, cancel_rx));
            }
        }
        tokio::select! {
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow_and_update() {
                    break;
                }
            }
            _ = inner.schedule_notify.notified() => {},
            Some(_) = running.join_next(), if !running.is_empty() => {},
        }
    }
    while running.join_next().await.is_some() {}
    drop(inner);
}

async fn run_task(
    inner: Arc<EngineInner>,
    record: TaskRecord,
    config: AppConfig,
    rt: Arc<ActiveRuntime>,
    cancel_rx: watch::Receiver<CancelReason>,
) {
    let task_id = record.id.clone();
    let id = task_id.clone();
    let metadata = Arc::clone(&inner);
    let result = match record.kind {
        TaskKind::Http => {
            run_download_task(DownloadRunContext {
                record,
                config,
                cancel_rx,
                storage: inner.storage.clone(),
                global_limiter: inner.global_limiter.clone(),
                task_limiter: rt.task_limiter.clone(),
                tuning: inner.tuning,
                completed_atomic: Arc::clone(&rt.completed_atomic),
                connections_atomic: Arc::clone(&rt.connections_atomic),
                verifying_atomic: Arc::clone(&rt.verifying_atomic),
                pool_slot: Arc::clone(&rt.pool_slot),
                mirrors_slot: Arc::clone(&rt.mirrors_slot),
                heuristic_slot: Arc::clone(&rt.heuristic_slot),
                metadata_callback: Box::new(move |probed| {
                    metadata.update_metadata(&id, |r| {
                        r.dir.clone_from(&probed.dir);
                        r.filename.clone_from(&probed.filename);
                        r.total_length = probed.total_length;
                        r.completed_length = probed.completed_length;
                        r.segments.clone_from(&probed.segments);
                        r.supports_range = probed.supports_range;
                        r.etag.clone_from(&probed.etag);
                        r.last_modified.clone_from(&probed.last_modified);
                        r.allow_etag_mismatch_on_resume = false;
                    })
                }),
            })
            .await
        }
        TaskKind::BitTorrent => {
            run_bt_task(BtRunContext {
                record,
                config,
                cancel_rx,
                manager: Arc::clone(&inner.bt_manager),
                completed_atomic: Arc::clone(&rt.completed_atomic),
                verifying_atomic: Arc::clone(&rt.verifying_atomic),
                speed_bps: Arc::clone(&rt.speed_bps),
                upload_speed_bps: Arc::clone(&rt.upload_speed_bps),
                connections_atomic: Arc::clone(&rt.connections_atomic),
                bt_slot: Arc::clone(&rt.bt_slot),
                metadata_callback: Box::new(move |name, total, hash| {
                    metadata.update_metadata(&id, |r| {
                        r.filename = name;
                        r.total_length = total;
                        r.info_hash = Some(hash);
                    })
                }),
            })
            .await
        }
    };
    handle_task_finished(&inner, &task_id, result);
}

fn retryable(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Http(_)
            | CoreError::HttpStatus {
                status: 408 | 429 | 500..=599,
                ..
            }
            | CoreError::Other(_)
    )
}

fn handle_task_finished(
    inner: &Arc<EngineInner>,
    task_id: &TaskId,
    result: CoreResult<DownloadOutcome>,
) {
    let mut retry_at = None;
    let mut state = inner.state.write().expect("state poisoned");
    let default_retries = state.config.max_retries;
    let default_wait = state.config.retry_wait_secs;
    let Some(entry) = state.tasks.get_mut(task_id) else {
        inner.schedule_notify.notify_one();
        return;
    };
    let rt = entry.runtime.take().expect("active task");
    let record = &mut entry.record;
    let reason = *rt.cancel_tx.borrow();
    rt.capture_progress(record);
    record.updated_at_ms = now_ms();
    let event = match result {
        Ok(DownloadOutcome::Completed {
            final_filename,
            total_length,
            verified_checksum,
            ..
        }) => {
            record.mark_complete(&final_filename, total_length);
            if verified_checksum.is_some() && verified_checksum == record.options.checksum {
                record.checksum_verified = Some(true);
            }
            Some(EngineEvent::TaskCompleted {
                id: task_id.clone(),
                path: record.target_path(),
                filename: final_filename,
            })
        }
        Ok(DownloadOutcome::Skipped {
            final_filename,
            total_length,
        }) => {
            record.mark_complete(&final_filename, total_length);
            Some(EngineEvent::TaskSkipped {
                id: task_id.clone(),
                path: record.target_path(),
                filename: final_filename,
                total_length,
            })
        }
        Ok(DownloadOutcome::Paused {
            completed_length,
            segments,
        }) => {
            record.completed_length = completed_length;
            record.segments = segments;
            record.status = TaskStatus::Paused;
            Some(EngineEvent::TaskPaused(task_id.clone()))
        }
        Ok(DownloadOutcome::Cancelled) | Err(CoreError::Cancelled) => {
            record.status = TaskStatus::Paused;
            Some(EngineEvent::TaskPaused(task_id.clone()))
        }
        Err(err) => {
            let max_retries = record.options.max_retries.unwrap_or(default_retries);
            let wait = record.options.retry_wait_secs.unwrap_or(default_wait);
            if matches!(err, CoreError::ChecksumMismatch { .. }) {
                record.checksum_verified = Some(false);
                if record.kind == TaskKind::Http {
                    record.segments.clear();
                    record.completed_length = 0;
                }
            }
            if reason != CancelReason::None && retryable(&err) {
                record.status = TaskStatus::Paused;
                Some(EngineEvent::TaskPaused(task_id.clone()))
            } else if record.retry_count < max_retries && retryable(&err) {
                record.retry_count += 1;
                record.status = TaskStatus::Waiting;
                record.error_message = Some(format!(
                    "重试中 ({}/{}): {err}",
                    record.retry_count, max_retries
                ));
                if wait > 0 {
                    entry.delayed_until_ms = now_ms().saturating_add(wait.saturating_mul(1000));
                    retry_at = Some(entry.delayed_until_ms);
                }
                None
            } else {
                let message = err.to_string();
                record.status = TaskStatus::Error;
                record.error_message = Some(message.clone());
                Some(EngineEvent::TaskError {
                    id: task_id.clone(),
                    message,
                })
            }
        }
    };
    let status = record.status;
    let _ = inner.storage.save_task(record);
    if status.is_stopped() {
        state.stopped_total += 1;
    }
    if let Some(event) = event {
        state.emit(event);
    }
    if status == TaskStatus::Complete
        && state.post_complete_action != PostCompleteAction::None
        && !state
            .tasks
            .values()
            .any(|e| matches!(e.record.status, TaskStatus::Active | TaskStatus::Waiting))
    {
        let action = std::mem::take(&mut state.post_complete_action);
        state.emit(EngineEvent::AllTasksFinished { action });
    }
    inner.emit_snapshot_locked(&mut state);
    drop(state);
    if let Some(deadline) = retry_at {
        // A one-shot wakeup must not hold the database open across shutdown.
        let mut shutdown_rx = inner.shutdown_tx.subscribe();
        let weak = Arc::downgrade(inner);
        let id = task_id.clone();
        tokio::spawn(async move {
            // Wall-clock deadlines and Tokio's monotonic clock can differ slightly.
            // Re-arm only if the deadline has not actually arrived yet.
            loop {
                if *shutdown_rx.borrow_and_update() {
                    return;
                }
                let remaining = deadline.saturating_sub(now_ms());
                if remaining == 0 {
                    break;
                }
                tokio::select! {
                    biased;
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow_and_update() {
                            return;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(remaining)) => {}
                }
            }
            if let Some(inner) = weak.upgrade()
                && inner
                    .state
                    .read()
                    .expect("state poisoned")
                    .tasks
                    .get(&id)
                    .is_some_and(|entry| {
                        entry.record.status == TaskStatus::Waiting
                            && entry.delayed_until_ms == deadline
                    })
            {
                inner.schedule_notify.notify_one();
            }
        });
    }
    inner.schedule_notify.notify_one();
}

/// Sleeps on `Notify` when idle; emits active tasks only every 250ms.
pub(super) async fn progress_broadcaster_loop(
    inner: Arc<EngineInner>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    const TICK_MS: u64 = 250;
    let mut ticks = 0u32;
    let mut was_active = false;
    while !*shutdown_rx.borrow_and_update() {
        let active = inner
            .state
            .read()
            .expect("state poisoned")
            .tasks
            .values()
            .any(|e| e.runtime.is_some());
        if !active {
            ticks = 0;
            if was_active {
                was_active = false;
                compact_process_heap();
            }
            tokio::select! {
                biased;
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow_and_update() {
                        break;
                    }
                }
                _ = inner.active_notify.notified() => continue,
            }
        }
        was_active = true;
        tokio::select! {
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow_and_update() {
                    break;
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(TICK_MS)) => {},
        }
        ticks = ticks.wrapping_add(1);
        {
            let mut state = inner.state.write().expect("state poisoned");
            let mut updated_tasks = Vec::new();
            let mut any_active = false;
            for entry in state.tasks.values() {
                let Some(rt) = &entry.runtime else { continue };
                any_active = true;
                if entry.record.kind == TaskKind::Http {
                    let current = rt.completed_atomic.load(Ordering::Relaxed);
                    let prev = rt.last_sample_bytes.swap(current, Ordering::Relaxed);
                    let instant = current.saturating_sub(prev).saturating_mul(1000 / TICK_MS);
                    let previous = rt.speed_bps.load(Ordering::Relaxed);
                    let speed = if previous == 0 {
                        instant
                    } else {
                        (instant as f64 * 0.65 + previous as f64 * 0.35) as u64
                    };
                    rt.speed_bps.store(speed, Ordering::Relaxed);
                }
                if !state.subscribers.is_empty() {
                    updated_tasks.push(snapshot_entry(entry));
                }
            }
            if !any_active {
                continue;
            }
            if ticks.is_multiple_of(40) {
                inner.apply_limits(&state.config);
            }
            if !updated_tasks.is_empty() {
                let tick = EngineTick {
                    updated_tasks,
                    stats: compute_global_stats(&state),
                    effective_download_limit: inner.global_limiter.limit(),
                    post_complete_action: state.post_complete_action,
                };
                state.emit(EngineEvent::Tick(tick));
            }
        }
        if ticks.is_multiple_of(8) {
            let inner = Arc::clone(&inner);
            let _ = tokio::task::spawn_blocking(move || inner.checkpoint()).await;
        }
    }
    drop(inner);
}

#[cfg(windows)]
pub(crate) fn compact_process_heap() {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetProcessHeap() -> *mut c_void;
        fn HeapCompact(h_heap: *mut c_void, dw_flags: u32) -> usize;
    }

    unsafe {
        let heap = GetProcessHeap();
        if !heap.is_null() {
            let _ = HeapCompact(heap, 0);
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn compact_process_heap() {}
