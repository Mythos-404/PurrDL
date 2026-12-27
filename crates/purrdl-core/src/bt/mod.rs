//! On-demand BitTorrent / Magnet downloads backed by `librqbit`.
mod manager;
mod preview;

pub use manager::BtManager;
pub use preview::{
    TorrentFileEntry, TorrentPreview, parse_torrent_metadata, preview_torrent_bytes,
};

use crate::checksum::verify_file_checksum;
use crate::config::AppConfig;
use crate::error::{CoreError, CoreResult};
use crate::model::{BtInfo, TaskFileSnapshot, TaskRecord};
use crate::worker::{CancelReason, DownloadOutcome, cancel_to_outcome};
use crate::writer::{ensure_disk_space, sanitize_filename};
use librqbit::api::TorrentIdOrHash;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, Magnet, ManagedTorrent, Session,
    TorrentStatsState,
};
use manager::{to_nonzero_u32, torrent_id};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

pub fn is_magnet_url(url: &str) -> bool {
    url.trim()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("magnet:"))
}

pub fn parse_magnet_metadata(url: &str) -> CoreResult<(String, String)> {
    let magnet = Magnet::parse(url.trim())
        .map_err(|e| CoreError::InvalidUrl(format!("invalid magnet link: {e}")))?;
    let info_hash = magnet
        .as_id20()
        .map(|h| h.as_string())
        .or_else(|| magnet.as_id32().map(|h| h.as_string()))
        .ok_or_else(|| CoreError::InvalidUrl("magnet link missing infohash".into()))?;
    let name = magnet
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(sanitize_filename)
        .unwrap_or_else(|| format!("magnet-{}", &info_hash[..12]));
    Ok((name, info_hash))
}

pub struct BtRunContext {
    pub record: TaskRecord,
    pub config: AppConfig,
    pub manager: Arc<BtManager>,
    pub cancel_rx: watch::Receiver<CancelReason>,
    pub completed_atomic: Arc<AtomicU64>,
    pub verifying_atomic: Arc<AtomicBool>,
    pub speed_bps: Arc<AtomicU64>,
    pub upload_speed_bps: Arc<AtomicU64>,
    pub connections_atomic: Arc<AtomicUsize>,
    pub bt_slot: Arc<Mutex<Option<BtInfo>>>,
    pub metadata_callback: Box<dyn Fn(String, Option<u64>, String) + Send + Sync>,
}

fn merge_trackers(global: &[String], task: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    global
        .iter()
        .chain(task)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && seen.insert(*s))
        .map(String::from)
        .collect()
}

async fn torrent_source(
    ctx: &mut BtRunContext,
    opts: &mut AddTorrentOptions,
) -> CoreResult<AddTorrent<'static>> {
    if let Some(bytes) = ctx.record.torrent_bytes.take() {
        return Ok(AddTorrent::from_bytes(bytes));
    }
    let magnet = Magnet::parse(ctx.record.primary_url())
        .map_err(|e| CoreError::InvalidUrl(e.to_string()))?;
    if opts.only_files.is_none() {
        opts.only_files = magnet.get_select_only();
    }
    // Only v1/hybrid links can use rqbit's Id20-keyed torrent metadata cache.
    if let Some(hash) = magnet.as_id20()
        && let Ok(bytes) =
            tokio::fs::read(ctx.manager.resume_dir.join(format!("{hash:?}.torrent"))).await
        && librqbit::torrent_from_bytes(&bytes).is_ok_and(|t| t.info_hash == hash)
    {
        return Ok(AddTorrent::from_bytes(bytes));
    }
    // The magnet branch in rqbit ignores AddTorrentOptions::trackers.
    let mut url = url::Url::parse(ctx.record.primary_url())
        .map_err(|e| CoreError::InvalidUrl(e.to_string()))?;
    for tracker in opts.trackers.iter().flatten() {
        if !magnet.trackers.contains(tracker) {
            url.query_pairs_mut().append_pair("tr", tracker);
        }
    }
    Ok(AddTorrent::from_url(url.to_string()))
}

pub async fn run_bt_task(mut ctx: BtRunContext) -> CoreResult<DownloadOutcome> {
    if !ctx.config.bt_enabled {
        return Err(CoreError::InvalidState(
            "BitTorrent downloads are disabled in settings".into(),
        ));
    }
    tokio::fs::create_dir_all(&ctx.record.dir).await?;
    let _active_guard = ctx.manager.enter_task();
    let session = ctx
        .manager
        .acquire_session(&ctx.config, &ctx.record.dir)
        .await?;
    let task_limit = ctx
        .record
        .options
        .max_download_limit
        .unwrap_or(ctx.config.max_task_download_limit);
    let trackers = merge_trackers(&ctx.config.bt_trackers, &ctx.record.options.bt_trackers);
    let mut opts = AddTorrentOptions {
        // Initialize/check existing pieces first. Only the scheduler-owned run unpauses,
        // after the selected size and the actual verified progress are available.
        paused: true,
        preferred_id: torrent_id(&ctx.record.id),
        overwrite: true,
        output_folder: Some(ctx.record.dir.to_string_lossy().into_owned()),
        only_files: ctx
            .record
            .options
            .selected_files
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(|indices| indices.iter().map(|i| i.saturating_sub(1)).collect()),
        trackers: (!trackers.is_empty()).then_some(trackers),
        ratelimits: LimitsConfig {
            download_bps: to_nonzero_u32(task_limit),
            upload_bps: to_nonzero_u32(ctx.config.bt_max_upload_limit),
        },
        ..Default::default()
    };
    let source = torrent_source(&mut ctx, &mut opts).await?;
    let selection = opts.only_files.clone();
    let owner = opts.preferred_id;
    let response = tokio::select! {
        biased;
        _ = ctx.cancel_rx.changed() => {
            let reason = *ctx.cancel_rx.borrow();
            if let Some(id) = owner && session.get(TorrentIdOrHash::Id(id)).is_some() {
                let _ = session.delete(TorrentIdOrHash::Id(id), false).await;
            }
            return Ok(cancel_to_outcome(reason, ctx.record.completed_length, Vec::new()));
        }
        result = session.add_torrent(source, Some(opts)) => result.map_err(|e| {
            // rqbit 9.1's peer resolver still requires btih. Do not retry an unsupported
            // protocol if the backend cannot resolve a syntactically valid btmh-only URI.
            let message = format!("failed to start torrent: {e}");
            if ctx.record.info_hash.as_ref().is_some_and(|hash| hash.len() == 64) {
                CoreError::InvalidState(message)
            } else {
                CoreError::Other(message)
            }
        })?,
    };
    let (id, handle) = match response {
        AddTorrentResponse::Added(id, handle) => (id, handle),
        AddTorrentResponse::AlreadyManaged(id, handle)
            if Some(id) == owner && handle.is_paused() =>
        {
            (id, handle)
        }
        AddTorrentResponse::AlreadyManaged(..) => {
            return Err(CoreError::InvalidState(
                "torrent already managed by another task".into(),
            ));
        }
        AddTorrentResponse::ListOnly(_) => {
            return Err(CoreError::InvalidState(
                "unexpected list_only response".into(),
            ));
        }
    };
    let result = monitor_torrent(&mut ctx, &session, &handle, selection).await;
    // delete(false) removes the bitfield as well as the manifest entry. Keep paused
    // torrents paused in the warm session; a cold session loads *only* their cached bits.
    let paused = matches!(
        result,
        Ok(DownloadOutcome::Paused { .. }) | Err(CoreError::Cancelled)
    ) && *ctx.cancel_rx.borrow() != CancelReason::Remove;
    if paused && !matches!(handle.stats().state, TorrentStatsState::Initializing { .. }) {
        if !handle.is_paused() {
            session
                .pause(&handle)
                .await
                .map_err(|e| CoreError::Other(e.to_string()))?;
        }
    } else {
        let _ = session.delete(TorrentIdOrHash::Id(id), false).await;
    }
    result
}

async fn monitor_torrent(
    ctx: &mut BtRunContext,
    session: &Arc<Session>,
    handle: &Arc<ManagedTorrent>,
    selection: Option<Vec<usize>>,
) -> CoreResult<DownloadOutcome> {
    let info_hash = handle.info_hash().as_string();
    let final_name = handle
        .name()
        .map(|s| sanitize_filename(&s))
        .unwrap_or_else(|| ctx.record.filename.clone());
    let selected: Option<HashSet<_>> = selection
        .as_ref()
        .map(|indices| indices.iter().copied().collect());
    let files = handle
        .with_metadata(|meta| {
            meta.file_infos
                .iter()
                .enumerate()
                .map(|(i, file)| TaskFileSnapshot {
                    index: i + 1,
                    path: file.relative_filename.to_string_lossy().replace('\\', "/"),
                    length: file.len,
                    completed_length: 0,
                    selected: selected.as_ref().is_none_or(|set| set.contains(&i)),
                })
                .collect::<Vec<_>>()
        })
        .map_err(|e| CoreError::Other(e.to_string()))?;
    let file_count = files.len();
    let single_path = (file_count == 1).then(|| handle.output_folder().join(&files[0].path));
    *ctx.bt_slot.lock().expect("BT slot poisoned") = Some(BtInfo {
        info_hash: info_hash.clone(),
        file_count,
        files,
        ..Default::default()
    });
    let mut last_total = None;
    let mut initialized = false;
    let mut verified_checksum = None;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = ctx.cancel_rx.changed() => {},
            _ = tick.tick() => {},
        }
        let mut stats = handle.stats();
        let reason = *ctx.cancel_rx.borrow();
        if matches!(stats.state, TorrentStatsState::Error) {
            return Err(CoreError::Other(
                stats
                    .error
                    .unwrap_or_else(|| "BitTorrent download error".into()),
            ));
        }
        let initializing = matches!(stats.state, TorrentStatsState::Initializing { .. });
        if !initializing && !initialized {
            if handle.only_files() != selection {
                let indices = selected
                    .clone()
                    .unwrap_or_else(|| (0..file_count).collect());
                session
                    .update_only_files(handle, &indices)
                    .await
                    .map_err(|e| CoreError::InvalidState(e.to_string()))?;
                stats = handle.stats();
            }
            ensure_disk_space(&ctx.record.dir, stats.total_bytes, stats.progress_bytes)?;
            initialized = true;
        }
        let (down_bps, up_bps, peers_live, peers_connected, seeders) =
            if let Some(live) = &stats.live {
                let ps = &live.snapshot.peer_stats;
                (
                    live.download_speed.as_bytes(),
                    live.upload_speed.as_bytes(),
                    ps.live as usize,
                    (ps.live + ps.connecting) as usize,
                    ps.live_seeders as usize,
                )
            } else {
                (0, 0, 0, 0, 0)
            };
        ctx.completed_atomic
            .store(stats.progress_bytes, Ordering::Relaxed);
        ctx.speed_bps.store(down_bps, Ordering::Relaxed);
        ctx.upload_speed_bps.store(up_bps, Ordering::Relaxed);
        ctx.connections_atomic.store(peers_live, Ordering::Relaxed);
        let seeding = stats.finished && ctx.manager.seed_after_complete();
        {
            let mut slot = ctx.bt_slot.lock().expect("BT slot poisoned");
            let info = slot.as_mut().expect("torrent metadata installed");
            info.peers_connected = peers_connected;
            info.peers_live = peers_live;
            info.seeders = seeders;
            info.upload_speed = up_bps;
            info.uploaded_bytes = stats.uploaded_bytes;
            info.seeding = seeding;
            for (file, progress) in info.files.iter_mut().zip(&stats.file_progress) {
                file.completed_length = (*progress).min(file.length);
            }
        }
        if last_total != Some(stats.total_bytes) {
            last_total = Some(stats.total_bytes);
            (ctx.metadata_callback)(final_name.clone(), last_total, info_hash.clone());
        }
        if reason == CancelReason::Remove {
            return Ok(DownloadOutcome::Cancelled);
        }
        if stats.finished {
            if let Some(path) = &single_path
                && verified_checksum.is_none()
                && let Some(spec) = &ctx.record.options.checksum
            {
                ctx.verifying_atomic.store(true, Ordering::Release);
                let result = verify_file_checksum(path, spec, &ctx.cancel_rx).await;
                ctx.verifying_atomic.store(false, Ordering::Release);
                result?;
                verified_checksum = Some(spec.clone());
            }
            if !seeding || reason == CancelReason::Pause {
                return Ok(DownloadOutcome::Completed {
                    final_filename: final_name,
                    total_length: stats.total_bytes,
                    segments: Vec::new(),
                    verified_checksum,
                });
            }
        }
        if reason != CancelReason::None {
            return Ok(cancel_to_outcome(reason, stats.progress_bytes, Vec::new()));
        }
        if initialized && handle.is_paused() {
            session
                .unpause(handle)
                .await
                .map_err(|e| CoreError::Other(e.to_string()))?;
        }
    }
}

#[cfg(test)]
mod tests;
