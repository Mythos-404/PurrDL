//! On-demand BitTorrent / Magnet download engine backed by `librqbit`.
//!
//! `BtManager` initializes `librqbit::Session` lazily only when a BitTorrent task
//! starts and automatically tears it down after an idle grace period so background
//! daemon memory stays near ~3.5 MB when no BT tasks are active.

use crate::config::{AppConfig, DEFAULT_USER_AGENT};
use crate::engine::compact_process_heap;
use crate::error::{CoreError, CoreResult};
use crate::model::{BtInfo, TaskRecord};
use crate::worker::{CancelReason, DownloadOutcome};
use crate::writer::sanitize_filename;
use librqbit::api::TorrentIdOrHash;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, ListenerOptions, Magnet,
    Session, SessionOptions, TorrentStatsState,
};
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

const IDLE_TEARDOWN_SECS: u64 = 15;

pub fn is_magnet_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("magnet:")
}

pub fn parse_magnet_metadata(url: &str) -> CoreResult<(String, String)> {
    let magnet = Magnet::parse(url.trim())
        .map_err(|e| CoreError::InvalidUrl(format!("invalid magnet link: {e}")))?;
    let info_hash = magnet
        .as_id20()
        .map(|h| h.as_string())
        .ok_or_else(|| CoreError::InvalidUrl("magnet link missing BTv1 infohash".into()))?;
    let name = magnet
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(sanitize_filename)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("magnet-{}", &info_hash[..12.min(info_hash.len())]));
    Ok((name, info_hash))
}

pub fn parse_torrent_metadata(bytes: &[u8]) -> CoreResult<(String, Option<u64>, String)> {
    let parsed = librqbit::torrent_from_bytes(bytes)
        .map_err(|e| CoreError::InvalidUrl(format!("invalid .torrent file: {e}")))?;
    let info_hash = parsed.info_hash.as_string();
    let name = parsed
        .info
        .data
        .name
        .as_ref()
        .and_then(|b| std::str::from_utf8(b.as_ref()).ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(sanitize_filename)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("torrent-{}", &info_hash[..12.min(info_hash.len())]));

    let total_length = parsed.info.data.length.or_else(|| {
        parsed.info.data.files.as_ref().map(|files| {
            files
                .iter()
                .fold(0u64, |acc, f| acc.saturating_add(f.length))
        })
    });

    Ok((name, total_length, info_hash))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SessionNetKey {
    enable_dht: bool,
    listen_port: u16,
}

pub struct BtManager {
    session: tokio::sync::Mutex<Option<(Arc<Session>, SessionNetKey)>>,
    session_alive: AtomicBool,
    active_tasks: AtomicUsize,
    idle_gen: AtomicU64,
    seed_after_complete: AtomicBool,
    download_limit: AtomicU64,
    upload_limit: AtomicU64,
}

impl Default for BtManager {
    fn default() -> Self {
        Self::new(false, 0, 0)
    }
}

impl BtManager {
    pub fn new(seed_after_complete: bool, download_limit: u64, upload_limit: u64) -> Self {
        Self {
            session: tokio::sync::Mutex::new(None),
            session_alive: AtomicBool::new(false),
            active_tasks: AtomicUsize::new(0),
            idle_gen: AtomicU64::new(0),
            seed_after_complete: AtomicBool::new(seed_after_complete),
            download_limit: AtomicU64::new(download_limit),
            upload_limit: AtomicU64::new(upload_limit),
        }
    }

    pub fn is_session_running(&self) -> bool {
        self.session_alive.load(Ordering::Relaxed)
    }

    pub fn sync_config(&self, config: &AppConfig) {
        self.seed_after_complete
            .store(config.bt_seed_after_complete, Ordering::Relaxed);
        self.download_limit
            .store(config.max_overall_download_limit, Ordering::Relaxed);
        self.upload_limit
            .store(config.bt_max_upload_limit, Ordering::Relaxed);

        if let Ok(guard) = self.session.try_lock()
            && let Some((ref session, _)) = *guard
        {
            session
                .ratelimits
                .set_download_bps(to_nonzero_u32(config.max_overall_download_limit));
            session
                .ratelimits
                .set_upload_bps(to_nonzero_u32(config.bt_max_upload_limit));
        }
    }

    pub fn seed_after_complete(&self) -> bool {
        self.seed_after_complete.load(Ordering::Relaxed)
    }

    async fn acquire_session(
        &self,
        config: &AppConfig,
        default_dir: &Path,
    ) -> CoreResult<Arc<Session>> {
        let mut guard = self.session.lock().await;
        let desired_key = SessionNetKey {
            enable_dht: config.bt_enable_dht,
            listen_port: config.bt_listen_port,
        };

        if let Some((ref existing, key)) = *guard {
            if key == desired_key || self.active_tasks.load(Ordering::Acquire) > 1 {
                existing
                    .ratelimits
                    .set_download_bps(to_nonzero_u32(self.download_limit.load(Ordering::Relaxed)));
                existing
                    .ratelimits
                    .set_upload_bps(to_nonzero_u32(self.upload_limit.load(Ordering::Relaxed)));
                return Ok(Arc::clone(existing));
            }
            // Network settings changed while no other task is using the session: rebuild cleanly.
            let old = guard.take();
            self.session_alive.store(false, Ordering::Release);
            if let Some((old_session, _)) = old {
                old_session.stop().await;
            }
        }

        let dht = if config.bt_enable_dht {
            Some(DhtSessionConfig {
                bootstrap_addrs: None,
                port: None,
                persistence: None,
            })
        } else {
            None
        };

        let opts = SessionOptions {
            dht,
            fastresume: false,
            persistence: None,
            listen: Some(ListenerOptions {
                listen_addr: SocketAddr::from(([0, 0, 0, 0], config.bt_listen_port)),
                ..Default::default()
            }),
            ratelimits: LimitsConfig {
                download_bps: to_nonzero_u32(self.download_limit.load(Ordering::Relaxed)),
                upload_bps: to_nonzero_u32(self.upload_limit.load(Ordering::Relaxed)),
            },
            client_name_and_version: Some(DEFAULT_USER_AGENT.to_string()),
            ..Default::default()
        };

        let session = Session::new_with_opts(default_dir.to_path_buf(), opts)
            .await
            .map_err(|e| CoreError::Other(format!("failed to initialize BT session: {e}")))?;
        self.session_alive.store(true, Ordering::Release);
        *guard = Some((Arc::clone(&session), desired_key));
        Ok(session)
    }

    pub async fn shutdown(&self) {
        let existing = {
            let mut guard = self.session.lock().await;
            self.session_alive.store(false, Ordering::Release);
            guard.take()
        };
        if let Some((session, _)) = existing {
            session.stop().await;
            compact_process_heap();
        }
    }

    fn enter_task(self: &Arc<Self>) -> ActiveBtGuard {
        self.active_tasks.fetch_add(1, Ordering::AcqRel);
        self.idle_gen.fetch_add(1, Ordering::AcqRel);
        ActiveBtGuard {
            manager: Arc::clone(self),
        }
    }

    fn schedule_idle_teardown(self: Arc<Self>) {
        let generation = self.idle_gen.fetch_add(1, Ordering::AcqRel) + 1;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(IDLE_TEARDOWN_SECS)).await;
            if self.active_tasks.load(Ordering::Acquire) == 0
                && self.idle_gen.load(Ordering::Acquire) == generation
            {
                let old = {
                    let mut guard = self.session.lock().await;
                    if self.active_tasks.load(Ordering::Acquire) == 0
                        && self.idle_gen.load(Ordering::Acquire) == generation
                    {
                        self.session_alive.store(false, Ordering::Release);
                        guard.take()
                    } else {
                        None
                    }
                };
                if let Some((session, _)) = old {
                    tracing::info!("BT session idle for {}s; tearing down", IDLE_TEARDOWN_SECS);
                    session.stop().await;
                    drop(session);
                    compact_process_heap();
                }
            }
        });
    }
}

struct ActiveBtGuard {
    manager: Arc<BtManager>,
}

impl Drop for ActiveBtGuard {
    fn drop(&mut self) {
        let prev = self.manager.active_tasks.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            Arc::clone(&self.manager).schedule_idle_teardown();
        }
    }
}

pub struct BtRunContext {
    pub record: TaskRecord,
    pub config: AppConfig,
    pub manager: Arc<BtManager>,
    pub cancel_rx: watch::Receiver<CancelReason>,
    pub completed_atomic: Arc<AtomicU64>,
    pub speed_bps: Arc<AtomicU64>,
    pub upload_speed_bps: Arc<AtomicU64>,
    pub connections_atomic: Arc<AtomicUsize>,
    pub bt_slot: Arc<Mutex<Option<BtInfo>>>,
    pub metadata_callback: Box<dyn Fn(String, Option<u64>, String) + Send + Sync>,
}

pub async fn run_bt_task(mut ctx: BtRunContext) -> CoreResult<DownloadOutcome> {
    if !ctx.config.bt_enabled {
        return Err(CoreError::Other(
            "BitTorrent downloads are disabled in settings".into(),
        ));
    }

    tokio::fs::create_dir_all(&ctx.record.dir).await?;
    let _active_guard = ctx.manager.enter_task();

    let session = ctx
        .manager
        .acquire_session(&ctx.config, &ctx.record.dir)
        .await?;

    let add_torrent = if let Some(ref bytes) = ctx.record.torrent_bytes {
        AddTorrent::from_bytes(bytes.clone())
    } else if let Some(url) = ctx.record.urls.first() {
        AddTorrent::from_url(url.as_str())
    } else {
        return Err(CoreError::InvalidUrl(
            "BT task missing magnet URL and torrent data".into(),
        ));
    };

    let task_down_limit = ctx
        .record
        .options
        .max_download_limit
        .unwrap_or(ctx.config.max_task_download_limit);

    let add_opts = AddTorrentOptions {
        overwrite: true,
        output_folder: Some(ctx.record.dir.to_string_lossy().into_owned()),
        ratelimits: LimitsConfig {
            download_bps: to_nonzero_u32(task_down_limit),
            upload_bps: to_nonzero_u32(ctx.config.bt_max_upload_limit),
        },
        ..Default::default()
    };

    // Allow cancelling even while magnet metadata is resolving.
    let add_res = tokio::select! {
        res = session.add_torrent(add_torrent, Some(add_opts)) => {
            res.map_err(|e| CoreError::Other(format!("failed to start torrent: {e}")))?
        }
        _ = ctx.cancel_rx.changed() => {
            return match *ctx.cancel_rx.borrow() {
                CancelReason::Pause | CancelReason::Shutdown => Ok(DownloadOutcome::Paused {
                    completed_length: ctx.record.completed_length,
                    segments: Vec::new(),
                }),
                CancelReason::Remove => Ok(DownloadOutcome::Cancelled),
                CancelReason::None => Ok(DownloadOutcome::Cancelled),
            };
        }
    };

    let (torrent_id, handle) = match add_res {
        AddTorrentResponse::Added(id, handle) | AddTorrentResponse::AlreadyManaged(id, handle) => {
            (id, handle)
        }
        AddTorrentResponse::ListOnly(_) => {
            return Err(CoreError::Other("unexpected list_only response".into()));
        }
    };

    let info_hash = handle.info_hash().as_string();
    let mut final_name = handle
        .name()
        .map(|s| sanitize_filename(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ctx.record.filename.clone());
    let mut last_reported_total = ctx.record.total_length;

    {
        let stats = handle.stats();
        let total_opt = if stats.total_bytes > 0 {
            Some(stats.total_bytes)
        } else {
            ctx.record.total_length
        };
        if final_name != ctx.record.filename
            || total_opt != last_reported_total
            || ctx.record.info_hash.as_deref() != Some(info_hash.as_str())
        {
            last_reported_total = total_opt;
            (ctx.metadata_callback)(final_name.clone(), total_opt, info_hash.clone());
        }
    }

    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = tick.tick() => {
                let stats = handle.stats();

                if let Some(name) = handle.name().map(|s| sanitize_filename(&s)).filter(|s| !s.is_empty())
                    && name != final_name
                {
                    final_name = name;
                    let total_opt = if stats.total_bytes > 0 { Some(stats.total_bytes) } else { last_reported_total };
                    last_reported_total = total_opt;
                    (ctx.metadata_callback)(final_name.clone(), total_opt, info_hash.clone());
                } else if stats.total_bytes > 0 && last_reported_total != Some(stats.total_bytes) {
                    last_reported_total = Some(stats.total_bytes);
                    (ctx.metadata_callback)(final_name.clone(), last_reported_total, info_hash.clone());
                }

                let (down_bps, up_bps, peers_live, peers_connected, seeders) =
                    if let Some(ref live) = stats.live {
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

                ctx.completed_atomic.store(stats.progress_bytes, Ordering::Relaxed);
                ctx.speed_bps.store(down_bps, Ordering::Relaxed);
                ctx.upload_speed_bps.store(up_bps, Ordering::Relaxed);
                ctx.connections_atomic.store(peers_live, Ordering::Relaxed);

                let seeding = stats.finished && ctx.manager.seed_after_complete();
                if let Ok(mut slot) = ctx.bt_slot.lock() {
                    *slot = Some(BtInfo {
                        info_hash: info_hash.clone(),
                        peers_connected,
                        peers_live,
                        seeders,
                        upload_speed: up_bps,
                        uploaded_bytes: stats.uploaded_bytes,
                        file_count: stats.file_progress.len().max(1),
                        seeding,
                    });
                }

                if matches!(stats.state, TorrentStatsState::Error) {
                    let err_msg = stats.error.unwrap_or_else(|| "BitTorrent download error".into());
                    let _ = session.delete(TorrentIdOrHash::Id(torrent_id), false).await;
                    return Err(CoreError::Other(err_msg));
                }

                if stats.finished && !ctx.manager.seed_after_complete() {
                    let total_length = stats.total_bytes.max(stats.progress_bytes);
                    let _ = session.delete(TorrentIdOrHash::Id(torrent_id), false).await;
                    return Ok(DownloadOutcome::Completed {
                        final_filename: final_name,
                        total_length,
                        segments: Vec::new(),
                    });
                }
            }
            _ = ctx.cancel_rx.changed() => {
                let reason = *ctx.cancel_rx.borrow();
                if reason == CancelReason::None {
                    continue;
                }
                let stats = handle.stats();
                let _ = session.delete(TorrentIdOrHash::Id(torrent_id), false).await;
                return match reason {
                    CancelReason::Remove => Ok(DownloadOutcome::Cancelled),
                    CancelReason::Pause if stats.finished => Ok(DownloadOutcome::Completed {
                        final_filename: final_name,
                        total_length: stats.total_bytes.max(stats.progress_bytes),
                        segments: Vec::new(),
                    }),
                    CancelReason::Pause | CancelReason::Shutdown => Ok(DownloadOutcome::Paused {
                        completed_length: stats.progress_bytes,
                        segments: Vec::new(),
                    }),
                    CancelReason::None => unreachable!(),
                };
            }
        }
    }
}

fn to_nonzero_u32(bps: u64) -> Option<NonZeroU32> {
    if bps == 0 {
        None
    } else {
        NonZeroU32::new(bps.min(u32::MAX as u64) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnet_detection_and_metadata_parsing() {
        assert!(is_magnet_url(
            "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=Ubuntu+ISO"
        ));
        assert!(is_magnet_url(
            "MAGNET:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862"
        ));
        assert!(!is_magnet_url("https://example.com/file.iso"));

        let (name, hash) = parse_magnet_metadata(
            "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=Ubuntu%20ISO",
        )
        .expect("parse magnet");
        assert_eq!(hash, "cab507494d02ebb1178b38f2e9d7be299c86b862");
        assert_eq!(name, "Ubuntu ISO");

        let (fallback_name, hash2) =
            parse_magnet_metadata("magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862")
                .expect("parse bare magnet");
        assert_eq!(hash2, "cab507494d02ebb1178b38f2e9d7be299c86b862");
        assert_eq!(fallback_name, "magnet-cab507494d02");
    }

    #[test]
    fn torrent_bytes_metadata_parsing() {
        // Minimal valid single-file bencoded .torrent (length 1234, piece length 16384, 1 piece hash)
        let mut torrent = Vec::new();
        torrent.extend_from_slice(
            b"d4:infod6:lengthi1234e4:name8:test.bin12:piece lengthi16384e6:pieces20:",
        );
        torrent.extend_from_slice(&[0xAB; 20]);
        torrent.extend_from_slice(b"ee");

        let (name, total, hash) = parse_torrent_metadata(&torrent).expect("parse torrent");
        assert_eq!(name, "test.bin");
        assert_eq!(total, Some(1234));
        assert_eq!(hash.len(), 40);

        assert!(parse_torrent_metadata(b"not-a-torrent").is_err());
    }

    #[test]
    fn bt_manager_starts_lazily_without_session() {
        let mgr = BtManager::default();
        assert!(!mgr.is_session_running());
    }
}
