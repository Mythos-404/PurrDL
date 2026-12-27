mod heuristic;
mod mirror;
mod pool;
mod probe;
mod segmented;
mod stream;
mod transfer;

pub use heuristic::heuristic_ceiling_for_size;
pub use mirror::MirrorPool;
pub use pool::{SegmentPool, WorkItem};
pub use probe::{ProbeInfo, build_http_client, derive_filename, probe_url};

use crate::checksum::{ChecksumSpec, verify_file_checksum};
use crate::config::{AppConfig, FileConflictPolicy};
use crate::error::{CoreError, CoreResult};
use crate::limiter::BandwidthLimiter;
use crate::model::{HeuristicInfo, HeuristicPhase, Segment, TaskRecord};
use crate::storage::Storage;
use crate::writer::{
    RandomAccessFile, ensure_disk_space, resolve_unique_filename, sanitize_filename,
};
use heuristic::extract_host_key;
use probe::{build_custom_headers, probe_mirrors};
use segmented::{SegmentedPlan, run_segmented_download};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stream::single_stream_download;
use tokio::sync::watch;

pub const MIN_SPLIT_SIZE: u64 = 256 * 1024;
pub const MIN_STEAL_REMAINING: u64 = 512 * 1024;
const WRITE_BUFFER_SIZE: usize = 512 * 1024;
const MAX_SEGMENT_RETRIES: usize = 5;

#[derive(Debug, Clone, Copy)]
pub struct WorkerTuning {
    pub read_stall_timeout: Duration,
    pub tail_hedge_delay: Duration,
    pub low_speed_grace: Duration,
    pub min_speed_bps: u64,
    pub ramp_up_interval: Duration,
    pub ramp_up_min_gain_ratio: f64,
}

impl Default for WorkerTuning {
    fn default() -> Self {
        Self {
            read_stall_timeout: Duration::from_secs(12),
            tail_hedge_delay: Duration::from_millis(1_500),
            low_speed_grace: Duration::from_secs(5),
            min_speed_bps: 16 * 1024,
            ramp_up_interval: Duration::from_millis(350),
            ramp_up_min_gain_ratio: 0.10,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelReason {
    None,
    Pause,
    Remove,
    Shutdown,
}

pub struct DownloadRunContext {
    pub record: TaskRecord,
    pub config: AppConfig,
    pub storage: Storage,
    pub global_limiter: BandwidthLimiter,
    pub task_limiter: BandwidthLimiter,
    pub tuning: WorkerTuning,
    pub cancel_rx: watch::Receiver<CancelReason>,
    pub completed_atomic: Arc<AtomicU64>,
    pub connections_atomic: Arc<AtomicUsize>,
    pub pool_slot: Arc<Mutex<Option<Arc<SegmentPool>>>>,
    pub heuristic_slot: Arc<Mutex<Option<HeuristicInfo>>>,
    pub verifying_atomic: Arc<AtomicBool>,
    pub mirrors_slot: Arc<Mutex<Option<Arc<MirrorPool>>>>,
    pub metadata_callback: Box<dyn Fn(&TaskRecord) + Send + Sync>,
}

pub enum DownloadOutcome {
    Completed {
        final_filename: String,
        total_length: u64,
        verified_checksum: Option<ChecksumSpec>,
        segments: Vec<Segment>,
    },
    Skipped {
        final_filename: String,
        total_length: u64,
    },
    Paused {
        completed_length: u64,
        segments: Vec<Segment>,
    },
    Cancelled,
}

pub async fn run_download_task(mut ctx: DownloadRunContext) -> CoreResult<DownloadOutcome> {
    if ctx.record.urls.is_empty() {
        return Err(CoreError::InvalidUrl("empty URL list".to_string()));
    }

    let mirrors = ctx
        .mirrors_slot
        .lock()
        .expect("mirrors slot poisoned")
        .get_or_insert_with(|| Arc::new(MirrorPool::new(ctx.record.urls.clone())))
        .clone();
    let probe_client = build_http_client(
        &ctx.record.options,
        &ctx.config,
        false,
        ctx.tuning.read_stall_timeout,
    )?;

    let is_resuming = (!ctx.record.segments.is_empty() || ctx.record.completed_length > 0)
        && ctx.record.temp_path().exists();
    let probe = tokio::select! {
        biased;
        _ = ctx.cancel_rx.changed() => return Err(CoreError::Cancelled),
        result = probe_mirrors(&probe_client, &ctx.record.options, &mirrors) => result?,
    };

    let can_resume = if is_resuming {
        let size_matches = match (ctx.record.total_length, probe.total_length) {
            (Some(old), Some(new)) => old == new,
            _ => false,
        };
        let etag_matches = match (&ctx.record.etag, &probe.etag) {
            (Some(old), Some(new)) => old == new,
            _ => true,
        };
        size_matches
            && (etag_matches || ctx.record.allow_etag_mismatch_on_resume)
            && probe.supports_range
            && !ctx.record.segments.is_empty()
    } else {
        false
    };

    let conflict_policy = ctx
        .record
        .options
        .conflict_policy
        .unwrap_or(ctx.config.file_conflict_policy);

    let final_filename = if is_resuming {
        ctx.record.filename.clone()
    } else {
        let desired = sanitize_filename(&probe.filename);
        if ctx.config.auto_categorize
            && ctx
                .record
                .options
                .dir
                .as_deref()
                .is_none_or(|p| p.as_os_str().is_empty())
        {
            ctx.record.dir = ctx.config.resolve_download_dir(None, &desired);
        }
        let desired_path = ctx.record.dir.join(&desired);
        if desired_path.exists() {
            match conflict_policy {
                FileConflictPolicy::Skip => {
                    let existing_len = std::fs::metadata(&desired_path)
                        .map(|m| m.len())
                        .unwrap_or_else(|_| probe.total_length.unwrap_or(0));
                    ctx.record.total_length = Some(existing_len);
                    ctx.record.filename = desired.clone();
                    (ctx.metadata_callback)(&ctx.record);
                    return Ok(DownloadOutcome::Skipped {
                        final_filename: desired,
                        total_length: existing_len,
                    });
                }
                FileConflictPolicy::Overwrite => desired,
                FileConflictPolicy::Rename => {
                    let (unique, _) = resolve_unique_filename(&ctx.record.dir, &desired);
                    unique
                }
            }
        } else if conflict_policy == FileConflictPolicy::Rename
            && ctx.record.dir.join(format!("{desired}.purrdl")).exists()
        {
            let (unique, _) = resolve_unique_filename(&ctx.record.dir, &desired);
            unique
        } else {
            desired
        }
    };

    ctx.record.filename = final_filename.clone();
    ctx.record.total_length = probe.total_length;
    ctx.record.supports_range = probe.supports_range;
    ctx.record.etag = probe.etag.clone();
    ctx.record.last_modified = probe.last_modified.clone();
    if !can_resume {
        ctx.record.segments.clear();
        ctx.record.completed_length = 0;
        ctx.completed_atomic.store(0, Ordering::Relaxed);
    }
    ctx.record.allow_etag_mismatch_on_resume = false;
    (ctx.metadata_callback)(&ctx.record);
    if let Some(total) = probe.total_length {
        ensure_disk_space(&ctx.record.dir, total, ctx.record.completed_length)?;
    }

    if *ctx.cancel_rx.borrow() != CancelReason::None {
        return Ok(cancel_to_outcome(
            *ctx.cancel_rx.borrow(),
            ctx.record.completed_length,
            ctx.record.segments.clone(),
        ));
    }

    let temp_path = ctx.record.temp_path();
    let target_path = ctx.record.target_path();
    let total_length = probe.total_length;

    if total_length == Some(0) {
        let file = RandomAccessFile::open_or_create(&temp_path, Some(0))?;
        file.sync_data().await?;
        drop(file);
        verify_and_finalize(&ctx, &temp_path, &target_path).await?;
        return Ok(DownloadOutcome::Completed {
            final_filename,
            verified_checksum: ctx.record.options.checksum.clone(),
            total_length: 0,
            segments: Vec::new(),
        });
    }

    let custom_headers = build_custom_headers(&ctx.record.options);
    let heuristic_enabled = ctx
        .record
        .options
        .heuristic_override
        .unwrap_or(ctx.config.lazy_ramp_up);

    let host_key =
        extract_host_key(&probe.final_url).or_else(|| extract_host_key(ctx.record.primary_url()));
    let prior_profile = if heuristic_enabled {
        host_key
            .as_deref()
            .and_then(|h| ctx.storage.load_host_profile(h).ok().flatten())
    } else {
        None
    };

    let desired_ceiling = if heuristic_enabled {
        if let Some(explicit_cap) = ctx.record.options.splits {
            explicit_cap.clamp(1, 32)
        } else if let Some(total) = total_length {
            heuristic_ceiling_for_size(total, ctx.config.heuristic_max_splits)
        } else {
            1
        }
    } else {
        ctx.record
            .options
            .splits
            .unwrap_or(ctx.config.default_splits)
            .clamp(1, 32)
    };

    let mut host_learned = false;
    let mut learned_rate_cap: Option<usize> = None;
    let mut effective_ceiling = desired_ceiling;
    if let Some(ref prof) = prior_profile {
        if let Some(cap) = prof.rate_limit_cap {
            effective_ceiling = effective_ceiling.min(cap.max(1));
            learned_rate_cap = Some(cap.max(1));
            host_learned = true;
        } else if prof.samples > 0 {
            host_learned = true;
        }
    }

    // Keep a durable range cursor even with one worker, so URL refresh can resume it.
    if let Some(total) = total_length
        && probe.supports_range
    {
        return run_segmented_download(
            &ctx,
            &probe,
            &probe_client,
            &mirrors,
            &custom_headers,
            &temp_path,
            &target_path,
            SegmentedPlan {
                total,
                can_resume,
                final_filename,
                heuristic_enabled,
                effective_ceiling,
                host_learned,
                learned_rate_cap,
                host_key,
                prior_profile,
            },
        )
        .await;
    }

    if let Ok(mut slot) = ctx.heuristic_slot.lock() {
        *slot = Some(HeuristicInfo {
            enabled: heuristic_enabled,
            phase: if heuristic_enabled {
                HeuristicPhase::SingleStream
            } else {
                HeuristicPhase::Fixed
            },
            current_workers: 1,
            max_workers: 1,
            host_learned,
        });
    }

    // Only a non-range or unknown-length response needs the streaming fallback.
    let file = RandomAccessFile::open_or_create(&temp_path, Some(total_length.unwrap_or(0)))?;
    let (mirror_id, url) = mirrors.acquire(None);
    let res = single_stream_download(
        probe_client,
        url,
        custom_headers,
        file.clone(),
        ctx.global_limiter.clone(),
        ctx.task_limiter.clone(),
        ctx.tuning,
        ctx.cancel_rx.clone(),
        Arc::clone(&ctx.completed_atomic),
        Arc::clone(&ctx.connections_atomic),
        &mirrors,
        mirror_id,
    )
    .await;
    mirrors.release(mirror_id);

    let reason = *ctx.cancel_rx.borrow();
    if reason != CancelReason::None {
        let _ = file.sync_data().await;
        drop(file);
        let done = ctx.completed_atomic.load(Ordering::Relaxed);
        return Ok(cancel_to_outcome(reason, done, Vec::new()));
    }

    let downloaded = res?;
    file.sync_data().await?;
    drop(file);
    verify_and_finalize(&ctx, &temp_path, &target_path).await?;

    Ok(DownloadOutcome::Completed {
        final_filename,
        verified_checksum: ctx.record.options.checksum.clone(),
        total_length: total_length.unwrap_or(downloaded),
        segments: Vec::new(),
    })
}

async fn acquire_bandwidth(
    global: &BandwidthLimiter,
    task: &BandwidthLimiter,
    bytes: usize,
    cancel: &mut watch::Receiver<CancelReason>,
) -> bool {
    if global.limit() == 0 && task.limit() == 0 {
        return true;
    }
    tokio::select! {
        biased;
        _ = cancel.changed() => false,
        _ = async { global.acquire(bytes).await; task.acquire(bytes).await; } => true,
    }
}

pub(super) fn record_worker_join_result(
    res: Result<CoreResult<()>, tokio::task::JoinError>,
    first_error: &mut Option<CoreError>,
) {
    match res {
        Ok(Ok(())) | Ok(Err(CoreError::Cancelled)) => {}
        Ok(Err(err)) => {
            if first_error.is_none() {
                *first_error = Some(err);
            }
        }
        Err(join_err) => {
            if first_error.is_none() {
                *first_error = Some(CoreError::Other(format!("worker panicked: {join_err}")));
            }
        }
    }
}

pub(super) fn cancel_to_outcome(
    reason: CancelReason,
    completed_length: u64,
    segments: Vec<Segment>,
) -> DownloadOutcome {
    match reason {
        CancelReason::Pause | CancelReason::Shutdown => DownloadOutcome::Paused {
            completed_length,
            segments,
        },
        CancelReason::Remove | CancelReason::None => DownloadOutcome::Cancelled,
    }
}

async fn verify_and_finalize(
    ctx: &DownloadRunContext,
    temp_path: &Path,
    target_path: &Path,
) -> CoreResult<()> {
    if let Some(spec) = &ctx.record.options.checksum {
        ctx.verifying_atomic.store(true, Ordering::Release);
        let result = verify_file_checksum(temp_path, spec, &ctx.cancel_rx).await;
        ctx.verifying_atomic.store(false, Ordering::Release);
        if matches!(result, Err(CoreError::ChecksumMismatch { .. })) {
            let _ = tokio::fs::remove_file(temp_path).await;
        }
        result?;
    }
    if *ctx.cancel_rx.borrow() != CancelReason::None {
        return Err(CoreError::Cancelled);
    }
    finalize_file(temp_path, target_path)
}

fn finalize_file(temp_path: &Path, target_path: &Path) -> CoreResult<()> {
    if target_path.exists() {
        let _ = std::fs::remove_file(target_path);
    }
    std::fs::rename(temp_path, target_path)?;
    Ok(())
}
