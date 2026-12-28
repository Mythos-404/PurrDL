mod controls;
mod runtime;

use crate::bt::{BtManager, is_magnet_url, parse_magnet_metadata, preview_torrent_bytes};
use crate::config::{AppConfig, PostCompleteAction};
use crate::error::{CoreError, CoreResult};
use crate::events::EngineEvent;
use crate::limiter::BandwidthLimiter;
use crate::model::{
    BtInfo, EngineSnapshot, GlobalStats, HeuristicInfo, HostProfile, TaskId, TaskKind, TaskOptions,
    TaskRecord, TaskSnapshot, TaskStatus, now_ms,
};
use crate::storage::Storage;
use crate::worker::{CancelReason, MirrorPool, SegmentPool, WorkerTuning, derive_filename};
use controls::validate_http_urls;
pub(crate) use runtime::compact_process_heap;
use runtime::{
    compute_global_stats, current_local_minutes_since_midnight, progress_broadcaster_loop,
    scheduler_loop, snapshot_entry,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::{Notify, watch};

pub(super) struct ActiveRuntime {
    pub(super) cancel_tx: watch::Sender<CancelReason>,
    pub(super) verifying_atomic: Arc<AtomicBool>,
    pub(super) mirrors_slot: Arc<Mutex<Option<Arc<MirrorPool>>>>,
    pub(super) pool_slot: Arc<Mutex<Option<Arc<SegmentPool>>>>,
    pub(super) heuristic_slot: Arc<Mutex<Option<HeuristicInfo>>>,
    pub(super) bt_slot: Arc<Mutex<Option<BtInfo>>>,
    pub(super) completed_atomic: Arc<AtomicU64>,
    pub(super) connections_atomic: Arc<AtomicUsize>,
    pub(super) speed_bps: Arc<AtomicU64>,
    pub(super) upload_speed_bps: Arc<AtomicU64>,
    pub(super) last_sample_bytes: AtomicU64,
    pub(super) task_limiter: BandwidthLimiter,
}

pub(super) struct TaskEntry {
    pub(super) record: TaskRecord,
    pub(super) runtime: Option<Arc<ActiveRuntime>>,
    pub(super) delayed_until_ms: u64,
}

pub(super) struct EngineState {
    pub(super) config: AppConfig,
    pub(super) tasks: BTreeMap<TaskId, TaskEntry>,
    pub(super) subscribers: Vec<async_channel::Sender<EngineEvent>>,
    pub(super) stopped_total: usize,
    pub(super) post_complete_action: PostCompleteAction,
}

pub(super) struct EngineInner {
    pub(super) storage: Storage,
    pub(super) state: RwLock<EngineState>,
    pub(super) global_limiter: BandwidthLimiter,
    pub(super) bt_manager: Arc<BtManager>,
    pub(super) tuning: WorkerTuning,
    pub(super) schedule_notify: Notify,
    pub(super) active_notify: Notify,
    pub(super) shutdown_tx: watch::Sender<bool>,
    background_tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct EngineHandle {
    pub(super) inner: Arc<EngineInner>,
    tokio_handle: tokio::runtime::Handle,
}

impl EngineHandle {
    pub fn start(
        db_path: impl AsRef<Path>,
        tokio_handle: tokio::runtime::Handle,
    ) -> CoreResult<Self> {
        Self::start_with_tuning(db_path, tokio_handle, WorkerTuning::default())
    }

    pub fn start_with_tuning(
        db_path: impl AsRef<Path>,
        tokio_handle: tokio::runtime::Handle,
        tuning: WorkerTuning,
    ) -> CoreResult<Self> {
        let db_path = db_path.as_ref();
        let storage = Storage::open(db_path)?;
        let config = storage.load_config()?.unwrap_or_default().normalized();
        let saved_tasks = storage.load_all_tasks()?;

        let mut tasks = BTreeMap::new();
        let mut stopped_total = 0usize;

        for mut record in saved_tasks {
            if record.status == TaskStatus::Active {
                record.status = TaskStatus::Paused;
                let _ = storage.save_task(&record);
            }
            if record.status.is_stopped() {
                stopped_total += 1;
            }
            tasks.insert(
                record.id.clone(),
                TaskEntry {
                    record,
                    runtime: None,
                    delayed_until_ms: 0,
                },
            );
        }

        let effective = config.effective_download_limit_at(current_local_minutes_since_midnight());
        let global_limiter = BandwidthLimiter::new(effective);
        let bt_manager = Arc::new(BtManager::for_database(db_path, &config, effective));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let inner = Arc::new(EngineInner {
            storage,
            state: RwLock::new(EngineState {
                config,
                tasks,
                subscribers: Vec::new(),
                stopped_total,
                post_complete_action: PostCompleteAction::None,
            }),
            global_limiter,
            bt_manager,
            tuning,
            schedule_notify: Notify::new(),
            active_notify: Notify::new(),
            shutdown_tx,
            background_tasks: Mutex::new(Vec::new()),
        });

        let sched_inner = Arc::clone(&inner);
        let sched_shutdown = shutdown_rx.clone();
        let sched_task = tokio_handle.spawn(async move {
            scheduler_loop(sched_inner, sched_shutdown).await;
        });

        let tick_inner = Arc::clone(&inner);
        let tick_task = tokio_handle.spawn(async move {
            progress_broadcaster_loop(tick_inner, shutdown_rx).await;
        });

        inner
            .background_tasks
            .lock()
            .expect("background tasks poisoned")
            .extend([sched_task, tick_task]);

        inner.schedule_notify.notify_one();

        Ok(Self {
            inner,
            tokio_handle,
        })
    }

    pub fn subscribe(&self) -> async_channel::Receiver<EngineEvent> {
        let (tx, rx) = async_channel::bounded(128);
        if let Ok(mut state) = self.inner.state.write() {
            state.subscribers.push(tx);
        }
        rx
    }

    pub fn add_uri(&self, urls: Vec<String>, options: TaskOptions) -> CoreResult<TaskId> {
        let cleaned_urls: Vec<String> = urls
            .into_iter()
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .collect();
        if cleaned_urls.is_empty() {
            return Err(CoreError::InvalidUrl("at least one URL is required".into()));
        }

        let is_magnet = is_magnet_url(&cleaned_urls[0]);
        let (kind, initial_name, info_hash) = if is_magnet {
            let (magnet_name, hash) = parse_magnet_metadata(&cleaned_urls[0])?;
            let name = options
                .out
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(crate::writer::sanitize_filename)
                .filter(|s| !s.is_empty())
                .unwrap_or(magnet_name);
            (TaskKind::BitTorrent, name, Some(hash))
        } else {
            validate_http_urls(&cleaned_urls)?;
            let name = derive_filename(options.out.as_deref(), None, &cleaned_urls[0]);
            (TaskKind::Http, name, None)
        };

        self.enqueue(cleaned_urls, initial_name, kind, info_hash, options, None)
    }

    fn enqueue(
        &self,
        urls: Vec<String>,
        initial_name: String,
        kind: TaskKind,
        info_hash: Option<String>,
        options: TaskOptions,
        torrent: Option<(Vec<u8>, crate::bt::TorrentPreview)>,
    ) -> CoreResult<TaskId> {
        let id = TaskId::generate();
        let now = now_ms();
        {
            let mut state = self.inner.state.write().expect("state poisoned");
            let dir = state
                .config
                .resolve_download_dir(options.dir.as_deref(), &initial_name);
            let status = if options.pause_on_add {
                TaskStatus::Paused
            } else {
                TaskStatus::Waiting
            };
            let (torrent_bytes, total_length, files) = match torrent {
                Some((bytes, preview)) => (
                    Some(bytes),
                    Some(preview.total_length),
                    preview.snapshots(options.selected_files.as_deref()),
                ),
                None => (None, None, Vec::new()),
            };
            let record = TaskRecord {
                id: id.clone(),
                kind,
                urls,
                dir,
                filename: initial_name,
                status,
                total_length,
                completed_length: 0,
                supports_range: false,
                etag: None,
                last_modified: None,
                segments: Vec::new(),
                options,
                info_hash,
                torrent_bytes,
                files,
                checksum_verified: None,
                allow_etag_mismatch_on_resume: false,
                queue_order: state.next_order(now),
                retry_count: 0,
                error_message: None,
                created_at_ms: now,
                updated_at_ms: now,
            };
            self.inner.storage.save_task(&record)?;
            state.tasks.insert(
                id.clone(),
                TaskEntry {
                    record,
                    runtime: None,
                    delayed_until_ms: 0,
                },
            );
            state.emit(EngineEvent::TaskAdded(id.clone()));
            self.inner.emit_snapshot_locked(&mut state);
        }
        self.inner.schedule_notify.notify_one();
        Ok(id)
    }

    pub fn add_torrent(&self, torrent_bytes: Vec<u8>, options: TaskOptions) -> CoreResult<TaskId> {
        if torrent_bytes.is_empty() {
            return Err(CoreError::InvalidUrl("empty .torrent payload".into()));
        }
        let preview = preview_torrent_bytes(&torrent_bytes)?;
        let initial_name = options
            .out
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(crate::writer::sanitize_filename)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| preview.name.clone());
        self.enqueue(
            vec![format!("magnet:?xt=urn:btih:{}", preview.info_hash)],
            initial_name,
            TaskKind::BitTorrent,
            Some(preview.info_hash.clone()),
            options,
            Some((torrent_bytes, preview)),
        )
    }

    pub fn pause(&self, id: &TaskId) -> CoreResult<()> {
        let mut state = self.inner.state.write().expect("state poisoned");
        let entry = state
            .tasks
            .get_mut(id)
            .ok_or_else(|| CoreError::TaskNotFound(id.to_string()))?;

        match entry.record.status {
            TaskStatus::Active => {
                if let Some(ref rt) = entry.runtime {
                    let _ = rt.cancel_tx.send(CancelReason::Pause);
                }
            }
            TaskStatus::Waiting => {
                entry.record.status = TaskStatus::Paused;
                entry.record.updated_at_ms = now_ms();
                self.inner.storage.save_task(&entry.record)?;
                state.emit(EngineEvent::TaskPaused(id.clone()));
                self.inner.emit_snapshot_locked(&mut state);
            }
            TaskStatus::Paused => {}
            other => {
                return Err(CoreError::InvalidState(format!(
                    "cannot pause task in state {:?}",
                    other
                )));
            }
        }
        Ok(())
    }

    pub fn pause_all(&self) -> CoreResult<()> {
        let mut to_save = Vec::new();
        {
            let mut state = self.inner.state.write().expect("state poisoned");
            for entry in state.tasks.values_mut() {
                match entry.record.status {
                    TaskStatus::Active => {
                        if let Some(ref rt) = entry.runtime {
                            let _ = rt.cancel_tx.send(CancelReason::Pause);
                        }
                    }
                    TaskStatus::Waiting => {
                        entry.record.status = TaskStatus::Paused;
                        entry.record.updated_at_ms = now_ms();
                        to_save.push(entry.record.clone());
                    }
                    _ => {}
                }
            }
            self.inner.storage.save_tasks_batch(&to_save)?;
        }
        self.inner.broadcast_snapshot();
        Ok(())
    }

    pub fn unpause(&self, id: &TaskId) -> CoreResult<()> {
        let updated = {
            let mut state = self.inner.state.write().expect("state poisoned");
            let entry = state
                .tasks
                .get_mut(id)
                .ok_or_else(|| CoreError::TaskNotFound(id.to_string()))?;

            match entry.record.status {
                TaskStatus::Paused | TaskStatus::Error => {
                    entry.delayed_until_ms = 0;
                    entry.record.retry_count = 0;
                    entry.record.status = TaskStatus::Waiting;
                    entry.record.error_message = None;
                    entry.record.updated_at_ms = now_ms();
                    self.inner.storage.save_task(&entry.record)?;
                    true
                }
                TaskStatus::Active | TaskStatus::Waiting => false,
                other => {
                    return Err(CoreError::InvalidState(format!(
                        "cannot resume task in state {:?}",
                        other
                    )));
                }
            }
        };

        if updated {
            self.inner.broadcast_snapshot();
            self.inner.schedule_notify.notify_one();
        }
        Ok(())
    }

    pub fn unpause_all(&self) -> CoreResult<()> {
        let mut to_save = Vec::new();
        {
            let mut state = self.inner.state.write().expect("state poisoned");
            for entry in state.tasks.values_mut() {
                if matches!(entry.record.status, TaskStatus::Paused | TaskStatus::Error) {
                    entry.delayed_until_ms = 0;
                    entry.record.retry_count = 0;
                    entry.record.status = TaskStatus::Waiting;
                    entry.record.error_message = None;
                    entry.record.updated_at_ms = now_ms();
                    to_save.push(entry.record.clone());
                }
            }
            self.inner.storage.save_tasks_batch(&to_save)?;
        }
        self.inner.broadcast_snapshot();
        self.inner.schedule_notify.notify_one();
        Ok(())
    }

    pub fn remove(&self, id: &TaskId, delete_files: bool) -> CoreResult<()> {
        let (removed, had_runtime) = {
            let mut state = self.inner.state.write().expect("state poisoned");
            let entry = state
                .tasks
                .remove(id)
                .ok_or_else(|| CoreError::TaskNotFound(id.to_string()))?;
            let had_runtime = entry.runtime.is_some();
            if let Some(ref rt) = entry.runtime {
                let _ = rt.cancel_tx.send(CancelReason::Remove);
            }
            (entry.record, had_runtime)
        };

        let _ = self.inner.storage.delete_task(id);
        if removed.kind == TaskKind::BitTorrent
            && removed.status != TaskStatus::Active
            && let Some(hash) = removed.info_hash.clone()
        {
            let manager = Arc::clone(&self.inner.bt_manager);
            let task_id = id.clone();
            self.tokio_handle.spawn(async move {
                manager.forget(&task_id, &hash).await;
            });
        }

        let remove_temp = delete_files || removed.status != TaskStatus::Complete;
        let temp = remove_temp.then(|| removed.temp_path());
        let target = delete_files.then(|| removed.target_path());
        if temp.is_some() || target.is_some() {
            if had_runtime {
                let weak = Arc::downgrade(&self.inner);
                self.tokio_handle.spawn(async move {
                    // Brief wait so cancelled workers release file handles on Windows.
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    let (skip_temp, skip_target) = weak
                        .upgrade()
                        .map(|inner| {
                            let state = inner.state.read().expect("state poisoned");
                            let skip_temp = temp.as_ref().is_some_and(|p| {
                                state.tasks.values().any(|e| e.record.temp_path() == *p)
                            });
                            let skip_target = target.as_ref().is_some_and(|p| {
                                state.tasks.values().any(|e| e.record.target_path() == *p)
                            });
                            (skip_temp, skip_target)
                        })
                        .unwrap_or((false, false));
                    if let Some(temp) = temp
                        && !skip_temp
                    {
                        let _ = tokio::fs::remove_file(&temp).await;
                    }
                    if let Some(target) = target
                        && !skip_target
                    {
                        if target.is_dir() {
                            let _ = tokio::fs::remove_dir_all(&target).await;
                        } else {
                            let _ = tokio::fs::remove_file(&target).await;
                        }
                    }
                });
            } else {
                // Non-active tasks hold no open worker handles; delete synchronously so an
                // immediate re-enqueue to the same path cannot race with a delayed cleanup.
                if let Some(temp) = temp {
                    let _ = std::fs::remove_file(&temp);
                }
                if let Some(target) = target {
                    if target.is_dir() {
                        let _ = std::fs::remove_dir_all(&target);
                    } else {
                        let _ = std::fs::remove_file(&target);
                    }
                }
            }
        }

        {
            let mut state = self.inner.state.write().expect("state poisoned");
            state.emit(EngineEvent::TaskRemoved(id.clone()));
            self.inner.emit_snapshot_locked(&mut state);
        }
        self.inner.schedule_notify.notify_one();
        Ok(())
    }

    pub fn purge_stopped(&self) -> CoreResult<usize> {
        let ids: Vec<TaskId> = {
            let mut state = self.inner.state.write().expect("state poisoned");
            let stopped_ids: Vec<TaskId> = state
                .tasks
                .iter()
                .filter(|(_, e)| e.record.status.is_stopped())
                .map(|(id, _)| id.clone())
                .collect();
            for id in &stopped_ids {
                state.tasks.remove(id);
            }
            stopped_ids
        };

        for id in &ids {
            let _ = self.inner.storage.delete_task(id);
        }
        if !ids.is_empty() {
            self.inner.broadcast_snapshot();
        }
        Ok(ids.len())
    }

    pub fn get_task(&self, id: &TaskId) -> Option<TaskSnapshot> {
        let state = self.inner.state.read().expect("state poisoned");
        state.tasks.get(id).map(snapshot_entry)
    }

    pub fn list_tasks(&self) -> Vec<TaskSnapshot> {
        let state = self.inner.state.read().expect("state poisoned");
        let mut list: Vec<TaskSnapshot> = state.tasks.values().map(snapshot_entry).collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        list
    }

    pub fn tell_active(&self) -> Vec<TaskSnapshot> {
        let state = self.inner.state.read().expect("state poisoned");
        let mut active: Vec<_> = state
            .tasks
            .values()
            .filter(|e| e.record.status == TaskStatus::Active)
            .map(snapshot_entry)
            .collect();
        active.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        active
    }

    pub fn tell_waiting(&self) -> Vec<TaskSnapshot> {
        let state = self.inner.state.read().expect("state poisoned");
        state.queued().into_iter().map(snapshot_entry).collect()
    }

    pub fn tell_stopped(&self) -> Vec<TaskSnapshot> {
        self.list_tasks()
            .into_iter()
            .filter(|t| t.status.is_stopped())
            .collect()
    }

    pub fn global_stats(&self) -> GlobalStats {
        let state = self.inner.state.read().expect("state poisoned");
        compute_global_stats(&state)
    }

    pub fn get_config(&self) -> AppConfig {
        let state = self.inner.state.read().expect("state poisoned");
        state.config.clone()
    }

    pub fn update_config(&self, config: AppConfig) -> CoreResult<()> {
        let normalized = config.normalized();
        {
            let mut state = self.inner.state.write().expect("state poisoned");
            self.inner.storage.save_config(&normalized)?;
            self.inner.apply_limits(&normalized);
            for entry in state.tasks.values() {
                if let Some(ref rt) = entry.runtime
                    && entry.record.options.max_download_limit.is_none()
                {
                    rt.task_limiter
                        .set_limit(normalized.max_task_download_limit);
                }
            }
            state.config = normalized.clone();
            state.emit(EngineEvent::ConfigUpdated(normalized));
            self.inner.emit_snapshot_locked(&mut state);
        }

        self.inner.schedule_notify.notify_one();
        Ok(())
    }

    pub fn list_host_profiles(&self) -> Vec<HostProfile> {
        self.inner.storage.list_host_profiles().unwrap_or_default()
    }

    pub fn clear_host_profiles(&self) -> CoreResult<usize> {
        let removed = self.inner.storage.clear_host_profiles()?;
        self.inner.broadcast_snapshot();
        Ok(removed)
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        self.inner.build_snapshot()
    }

    fn signal_shutdown(&self) {
        let _ = self.inner.shutdown_tx.send(true);
        let mut active_cancels = Vec::new();
        {
            let state = self.inner.state.read().expect("state poisoned");
            for entry in state.tasks.values() {
                if let Some(ref rt) = entry.runtime {
                    active_cancels.push(rt.cancel_tx.clone());
                }
            }
        }
        for tx in active_cancels {
            let _ = tx.send(CancelReason::Shutdown);
        }
        self.inner.schedule_notify.notify_waiters();
        self.inner.active_notify.notify_waiters();
    }

    pub fn shutdown(&self) {
        self.signal_shutdown();
        let bt = Arc::clone(&self.inner.bt_manager);
        self.tokio_handle.spawn(async move {
            bt.shutdown().await;
        });
    }

    /// Gracefully stop the engine and wait until all background loops, active tasks,
    /// and the BitTorrent session have exited and released their `redb` database lock.
    pub async fn shutdown_and_wait(self) {
        self.signal_shutdown();
        let handles = std::mem::take(
            &mut *self
                .inner
                .background_tasks
                .lock()
                .expect("background tasks poisoned"),
        );
        let bt = Arc::clone(&self.inner.bt_manager);
        drop(self);
        for handle in handles {
            let _ = handle.await;
        }
        bt.shutdown().await;
    }
}
