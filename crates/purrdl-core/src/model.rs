use crate::checksum::ChecksumSpec;
use crate::config::{AppConfig, FileConflictPolicy, PostCompleteAction};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// 16-character lowercase hex identifier (100% compatible with Aria2 GID format).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TaskId(pub String);

impl TaskId {
    pub fn generate() -> Self {
        let value: u64 = rand::random();
        Self(format!("{value:016x}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for TaskId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for TaskId {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Active,
    Waiting,
    Paused,
    Complete,
    Error,
    Removed,
}

impl TaskStatus {
    pub fn aria2_name(self) -> &'static str {
        match self {
            TaskStatus::Active => "active",
            TaskStatus::Waiting => "waiting",
            TaskStatus::Paused => "paused",
            TaskStatus::Complete => "complete",
            TaskStatus::Error => "error",
            TaskStatus::Removed => "removed",
        }
    }

    pub fn is_stopped(self) -> bool {
        matches!(
            self,
            TaskStatus::Complete | TaskStatus::Error | TaskStatus::Removed
        )
    }
}

/// Inclusive byte range `[start, end]` tracked by a download worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub id: u32,
    pub start: u64,
    /// Next byte offset to download. When `current > end`, the segment is complete.
    pub current: u64,
    pub end: u64,
}

impl Segment {
    pub fn new(id: u32, start: u64, end: u64) -> Self {
        Self {
            id,
            start,
            current: start,
            end,
        }
    }

    pub fn total(&self) -> u64 {
        if self.end >= self.start {
            self.end - self.start + 1
        } else {
            0
        }
    }

    pub fn completed(&self) -> u64 {
        self.current.saturating_sub(self.start).min(self.total())
    }

    pub fn remaining(&self) -> u64 {
        if self.current > self.end {
            0
        } else {
            self.end - self.current + 1
        }
    }

    pub fn is_done(&self) -> bool {
        self.current > self.end
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HeuristicPhase {
    #[default]
    Probing,
    HostLearned,
    Saturated,
    RateLimited,
    SpeedCapped,
    SingleStream,
    Fixed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HeuristicInfo {
    pub enabled: bool,
    pub phase: HeuristicPhase,
    pub current_workers: usize,
    pub max_workers: usize,
    pub host_learned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostProfile {
    pub host: String,
    pub optimal_splits: usize,
    pub rate_limit_cap: Option<usize>,
    pub peak_bps: u64,
    pub samples: u32,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskOptions {
    pub dir: Option<PathBuf>,
    pub out: Option<String>,
    pub splits: Option<usize>,
    /// `None` inherits `AppConfig::lazy_ramp_up`.
    pub heuristic_override: Option<bool>,
    pub headers: BTreeMap<String, String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub proxy: Option<String>,
    /// Explicitly bypasses both configured and system/environment proxies.
    pub no_proxy: bool,
    /// Bytes/sec (`None` inherits global default, `Some(0)` = unlimited).
    pub max_download_limit: Option<u64>,
    /// `None` inherits `AppConfig::file_conflict_policy`.
    pub conflict_policy: Option<FileConflictPolicy>,
    pub pause_on_add: bool,
    #[serde(default)]
    pub checksum: Option<ChecksumSpec>,
    /// One-based torrent file indices. None or an empty list selects all files.
    #[serde(default)]
    pub selected_files: Option<Vec<usize>>,
    #[serde(default)]
    pub bt_trackers: Vec<String>,
    #[serde(default)]
    pub max_retries: Option<u32>,
    #[serde(default)]
    pub retry_wait_secs: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct TaskOptionPatch {
    pub max_download_limit: Option<u64>,
    pub splits: Option<usize>,
    pub heuristic_override: Option<bool>,
    pub headers: Option<BTreeMap<String, String>>,
    pub referer: Option<Option<String>>,
    pub user_agent: Option<Option<String>>,
    pub proxy: Option<Option<String>>,
    pub no_proxy: Option<bool>,
    pub selected_files: Option<Option<Vec<usize>>>,
    pub checksum: Option<Option<ChecksumSpec>>,
    pub max_retries: Option<u32>,
    pub retry_wait_secs: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePositionHow {
    Set,
    Cur,
    End,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MirrorSnapshot {
    pub url: String,
    pub ewma_bps: u64,
    pub active_workers: usize,
    pub consecutive_failures: u32,
    pub in_cooldown: bool,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskFileSnapshot {
    pub index: usize,
    /// Path relative to the torrent's output directory, with `/` separators.
    pub path: String,
    pub length: u64,
    pub completed_length: u64,
    pub selected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Http,
    BitTorrent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BtInfo {
    pub info_hash: String,
    pub peers_connected: usize,
    pub peers_live: usize,
    pub seeders: usize,
    pub upload_speed: u64,
    pub uploaded_bytes: u64,
    pub file_count: usize,
    pub seeding: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<TaskFileSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: TaskId,
    #[serde(default)]
    pub kind: TaskKind,
    pub urls: Vec<String>,
    pub dir: PathBuf,
    pub filename: String,
    pub status: TaskStatus,
    pub total_length: Option<u64>,
    pub completed_length: u64,
    pub supports_range: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub segments: Vec<Segment>,
    pub options: TaskOptions,
    #[serde(default)]
    pub info_hash: Option<String>,
    #[serde(default)]
    pub torrent_bytes: Option<Vec<u8>>,
    #[serde(default)]
    pub files: Vec<TaskFileSnapshot>,
    #[serde(default)]
    pub checksum_verified: Option<bool>,
    #[serde(default)]
    pub allow_etag_mismatch_on_resume: bool,
    #[serde(default)]
    pub queue_order: i64,
    #[serde(default)]
    pub retry_count: u32,
    pub error_message: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl TaskRecord {
    pub(crate) fn queue_key(&self) -> (i64, u64) {
        let order = if self.queue_order == 0 {
            self.created_at_ms as i64
        } else {
            self.queue_order
        };
        (order, self.created_at_ms)
    }

    pub(crate) fn mark_complete(&mut self, filename: &str, total_length: u64) {
        filename.clone_into(&mut self.filename);
        self.total_length = Some(total_length);
        self.completed_length = total_length;
        self.segments = Vec::new();
        self.torrent_bytes = None;
        self.status = TaskStatus::Complete;
        self.error_message = None;
    }

    pub fn target_path(&self) -> PathBuf {
        self.dir.join(&self.filename)
    }

    pub fn temp_path(&self) -> PathBuf {
        self.dir.join(format!("{}.purrdl", self.filename))
    }

    pub fn primary_url(&self) -> &str {
        self.urls.first().map(|s| s.as_str()).unwrap_or("")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub id: TaskId,
    #[serde(default)]
    pub kind: TaskKind,
    pub urls: Vec<String>,
    pub dir: PathBuf,
    pub filename: String,
    pub target_path: PathBuf,
    #[serde(default)]
    pub options: TaskOptions,
    pub status: TaskStatus,
    pub total_length: Option<u64>,
    pub completed_length: u64,
    pub download_speed: u64,
    pub connections: usize,
    pub eta_secs: Option<u64>,
    pub progress: f32,
    pub supports_range: bool,
    pub segments: Vec<Segment>,
    #[serde(default)]
    pub heuristic: Option<HeuristicInfo>,
    #[serde(default)]
    pub bt: Option<BtInfo>,
    #[serde(default)]
    pub files: Vec<TaskFileSnapshot>,
    #[serde(default)]
    pub mirrors: Vec<MirrorSnapshot>,
    #[serde(default)]
    pub verifying: bool,
    #[serde(default)]
    pub checksum_verified: Option<bool>,
    #[serde(default)]
    pub retry_count: u32,
    pub error_message: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl TaskSnapshot {
    pub fn from_record(
        record: &TaskRecord,
        download_speed: u64,
        connections: usize,
        heuristic: Option<HeuristicInfo>,
        bt: Option<BtInfo>,
    ) -> Self {
        Self::from_progress(
            record,
            record.completed_length,
            download_speed,
            connections,
            heuristic,
            bt,
            None,
        )
    }

    pub(crate) fn from_progress(
        record: &TaskRecord,
        completed_length: u64,
        download_speed: u64,
        connections: usize,
        heuristic: Option<HeuristicInfo>,
        bt: Option<BtInfo>,
        mirrors: Option<Vec<MirrorSnapshot>>,
    ) -> Self {
        let progress = match record.total_length {
            Some(total) if total > 0 => {
                (completed_length as f64 / total as f64).clamp(0.0, 1.0) as f32
            }
            Some(0) if record.status == TaskStatus::Complete => 1.0,
            _ if record.status == TaskStatus::Complete => 1.0,
            _ => 0.0,
        };

        let eta_secs = match (record.total_length, download_speed) {
            (Some(total), speed) if speed > 0 && total > completed_length => {
                Some((total - completed_length) / speed)
            }
            _ => None,
        };

        let mut bt = bt.or_else(|| {
            if record.kind == TaskKind::BitTorrent {
                Some(BtInfo {
                    info_hash: record.info_hash.clone().unwrap_or_default(),
                    file_count: record.files.len(),
                    ..Default::default()
                })
            } else {
                None
            }
        });

        Self {
            id: record.id.clone(),
            kind: record.kind,
            urls: record.urls.clone(),
            dir: record.dir.clone(),
            filename: record.filename.clone(),
            target_path: record.target_path(),
            options: record.options.clone(),
            status: record.status,
            total_length: record.total_length,
            completed_length,
            download_speed,
            connections,
            eta_secs,
            progress,
            supports_range: record.supports_range,
            segments: record.segments.clone(),
            heuristic,
            files: match &mut bt {
                Some(info) if !info.files.is_empty() => std::mem::take(&mut info.files),
                _ => record.files.clone(),
            },
            bt,
            mirrors: mirrors.unwrap_or_else(|| {
                if record.kind == TaskKind::Http {
                    record
                        .urls
                        .iter()
                        .map(|url| MirrorSnapshot {
                            url: url.clone(),
                            ..Default::default()
                        })
                        .collect()
                } else {
                    Vec::new()
                }
            }),
            verifying: false,
            checksum_verified: record.checksum_verified,
            retry_count: record.retry_count,
            error_message: record.error_message.clone(),
            created_at_ms: record.created_at_ms,
            updated_at_ms: record.updated_at_ms,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GlobalStats {
    pub download_speed: u64,
    pub upload_speed: u64,
    pub num_active: usize,
    pub num_waiting: usize,
    pub num_stopped: usize,
    pub num_stopped_total: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EngineSnapshot {
    pub tasks: Vec<TaskSnapshot>,
    pub stats: GlobalStats,
    pub config: AppConfig,
    #[serde(default)]
    pub learned_hosts: usize,
    #[serde(default)]
    pub effective_download_limit: u64,
    #[serde(default)]
    pub post_complete_action: PostCompleteAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineTick {
    pub updated_tasks: Vec<TaskSnapshot>,
    pub stats: GlobalStats,
    pub effective_download_limit: u64,
    pub post_complete_action: PostCompleteAction,
}

impl EngineSnapshot {
    /// Merge only progress into the last full (structural) snapshot.
    pub fn apply_tick(&mut self, tick: EngineTick) {
        for task in tick.updated_tasks {
            if let Some(current) = self
                .tasks
                .iter_mut()
                .find(|t| t.id == task.id && t.status == TaskStatus::Active)
            {
                *current = task;
            }
        }
        self.stats = tick.stats;
        self.effective_download_limit = tick.effective_download_limit;
        self.post_complete_action = tick.post_complete_action;
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
