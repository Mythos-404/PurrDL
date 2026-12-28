use super::{EngineHandle, EngineState, TaskEntry};
use crate::config::PostCompleteAction;
use crate::error::{CoreError, CoreResult};
use crate::model::{QueuePositionHow, TaskId, TaskKind, TaskOptionPatch, TaskStatus, now_ms};
use crate::worker::MirrorPool;
use std::sync::Arc;

pub(super) fn validate_http_urls(urls: &[String]) -> CoreResult<()> {
    for url in urls {
        let parsed =
            url::Url::parse(url).map_err(|e| CoreError::InvalidUrl(format!("{url}: {e}")))?;
        if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
            return Err(CoreError::InvalidUrl(url.clone()));
        }
    }
    Ok(())
}

impl EngineState {
    pub(super) fn queued(&self) -> Vec<&TaskEntry> {
        let mut entries: Vec<_> = self
            .tasks
            .values()
            .filter(|entry| {
                matches!(
                    entry.record.status,
                    TaskStatus::Waiting | TaskStatus::Paused
                )
            })
            .collect();
        entries.sort_by_key(|entry| entry.record.queue_key());
        entries
    }

    pub(super) fn next_order(&self, now: u64) -> i64 {
        self.tasks
            .values()
            .filter(|entry| !entry.record.status.is_stopped())
            .map(|entry| entry.record.queue_key().0.saturating_add(1))
            .max()
            .unwrap_or_default()
            .max(now as i64)
    }
}

impl EngineHandle {
    fn edit_task<T>(
        &self,
        id: &TaskId,
        edit: impl FnOnce(&mut TaskEntry) -> CoreResult<T>,
    ) -> CoreResult<T> {
        let result = {
            let mut state = self.inner.state.write().expect("state poisoned");
            let entry = state
                .tasks
                .get_mut(id)
                .ok_or_else(|| CoreError::TaskNotFound(id.to_string()))?;
            if let Some(runtime) = &entry.runtime {
                // Do not overwrite a recent durable segment checkpoint with the launch record.
                runtime.capture_progress(&mut entry.record);
            }
            let result = edit(entry)?;
            entry.record.updated_at_ms = now_ms();
            self.inner.storage.save_task(&entry.record)?;
            self.inner.emit_snapshot_locked(&mut state);
            result
        };
        Ok(result)
    }

    /// Replace an expired URL without discarding the durable range cursors. Only the next
    /// successful probe may bypass the ETag check; length and range support are still required.
    pub fn refresh_task_url(&self, id: &TaskId, mut new_urls: Vec<String>) -> CoreResult<()> {
        if new_urls.is_empty() {
            return Err(CoreError::InvalidUrl("at least one URL is required".into()));
        }
        for url in &mut new_urls {
            *url = url.trim().to_owned();
        }
        validate_http_urls(&new_urls)?;
        self.edit_task(id, move |entry| {
            let record = &mut entry.record;
            if record.kind != TaskKind::Http
                || !matches!(record.status, TaskStatus::Paused | TaskStatus::Error)
            {
                return Err(CoreError::InvalidState(
                    "URL refresh requires a paused or failed HTTP task".into(),
                ));
            }
            record.urls = new_urls;
            record.allow_etag_mismatch_on_resume = true;
            record.error_message = None;
            Ok(())
        })
    }

    pub fn change_uris(
        &self,
        id: &TaskId,
        _file_index: usize,
        del_uris: &[String],
        add_uris: &[String],
        position: Option<usize>,
    ) -> CoreResult<(usize, usize)> {
        validate_http_urls(add_uris)?;
        self.edit_task(id, |entry| {
            if entry.record.kind != TaskKind::Http {
                return Err(CoreError::InvalidState(
                    "only HTTP tasks have mirrors".into(),
                ));
            }
            let pool = entry
                .runtime
                .as_ref()
                .and_then(|rt| {
                    rt.mirrors_slot
                        .lock()
                        .expect("mirrors slot poisoned")
                        .clone()
                })
                .unwrap_or_else(|| Arc::new(MirrorPool::new(entry.record.urls.clone())));
            let counts = pool.modify_uris(del_uris, add_uris, position);
            entry.record.urls = pool.snapshot().into_iter().map(|m| m.url).collect();
            Ok(counts)
        })
    }

    /// Transfer setup options take effect on the next run. Limits are also applied in flight.
    pub fn update_task_options(&self, id: &TaskId, patch: TaskOptionPatch) -> CoreResult<()> {
        self.edit_task(id, |entry| {
            let opts = &mut entry.record.options;
            if let Some(limit) = patch.max_download_limit {
                opts.max_download_limit = Some(limit);
                if let Some(rt) = &entry.runtime {
                    rt.task_limiter.set_limit(limit);
                }
            }
            if let Some(value) = patch.splits {
                opts.splits = Some(value);
            }
            if let Some(value) = patch.heuristic_override {
                opts.heuristic_override = Some(value);
            }
            if let Some(value) = patch.headers {
                opts.headers = value;
            }
            if let Some(value) = patch.referer {
                opts.referer = value;
            }
            if let Some(value) = patch.user_agent {
                opts.user_agent = value;
            }
            if let Some(value) = patch.proxy {
                opts.proxy = value;
            }
            if let Some(value) = patch.no_proxy {
                opts.no_proxy = value;
            }
            if let Some(value) = patch.selected_files {
                opts.selected_files = value;
                for file in &mut entry.record.files {
                    file.selected = opts
                        .selected_files
                        .as_ref()
                        .is_none_or(|indices| indices.is_empty() || indices.contains(&file.index));
                }
            }
            if let Some(value) = patch.checksum
                && opts.checksum != value
            {
                opts.checksum = value;
                entry.record.checksum_verified = None;
            }
            if let Some(value) = patch.max_retries {
                opts.max_retries = Some(value);
            }
            if let Some(value) = patch.retry_wait_secs {
                opts.retry_wait_secs = Some(value);
            }
            Ok(())
        })
    }

    pub fn change_position(
        &self,
        id: &TaskId,
        pos: isize,
        how: QueuePositionHow,
    ) -> CoreResult<usize> {
        let new_pos = {
            let mut state = self.inner.state.write().expect("state poisoned");
            if !state.tasks.contains_key(id) {
                return Err(CoreError::TaskNotFound(id.to_string()));
            }
            let mut ids: Vec<_> = state
                .queued()
                .into_iter()
                .map(|e| e.record.id.clone())
                .collect();
            let old_pos = ids
                .iter()
                .position(|key| key == id)
                .ok_or_else(|| CoreError::InvalidState("task is not queued".into()))?;
            let last = ids.len() - 1;
            let base = match how {
                QueuePositionHow::Set => 0,
                QueuePositionHow::Cur => old_pos,
                QueuePositionHow::End => last,
            };
            let new_pos = base.saturating_add_signed(pos).min(last);
            let moved = ids.remove(old_pos);
            ids.insert(new_pos, moved);
            let now = now_ms();
            let mut changed = Vec::new();
            for (index, key) in ids.iter().enumerate() {
                let record = &state.tasks[key].record;
                let order = (index + 1) as i64;
                if record.queue_order != order {
                    let mut updated = record.clone();
                    updated.queue_order = order;
                    updated.updated_at_ms = now;
                    changed.push(updated);
                }
            }
            self.inner.storage.save_tasks_batch(&changed)?;
            for record in changed {
                let entry = state.tasks.get_mut(&record.id).expect("queued task");
                entry.record = record;
            }
            self.inner.emit_snapshot_locked(&mut state);
            new_pos
        };
        self.inner.schedule_notify.notify_one();
        Ok(new_pos)
    }

    pub fn set_post_complete_action(&self, action: PostCompleteAction) {
        let mut state = self.inner.state.write().expect("state poisoned");
        state.post_complete_action = action;
        self.inner.emit_snapshot_locked(&mut state);
    }

    pub fn get_post_complete_action(&self) -> PostCompleteAction {
        self.inner
            .state
            .read()
            .expect("state poisoned")
            .post_complete_action
    }
}
