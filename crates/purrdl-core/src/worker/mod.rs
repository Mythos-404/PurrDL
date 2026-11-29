mod heuristic;
mod mirror;
mod pool;
mod probe;
mod transfer;

pub use heuristic::heuristic_ceiling_for_size;
pub use mirror::MirrorPool;
pub use pool::{SegmentPool, WorkItem};
pub use probe::{ProbeInfo, build_http_client, derive_filename, probe_url};

use crate::config::AppConfig;
use crate::error::{CoreError, CoreResult};
use crate::limiter::BandwidthLimiter;
use crate::model::{HeuristicInfo, HeuristicPhase, Segment, TaskRecord};
use crate::storage::Storage;
use crate::writer::{RandomAccessFile, resolve_unique_filename, sanitize_filename};
use heuristic::{extract_host_key, persist_host_learning};
use probe::{build_custom_headers, probe_mirrors};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use transfer::{segmented_worker_loop, single_stream_download};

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
    pub metadata_callback: Box<dyn Fn(ProbeInfo, String) + Send + Sync>,
}

pub enum DownloadOutcome {
    Completed {
        final_filename: String,
        total_length: u64,
        segments: Vec<Segment>,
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

    let mirrors = Arc::new(MirrorPool::new(ctx.record.urls.clone()));
    let probe_client = build_http_client(
        &ctx.record.options,
        &ctx.config,
        false,
        ctx.tuning.read_stall_timeout,
    )?;

    let is_resuming = !ctx.record.segments.is_empty() && ctx.record.temp_path().exists();
    let probe = probe_mirrors(
        &probe_client,
        &ctx.record.urls,
        &ctx.record.options,
        &mirrors,
    )
    .await?;

    let can_resume = if is_resuming {
        let size_matches = match (ctx.record.total_length, probe.total_length) {
            (Some(old), Some(new)) => old == new,
            _ => false,
        };
        let etag_matches = match (&ctx.record.etag, &probe.etag) {
            (Some(old), Some(new)) => old == new,
            _ => true,
        };
        size_matches && etag_matches && probe.supports_range
    } else {
        false
    };

    let final_filename = if is_resuming {
        ctx.record.filename.clone()
    } else if ctx.record.options.out.is_some() {
        sanitize_filename(&probe.filename)
    } else {
        let (unique, _) = resolve_unique_filename(&ctx.record.dir, &probe.filename);
        unique
    };

    ctx.record.filename = final_filename.clone();
    ctx.record.total_length = probe.total_length;
    ctx.record.supports_range = probe.supports_range;
    ctx.record.etag = probe.etag.clone();
    ctx.record.last_modified = probe.last_modified.clone();
    (ctx.metadata_callback)(probe.clone(), final_filename.clone());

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
        finalize_file(&temp_path, &target_path)?;
        return Ok(DownloadOutcome::Completed {
            final_filename,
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

    let set_heuristic = |info: HeuristicInfo| {
        if let Ok(mut slot) = ctx.heuristic_slot.lock() {
            *slot = Some(info);
        }
    };

    if let Some(total) = total_length
        && probe.supports_range
        && total >= MIN_SPLIT_SIZE
        && effective_ceiling > 1
    {
        let max_workers = effective_ceiling.min((total / MIN_SPLIT_SIZE).max(1) as usize);

        let initial_workers = if !heuristic_enabled {
            max_workers
        } else if let Some(ref prof) = prior_profile
            && total >= 2 * 1024 * 1024
            && prof.optimal_splits >= 2
        {
            prof.optimal_splits.min(max_workers).clamp(1, 4)
        } else {
            1
        };

        let pool = if can_resume {
            Arc::new(SegmentPool::from_existing(ctx.record.segments.clone()))
        } else if heuristic_enabled {
            Arc::new(SegmentPool::new_fresh(total, initial_workers))
        } else {
            Arc::new(SegmentPool::new_fresh(total, max_workers))
        };
        ctx.completed_atomic
            .store(pool.completed_bytes(), Ordering::Relaxed);
        *ctx.pool_slot.lock().expect("pool slot poisoned") = Some(Arc::clone(&pool));

        let initial_phase = if !heuristic_enabled {
            HeuristicPhase::Fixed
        } else if learned_rate_cap.is_some() && initial_workers >= max_workers {
            HeuristicPhase::RateLimited
        } else if host_learned {
            HeuristicPhase::HostLearned
        } else {
            HeuristicPhase::Probing
        };

        set_heuristic(HeuristicInfo {
            enabled: heuristic_enabled,
            phase: initial_phase,
            current_workers: initial_workers,
            max_workers,
            host_learned,
        });

        let file = RandomAccessFile::open_or_create(&temp_path, Some(total))?;
        let if_range = if mirrors.mirror_count() == 1 {
            probe.etag.clone().or(probe.last_modified.clone())
        } else {
            // Different mirrors may emit distinct ETags for the exact same file.
            None
        };

        let rate_limit_hit = Arc::new(AtomicBool::new(false));
        let mut join_set: tokio::task::JoinSet<CoreResult<()>> = tokio::task::JoinSet::new();

        // One shared HTTP/1.1 client per task: HTTP/1.1 opens separate TCP sockets per in-flight
        // request while avoiding redundant rustls root stores across workers.
        let shared_http1_client = build_http_client(
            &ctx.record.options,
            &ctx.config,
            true,
            ctx.tuning.read_stall_timeout,
        )?;
        let shared_fallback_client = probe_client.clone();

        let spawn_worker = |join_set: &mut tokio::task::JoinSet<CoreResult<()>>| -> CoreResult<()> {
            let worker_http1 = shared_http1_client.clone();
            let worker_fallback = shared_fallback_client.clone();
            let headers = custom_headers.clone();
            let if_range = if_range.clone();
            let mirrors = Arc::clone(&mirrors);
            let pool = Arc::clone(&pool);
            let file = file.clone();
            let global_limiter = ctx.global_limiter.clone();
            let task_limiter = ctx.task_limiter.clone();
            let tuning = ctx.tuning;
            let cancel_rx = ctx.cancel_rx.clone();
            let completed_atomic = Arc::clone(&ctx.completed_atomic);
            let connections_atomic = Arc::clone(&ctx.connections_atomic);
            let rate_limit_hit = Arc::clone(&rate_limit_hit);

            join_set.spawn(async move {
                segmented_worker_loop(
                    worker_http1,
                    worker_fallback,
                    mirrors,
                    headers,
                    if_range,
                    pool,
                    file,
                    global_limiter,
                    task_limiter,
                    tuning,
                    cancel_rx,
                    completed_atomic,
                    connections_atomic,
                    rate_limit_hit,
                )
                .await
            });
            Ok(())
        };

        for _ in 0..initial_workers {
            spawn_worker(&mut join_set)?;
        }

        let mut spawned_workers = initial_workers;
        let mut current_phase = initial_phase;
        let mut ramp_braked = !heuristic_enabled;
        let mut prev_bytes = ctx.completed_atomic.load(Ordering::Relaxed);
        let mut last_ramp_check = Instant::now();
        let mut prev_step_bps: f64 = 0.0;
        let mut stagnant_steps: u8 = 0;
        let task_started = Instant::now();

        let effective_speed_cap = match (ctx.global_limiter.limit(), ctx.task_limiter.limit()) {
            (0, 0) => 0,
            (g, 0) => g,
            (0, t) => t,
            (g, t) => g.min(t),
        };

        let mut first_error: Option<CoreError> = None;

        while !join_set.is_empty() {
            let can_spawn_more = spawned_workers < max_workers && pool.has_pending_work();
            let check_tick = if can_spawn_more && (!ramp_braked || spawned_workers == 1) {
                Some(ctx.tuning.ramp_up_interval.max(Duration::from_millis(50)))
            } else {
                None
            };

            if let Some(tick) = check_tick {
                tokio::select! {
                    biased;
                    joined = join_set.join_next() => {
                        if let Some(res) = joined {
                            record_worker_join_result(res, &mut first_error);
                        }
                    }
                    _ = tokio::time::sleep(tick) => {
                        if *ctx.cancel_rx.borrow() != CancelReason::None || !pool.has_pending_work() {
                            continue;
                        }

                        // Even if ramp-up braked at 1 worker, allow 1 rescue worker if the sole
                        // worker is completely stalled on a tail segment.
                        if ramp_braked {
                            if spawned_workers == 1
                                && pool.has_stalled_tail(ctx.tuning.tail_hedge_delay)
                                && spawn_worker(&mut join_set).is_ok()
                            {
                                spawned_workers += 1;
                                set_heuristic(HeuristicInfo {
                                    enabled: heuristic_enabled,
                                    phase: current_phase,
                                    current_workers: spawned_workers,
                                    max_workers,
                                    host_learned,
                                });
                            }
                            continue;
                        }

                        // Brake immediately if the server returned 429 Too Many Requests / 503.
                        if rate_limit_hit.load(Ordering::Relaxed) {
                            tracing::debug!(
                                spawned_workers,
                                "heuristic ramp-up braked due to server 429/503 rate limit"
                            );
                            ramp_braked = true;
                            current_phase = HeuristicPhase::RateLimited;
                            set_heuristic(HeuristicInfo {
                                enabled: heuristic_enabled,
                                phase: current_phase,
                                current_workers: spawned_workers,
                                max_workers,
                                host_learned,
                            });
                            continue;
                        }

                        let now = Instant::now();
                        let elapsed = now.saturating_duration_since(last_ramp_check).as_secs_f64().max(0.01);
                        let cur_bytes = ctx.completed_atomic.load(Ordering::Relaxed);
                        let step_bps = cur_bytes.saturating_sub(prev_bytes) as f64 / elapsed;
                        prev_bytes = cur_bytes;
                        last_ramp_check = now;

                        // Brake if we already hit the user's configured speed cap.
                        if effective_speed_cap > 0 && step_bps >= effective_speed_cap as f64 * 0.90 {
                            tracing::debug!(
                                spawned_workers,
                                step_bps = step_bps as u64,
                                effective_speed_cap,
                                "heuristic ramp-up braked at configured speed limit"
                            );
                            ramp_braked = true;
                            current_phase = HeuristicPhase::SpeedCapped;
                            set_heuristic(HeuristicInfo {
                                enabled: heuristic_enabled,
                                phase: current_phase,
                                current_workers: spawned_workers,
                                max_workers,
                                host_learned,
                            });
                            continue;
                        }

                        // Saturation check: once we have >= 2 workers and a baseline throughput,
                        // brake if adding workers stopped improving throughput for 2 consecutive checks.
                        if spawned_workers >= 2 && prev_step_bps > 0.0 {
                            let target_bps = prev_step_bps * (1.0 + ctx.tuning.ramp_up_min_gain_ratio);
                            if step_bps < target_bps {
                                stagnant_steps += 1;
                                if stagnant_steps >= 2 {
                                    tracing::debug!(
                                        spawned_workers,
                                        prev_step_bps = prev_step_bps as u64,
                                        step_bps = step_bps as u64,
                                        "heuristic ramp-up braked due to bandwidth saturation"
                                    );
                                    ramp_braked = true;
                                    current_phase = HeuristicPhase::Saturated;
                                    set_heuristic(HeuristicInfo {
                                        enabled: heuristic_enabled,
                                        phase: current_phase,
                                        current_workers: spawned_workers,
                                        max_workers,
                                        host_learned,
                                    });
                                    continue;
                                }
                            } else {
                                stagnant_steps = 0;
                            }
                        }

                        if step_bps > prev_step_bps {
                            prev_step_bps = step_bps;
                        }

                        // Only spawn as many workers as can actually claim unassigned or stealable work.
                        let available_slots = pool.stealable_slots();
                        if available_slots == 0 {
                            if spawned_workers == 1
                                && pool.has_stalled_tail(ctx.tuning.tail_hedge_delay)
                                && spawn_worker(&mut join_set).is_ok()
                            {
                                spawned_workers += 1;
                                set_heuristic(HeuristicInfo {
                                    enabled: heuristic_enabled,
                                    phase: current_phase,
                                    current_workers: spawned_workers,
                                    max_workers,
                                    host_learned,
                                });
                            }
                            continue;
                        }

                        let step_add = (spawned_workers / 2).clamp(1, 4);
                        let to_add = step_add
                            .min(available_slots)
                            .min(max_workers - spawned_workers);

                        for _ in 0..to_add {
                            if spawn_worker(&mut join_set).is_ok() {
                                spawned_workers += 1;
                            }
                        }
                        if to_add > 0 {
                            current_phase = if spawned_workers >= max_workers {
                                HeuristicPhase::Saturated
                            } else {
                                HeuristicPhase::Probing
                            };
                            set_heuristic(HeuristicInfo {
                                enabled: heuristic_enabled,
                                phase: current_phase,
                                current_workers: spawned_workers,
                                max_workers,
                                host_learned,
                            });
                            tracing::debug!(
                                added = to_add,
                                total_workers = spawned_workers,
                                step_bps = step_bps as u64,
                                "heuristic ramp-up scaled worker concurrency"
                            );
                        }
                    }
                }
            } else if let Some(res) = join_set.join_next().await {
                record_worker_join_result(res, &mut first_error);
            }
        }

        let reason = *ctx.cancel_rx.borrow();
        let durable_segments = pool.snapshot_durable();
        let durable_completed: u64 = durable_segments.iter().map(|s| s.completed()).sum();
        ctx.completed_atomic
            .store(durable_completed, Ordering::Relaxed);

        if reason != CancelReason::None {
            let _ = file.sync_data().await;
            drop(file);
            return Ok(cancel_to_outcome(
                reason,
                durable_completed,
                durable_segments,
            ));
        }

        if pool.is_all_done() {
            file.sync_data().await?;
            drop(file);
            finalize_file(&temp_path, &target_path)?;

            // Persist learned per-host heuristic profile for future downloads from this host.
            if heuristic_enabled && let Some(ref host) = host_key {
                let avg_bps =
                    (total as f64 / task_started.elapsed().as_secs_f64().max(0.01)) as u64;
                let observed_peak = avg_bps.max(prev_step_bps as u64);
                let hit_429 = rate_limit_hit.load(Ordering::Relaxed);
                if hit_429 || total >= 1024 * 1024 {
                    persist_host_learning(
                        &ctx.storage,
                        host,
                        prior_profile.as_ref(),
                        spawned_workers,
                        observed_peak,
                        hit_429,
                    );
                }
            }

            return Ok(DownloadOutcome::Completed {
                final_filename,
                total_length: total,
                segments: durable_segments,
            });
        }

        if let Some(err) = first_error {
            let _ = file.sync_data().await;
            return Err(err);
        }

        Err(CoreError::Other(
            "download stopped with incomplete segments".to_string(),
        ))
    } else {
        set_heuristic(HeuristicInfo {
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

        // Single-stream download (either server lacks Range support, small file, or splits == 1).
        let file = RandomAccessFile::open_or_create(&temp_path, total_length)?;
        let res = single_stream_download(
            probe_client,
            probe.final_url,
            custom_headers,
            file.clone(),
            ctx.global_limiter,
            ctx.task_limiter,
            ctx.tuning,
            ctx.cancel_rx.clone(),
            Arc::clone(&ctx.completed_atomic),
            Arc::clone(&ctx.connections_atomic),
        )
        .await;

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
        finalize_file(&temp_path, &target_path)?;

        Ok(DownloadOutcome::Completed {
            final_filename,
            total_length: total_length.unwrap_or(downloaded),
            segments: Vec::new(),
        })
    }
}

fn record_worker_join_result(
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

fn cancel_to_outcome(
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

fn finalize_file(temp_path: &Path, target_path: &Path) -> CoreResult<()> {
    if target_path.exists() {
        let _ = std::fs::remove_file(target_path);
    }
    std::fs::rename(temp_path, target_path)?;
    Ok(())
}
