mod runtime;

use crate::bt::{BtManager, is_magnet_url, parse_magnet_metadata, parse_torrent_metadata};
use crate::config::AppConfig;
use crate::error::{CoreError, CoreResult};
use crate::events::EngineEvent;
use crate::limiter::BandwidthLimiter;
use crate::model::{
    BtInfo, EngineSnapshot, GlobalStats, HeuristicInfo, HostProfile, TaskId, TaskKind, TaskOptions,
    TaskRecord, TaskSnapshot, TaskStatus, now_ms,
};
use crate::storage::Storage;
use crate::worker::{CancelReason, SegmentPool, WorkerTuning, derive_filename};
pub(crate) use runtime::compact_process_heap;
use runtime::{compute_global_stats, progress_broadcaster_loop, scheduler_loop, snapshot_entry};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::{Notify, watch};

pub(super) struct ActiveRuntime {
    pub(super) cancel_tx: watch::Sender<CancelReason>,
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
}

pub(super) struct EngineState {
    pub(super) config: AppConfig,
    pub(super) tasks: BTreeMap<TaskId, TaskEntry>,
    pub(super) subscribers: Vec<async_channel::Sender<EngineEvent>>,
    pub(super) stopped_total: usize,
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
                },
            );
        }

        let global_limiter = BandwidthLimiter::new(config.max_overall_download_limit);
        let bt_manager = Arc::new(BtManager::new(
            config.bt_seed_after_complete,
            config.max_overall_download_limit,
            config.bt_max_upload_limit,
        ));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let inner = Arc::new(EngineInner {
            storage,
            state: RwLock::new(EngineState {
                config,
                tasks,
                subscribers: Vec::new(),
                stopped_total,
            }),
            global_limiter,
            bt_manager,
            tuning,
            schedule_notify: Notify::new(),
            active_notify: Notify::new(),
            shutdown_tx,
        });

        let handle = Self {
            inner: Arc::clone(&inner),
            tokio_handle: tokio_handle.clone(),
        };

        let sched_handle = handle.clone();
        let sched_shutdown = shutdown_rx.clone();
        tokio_handle.spawn(async move {
            scheduler_loop(sched_handle, sched_shutdown).await;
        });

        let tick_inner = Arc::clone(&inner);
        tokio_handle.spawn(async move {
            progress_broadcaster_loop(tick_inner, shutdown_rx).await;
        });

        inner.schedule_notify.notify_one();

        Ok(handle)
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
            for u in &cleaned_urls {
                let parsed =
                    url::Url::parse(u).map_err(|e| CoreError::InvalidUrl(format!("{u}: {e}")))?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err(CoreError::InvalidUrl(format!(
                        "unsupported scheme '{}'",
                        parsed.scheme()
                    )));
                }
            }
            let name = derive_filename(options.out.as_deref(), None, &cleaned_urls[0]);
            (TaskKind::Http, name, None)
        };

        let id = TaskId::generate();
        let now = now_ms();

        let record = {
            let mut state = self.inner.state.write().expect("state poisoned");
            let dir = options
                .dir
                .clone()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| state.config.download_dir.clone());
            let status = if options.pause_on_add {
                TaskStatus::Paused
            } else {
                TaskStatus::Waiting
            };

            let record = TaskRecord {
                id: id.clone(),
                kind,
                urls: cleaned_urls,
                dir,
                filename: initial_name,
                status,
                total_length: None,
                completed_length: 0,
                supports_range: false,
                etag: None,
                last_modified: None,
                segments: Vec::new(),
                options,
                info_hash,
                torrent_bytes: None,
                error_message: None,
                created_at_ms: now,
                updated_at_ms: now,
            };
            state.tasks.insert(
                id.clone(),
                TaskEntry {
                    record: record.clone(),
                    runtime: None,
                },
            );
            record
        };

        self.inner.storage.save_task(&record)?;
        self.inner.broadcast(EngineEvent::TaskAdded(id.clone()));
        self.inner.broadcast_snapshot();
        self.inner.schedule_notify.notify_one();
        Ok(id)
    }

    pub fn add_torrent(&self, torrent_bytes: Vec<u8>, options: TaskOptions) -> CoreResult<TaskId> {
        if torrent_bytes.is_empty() {
            return Err(CoreError::InvalidUrl("empty .torrent payload".into()));
        }
        let (parsed_name, total_length, info_hash) = parse_torrent_metadata(&torrent_bytes)?;
        let initial_name = options
            .out
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(crate::writer::sanitize_filename)
            .filter(|s| !s.is_empty())
            .unwrap_or(parsed_name);

        let id = TaskId::generate();
        let now = now_ms();

        let record = {
            let mut state = self.inner.state.write().expect("state poisoned");
            let dir = options
                .dir
                .clone()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| state.config.download_dir.clone());
            let status = if options.pause_on_add {
                TaskStatus::Paused
            } else {
                TaskStatus::Waiting
            };

            let record = TaskRecord {
                id: id.clone(),
                kind: TaskKind::BitTorrent,
                urls: vec![format!("magnet:?xt=urn:btih:{info_hash}")],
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
                info_hash: Some(info_hash),
                torrent_bytes: Some(torrent_bytes),
                error_message: None,
                created_at_ms: now,
                updated_at_ms: now,
            };
            state.tasks.insert(
                id.clone(),
                TaskEntry {
                    record: record.clone(),
                    runtime: None,
                },
            );
            record
        };

        self.inner.storage.save_task(&record)?;
        self.inner.broadcast(EngineEvent::TaskAdded(id.clone()));
        self.inner.broadcast_snapshot();
        self.inner.schedule_notify.notify_one();
        Ok(id)
    }

    pub fn pause(&self, id: &TaskId) -> CoreResult<()> {
        let updated = {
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
                    None
                }
                TaskStatus::Waiting => {
                    entry.record.status = TaskStatus::Paused;
                    entry.record.updated_at_ms = now_ms();
                    Some(entry.record.clone())
                }
                TaskStatus::Paused => None,
                other => {
                    return Err(CoreError::InvalidState(format!(
                        "cannot pause task in state {:?}",
                        other
                    )));
                }
            }
        };

        if let Some(rec) = updated {
            self.inner.storage.save_task(&rec)?;
            self.inner.broadcast(EngineEvent::TaskPaused(id.clone()));
            self.inner.broadcast_snapshot();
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
        }
        for rec in to_save {
            let _ = self.inner.storage.save_task(&rec);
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
                    entry.record.status = TaskStatus::Waiting;
                    entry.record.error_message = None;
                    entry.record.updated_at_ms = now_ms();
                    Some(entry.record.clone())
                }
                TaskStatus::Active | TaskStatus::Waiting => None,
                other => {
                    return Err(CoreError::InvalidState(format!(
                        "cannot resume task in state {:?}",
                        other
                    )));
                }
            }
        };

        if let Some(rec) = updated {
            self.inner.storage.save_task(&rec)?;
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
                    entry.record.status = TaskStatus::Waiting;
                    entry.record.error_message = None;
                    entry.record.updated_at_ms = now_ms();
                    to_save.push(entry.record.clone());
                }
            }
        }
        for rec in to_save {
            let _ = self.inner.storage.save_task(&rec);
        }
        self.inner.broadcast_snapshot();
        self.inner.schedule_notify.notify_one();
        Ok(())
    }

    pub fn remove(&self, id: &TaskId, delete_files: bool) -> CoreResult<()> {
        let removed = {
            let mut state = self.inner.state.write().expect("state poisoned");
            let entry = state
                .tasks
                .remove(id)
                .ok_or_else(|| CoreError::TaskNotFound(id.to_string()))?;
            if let Some(ref rt) = entry.runtime {
                let _ = rt.cancel_tx.send(CancelReason::Remove);
            }
            entry.record
        };

        let _ = self.inner.storage.delete_task(id);

        if delete_files {
            let temp = removed.temp_path();
            let target = removed.target_path();
            self.tokio_handle.spawn(async move {
                // Brief wait so cancelled workers release file handles on Windows.
                tokio::time::sleep(Duration::from_millis(150)).await;
                let _ = tokio::fs::remove_file(&temp).await;
                if target.is_dir() {
                    let _ = tokio::fs::remove_dir_all(&target).await;
                } else {
                    let _ = tokio::fs::remove_file(&target).await;
                }
            });
        } else {
            // Always clean up partial `.purrdl` file when a non-complete task is removed.
            if removed.status != TaskStatus::Complete {
                let temp = removed.temp_path();
                self.tokio_handle.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    let _ = tokio::fs::remove_file(&temp).await;
                });
            }
        }

        self.inner.broadcast(EngineEvent::TaskRemoved(id.clone()));
        self.inner.broadcast_snapshot();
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
        self.list_tasks()
            .into_iter()
            .filter(|t| t.status == TaskStatus::Active)
            .collect()
    }

    pub fn tell_waiting(&self) -> Vec<TaskSnapshot> {
        self.list_tasks()
            .into_iter()
            .filter(|t| matches!(t.status, TaskStatus::Waiting | TaskStatus::Paused))
            .collect()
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
        self.inner.storage.save_config(&normalized)?;
        self.inner
            .global_limiter
            .set_limit(normalized.max_overall_download_limit);
        self.inner.bt_manager.sync_config(&normalized);

        {
            let mut state = self.inner.state.write().expect("state poisoned");
            for entry in state.tasks.values() {
                if let Some(ref rt) = entry.runtime
                    && entry.record.options.max_download_limit.is_none()
                {
                    rt.task_limiter
                        .set_limit(normalized.max_task_download_limit);
                }
            }
            state.config = normalized.clone();
        }

        self.inner.broadcast(EngineEvent::ConfigUpdated(normalized));
        self.inner.broadcast_snapshot();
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

    pub fn shutdown(&self) {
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
        let bt = Arc::clone(&self.inner.bt_manager);
        self.tokio_handle.spawn(async move {
            bt.shutdown().await;
        });
    }
}
