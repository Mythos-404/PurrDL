use super::{ActiveRuntime, EngineHandle, EngineInner, EngineState, TaskEntry};
use crate::bt::{BtRunContext, run_bt_task};
use crate::error::CoreResult;
use crate::events::EngineEvent;
use crate::limiter::BandwidthLimiter;
use crate::model::{
    EngineSnapshot, GlobalStats, TaskId, TaskKind, TaskRecord, TaskSnapshot, TaskStatus, now_ms,
};
use crate::worker::{CancelReason, DownloadOutcome, DownloadRunContext, run_download_task};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

impl EngineInner {
    pub(super) fn build_snapshot(&self) -> EngineSnapshot {
        let state = self.state.read().expect("state poisoned");
        let mut tasks: Vec<TaskSnapshot> = state.tasks.values().map(snapshot_entry).collect();
        tasks.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        let stats = compute_global_stats(&state);
        let learned_hosts = self.storage.host_profiles_count();
        EngineSnapshot {
            tasks,
            stats,
            config: state.config.clone(),
            learned_hosts,
        }
    }

    pub(super) fn broadcast(&self, event: EngineEvent) {
        if let Ok(mut state) = self.state.write() {
            state
                .subscribers
                .retain(|tx| match tx.try_send(event.clone()) {
                    Ok(()) => true,
                    Err(async_channel::TrySendError::Full(_)) => true,
                    Err(async_channel::TrySendError::Closed(_)) => false,
                });
        }
    }

    pub(super) fn broadcast_snapshot(&self) {
        let has_subscribers = self
            .state
            .read()
            .map(|s| !s.subscribers.is_empty())
            .unwrap_or(false);
        if !has_subscribers {
            return;
        }
        let snapshot = self.build_snapshot();
        self.broadcast(EngineEvent::Snapshot(snapshot));
    }
}

pub(super) fn snapshot_entry(entry: &TaskEntry) -> TaskSnapshot {
    if let Some(ref rt) = entry.runtime {
        let mut rec = entry.record.clone();
        rec.completed_length = rt.completed_atomic.load(Ordering::Relaxed);
        if let Some(pool) = rt.pool_slot.lock().ok().and_then(|g| g.clone()) {
            rec.segments = pool.snapshot_live();
        }
        let speed = rt.speed_bps.load(Ordering::Relaxed);
        let conns = rt.connections_atomic.load(Ordering::Relaxed);
        let heuristic = rt.heuristic_slot.lock().ok().and_then(|g| g.clone());
        let bt = rt.bt_slot.lock().ok().and_then(|g| g.clone());
        TaskSnapshot::from_record(&rec, speed, conns, heuristic, bt)
    } else {
        TaskSnapshot::from_record(&entry.record, 0, 0, None, None)
    }
}

pub(super) fn compute_global_stats(state: &EngineState) -> GlobalStats {
    let mut download_speed = 0u64;
    let mut upload_speed = 0u64;
    let mut num_active = 0usize;
    let mut num_waiting = 0usize;
    let mut num_stopped = 0usize;

    for entry in state.tasks.values() {
        match entry.record.status {
            TaskStatus::Active => {
                num_active += 1;
                if let Some(ref rt) = entry.runtime {
                    download_speed =
                        download_speed.saturating_add(rt.speed_bps.load(Ordering::Relaxed));
                    upload_speed =
                        upload_speed.saturating_add(rt.upload_speed_bps.load(Ordering::Relaxed));
                }
            }
            TaskStatus::Waiting | TaskStatus::Paused => num_waiting += 1,
            TaskStatus::Complete | TaskStatus::Error | TaskStatus::Removed => num_stopped += 1,
        }
    }

    GlobalStats {
        download_speed,
        upload_speed,
        num_active,
        num_waiting,
        num_stopped,
        num_stopped_total: state.stopped_total.max(num_stopped),
    }
}

pub(super) async fn scheduler_loop(handle: EngineHandle, mut shutdown_rx: watch::Receiver<bool>) {
    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let to_launch = {
            let mut state = handle.inner.state.write().expect("state poisoned");
            let max_conc = state.config.max_concurrent_downloads;
            let active_count = state
                .tasks
                .values()
                .filter(|e| e.record.status == TaskStatus::Active)
                .count();

            let mut waiting_ids: Vec<(u64, TaskId)> = state
                .tasks
                .values()
                .filter(|e| e.record.status == TaskStatus::Waiting)
                .map(|e| (e.record.created_at_ms, e.record.id.clone()))
                .collect();
            waiting_ids.sort_by_key(|(ts, _)| *ts);

            let slots = max_conc.saturating_sub(active_count);
            let mut launch = Vec::new();
            for (_, id) in waiting_ids.into_iter().take(slots) {
                let config = state.config.clone();
                if let Some(entry) = state.tasks.get_mut(&id) {
                    entry.record.status = TaskStatus::Active;
                    entry.record.error_message = None;
                    entry.record.updated_at_ms = now_ms();

                    let (cancel_tx, cancel_rx) = watch::channel(CancelReason::None);
                    let limit = entry
                        .record
                        .options
                        .max_download_limit
                        .unwrap_or(config.max_task_download_limit);
                    let task_limiter = BandwidthLimiter::new(limit);
                    let completed_atomic = Arc::new(AtomicU64::new(entry.record.completed_length));
                    let connections_atomic = Arc::new(AtomicUsize::new(0));
                    let speed_bps = Arc::new(AtomicU64::new(0));
                    let upload_speed_bps = Arc::new(AtomicU64::new(0));
                    let pool_slot = Arc::new(Mutex::new(None));
                    let heuristic_slot = Arc::new(Mutex::new(None));
                    let bt_slot = Arc::new(Mutex::new(None));

                    let runtime = Arc::new(ActiveRuntime {
                        cancel_tx,
                        pool_slot: Arc::clone(&pool_slot),
                        heuristic_slot: Arc::clone(&heuristic_slot),
                        bt_slot: Arc::clone(&bt_slot),
                        completed_atomic: Arc::clone(&completed_atomic),
                        connections_atomic: Arc::clone(&connections_atomic),
                        speed_bps: Arc::clone(&speed_bps),
                        upload_speed_bps: Arc::clone(&upload_speed_bps),
                        last_sample_bytes: AtomicU64::new(entry.record.completed_length),
                        task_limiter: task_limiter.clone(),
                    });
                    entry.runtime = Some(runtime);
                    launch.push((
                        entry.record.clone(),
                        config,
                        task_limiter,
                        cancel_rx,
                        completed_atomic,
                        connections_atomic,
                        speed_bps,
                        upload_speed_bps,
                        pool_slot,
                        heuristic_slot,
                        bt_slot,
                    ));
                }
            }
            launch
        };

        for (
            record,
            config,
            task_limiter,
            cancel_rx,
            completed_atomic,
            connections_atomic,
            speed_bps,
            upload_speed_bps,
            pool_slot,
            heuristic_slot,
            bt_slot,
        ) in to_launch
        {
            let task_id = record.id.clone();
            let kind = record.kind;
            let _ = handle.inner.storage.save_task(&record);
            handle
                .inner
                .broadcast(EngineEvent::TaskStarted(task_id.clone()));
            handle.inner.broadcast_snapshot();
            handle.inner.active_notify.notify_one();

            let inner = Arc::clone(&handle.inner);
            let id_for_meta = task_id.clone();
            let inner_for_meta = Arc::clone(&inner);

            match kind {
                TaskKind::Http => {
                    let run_ctx = DownloadRunContext {
                        record,
                        config,
                        storage: inner.storage.clone(),
                        global_limiter: inner.global_limiter.clone(),
                        task_limiter,
                        tuning: inner.tuning,
                        cancel_rx,
                        completed_atomic,
                        connections_atomic,
                        pool_slot,
                        heuristic_slot,
                        metadata_callback: Box::new(move |probe, final_filename| {
                            let saved = {
                                let mut state =
                                    inner_for_meta.state.write().expect("state poisoned");
                                if let Some(entry) = state.tasks.get_mut(&id_for_meta) {
                                    entry.record.filename = final_filename;
                                    entry.record.total_length = probe.total_length;
                                    entry.record.supports_range = probe.supports_range;
                                    entry.record.etag = probe.etag;
                                    entry.record.last_modified = probe.last_modified;
                                    entry.record.updated_at_ms = now_ms();
                                    Some(entry.record.clone())
                                } else {
                                    None
                                }
                            };
                            if let Some(rec) = saved {
                                let _ = inner_for_meta.storage.save_task(&rec);
                                inner_for_meta.broadcast_snapshot();
                            }
                        }),
                    };

                    tokio::spawn(async move {
                        let res = run_download_task(run_ctx).await;
                        handle_task_finished(&inner, &task_id, res);
                    });
                }
                TaskKind::BitTorrent => {
                    let bt_ctx = BtRunContext {
                        record,
                        config,
                        manager: Arc::clone(&inner.bt_manager),
                        cancel_rx,
                        completed_atomic,
                        speed_bps,
                        upload_speed_bps,
                        connections_atomic,
                        bt_slot,
                        metadata_callback: Box::new(move |final_name, total_len, info_hash| {
                            let saved = {
                                let mut state =
                                    inner_for_meta.state.write().expect("state poisoned");
                                if let Some(entry) = state.tasks.get_mut(&id_for_meta) {
                                    entry.record.filename = final_name;
                                    entry.record.total_length = total_len;
                                    entry.record.info_hash = Some(info_hash);
                                    entry.record.updated_at_ms = now_ms();
                                    Some(entry.record.clone())
                                } else {
                                    None
                                }
                            };
                            if let Some(rec) = saved {
                                let _ = inner_for_meta.storage.save_task(&rec);
                                inner_for_meta.broadcast_snapshot();
                            }
                        }),
                    };

                    tokio::spawn(async move {
                        let res = run_bt_task(bt_ctx).await;
                        handle_task_finished(&inner, &task_id, res);
                    });
                }
            }
        }

        tokio::select! {
            _ = handle.inner.schedule_notify.notified() => {}
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }
}

fn handle_task_finished(
    inner: &Arc<EngineInner>,
    task_id: &TaskId,
    result: CoreResult<DownloadOutcome>,
) {
    let mut event_to_send: Option<EngineEvent> = None;
    let mut record_to_save: Option<TaskRecord> = None;

    {
        let mut state = inner.state.write().expect("state poisoned");
        let mut inc_stopped = false;
        {
            let Some(entry) = state.tasks.get_mut(task_id) else {
                inner.schedule_notify.notify_one();
                return;
            };

            entry.runtime = None;
            entry.record.updated_at_ms = now_ms();

            match result {
                Ok(DownloadOutcome::Completed {
                    final_filename,
                    total_length,
                    ..
                }) => {
                    entry.record.filename = final_filename.clone();
                    entry.record.total_length = Some(total_length);
                    entry.record.completed_length = total_length;
                    entry.record.segments = Vec::new();
                    entry.record.torrent_bytes = None;
                    entry.record.status = TaskStatus::Complete;
                    entry.record.error_message = None;
                    inc_stopped = true;
                    record_to_save = Some(entry.record.clone());
                    event_to_send = Some(EngineEvent::TaskCompleted {
                        id: task_id.clone(),
                        path: entry.record.target_path(),
                        filename: final_filename,
                    });
                }
                Ok(DownloadOutcome::Skipped {
                    final_filename,
                    total_length,
                }) => {
                    entry.record.filename = final_filename.clone();
                    entry.record.total_length = Some(total_length);
                    entry.record.completed_length = total_length;
                    entry.record.segments = Vec::new();
                    entry.record.torrent_bytes = None;
                    entry.record.status = TaskStatus::Complete;
                    entry.record.error_message = None;
                    inc_stopped = true;
                    record_to_save = Some(entry.record.clone());
                    event_to_send = Some(EngineEvent::TaskSkipped {
                        id: task_id.clone(),
                        path: entry.record.target_path(),
                        filename: final_filename,
                        total_length,
                    });
                }
                Ok(DownloadOutcome::Paused {
                    completed_length,
                    segments,
                }) => {
                    entry.record.completed_length = completed_length;
                    entry.record.segments = segments;
                    entry.record.status = TaskStatus::Paused;
                    record_to_save = Some(entry.record.clone());
                    event_to_send = Some(EngineEvent::TaskPaused(task_id.clone()));
                }
                Ok(DownloadOutcome::Cancelled) => {}
                Err(err) => {
                    let msg = err.to_string();
                    entry.record.status = TaskStatus::Error;
                    entry.record.error_message = Some(msg.clone());
                    inc_stopped = true;
                    record_to_save = Some(entry.record.clone());
                    event_to_send = Some(EngineEvent::TaskError {
                        id: task_id.clone(),
                        message: msg,
                    });
                }
            }
        }
        if inc_stopped {
            state.stopped_total += 1;
        }
    }

    if let Some(rec) = record_to_save {
        let _ = inner.storage.save_task(&rec);
    }
    if let Some(ev) = event_to_send {
        inner.broadcast(ev);
    }
    inner.broadcast_snapshot();
    inner.schedule_notify.notify_one();
}

/// Sleeps on `Notify` when idle; ticks every 250ms while downloads are active.
pub(super) async fn progress_broadcaster_loop(
    inner: Arc<EngineInner>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let tick_ms = 250u64;
    let mut ticks_since_checkpoint = 0u32;
    let mut was_active = false;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let has_active = {
            let state = inner.state.read().expect("state poisoned");
            state
                .tasks
                .values()
                .any(|e| e.record.status == TaskStatus::Active)
        };

        if !has_active {
            ticks_since_checkpoint = 0;
            if was_active {
                was_active = false;
                compact_process_heap();
            }
            tokio::select! {
                _ = inner.active_notify.notified() => continue,
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
            }
        }
        was_active = true;

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(tick_ms)) => {}
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
        }

        ticks_since_checkpoint += 1;
        let should_checkpoint = ticks_since_checkpoint >= 8; // ~2 seconds
        if should_checkpoint {
            ticks_since_checkpoint = 0;
        }

        let mut checkpoints = Vec::new();
        {
            let mut state = inner.state.write().expect("state poisoned");
            for entry in state.tasks.values_mut() {
                if entry.record.status != TaskStatus::Active {
                    continue;
                }
                if let Some(ref rt) = entry.runtime {
                    let current_bytes = rt.completed_atomic.load(Ordering::Relaxed);
                    entry.record.completed_length = current_bytes;

                    if entry.record.kind == TaskKind::Http {
                        let prev_bytes =
                            rt.last_sample_bytes.swap(current_bytes, Ordering::Relaxed);
                        let delta = current_bytes.saturating_sub(prev_bytes);
                        let instant_bps = delta * (1000 / tick_ms);
                        let prev_speed = rt.speed_bps.load(Ordering::Relaxed);
                        let smoothed = if prev_speed == 0 {
                            instant_bps
                        } else {
                            ((instant_bps as f64 * 0.65) + (prev_speed as f64 * 0.35)) as u64
                        };
                        rt.speed_bps.store(smoothed, Ordering::Relaxed);
                    }

                    if should_checkpoint {
                        if let Some(pool) = rt.pool_slot.lock().ok().and_then(|g| g.clone()) {
                            let mut durable = entry.record.clone();
                            let segs = pool.snapshot_durable();
                            durable.completed_length = segs.iter().map(|s| s.completed()).sum();
                            durable.segments = segs;
                            durable.updated_at_ms = now_ms();
                            checkpoints.push(durable);
                        } else if entry.record.kind == TaskKind::BitTorrent {
                            let mut durable = entry.record.clone();
                            durable.updated_at_ms = now_ms();
                            checkpoints.push(durable);
                        }
                    }
                }
            }
        }

        if !checkpoints.is_empty() {
            let storage = inner.storage.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = storage.save_tasks_batch(&checkpoints);
            })
            .await;
        }

        inner.broadcast_snapshot();
    }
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
