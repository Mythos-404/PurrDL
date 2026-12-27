use crate::config::{AppConfig, DEFAULT_USER_AGENT};
use crate::engine::compact_process_heap;
use crate::error::{CoreError, CoreResult};
use crate::model::TaskId;
use librqbit::api::TorrentIdOrHash;
use librqbit::limits::LimitsConfig;
use librqbit::{
    DhtSessionConfig, ListenerOptions, Session, SessionOptions, SessionPersistenceConfig,
};
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

const IDLE_TEARDOWN_SECS: u64 = 15;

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
    pub(super) resume_dir: PathBuf,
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
            resume_dir: AppConfig::default_data_dir().join("bt-fastresume"),
        }
    }

    pub(crate) fn for_database(path: &Path, config: &AppConfig, effective_limit: u64) -> Self {
        use sha2::{Digest, Sha256};
        let mut manager = Self::new(
            config.bt_seed_after_complete,
            effective_limit,
            config.bt_max_upload_limit,
        );
        // Direct CLI and daemon databases can be open simultaneously, but sessions must
        // never share a manifest or a writable piece bitfield.
        let absolute = path.canonicalize().unwrap_or_else(|_| path.to_owned());
        let key = Sha256::digest(absolute.as_os_str().as_encoded_bytes());
        manager.resume_dir.push(format!("{key:x}"));
        manager
    }

    pub fn is_session_running(&self) -> bool {
        self.session_alive.load(Ordering::Relaxed)
    }

    pub fn sync_config(&self, config: &AppConfig) {
        self.sync_limits(config, config.max_overall_download_limit);
    }

    pub(crate) fn sync_limits(&self, config: &AppConfig, effective_limit: u64) {
        self.seed_after_complete
            .store(config.bt_seed_after_complete, Ordering::Relaxed);
        self.download_limit
            .store(effective_limit, Ordering::Relaxed);
        self.upload_limit
            .store(config.bt_max_upload_limit, Ordering::Relaxed);
        if let Ok(guard) = self.session.try_lock()
            && let Some((session, _)) = guard.as_ref()
        {
            if session.ratelimits.get_download_bps() != to_nonzero_u32(effective_limit) {
                session
                    .ratelimits
                    .set_download_bps(to_nonzero_u32(effective_limit));
            }
            if session.ratelimits.get_upload_bps() != to_nonzero_u32(config.bt_max_upload_limit) {
                session
                    .ratelimits
                    .set_upload_bps(to_nonzero_u32(config.bt_max_upload_limit));
            }
        }
    }

    pub fn seed_after_complete(&self) -> bool {
        self.seed_after_complete.load(Ordering::Relaxed)
    }

    pub(super) async fn acquire_session(
        &self,
        config: &AppConfig,
        default_dir: &Path,
    ) -> CoreResult<Arc<Session>> {
        let mut guard = self.session.lock().await;
        let desired_key = SessionNetKey {
            enable_dht: config.bt_enable_dht,
            listen_port: config.bt_listen_port,
        };
        if let Some((existing, key)) = guard.as_ref() {
            if *key == desired_key || self.active_tasks.load(Ordering::Acquire) > 1 {
                return Ok(Arc::clone(existing));
            }
            self.session_alive.store(false, Ordering::Release);
            if let Some((old_session, _)) = guard.take() {
                old_session.stop().await;
            }
        }

        // rqbit 9 re-adds *every* entry from session.json inside new_with_opts, even
        // before returning the session. Discard just that queue (including after a crash),
        // retaining the hash-keyed .bitv/.torrent files. Fail closed if it can't be removed.
        match tokio::fs::remove_file(self.resume_dir.join("session.json")).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let opts = SessionOptions {
            dht: config.bt_enable_dht.then_some(DhtSessionConfig {
                bootstrap_addrs: None,
                port: None,
                persistence: None,
            }),
            fastresume: true,
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(self.resume_dir.clone()),
            }),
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
        session
            .ratelimits
            .set_download_bps(to_nonzero_u32(self.download_limit.load(Ordering::Relaxed)));
        session
            .ratelimits
            .set_upload_bps(to_nonzero_u32(self.upload_limit.load(Ordering::Relaxed)));
        self.session_alive.store(true, Ordering::Release);
        *guard = Some((Arc::clone(&session), desired_key));
        Ok(session)
    }

    pub(crate) async fn forget(&self, id: &TaskId, hash: &str) {
        if hash.len() != 40 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return;
        }
        let guard = self.session.lock().await;
        if let Some((session, _)) = guard.as_ref() {
            let owner = session.with_torrents(|iter| {
                for (i, torrent) in iter {
                    if torrent.info_hash().as_string() == hash {
                        return Some(i);
                    }
                }
                None
            });
            if let Some(owner) = owner {
                if Some(owner) == torrent_id(id) {
                    let _ = session.delete(TorrentIdOrHash::Id(owner), false).await;
                }
                return;
            }
        }
        for ext in ["torrent", "bitv"] {
            let _ = tokio::fs::remove_file(self.resume_dir.join(format!("{hash}.{ext}"))).await;
        }
    }

    pub async fn shutdown(&self) {
        let mut guard = self.session.lock().await;
        self.session_alive.store(false, Ordering::Release);
        if let Some((session, _)) = guard.take() {
            session.stop().await;
            drop(session);
            compact_process_heap();
        }
    }

    pub(super) fn enter_task(self: &Arc<Self>) -> ActiveBtGuard {
        self.active_tasks.fetch_add(1, Ordering::AcqRel);
        self.idle_gen.fetch_add(1, Ordering::AcqRel);
        ActiveBtGuard(Arc::clone(self))
    }

    fn schedule_idle_teardown(self: Arc<Self>) {
        let generation = self.idle_gen.fetch_add(1, Ordering::AcqRel) + 1;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(IDLE_TEARDOWN_SECS)).await;
            let mut guard = self.session.lock().await;
            if self.active_tasks.load(Ordering::Acquire) == 0
                && self.idle_gen.load(Ordering::Acquire) == generation
                && let Some((session, _)) = guard.take()
            {
                self.session_alive.store(false, Ordering::Release);
                session.stop().await;
                drop(session);
                compact_process_heap();
            }
        });
    }
}

pub(super) struct ActiveBtGuard(Arc<BtManager>);

impl Drop for ActiveBtGuard {
    fn drop(&mut self) {
        if self.0.active_tasks.fetch_sub(1, Ordering::AcqRel) == 1 {
            Arc::clone(&self.0).schedule_idle_teardown();
        }
    }
}

pub(super) fn torrent_id(id: &TaskId) -> Option<usize> {
    u64::from_str_radix(id.as_str(), 16)
        .ok()
        .map(|value| value as usize)
}

pub(super) fn to_nonzero_u32(bps: u64) -> Option<NonZeroU32> {
    NonZeroU32::new(bps.min(u32::MAX as u64) as u32)
}
